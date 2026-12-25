//! Dates round-trip through DATETIME(3). sqlx negotiates CLIENT_FOUND_ROWS,
//! so affected counts include matched rows with no changed values.

use super::*;
use crate::test_support::test_store as new_test_store;
use chrono::Duration;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap()
}

async fn count_device_tokens(s: &Store, device_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM device_tokens WHERE device_id = ?")
        .bind(device_id)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn fresh_schema_does_not_create_endpoints_table() {
    let (s, _db) = new_test_store().await;
    assert_eq!(s.count_users().await.unwrap(), 0);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name = 'endpoints'",
    )
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(count, 0, "fresh omts schema must not create endpoints");
}

#[tokio::test]
async fn migration_adds_terminal_session_activity_columns_idempotently() {
    let (store, db) = crate::test_support::test_store_fresh().await;

    sqlx::query(
        "ALTER TABLE terminal_sessions DROP COLUMN activity_updated_at, \
         DROP COLUMN activity_active, DROP COLUMN activity_acknowledged_at, DROP COLUMN pending",
    )
    .execute(store.pool())
    .await
    .unwrap();

    let migrated = Store::connect_with(db.connect_options()).await.unwrap();
    let ordered: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = 'terminal_sessions' \
         AND column_name IN ('exit_code', 'activity_active', 'activity_updated_at', 'activity_acknowledged_at', 'pending', 'created_at') \
         ORDER BY ordinal_position",
    )
    .fetch_all(migrated.pool())
    .await
    .unwrap();
    assert_eq!(
        ordered,
        [
            "exit_code",
            "activity_active",
            "activity_updated_at",
            "activity_acknowledged_at",
            "pending",
            "created_at"
        ]
    );

    Store::connect_with(db.connect_options()).await.unwrap();
}

#[tokio::test]
async fn simultaneous_connects_serialize_on_the_schema_lock() {
    let (store, db) = crate::test_support::test_store_fresh().await;
    store
        .create_user(&make_user("existing", "alice"))
        .await
        .unwrap();
    sqlx::query("ALTER TABLE users DROP COLUMN last_login_at")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DROP INDEX idx_fp_log_user_device ON pubkey_fp_change_log")
        .execute(store.pool())
        .await
        .unwrap();

    let (a, b) = tokio::try_join!(
        Store::connect_with(db.connect_options()),
        Store::connect_with(db.connect_options()),
    )
    .unwrap();
    assert!(a
        .get_user_by_id("existing")
        .await
        .unwrap()
        .last_login_at
        .is_some());
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = 'pubkey_fp_change_log' \
         AND index_name = 'idx_fp_log_user_device' ORDER BY seq_in_index",
    )
    .fetch_all(b.pool())
    .await
    .unwrap();
    assert_eq!(columns, ["user_id", "device_id", "changed_at"]);
}

#[tokio::test]
async fn migration_backfills_activity_acknowledged_at_only_when_added() {
    let (store, db) = crate::test_support::test_store_fresh().await;
    let n = now();
    let activity_at = n - Duration::seconds(1);

    store
        .create_device(&Device {
            name: "Activity migration device".into(),
            registration_token_hash: "rh-activity-migration".into(),
            device_token_hash: "dh-activity-migration".into(),
            ..crate::test_support::device("dev-activity-migration", "u-activity-migration", n)
        })
        .await
        .unwrap();
    store
        .create_terminal_session(&TerminalSession {
            name: "bash".into(),
            pid: 1,
            activity_updated_at: Some(activity_at),
            ..crate::test_support::session(
                "session-activity-migration",
                "u-activity-migration",
                "dev-activity-migration",
                n,
            )
        })
        .await
        .unwrap();

    // Emulate a pre-ack schema while preserving the existing activity
    // timestamp that the migration must use as its initial read cursor.
    sqlx::query("ALTER TABLE terminal_sessions DROP COLUMN activity_acknowledged_at")
        .execute(store.pool())
        .await
        .unwrap();

    let migrated = Store::connect_with(db.connect_options()).await.unwrap();
    let seeded = migrated
        .get_terminal_session("u-activity-migration", "session-activity-migration")
        .await
        .unwrap();
    assert_eq!(seeded.activity_updated_at, Some(activity_at));
    assert_eq!(
        seeded.activity_acknowledged_at,
        Some(activity_at),
        "existing activity must be considered read during the one-time backfill"
    );

    // A later transition creates a real unread completion. A second startup
    // must leave its acknowledgement cursor untouched.
    migrated
        .update_terminal_session_activity("session-activity-migration", false)
        .await
        .unwrap();
    let unread = migrated
        .get_terminal_session("u-activity-migration", "session-activity-migration")
        .await
        .unwrap();
    assert_ne!(
        unread.activity_updated_at, unread.activity_acknowledged_at,
        "new activity after migration must be unread"
    );

    let restarted = Store::connect_with(db.connect_options()).await.unwrap();
    let preserved = restarted
        .get_terminal_session("u-activity-migration", "session-activity-migration")
        .await
        .unwrap();
    assert_eq!(preserved.activity_updated_at, unread.activity_updated_at);
    assert_eq!(
        preserved.activity_acknowledged_at,
        unread.activity_acknowledged_at
    );
}

#[tokio::test]
async fn test_create_and_get_device() {
    let (s, _db) = new_test_store().await;
    let n = now();

    let d = Device {
        name: "My Laptop".into(),
        registration_token_hash: "reghash1".into(),
        device_token_hash: "devhash1".into(),
        registered_ip: "127.0.0.1".into(),
        ..crate::test_support::device("dev-1", "", n)
    };
    s.create_device(&d).await.unwrap();

    let got = s.get_device_by_token_hash("devhash1").await.unwrap();
    assert_eq!(got.id, d.id);
    assert_eq!(got.name, d.name);
    assert_eq!(got.registered_ip, d.registered_ip);

    let got2 = s.get_device_by_id("", "dev-1").await.unwrap();
    assert_eq!(got2.id, d.id);
}

#[tokio::test]
async fn test_revoke_device() {
    let (s, _db) = new_test_store().await;
    let n = now();

    let d = Device {
        name: "Revokable".into(),
        registration_token_hash: "rh".into(),
        device_token_hash: "dh".into(),
        ..crate::test_support::device("dev-r", "", n)
    };
    s.create_device(&d).await.unwrap();
    s.revoke_device("", "dev-r").await.unwrap();

    let got = s.get_device_by_id("", "dev-r").await.unwrap();
    assert_eq!(got.status, "revoked");
}

#[tokio::test]
async fn test_list_devices() {
    let (s, _db) = new_test_store().await;
    let n = now();

    for (i, name) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
        let d = Device {
            registration_token_hash: format!("rh{name}"),
            device_token_hash: format!("dh{name}"),
            created_at: n + Duration::seconds(i as i64),
            ..crate::test_support::device(name, "", n)
        };
        s.create_device(&d).await.unwrap();
    }

    let devices = s.list_devices("").await.unwrap();
    assert_eq!(devices.len(), 3);
    assert_eq!(devices[0].id, "Gamma");
    let summaries = s.list_device_summaries("").await.unwrap();
    assert_eq!(summaries.len(), devices.len());
    for (device, summary) in devices.iter().zip(summaries) {
        let mut expected = serde_json::to_value(device).unwrap();
        expected["catalog_on_device"] = false.into();
        assert_eq!(serde_json::to_value(summary).unwrap(), expected);
    }
}

#[tokio::test]
async fn test_device_client_os_persisted() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "wsl".into(),
        registration_token_hash: "rh".into(),
        device_token_hash: "dh".into(),
        client_version: "3.39.0".into(),
        client_os: "linux".into(),
        ..crate::test_support::device("dev-os", "", n)
    })
    .await
    .unwrap();

    let got = s.get_device_by_id("", "dev-os").await.unwrap();
    assert_eq!(got.client_os, "linux");
}

#[tokio::test]
async fn test_audit_log() {
    let (s, _db) = new_test_store().await;
    let n = now();

    let entries = vec![
        AuditEntry {
            id: 0,
            user_id: String::new(),
            device_id: "dev-a1".into(),
            action: "login".into(),
            source_ip: "1.2.3.4".into(),
            token_prefix: "abc".into(),
            details: "first".into(),
            created_at: n,
        },
        AuditEntry {
            id: 0,
            user_id: String::new(),
            device_id: "dev-a1".into(),
            action: "logout".into(),
            source_ip: "1.2.3.4".into(),
            token_prefix: "abc".into(),
            details: "second".into(),
            created_at: n + Duration::seconds(1),
        },
        AuditEntry {
            id: 0,
            user_id: String::new(),
            device_id: "dev-a2".into(),
            action: "login".into(),
            source_ip: "5.6.7.8".into(),
            token_prefix: "xyz".into(),
            details: "other".into(),
            created_at: n,
        },
    ];
    for e in &entries {
        s.insert_audit(e).await.unwrap();
    }

    let got = s.list_audit_by_device("dev-a1", 10).await.unwrap();
    assert_eq!(got.len(), 2);
    // Ordered by created_at DESC, so "logout" first
    assert_eq!(got[0].action, "logout");
}

#[tokio::test]
async fn test_resume_device() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "dev".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        status: "revoked".into(),
        ..crate::test_support::device("d1", "", n)
    })
    .await
    .unwrap();

    s.resume_device("", "d1").await.unwrap();
    let got = s.get_device_by_id("", "d1").await.unwrap();
    assert_eq!(got.status, "active");
}

#[tokio::test]
async fn test_delete_device() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "dev".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        ..crate::test_support::device("d1", "", n)
    })
    .await
    .unwrap();

    assert_eq!(count_device_tokens(&s, "d1").await, 1);
    s.delete_device("", "d1").await.unwrap();
    assert!(s.get_device_by_id("", "d1").await.is_err());
    assert_eq!(count_device_tokens(&s, "d1").await, 0);
}

#[tokio::test]
async fn test_delete_device_with_sessions() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "dev".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        ..crate::test_support::device("d1", "u1", n)
    })
    .await
    .unwrap();

    s.create_terminal_session(&TerminalSession {
        name: "test".into(),
        ..crate::test_support::session("s1", "u1", "d1", n)
    })
    .await
    .unwrap();

    // Delete should succeed despite FK reference
    s.delete_device("u1", "d1").await.unwrap();
    assert!(s.get_device_by_id("u1", "d1").await.is_err());

    // Session should also be gone
    assert!(s.get_terminal_session("u1", "s1").await.is_err());
}

#[tokio::test]
async fn test_delete_device_wrong_owner_preserves_sessions() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "victim-device".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        ..crate::test_support::device("d-victim", "victim", n)
    })
    .await
    .unwrap();

    s.create_terminal_session(&TerminalSession {
        name: "victim-session".into(),
        ..crate::test_support::session("s-victim", "victim", "d-victim", n)
    })
    .await
    .unwrap();

    assert!(s.delete_device("attacker", "d-victim").await.is_err());
    assert!(s.get_device_by_id("victim", "d-victim").await.is_ok());
    assert!(s.get_terminal_session("victim", "s-victim").await.is_ok());
}

#[tokio::test]
async fn test_rollback_setup_backed_registration_deletes_device_and_restores_token() {
    let (s, _db) = new_test_store().await;
    let n = now();
    let expires = n + Duration::hours(1);
    s.create_device(&Device {
        name: "setup-device".into(),
        registration_token_hash: "reg-rollback".into(),
        device_token_hash: "devtok-rollback".into(),
        ..crate::test_support::device("d-rollback", "u1", n)
    })
    .await
    .unwrap();
    s.create_terminal_session(&TerminalSession {
        name: "test".into(),
        ..crate::test_support::session("s-rollback", "u1", "d-rollback", n)
    })
    .await
    .unwrap();

    s.rollback_setup_backed_registration("u1", "d-rollback", "reg-rollback", &expires)
        .await
        .unwrap();

    assert!(matches!(
        s.get_device_by_id("u1", "d-rollback").await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        s.get_terminal_session("u1", "s-rollback").await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(count_device_tokens(&s, "d-rollback").await, 0);
    assert_eq!(
        s.get_registration_token("reg-rollback").await.unwrap(),
        ("u1".to_string(), expires)
    );
}

#[tokio::test]
async fn test_rollback_setup_backed_registration_is_atomic_when_restore_fails() {
    let (s, _db) = new_test_store().await;
    let n = now();
    let expires = n + Duration::hours(1);
    s.create_device(&Device {
        name: "setup-device".into(),
        registration_token_hash: "reg-rollback-fail".into(),
        device_token_hash: "devtok-rollback-fail".into(),
        ..crate::test_support::device("d-rollback-fail", "u1", n)
    })
    .await
    .unwrap();
    s.create_terminal_session(&TerminalSession {
        name: "test".into(),
        ..crate::test_support::session("s-rollback-fail", "u1", "d-rollback-fail", n)
    })
    .await
    .unwrap();

    // The SQLite version forced the restore INSERT to fail with a trigger.
    // MySQL equivalent: pre-insert a registration_tokens row with the same
    // token_hash for a DIFFERENT user. The u1-scoped DELETE inside
    // rollback_setup_backed_registration cannot remove it, so the restore
    // INSERT hits a duplicate primary key and the whole transaction must
    // roll back.
    let other_expires = n + Duration::hours(2);
    sqlx::query(
        "INSERT INTO registration_tokens (token_hash, user_id, created_at, expires_at) \
         VALUES ('reg-rollback-fail', 'user-b', ?, ?)",
    )
    .bind(to_db(&n))
    .bind(to_db(&other_expires))
    .execute(s.pool())
    .await
    .unwrap();

    assert!(
        s.rollback_setup_backed_registration(
            "u1",
            "d-rollback-fail",
            "reg-rollback-fail",
            &expires
        )
        .await
        .is_err()
    );
    assert!(s.get_device_by_id("u1", "d-rollback-fail").await.is_ok());
    assert!(
        s.get_terminal_session("u1", "s-rollback-fail")
            .await
            .is_ok()
    );
    assert_eq!(count_device_tokens(&s, "d-rollback-fail").await, 1);
    // The pre-existing row (user-b's token) must survive the failed restore
    // untouched — the failed transaction may not delete it either.
    assert_eq!(
        s.get_registration_token("reg-rollback-fail").await.unwrap(),
        ("user-b".to_string(), other_expires)
    );
}

#[tokio::test]
async fn test_rollback_setup_backed_registration_restores_token_when_device_is_missing() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.rollback_setup_backed_registration("u1", "d-missing", "reg-missing", &expires)
        .await
        .unwrap();

    assert_eq!(count_device_tokens(&s, "d-missing").await, 0);
    assert_eq!(
        s.get_registration_token("reg-missing").await.unwrap(),
        ("u1".to_string(), expires)
    );
}

#[tokio::test]
async fn test_rollback_setup_backed_registration_does_not_clobber_other_users_token() {
    let (s, _db) = new_test_store().await;
    let user_b_expires = now() + Duration::hours(2);

    s.create_registration_token("shared-reg-hash", "user-b", &user_b_expires)
        .await
        .unwrap();

    assert!(
        s.rollback_setup_backed_registration(
            "user-a",
            "missing-device",
            "shared-reg-hash",
            &(now() + Duration::hours(1))
        )
        .await
        .is_err()
    );
    assert_eq!(
        s.get_registration_token("shared-reg-hash").await.unwrap(),
        ("user-b".to_string(), user_b_expires)
    );
}

#[tokio::test]
async fn test_admin_delete_device_with_sessions() {
    let (s, _db) = new_test_store().await;
    let n = now();
    s.create_device(&Device {
        name: "dev2".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        ..crate::test_support::device("d2", "u1", n)
    })
    .await
    .unwrap();

    s.create_terminal_session(&TerminalSession {
        name: "test".into(),
        status: "exited".into(),
        ..crate::test_support::session("s2", "u1", "d2", n)
    })
    .await
    .unwrap();

    assert_eq!(count_device_tokens(&s, "d2").await, 1);
    // Admin delete should succeed despite FK reference
    s.admin_delete_device("d2").await.unwrap();
    assert!(s.get_device_by_id("u1", "d2").await.is_err());
    assert!(s.get_terminal_session("u1", "s2").await.is_err());
    assert_eq!(count_device_tokens(&s, "d2").await, 0);
}

#[tokio::test]
async fn test_admin_device_ops() {
    let (s, _db) = new_test_store().await;
    let n = now();

    s.create_device(&Device {
        name: "TestDev".into(),
        registration_token_hash: "r".into(),
        device_token_hash: "t".into(),
        ..crate::test_support::device("d-admin", "user_a", n)
    })
    .await
    .unwrap();

    // Normal user_b cannot delete user_a's device
    assert!(s.delete_device("user_b", "d-admin").await.is_err());

    // Admin revoke
    s.admin_revoke_device("d-admin").await.unwrap();
    let got = s.get_device_by_id("user_a", "d-admin").await.unwrap();
    assert_eq!(got.status, "revoked");

    // Admin resume
    s.admin_resume_device("d-admin").await.unwrap();
    let got = s.get_device_by_id("user_a", "d-admin").await.unwrap();
    assert_eq!(got.status, "active");

    // Admin delete (no user_id filter)
    s.admin_delete_device("d-admin").await.unwrap();
    assert!(s.get_device_by_id("user_a", "d-admin").await.is_err());
}

#[tokio::test]
async fn test_config() {
    let (s, _db) = new_test_store().await;
    assert_eq!(s.get_config("nonexistent").await.unwrap(), "");
    s.set_config("theme", "dark").await.unwrap();
    assert_eq!(s.get_config("theme").await.unwrap(), "dark");
    s.set_config("theme", "light").await.unwrap();
    assert_eq!(s.get_config("theme").await.unwrap(), "light");
    s.set_config("my_key", "my_value").await.unwrap();
    assert_eq!(s.get_config("my_key").await.unwrap(), "my_value");

    s.set_config("private", "must stay private").await.unwrap();
    assert!(s.get_configs(&[]).await.unwrap().is_empty());
    let settings = s
        .get_configs(&["my_key", "theme", "nonexistent", "theme"])
        .await
        .unwrap();
    assert_eq!(settings.len(), 2);
    assert_eq!(settings["theme"], "light");
    assert_eq!(settings["my_key"], "my_value");
}

#[tokio::test]
async fn test_terminal_session_crud() {
    let (s, _db) = new_test_store().await;
    let n = now();

    s.create_device(&Device {
        name: "Dev".into(),
        registration_token_hash: "rh".into(),
        device_token_hash: "dh".into(),
        ..crate::test_support::device("dev-ts", "", n)
    })
    .await
    .unwrap();

    let ts = TerminalSession {
        name: "bash".into(),
        cmd: "/bin/bash".into(),
        args: r#"["-l"]"#.into(),
        cwd: "/home/user".into(),
        env: r#"{"TERM":"xterm"}"#.into(),
        status: "starting".into(),
        ..crate::test_support::session("ts-1", "", "dev-ts", n)
    };
    s.create_terminal_session(&ts).await.unwrap();

    let got = s.get_terminal_session("", "ts-1").await.unwrap();
    assert_eq!(got.cmd, "/bin/bash");
    assert_eq!(got.name, "bash");
    assert_eq!(got.status, "starting");

    // UpdateStatus
    s.update_terminal_session_status("ts-1", "running", 0)
        .await
        .unwrap();
    let got = s.get_terminal_session("", "ts-1").await.unwrap();
    assert_eq!(got.status, "running");

    // UpdatePid
    s.update_terminal_session_pid("ts-1", 12345).await.unwrap();
    let got = s.get_terminal_session("", "ts-1").await.unwrap();
    assert_eq!(got.pid, 12345);

    let ts2 = TerminalSession {
        name: "zsh".into(),
        cmd: "/bin/zsh".into(),
        cwd: "/home/user".into(),
        status: "starting".into(),
        ..crate::test_support::session("ts-2", "", "dev-ts", n + Duration::seconds(1))
    };
    s.create_terminal_session(&ts2).await.unwrap();

    // List
    let sessions = s.list_terminal_sessions("").await.unwrap();
    assert_eq!(sessions.len(), 2);
    // Ordered by created_at DESC, so ts-2 first
    assert_eq!(sessions[0].id, "ts-2");

    // ListByDevice
    let sessions = s.list_terminal_sessions_by_device("dev-ts").await.unwrap();
    assert_eq!(sessions.len(), 2);

    // Delete
    s.delete_terminal_session("", "ts-1").await.unwrap();
    assert!(s.get_terminal_session("", "ts-1").await.is_err());

    let sessions = s.list_terminal_sessions("").await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "ts-2");

    // GroupName: create with group, verify round-trip
    let ts3 = TerminalSession {
        name: "vim".into(),
        group_name: "dev-servers".into(),
        cmd: "/usr/bin/vim".into(),
        cwd: "/tmp".into(),
        status: "starting".into(),
        ..crate::test_support::session("ts-3", "", "dev-ts", n + Duration::seconds(2))
    };
    s.create_terminal_session(&ts3).await.unwrap();
    let got = s.get_terminal_session("", "ts-3").await.unwrap();
    assert_eq!(got.group_name, "dev-servers");

    // UpdateTerminalSessionGroup
    s.update_terminal_session_group("", "ts-3", "prod-servers")
        .await
        .unwrap();
    let got = s.get_terminal_session("", "ts-3").await.unwrap();
    assert_eq!(got.group_name, "prod-servers");

    let sessions = s.list_terminal_sessions("").await.unwrap();
    let found = sessions
        .iter()
        .any(|s| s.id == "ts-3" && s.group_name == "prod-servers");
    assert!(found, "ts-3 with group_name 'prod-servers' not found");
}

#[tokio::test]
async fn terminal_session_activity_roundtrip_touch_and_clear() {
    let (s, _db) = new_test_store().await;
    let n = now();

    s.create_device(&Device {
        name: "Activity device".into(),
        registration_token_hash: "rh-activity".into(),
        device_token_hash: "dh-activity".into(),
        ..crate::test_support::device("dev-activity", "u-activity", n)
    })
    .await
    .unwrap();

    let activity_at = n - Duration::seconds(1);
    let session = TerminalSession {
        name: "bash".into(),
        pid: 123,
        activity_active: true,
        activity_updated_at: Some(activity_at),
        ..crate::test_support::session("session-activity", "u-activity", "dev-activity", n)
    };
    s.create_terminal_session(&session).await.unwrap();

    // Both activity fields are part of the normal create/get/list roundtrip.
    let got = s
        .get_terminal_session("u-activity", "session-activity")
        .await
        .unwrap();
    assert!(got.activity_active);
    assert_eq!(got.activity_updated_at, Some(activity_at));
    assert_eq!(
        s.list_terminal_sessions("u-activity").await.unwrap()[0].activity_updated_at,
        Some(activity_at)
    );

    // Activity updates must not age the lifecycle timestamp.
    s.update_terminal_session_activity("session-activity", false)
        .await
        .unwrap();
    let got = s
        .get_terminal_session("u-activity", "session-activity")
        .await
        .unwrap();
    assert!(!got.activity_active);
    assert!(got.activity_updated_at.is_some());
    assert_eq!(got.updated_at, session.updated_at);

    // Acknowledgement is scoped to the owning user and copies the current
    // activity timestamp. Repeating the same acknowledgement is idempotent.
    let before_ack = got.activity_acknowledged_at;
    assert!(matches!(
        s.acknowledge_terminal_session_activity("another-user", "session-activity")
            .await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(
        s.get_terminal_session("u-activity", "session-activity")
            .await
            .unwrap()
            .activity_acknowledged_at,
        before_ack,
        "a different user must not be able to acknowledge the session"
    );
    s.acknowledge_terminal_session_activity("u-activity", "session-activity")
        .await
        .unwrap();
    let acknowledged = s
        .get_terminal_session("u-activity", "session-activity")
        .await
        .unwrap();
    assert_eq!(
        acknowledged.activity_acknowledged_at,
        acknowledged.activity_updated_at
    );
    s.acknowledge_terminal_session_activity("u-activity", "session-activity")
        .await
        .unwrap();
    assert_eq!(
        s.get_terminal_session("u-activity", "session-activity")
            .await
            .unwrap()
            .activity_acknowledged_at,
        acknowledged.activity_acknowledged_at,
        "acknowledging twice must keep the same cursor"
    );

    // A lifecycle transition out of running must never retain a stale active
    // bit, even when it comes through a non-activity code path.
    s.update_terminal_session_activity("session-activity", true)
        .await
        .unwrap();
    s.update_terminal_session_status("session-activity", "exited", 0)
        .await
        .unwrap();
    let got = s
        .get_terminal_session("u-activity", "session-activity")
        .await
        .unwrap();
    assert!(!got.activity_active);
    assert!(got.activity_updated_at.is_some());

    s.update_terminal_session_activity("session-activity", true)
        .await
        .unwrap();
    assert!(
        !s.get_terminal_session("u-activity", "session-activity")
            .await
            .unwrap()
            .activity_active,
        "non-running sessions cannot be promoted to active"
    );
}

#[tokio::test]
async fn terminal_session_pending_flag_is_owner_scoped_and_independent() {
    let (s, _db) = new_test_store().await;
    let n = now();

    s.create_device(&Device {
        name: "Pending device".into(),
        registration_token_hash: "rh-pending".into(),
        device_token_hash: "dh-pending".into(),
        ..crate::test_support::device("dev-pending", "u-pending", n)
    })
    .await
    .unwrap();

    s.create_terminal_session(&TerminalSession {
        name: "bash".into(),
        pid: 5,
        activity_active: true,
        activity_updated_at: Some(n),
        ..crate::test_support::session("session-pending", "u-pending", "dev-pending", n)
    })
    .await
    .unwrap();

    // Default is unset; toggling sets the flag and persists through get/list.
    assert!(
        !s.get_terminal_session("u-pending", "session-pending")
            .await
            .unwrap()
            .pending
    );
    s.update_terminal_session_pending("u-pending", "session-pending", true)
        .await
        .unwrap();
    assert!(
        s.get_terminal_session("u-pending", "session-pending")
            .await
            .unwrap()
            .pending
    );
    assert!(s.list_terminal_sessions("u-pending").await.unwrap()[0].pending);

    // The flag is user state: it must survive lifecycle/activity writes.
    s.update_terminal_session_status("session-pending", "running", 0)
        .await
        .unwrap();
    s.acknowledge_terminal_session_activity("u-pending", "session-pending")
        .await
        .unwrap();
    assert!(
        s.get_terminal_session("u-pending", "session-pending")
            .await
            .unwrap()
            .pending,
        "acknowledgement must not clear the pending flag"
    );

    // Owner-scoped, idempotent on untoggle.
    assert!(matches!(
        s.update_terminal_session_pending("another-user", "session-pending", false)
            .await,
        Err(StorageError::NotFound)
    ));
    s.update_terminal_session_pending("u-pending", "session-pending", false)
        .await
        .unwrap();
    s.update_terminal_session_pending("u-pending", "session-pending", false)
        .await
        .unwrap();
    assert!(
        !s.get_terminal_session("u-pending", "session-pending")
            .await
            .unwrap()
            .pending
    );
}

#[tokio::test]
async fn test_trusted_device_crud() {
    let (s, _db) = new_test_store().await;
    let n = now();
    let td = TrustedDevice {
        id: 0,
        user_id: String::new(),
        display_name: "Office browser".into(),
        trust_token_hash: "hash1".into(),
        user_agent_summary: "Chrome/120".into(),
        ip: "1.2.3.4".into(),
        expires_at: n + Duration::hours(24),
        created_at: n,
        last_used_at: n,
    };
    let id = s.create_trusted_device(&td).await.unwrap();
    assert_ne!(id, 0);

    // GetByHash
    let got = s.get_trusted_device_by_hash("hash1").await.unwrap();
    assert_eq!(got.trust_token_hash, "hash1");
    assert_eq!(got.display_name, "Office browser");
    assert_eq!(got.user_agent_summary, "Chrome/120");
    assert_eq!(got.ip, "1.2.3.4");
    assert_eq!(got.id, id);

    // UpdateLastUsed
    s.update_trusted_device_last_used(id).await.unwrap();
    let got = s.get_trusted_device_by_hash("hash1").await.unwrap();
    assert!(got.last_used_at >= n);

    let td2 = TrustedDevice {
        id: 0,
        user_id: String::new(),
        display_name: String::new(),
        trust_token_hash: "hash2".into(),
        user_agent_summary: "Firefox/121".into(),
        ip: "5.6.7.8".into(),
        expires_at: n + Duration::hours(48),
        created_at: n + Duration::seconds(1),
        last_used_at: n,
    };
    s.create_trusted_device(&td2).await.unwrap();

    // List
    let devices = s.list_trusted_devices("").await.unwrap();
    assert_eq!(devices.len(), 2);

    // Delete
    s.delete_trusted_device("", id).await.unwrap();
    assert!(s.get_trusted_device_by_hash("hash1").await.is_err());

    let devices = s.list_trusted_devices("").await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].trust_token_hash, "hash2");

    // CleanExpired
    let td3 = TrustedDevice {
        id: 0,
        user_id: String::new(),
        display_name: String::new(),
        trust_token_hash: "expired-hash".into(),
        user_agent_summary: "Old".into(),
        ip: "9.9.9.9".into(),
        expires_at: n - Duration::hours(1), // expired
        created_at: n,
        last_used_at: n,
    };
    s.create_trusted_device(&td3).await.unwrap();

    s.clean_expired_trusted_devices().await.unwrap();

    let devices = s.list_trusted_devices("").await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].trust_token_hash, "hash2");
}

#[tokio::test]
async fn trusted_device_display_name_backfills_from_user_agent_summary() {
    let (s, db) = new_test_store().await;
    let n = now();
    // Seed a legacy-shape row: display_name empty, user_agent_summary set
    // (raw INSERT so the backfill cannot run before the reconnect below).
    sqlx::query(
        "INSERT INTO trusted_devices \
         (user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at, created_at, last_used_at) \
         VALUES ('user-a', '', 'hash-backfill', 'Safari on iPad', '10.0.0.2', ?, ?, ?)",
    )
    .bind(to_db(&(n + Duration::hours(24))))
    .bind(to_db(&n))
    .bind(to_db(&n))
    .execute(s.pool())
    .await
    .unwrap();

    // Reconnect to the same database: connect_with re-runs the boot
    // migrations, including the display_name backfill.
    let store = Store::connect_with(db.connect_options()).await.unwrap();
    let devices = store.list_trusted_devices("user-a").await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].display_name, "Safari on iPad");
    assert_eq!(devices[0].user_agent_summary, "Safari on iPad");
}

fn make_user(id: &str, username: &str) -> User {
    let n = now();
    User {
        display_name: format!("Display {username}"),
        email: format!("{username}@example.com"),
        password_hash: "hashed_password".into(),
        ..crate::test_support::user(id, username, n)
    }
}

#[tokio::test]
async fn test_create_and_get_user() {
    let (s, _db) = new_test_store().await;

    let u = make_user("user-1", "alice");
    s.create_user(&u).await.unwrap();

    let got = s.get_user_by_id("user-1").await.unwrap();
    assert_eq!(got.id, u.id);
    assert_eq!(got.username, u.username);
    assert_eq!(got.display_name, u.display_name);
    assert_eq!(got.email, u.email);
    assert_eq!(got.password_hash, u.password_hash);
    assert_eq!(got.role, u.role);
    assert_eq!(got.totp_enabled, u.totp_enabled);
    assert_eq!(got.status, u.status);
    assert_eq!(got.auth_version, 0);

    let access = s.get_user_access(&u.id).await.unwrap();
    assert_eq!(access.id, u.id);
    assert_eq!(access.username, u.username);
    assert!(access.matches_session(&u.role, 0));
    assert!(!access.matches_session("admin", 0));
    assert!(!access.matches_session(&u.role, 1));
    assert!(matches!(
        s.get_user_access("nonexistent").await,
        Err(StorageError::NotFound)
    ));

    let got2 = s.get_user_by_username("alice").await.unwrap();
    assert_eq!(got2.id, u.id);

    // not found by id
    assert!(s.get_user_by_id("nonexistent").await.is_err());

    // not found by username
    assert!(s.get_user_by_username("nobody").await.is_err());
}

#[tokio::test]
async fn test_update_user_p2p_relay_roundtrip() {
    let (s, _db) = new_test_store().await;
    s.create_user(&make_user("user-1", "alice")).await.unwrap();
    assert!(!s.get_user_by_id("user-1").await.unwrap().p2p_relay_deny);

    // Flip on; an unknown id reports Ok(false).
    assert!(s.update_user_p2p_relay("user-1", true).await.unwrap());
    assert!(s.get_user_by_id("user-1").await.unwrap().p2p_relay_deny);
    assert!(s.get_user_access("user-1").await.unwrap().p2p_relay_deny);
    assert!(!s.update_user_p2p_relay("nobody", true).await.unwrap());

    // Writing the same deny value again still reports Ok(true): the row
    // exists (updated_at moves), so the CHANGED-rows disambiguation must
    // not read an identical write as "missing user".
    assert!(s.update_user_p2p_relay("user-1", true).await.unwrap());
    assert!(s.get_user_by_id("user-1").await.unwrap().p2p_relay_deny);
}

#[tokio::test]
async fn migrate_p2p_relay_allowlist_backfills_and_marks_ledger() {
    let (s, _db) = new_test_store().await;
    for (id, name) in [("u1", "alice"), ("u2", "bob"), ("u3", "carol")] {
        s.create_user(&make_user(id, name)).await.unwrap();
    }
    s.set_config("p2p_relay_mode", " allowlist ").await.unwrap();
    s.set_config("p2p_relay_allowlist", "alice , bob,alice,")
        .await
        .unwrap();

    let (applied, denied) = s.migrate_p2p_relay_allowlist().await.unwrap();
    assert!(!applied);
    assert_eq!(denied, 1, "only carol (not in the list) is denied");
    assert!(!s.get_user_by_id("u1").await.unwrap().p2p_relay_deny);
    assert!(!s.get_user_by_id("u2").await.unwrap().p2p_relay_deny);
    assert!(s.get_user_by_id("u3").await.unwrap().p2p_relay_deny);
    assert!(
        s.has_migration("p2p_relay_allowlist_to_users")
            .await
            .unwrap()
    );

    // A completed run never re-applies the old CSV: re-allowing carol and
    // rerunning must neither re-deny her nor touch anyone else.
    s.update_user_p2p_relay("u3", false).await.unwrap();
    let (applied, denied) = s.migrate_p2p_relay_allowlist().await.unwrap();
    assert!(applied);
    assert_eq!(denied, 0);
    assert!(!s.get_user_by_id("u3").await.unwrap().p2p_relay_deny);
}

#[tokio::test]
async fn migrate_p2p_relay_allowlist_all_mode_nobody_and_empty_csv_everyone() {
    let (s, _db) = new_test_store().await;
    for (id, name) in [("u1", "alice"), ("u2", "bob")] {
        s.create_user(&make_user(id, name)).await.unwrap();
    }
    // all mode (the default): nobody is denied, but the migration still
    // marks completion so a later allowlist flip cannot retrigger it.
    let (applied, denied) = s.migrate_p2p_relay_allowlist().await.unwrap();
    assert!(!applied);
    assert_eq!(denied, 0);
    assert!(!s.get_user_by_id("u1").await.unwrap().p2p_relay_deny);
    assert!(
        s.has_migration("p2p_relay_allowlist_to_users")
            .await
            .unwrap()
    );

    // Empty allowlist was legal and meant "deny everyone" — and must not
    // form invalid `NOT IN ()` SQL.
    let (s2, _db2) = new_test_store().await;
    for (id, name) in [("u1", "alice"), ("u2", "bob")] {
        s2.create_user(&make_user(id, name)).await.unwrap();
    }
    s2.set_config("p2p_relay_mode", "allowlist").await.unwrap();
    s2.set_config("p2p_relay_allowlist", "").await.unwrap();
    let (applied, denied) = s2.migrate_p2p_relay_allowlist().await.unwrap();
    assert!(!applied);
    assert_eq!(denied, 2);
    assert!(s2.get_user_by_id("u1").await.unwrap().p2p_relay_deny);
    assert!(s2.get_user_by_id("u2").await.unwrap().p2p_relay_deny);
}

#[tokio::test]
async fn test_list_users() {
    let (s, _db) = new_test_store().await;

    for (id, username) in [("u1", "alice"), ("u2", "bob"), ("u3", "charlie")] {
        s.create_user(&make_user(id, username)).await.unwrap();
    }

    let users = s.admin_list_users().await.unwrap();
    assert_eq!(users.len(), 3);
}

#[tokio::test]
async fn test_update_user_password() {
    let (s, _db) = new_test_store().await;

    let u = make_user("user-1", "alice");
    s.create_user(&u).await.unwrap();

    s.update_user_password("user-1", "new_hashed_password")
        .await
        .unwrap();
    let got = s.get_user_by_id("user-1").await.unwrap();
    assert_eq!(got.password_hash, "new_hashed_password");
    assert_eq!(got.auth_version, 1);
}

#[tokio::test]
async fn test_update_user_status() {
    let (s, _db) = new_test_store().await;

    let u = make_user("user-1", "alice");
    s.create_user(&u).await.unwrap();

    s.update_user_status("user-1", "disabled").await.unwrap();
    let got = s.get_user_by_id("user-1").await.unwrap();
    let access = s.get_user_access(&u.id).await.unwrap();
    assert_eq!(access.status, "disabled");
    assert!(!access.matches_session(&u.role, got.auth_version));
    assert_eq!(got.status, "disabled");
    assert_eq!(got.auth_version, 1);
    assert!(!s.update_user_status("user-1", "disabled").await.unwrap());
    assert_eq!(s.get_user_by_id("user-1").await.unwrap().auth_version, 1);
}

#[tokio::test]
async fn test_update_user_role_increments_auth_version() {
    let (s, _db) = new_test_store().await;

    let u = make_user("user-1", "alice");
    s.create_user(&u).await.unwrap();

    s.update_user_role("user-1", "admin").await.unwrap();
    let got = s.get_user_by_id("user-1").await.unwrap();
    assert_eq!(got.role, "admin");
    assert_eq!(got.auth_version, 1);
    assert!(!s.update_user_role("user-1", "admin").await.unwrap());
    assert_eq!(s.get_user_by_id("user-1").await.unwrap().auth_version, 1);
}

#[tokio::test]
async fn revoke_user_sessions_always_increments_auth_version() {
    let (s, _db) = new_test_store().await;
    let user = make_user("user-revoke-sessions", "revoke-sessions");
    s.create_user(&user).await.unwrap();

    assert!(s.revoke_user_sessions(&user.id).await.unwrap());
    assert_eq!(s.get_user_by_id(&user.id).await.unwrap().auth_version, 1);

    assert!(s.revoke_user_sessions(&user.id).await.unwrap());
    assert_eq!(s.get_user_by_id(&user.id).await.unwrap().auth_version, 2);
    assert!(!s.revoke_user_sessions("missing-user").await.unwrap());
}

#[tokio::test]
async fn test_count_users() {
    let (s, _db) = new_test_store().await;

    // empty store
    assert_eq!(s.count_users().await.unwrap(), 0);

    s.create_user(&make_user("user-1", "alice")).await.unwrap();
    assert_eq!(s.count_users().await.unwrap(), 1);

    s.create_user(&make_user("user-2", "bob")).await.unwrap();
    assert_eq!(s.count_users().await.unwrap(), 2);
}

fn make_oauth_provider(id: &str, provider_type: &str) -> OAuthProvider {
    let callback = format!("https://example.com/callback/{id}");
    OAuthProvider {
        display_name: format!("Provider {id}"),
        app_id: format!("app-{id}"),
        app_secret_encrypted: format!("secret-{id}"),
        ..crate::test_support::provider(id, provider_type, &callback, now())
    }
}

#[tokio::test]
async fn test_oauth_provider_crud() {
    let (s, _db) = new_test_store().await;

    let p1 = make_oauth_provider("prov-1", "github");
    s.create_oauth_provider(&p1).await.unwrap();

    let p2 = make_oauth_provider("prov-2", "google");
    s.create_oauth_provider(&p2).await.unwrap();

    let got = s.get_oauth_provider("prov-1").await.unwrap();
    assert_eq!(got.id, "prov-1");
    assert_eq!(got.provider_type, "github");
    assert_eq!(got.app_id, "app-prov-1");
    assert_eq!(got.redirect_uri, "https://example.com/callback/prov-1");
    assert!(got.enabled);

    // Not found
    assert!(s.get_oauth_provider("nonexistent").await.is_err());

    // List all
    let all = s.list_oauth_providers().await.unwrap();
    assert_eq!(all.len(), 2);

    // List enabled
    let enabled = s.list_enabled_oauth_providers().await.unwrap();
    assert_eq!(enabled.len(), 2);

    // Disable prov-2
    s.update_oauth_provider_enabled("prov-2", false)
        .await
        .unwrap();
    let enabled = s.list_enabled_oauth_providers().await.unwrap();
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].id, "prov-1");

    let all = s.list_oauth_providers().await.unwrap();
    assert_eq!(all.len(), 2);

    // Update full
    let mut updated = got.clone();
    updated.display_name = "Updated GitHub".into();
    updated.app_id = "new-app-id".into();
    updated.native_callback_supported = true;
    updated.native_callback_registered = true;
    s.update_oauth_provider(&updated).await.unwrap();
    let got2 = s.get_oauth_provider("prov-1").await.unwrap();
    assert_eq!(got2.display_name, "Updated GitHub");
    assert_eq!(got2.app_id, "new-app-id");
    assert!(got2.native_callback_supported);
    assert!(got2.native_callback_registered);
    let public = s.list_public_oauth_providers().await.unwrap();
    assert_eq!(public.len(), 1);
    assert_eq!(public[0].id, got2.id);
    assert_eq!(public[0].provider_type, got2.provider_type);
    assert_eq!(public[0].display_name, got2.display_name);
    assert!(public[0].native_callback_supported);
    assert!(public[0].native_callback_registered);

    // Delete
    s.delete_oauth_provider("prov-1").await.unwrap();
    assert!(s.get_oauth_provider("prov-1").await.is_err());
    let all = s.list_oauth_providers().await.unwrap();
    assert_eq!(all.len(), 1);
}

#[tokio::test]
async fn migration_backfills_target_callbacks_from_legacy_redirect_uri() {
    let (s, db) = new_test_store().await;
    let n = now();
    // Seed a legacy row: single redirect_uri, empty redirect_uris_json (raw
    // INSERT so no backfill has run yet).
    sqlx::query(
        "INSERT INTO oauth_providers \
         (id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, \
          redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, created_at, updated_at) \
         VALUES ('legacy', 'Legacy', 'feishu', 'app-id', 'encrypted', \
          'https://static.example.test/oauth-callback/browser/legacy', '{}', 0, 0, 1, '{}', ?, ?)",
    )
    .bind(to_db(&n))
    .bind(to_db(&n))
    .execute(s.pool())
    .await
    .unwrap();

    // Reconnect: connect_with re-runs the boot migrations, including the
    // redirect_uris_json backfill from the legacy single redirect_uri.
    let store = Store::connect_with(db.connect_options()).await.unwrap();
    let provider = store.get_oauth_provider("legacy").await.unwrap();
    assert_eq!(
        provider.redirect_uris,
        omt_common::models::OAuthRedirectUris::from_legacy(
            "https://static.example.test/oauth-callback/browser/legacy"
        )
    );
    assert!(!provider.native_callback_supported);
    assert!(!provider.native_callback_registered);
}

#[tokio::test]
async fn oauth_redirect_uris_json_supports_string_and_array_shapes() {
    let (s, _db) = new_test_store().await;
    let n = now();
    // Seed both JSON shapes straight into the table (no reconnect — the
    // migration backfill only rewrites ''/'{}' payloads, so these survive).
    for (id, redirect_uris_json) in [
        (
            "legacy-str",
            "{\"browser\":\"https://a.example/cb\",\"desktop\":\"https://a.example/cb\",\"android\":\"https://a.example/cb\"}",
        ),
        (
            "multi-arr",
            "{\"browser\":[\"https://a.example/cb\",\"https://b.example/cb\"],\"desktop\":\"https://a.example/cb\",\"android\":\"https://a.example/cb\"}",
        ),
    ] {
        sqlx::query(
            "INSERT INTO oauth_providers \
             (id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, \
              redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, created_at, updated_at) \
             VALUES (?, 'X', 'feishu', 'app', 'enc', 'https://a.example/cb', ?, 0, 0, 1, '{}', ?, ?)",
        )
        .bind(id)
        .bind(redirect_uris_json)
        .bind(to_db(&n))
        .bind(to_db(&n))
        .execute(s.pool())
        .await
        .unwrap();
    }

    let legacy = s.get_oauth_provider("legacy-str").await.unwrap();
    assert_eq!(
        legacy.redirect_uris.browser,
        vec!["https://a.example/cb".to_string()]
    );
    let multi = s.get_oauth_provider("multi-arr").await.unwrap();
    assert_eq!(
        multi.redirect_uris.browser,
        vec![
            "https://a.example/cb".to_string(),
            "https://b.example/cb".to_string()
        ]
    );

    // Round-trip: re-saving a single-candidate provider keeps the exact
    // legacy JSON shape (byte-compat with pre-multi-callback omts).
    s.update_oauth_provider(&legacy).await.unwrap();
    let json: String = sqlx::query_scalar(
        "SELECT redirect_uris_json FROM oauth_providers WHERE id = 'legacy-str'",
    )
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(
        json,
        "{\"browser\":\"https://a.example/cb\",\"desktop\":\"https://a.example/cb\",\"android\":\"https://a.example/cb\"}"
    );
    // Multi-candidate rows serialize as an array for the browser key.
    s.update_oauth_provider(&multi).await.unwrap();
    let json: String =
        sqlx::query_scalar("SELECT redirect_uris_json FROM oauth_providers WHERE id = 'multi-arr'")
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert!(json.contains("\"browser\":[\"https://a.example/cb\",\"https://b.example/cb\"]"));
}

#[tokio::test]
async fn new_accounts_persist_relay_default_at_creation() {
    let (store, _db) = new_test_store().await;
    let provider = make_oauth_provider("provider-1", "github");
    store.create_oauth_provider(&provider).await.unwrap();

    let existing = make_user("user-before", "existing");
    store.create_user(&existing).await.unwrap();
    store.set_config("p2p_relay_enabled", "0").await.unwrap();

    let password_user = make_user("user-password", "password");
    store.create_user(&password_user).await.unwrap();
    let oauth_user = make_user("user-oauth", "user@example.test");
    let link = UserOAuthLink {
        id: "link-1".into(),
        user_id: oauth_user.id.clone(),
        provider_id: provider.id.clone(),
        external_user_id: "provider-user-1".into(),
        external_username: "oauth-user".into(),
        created_at: now(),
    };
    store
        .create_user_and_oauth_link(&oauth_user, &link)
        .await
        .unwrap();

    store.set_config("p2p_relay_enabled", "1").await.unwrap();
    let later = make_user("user-later", "later");
    store.create_user(&later).await.unwrap();
    for (user, denied) in [(&existing, false), (&password_user, true), (&later, false)] {
        let stored = store.get_user_by_id(&user.id).await.unwrap();
        assert_eq!(stored.p2p_relay_deny, denied, "{}", user.username);
    }
    let linked = store
        .get_user_by_oauth(&provider.id, &link.external_user_id)
        .await
        .unwrap();
    assert!(linked.p2p_relay_deny);
}

#[tokio::test]
async fn test_user_oauth_link_crud() {
    let (s, _db) = new_test_store().await;
    let n = now();

    // Setup: create user and provider
    let user = make_user("user-1", "alice");
    s.create_user(&user).await.unwrap();

    let provider = make_oauth_provider("prov-1", "github");
    s.create_oauth_provider(&provider).await.unwrap();

    let link = UserOAuthLink {
        id: "link-1".into(),
        user_id: "user-1".into(),
        provider_id: "prov-1".into(),
        external_user_id: "gh-12345".into(),
        external_username: "alice-gh".into(),
        created_at: n,
    };
    s.create_user_oauth_link(&link).await.unwrap();

    // get_user_by_oauth returns the correct user
    let got_user = s.get_user_by_oauth("prov-1", "gh-12345").await.unwrap();
    assert_eq!(got_user.id, "user-1");
    assert_eq!(got_user.username, "alice");
    assert!(!got_user.p2p_relay_deny);

    // The OAuth hydration path (its own SELECT) reads back the deny flag.
    s.update_user_p2p_relay("user-1", true).await.unwrap();
    let denied_user = s.get_user_by_oauth("prov-1", "gh-12345").await.unwrap();
    assert!(denied_user.p2p_relay_deny);
    s.update_user_p2p_relay("user-1", false).await.unwrap();

    // Not found for wrong external_user_id
    assert!(s.get_user_by_oauth("prov-1", "nonexistent").await.is_err());

    // list_user_oauth_links
    let links = s.list_user_oauth_links("user-1").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, "link-1");
    assert_eq!(links[0].external_username, "alice-gh");

    // Empty for unknown user
    let links2 = s.list_user_oauth_links("user-unknown").await.unwrap();
    assert_eq!(links2.len(), 0);

    // count_oauth_links_by_provider
    let count = s.count_oauth_links_by_provider("prov-1").await.unwrap();
    assert_eq!(count, 1);

    let count2 = s.count_oauth_links_by_provider("prov-99").await.unwrap();
    assert_eq!(count2, 0);

    // delete_user_oauth_link
    s.delete_user_oauth_link("user-1", "link-1").await.unwrap();
    let links = s.list_user_oauth_links("user-1").await.unwrap();
    assert_eq!(links.len(), 0);

    // get_user_by_oauth now returns NotFound
    assert!(s.get_user_by_oauth("prov-1", "gh-12345").await.is_err());
}

#[tokio::test]
async fn oauth_link_insert_is_atomic_with_auth_version_check() {
    let (s, _db) = new_test_store().await;
    let user = make_user("user-1", "alice");
    s.create_user(&user).await.unwrap();
    let provider = make_oauth_provider("prov-1", "github");
    s.create_oauth_provider(&provider).await.unwrap();
    s.update_user_password("user-1", "replacement-hash")
        .await
        .unwrap();

    let stale_link = UserOAuthLink {
        id: "link-stale".into(),
        user_id: "user-1".into(),
        provider_id: "prov-1".into(),
        external_user_id: "gh-stale".into(),
        external_username: "alice-gh".into(),
        created_at: now(),
    };
    assert!(
        !s.create_user_oauth_link_if_auth_current(&stale_link, 0)
            .await
            .unwrap()
    );
    assert!(s.get_user_by_oauth("prov-1", "gh-stale").await.is_err());

    let current_link = UserOAuthLink {
        id: "link-current".into(),
        external_user_id: "gh-current".into(),
        ..stale_link
    };
    assert!(
        s.create_user_oauth_link_if_auth_current(&current_link, 1)
            .await
            .unwrap()
    );
    assert_eq!(
        s.get_user_by_oauth("prov-1", "gh-current")
            .await
            .unwrap()
            .id,
        "user-1"
    );
}

#[tokio::test]
async fn oauth_link_insert_gates_on_the_provider_inside_the_transaction() {
    let (s, _db) = new_test_store().await;
    let user = make_user("user-1", "alice");
    s.create_user(&user).await.unwrap();
    let provider = make_oauth_provider("prov-1", "github");
    s.create_oauth_provider(&provider).await.unwrap();
    let link = |id: &str| UserOAuthLink {
        id: id.into(),
        user_id: "user-1".into(),
        provider_id: "prov-1".into(),
        external_user_id: format!("gh-{id}"),
        external_username: "alice-gh".into(),
        created_at: now(),
    };

    assert_eq!(
        s.create_user_oauth_link_if_provider_and_auth_current(&link("ok"), 0)
            .await
            .unwrap(),
        LinkWriteOutcome::Linked
    );

    s.update_oauth_provider_enabled("prov-1", false).await.unwrap();
    assert_eq!(
        s.create_user_oauth_link_if_provider_and_auth_current(&link("disabled"), 0)
            .await
            .unwrap(),
        LinkWriteOutcome::ProviderUnavailable
    );
    assert!(s.get_user_by_oauth("prov-1", "gh-disabled").await.is_err());

    s.update_oauth_provider_enabled("prov-1", true).await.unwrap();
    assert_eq!(
        s.create_user_oauth_link_if_provider_and_auth_current(&link("stale"), 7)
            .await
            .unwrap(),
        LinkWriteOutcome::SessionRevoked
    );
    assert!(s.get_user_by_oauth("prov-1", "gh-stale").await.is_err());

    s.delete_oauth_provider("prov-1").await.unwrap();
    assert_eq!(
        s.create_user_oauth_link_if_provider_and_auth_current(&link("deleted"), 0)
            .await
            .unwrap(),
        LinkWriteOutcome::ProviderUnavailable
    );
    assert!(s.get_user_by_oauth("prov-1", "gh-deleted").await.is_err());
}

#[tokio::test]
async fn oauth_link_insert_waits_for_an_in_flight_provider_change() {
    let (s, _db) = new_test_store().await;
    let user = make_user("user-1", "alice");
    s.create_user(&user).await.unwrap();
    let provider = make_oauth_provider("prov-1", "github");
    s.create_oauth_provider(&provider).await.unwrap();
    let link = |id: &str| UserOAuthLink {
        id: id.into(),
        user_id: "user-1".into(),
        provider_id: "prov-1".into(),
        external_user_id: format!("gh-{id}"),
        external_username: "alice-gh".into(),
        created_at: now(),
    };

    // (statement the admin commits while holding the row, expected outcome,
    // how to restore the provider for the next round)
    let rounds: [(&str, LinkWriteOutcome, Option<&str>); 3] = [
        // Control: the admin locks the row, changes nothing, commits.
        ("SELECT 1", LinkWriteOutcome::Linked, None),
        (
            "UPDATE oauth_providers SET enabled = 0 WHERE id = 'prov-1'",
            LinkWriteOutcome::ProviderUnavailable,
            Some("UPDATE oauth_providers SET enabled = 1 WHERE id = 'prov-1'"),
        ),
        (
            "DELETE FROM oauth_providers WHERE id = 'prov-1'",
            LinkWriteOutcome::ProviderUnavailable,
            None,
        ),
    ];
    for (i, (admin_sql, expected, restore)) in rounds.into_iter().enumerate() {
        if let Some(restore) = restore {
            sqlx::query(restore).execute(s.pool()).await.unwrap();
        }
        let mut admin = s.pool().begin().await.unwrap();
        sqlx::query("SELECT enabled FROM oauth_providers WHERE id = 'prov-1' FOR UPDATE")
            .fetch_one(&mut *admin)
            .await
            .expect("admin locks the provider row");

        let writer_store = s.clone();
        let writer_link = link(&format!("round-{i}"));
        let mut writer = tokio::spawn(async move {
            writer_store
                .create_user_oauth_link_if_provider_and_auth_current(&writer_link, 0)
                .await
        });
        // The write is stuck behind the admin's row lock…
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), &mut writer)
                .await
                .is_err(),
            "round {i}: the write must wait for the provider row"
        );
        // …and the committed change is what it sees.
        sqlx::query(admin_sql).execute(&mut *admin).await.unwrap();
        admin.commit().await.unwrap();
        let outcome = writer.await.unwrap().unwrap();
        assert_eq!(outcome, expected, "round {i}: {admin_sql}");
        let stored = s.get_user_by_oauth("prov-1", &format!("gh-round-{i}")).await;
        assert_eq!(
            stored.is_ok(),
            expected == LinkWriteOutcome::Linked,
            "round {i}: binding row matches the outcome"
        );
    }
}

#[tokio::test]
async fn test_setup_token_crud() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.create_setup_token("hash1", "user1", &expires)
        .await
        .unwrap();

    let (user_id, exp) = s.get_setup_token("hash1").await.unwrap();
    assert_eq!(user_id, "user1");
    assert_eq!(exp, expires);

    // Delete
    s.delete_setup_token("hash1").await.unwrap();
    assert!(s.get_setup_token("hash1").await.is_err());
}

#[tokio::test]
async fn test_registration_token_crud() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.create_registration_token("reghash1", "user1", &expires)
        .await
        .unwrap();

    let (user_id, exp) = s.get_registration_token("reghash1").await.unwrap();
    assert_eq!(user_id, "user1");
    assert_eq!(exp, expires);

    // Delete
    s.delete_registration_token("reghash1").await.unwrap();
    assert!(s.get_registration_token("reghash1").await.is_err());
}

#[tokio::test]
async fn test_registration_token_not_found() {
    let (s, _db) = new_test_store().await;
    assert!(matches!(
        s.get_registration_token("nonexistent").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn test_consume_setup_token_deletes_before_returning() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.create_setup_token("setup-consume-hash", "user-setup", &expires)
        .await
        .unwrap();

    let (user_id, exp) = s.consume_setup_token("setup-consume-hash").await.unwrap();
    assert_eq!(user_id, "user-setup");
    assert_eq!(exp, expires);
    assert!(matches!(
        s.consume_setup_token("setup-consume-hash").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn test_consume_registration_token_deletes_before_returning() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.create_registration_token("reg-consume-hash", "user-reg", &expires)
        .await
        .unwrap();

    let (user_id, exp) = s
        .consume_registration_token("reg-consume-hash")
        .await
        .unwrap();
    assert_eq!(user_id, "user-reg");
    assert_eq!(exp, expires);
    assert!(matches!(
        s.consume_registration_token("reg-consume-hash").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn test_session_delete_nonexistent_succeeds() {
    let (s, _db) = new_test_store().await;
    // Deleting a session that does not exist should succeed silently
    s.delete_terminal_session("user", "nonexistent")
        .await
        .unwrap();
}

#[tokio::test]
async fn test_pending_close_is_hidden_from_user_list_but_visible_by_device() {
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-pc", "dev-pc").await;
    create_session_with_status(&s, "u-pc", "dev-pc", "sess-pc", "running").await;

    assert!(
        s.mark_terminal_session_pending_close("u-pc", "sess-pc")
            .await
            .unwrap()
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-pc")
            .await
            .unwrap()
            .status,
        "pending_close"
    );

    let user_sessions = s.list_terminal_sessions("u-pc").await.unwrap();
    assert!(
        user_sessions.iter().all(|s| s.id != "sess-pc"),
        "pending_close sessions should disappear from normal UI lists"
    );

    let device_sessions = s.list_terminal_sessions_by_device("dev-pc").await.unwrap();
    assert!(
        device_sessions
            .iter()
            .any(|s| s.id == "sess-pc" && s.status == "pending_close"),
        "device reconcile must still see pending_close rows"
    );
}

#[tokio::test]
async fn test_session_list_empty() {
    let (s, _db) = new_test_store().await;
    let sessions = s
        .list_terminal_sessions("user-with-no-sessions")
        .await
        .unwrap();
    assert_eq!(sessions.len(), 0);
}

#[tokio::test]
async fn test_registration_token_lifecycle() {
    let (s, _db) = new_test_store().await;
    let expires = now() + Duration::hours(1);

    s.create_registration_token("lifecycle-hash", "user-42", &expires)
        .await
        .unwrap();

    let (user_id, exp) = s.get_registration_token("lifecycle-hash").await.unwrap();
    assert_eq!(user_id, "user-42");
    assert_eq!(exp, expires);

    // Delete
    s.delete_registration_token("lifecycle-hash").await.unwrap();

    assert!(matches!(
        s.get_registration_token("lifecycle-hash").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn test_registration_token_cleanup_expired() {
    let (s, _db) = new_test_store().await;

    let expired_at = now() - Duration::hours(1);
    s.create_registration_token("expired-hash", "user-99", &expired_at)
        .await
        .unwrap();

    assert!(s.get_registration_token("expired-hash").await.is_ok());

    let removed = s.cleanup_expired_registration_tokens().await.unwrap();
    assert!(removed >= 1);

    assert!(matches!(
        s.get_registration_token("expired-hash").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn test_setup_session_lifecycle() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(30);

    s.create_setup_session("setup-1", "setup-hash-1", "user-1", &expires_at)
        .await
        .unwrap();

    let issued = s.get_setup_session("setup-1", "user-1").await.unwrap();
    assert_eq!(issued.setup_id, "setup-1");
    assert_eq!(issued.setup_token_hash, "setup-hash-1");
    assert_eq!(issued.registration_token_hash, "");
    assert_eq!(issued.user_id, "user-1");
    assert_eq!(issued.state, "issued");
    assert_eq!(issued.device_id, "");
    assert_eq!(issued.device_name, "");
    assert_eq!(issued.expires_at, expires_at);
    assert!(issued.consumed_at.is_none());
    assert!(issued.registered_at.is_none());
    assert!(issued.online_at.is_none());
    assert!(issued.created_at >= created_before);

    let consumed_at = created_before + Duration::minutes(5);
    s.mark_setup_session_consumed("setup-hash-1", "reg-hash-1", &consumed_at)
        .await
        .unwrap();

    let consumed = s.get_setup_session("setup-1", "user-1").await.unwrap();
    assert_eq!(consumed.state, "consumed");
    assert_eq!(consumed.registration_token_hash, "reg-hash-1");
    assert_eq!(consumed.consumed_at, Some(consumed_at));
    assert!(consumed.registered_at.is_none());
    assert!(consumed.online_at.is_none());

    let registered_at = consumed_at + Duration::minutes(3);
    s.mark_setup_session_registered("reg-hash-1", "device-1", "Office NUC", &registered_at)
        .await
        .unwrap();

    let registered = s.get_setup_session("setup-1", "user-1").await.unwrap();
    assert_eq!(registered.state, "registered");
    assert_eq!(registered.device_id, "device-1");
    assert_eq!(registered.device_name, "Office NUC");
    assert_eq!(registered.registered_at, Some(registered_at));
    assert!(registered.online_at.is_none());
}

#[tokio::test]
async fn test_setup_session_expiry_is_terminal_before_online() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(10);
    s.create_setup_session("setup-expired", "setup-hash-expired", "user-1", &expires_at)
        .await
        .unwrap();

    let consumed_at = created_before + Duration::minutes(2);
    s.mark_setup_session_consumed("setup-hash-expired", "reg-hash-expired", &consumed_at)
        .await
        .unwrap();

    let registered_at = created_before + Duration::minutes(4);
    s.mark_setup_session_registered(
        "reg-hash-expired",
        "device-expired",
        "Lab Node",
        &registered_at,
    )
    .await
    .unwrap();

    let after_expiry = expires_at + Duration::seconds(1);
    let changed = s
        .expire_setup_session_if_pending("setup-expired", "user-1", &after_expiry)
        .await
        .unwrap();
    assert!(changed);

    let expired = s
        .get_setup_session("setup-expired", "user-1")
        .await
        .unwrap();
    assert_eq!(expired.state, "expired");
    assert_eq!(expired.consumed_at, Some(consumed_at));
    assert_eq!(expired.registered_at, Some(registered_at));
    assert!(expired.online_at.is_none());

    let later_online = after_expiry + Duration::minutes(1);
    s.mark_setup_session_online("setup-expired", "user-1", &later_online)
        .await
        .unwrap();

    let still_expired = s
        .get_setup_session("setup-expired", "user-1")
        .await
        .unwrap();
    assert_eq!(still_expired.state, "expired");
    assert!(still_expired.online_at.is_none());
}

#[tokio::test]
async fn test_get_setup_session_is_owner_scoped() {
    let (s, _db) = new_test_store().await;
    let expires_at = now() + Duration::minutes(20);
    s.create_setup_session("setup-owned", "setup-hash-owned", "user-owner", &expires_at)
        .await
        .unwrap();

    assert!(matches!(
        s.get_setup_session("setup-owned", "user-other").await,
        Err(StorageError::NotFound)
    ));

    let owned = s
        .get_setup_session("setup-owned", "user-owner")
        .await
        .unwrap();
    assert_eq!(owned.user_id, "user-owner");
}

#[tokio::test]
async fn test_setup_session_online_marker() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(15);
    s.create_setup_session("setup-online", "setup-hash-online", "user-1", &expires_at)
        .await
        .unwrap();

    let consumed_at = created_before + Duration::minutes(1);
    s.mark_setup_session_consumed("setup-hash-online", "reg-hash-online", &consumed_at)
        .await
        .unwrap();

    let registered_at = created_before + Duration::minutes(2);
    s.mark_setup_session_registered(
        "reg-hash-online",
        "device-online",
        "Studio Mac",
        &registered_at,
    )
    .await
    .unwrap();

    let online_at = created_before + Duration::minutes(3);
    s.mark_setup_session_online("setup-online", "user-1", &online_at)
        .await
        .unwrap();

    let online = s.get_setup_session("setup-online", "user-1").await.unwrap();
    assert_eq!(online.state, "online");
    assert_eq!(online.online_at, Some(online_at));

    let after_expiry = expires_at + Duration::seconds(1);
    let changed = s
        .expire_setup_session_if_pending("setup-online", "user-1", &after_expiry)
        .await
        .unwrap();
    assert!(!changed);

    let still_online = s.get_setup_session("setup-online", "user-1").await.unwrap();
    assert_eq!(still_online.state, "online");
    assert_eq!(still_online.online_at, Some(online_at));
}

#[tokio::test]
async fn test_setup_session_online_after_expiry_flips_to_expired() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(5);
    s.create_setup_session(
        "setup-expire-on-online",
        "setup-hash-expire-on-online",
        "user-1",
        &expires_at,
    )
    .await
    .unwrap();

    let consumed_at = created_before + Duration::minutes(1);
    s.mark_setup_session_consumed(
        "setup-hash-expire-on-online",
        "reg-hash-expire-on-online",
        &consumed_at,
    )
    .await
    .unwrap();

    let registered_at = created_before + Duration::minutes(2);
    s.mark_setup_session_registered(
        "reg-hash-expire-on-online",
        "device-expire-on-online",
        "Slow Laptop",
        &registered_at,
    )
    .await
    .unwrap();

    let late_online = expires_at + Duration::seconds(30);
    s.mark_setup_session_online("setup-expire-on-online", "user-1", &late_online)
        .await
        .unwrap();

    let expired = s
        .get_setup_session("setup-expire-on-online", "user-1")
        .await
        .unwrap();
    assert_eq!(expired.state, "expired");
    assert!(expired.online_at.is_none());
    assert_eq!(expired.registered_at, Some(registered_at));

    let changed = s
        .expire_setup_session_if_pending("setup-expire-on-online", "user-1", &late_online)
        .await
        .unwrap();
    assert!(!changed);
}

#[tokio::test]
async fn test_setup_session_duplicate_non_empty_registration_hash_is_rejected() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(30);

    s.create_setup_session("setup-dup-1", "setup-hash-dup-1", "user-1", &expires_at)
        .await
        .unwrap();
    s.create_setup_session("setup-dup-2", "setup-hash-dup-2", "user-1", &expires_at)
        .await
        .unwrap();

    let consumed_at = created_before + Duration::minutes(1);
    s.mark_setup_session_consumed("setup-hash-dup-1", "reg-hash-dup", &consumed_at)
        .await
        .unwrap();

    let duplicate = s
        .mark_setup_session_consumed(
            "setup-hash-dup-2",
            "reg-hash-dup",
            &(consumed_at + Duration::minutes(1)),
        )
        .await;
    assert!(duplicate.is_err());

    let first = s.get_setup_session("setup-dup-1", "user-1").await.unwrap();
    assert_eq!(first.state, "consumed");
    assert_eq!(first.registration_token_hash, "reg-hash-dup");

    let second = s.get_setup_session("setup-dup-2", "user-1").await.unwrap();
    assert_eq!(second.state, "issued");
    assert_eq!(second.registration_token_hash, "");
}

#[tokio::test]
async fn test_setup_session_empty_registration_hash_fails_closed() {
    let (s, _db) = new_test_store().await;
    let created_before = now();
    let expires_at = created_before + Duration::minutes(30);

    s.create_setup_session(
        "setup-empty-issued",
        "setup-hash-empty-issued",
        "user-1",
        &expires_at,
    )
    .await
    .unwrap();
    s.create_setup_session(
        "setup-empty-consumed",
        "setup-hash-empty-consumed",
        "user-1",
        &expires_at,
    )
    .await
    .unwrap();

    let consumed_at = created_before + Duration::minutes(1);
    s.mark_setup_session_consumed(
        "setup-hash-empty-consumed",
        "reg-hash-non-empty",
        &consumed_at,
    )
    .await
    .unwrap();

    let result = s
        .mark_setup_session_registered(
            "",
            "device-should-not-apply",
            "No Match",
            &(consumed_at + Duration::minutes(1)),
        )
        .await;
    assert!(matches!(result, Err(StorageError::NotFound)));

    let issued = s
        .get_setup_session("setup-empty-issued", "user-1")
        .await
        .unwrap();
    assert_eq!(issued.state, "issued");
    assert_eq!(issued.registration_token_hash, "");

    let consumed = s
        .get_setup_session("setup-empty-consumed", "user-1")
        .await
        .unwrap();
    assert_eq!(consumed.state, "consumed");
    assert_eq!(consumed.registration_token_hash, "reg-hash-non-empty");
    assert_eq!(consumed.device_id, "");
    assert!(consumed.registered_at.is_none());
}

#[tokio::test]
async fn test_audit_log_ordering() {
    let (s, _db) = new_test_store().await;
    let n = now();
    let user_id = "audit-user";

    // Insert 5 entries with distinct timestamps
    for i in 0..5u32 {
        s.insert_audit(&AuditEntry {
            id: 0,
            user_id: user_id.into(),
            device_id: "dev-audit".into(),
            action: format!("action-{i}"),
            source_ip: "1.2.3.4".into(),
            token_prefix: "tok".into(),
            details: format!("entry {i}"),
            created_at: n + Duration::seconds(i as i64),
        })
        .await
        .unwrap();
    }

    // list with limit=3 should return newest first
    let got = s.list_audit(user_id, 3).await.unwrap();
    assert_eq!(got.len(), 3);
    // Newest (action-4) should be first
    assert_eq!(got[0].action, "action-4");
    assert_eq!(got[1].action, "action-3");
    assert_eq!(got[2].action, "action-2");
}

#[tokio::test]
async fn test_user_duplicate_username_fails() {
    let (s, _db) = new_test_store().await;

    let u1 = make_user("user-dup-1", "duplicate");
    s.create_user(&u1).await.unwrap();

    // Second user with same username but different id
    let u2 = make_user("user-dup-2", "duplicate");
    let result = s.create_user(&u2).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_reconcile_empty_live_ids() {
    let (s, _db) = new_test_store().await;
    let n = now();

    s.create_device(&Device {
        name: "RecDev".into(),
        registration_token_hash: "rh-rec".into(),
        device_token_hash: "dh-rec".into(),
        ..crate::test_support::device("dev-reconcile", "u-rec", n)
    })
    .await
    .unwrap();

    // Create two running sessions on that device
    for (id, offset) in [("rs-1", 0i64), ("rs-2", 1)] {
        s.create_terminal_session(&TerminalSession {
            id: id.into(),
            user_id: "u-rec".into(),
            device_id: "dev-reconcile".into(),
            name: id.into(),
            group_name: String::new(),
            cmd: "bash".into(),
            args: "[]".into(),
            cwd: String::new(),
            env: "{}".into(),
            pid: 0,
            status: "running".into(),
            exit_code: 0,
            activity_active: false,
            activity_updated_at: None,
            activity_acknowledged_at: None,
            pending: false,
            created_at: n + Duration::seconds(offset),
            updated_at: n + Duration::seconds(offset),
        })
        .await
        .unwrap();
    }

    // Reconcile with empty live_ids and empty recently_exited is only a
    // snapshot gap. omts must not infer session liveness from it.
    let (reclaimed, tombstoned, offlined) = s
        .reconcile_terminal_sessions("dev-reconcile", &[], &[])
        .await
        .unwrap();
    assert_eq!(reclaimed, 0);
    assert_eq!(tombstoned, 0);
    assert_eq!(offlined, 0);

    let sessions = s.list_terminal_sessions("u-rec").await.unwrap();
    assert!(
        sessions.iter().all(|s| s.status == "running"),
        "empty reconcile must leave running sessions running"
    );
}

// Offline state machine tests (P3.21.x → P3.22.x)

async fn create_session_with_status(
    s: &Store,
    user_id: &str,
    device_id: &str,
    id: &str,
    status: &str,
) {
    let n = now();
    s.create_terminal_session(&TerminalSession {
        status: status.into(),
        ..crate::test_support::session(id, user_id, device_id, n)
    })
    .await
    .unwrap();
}

async fn create_device_for_offline_tests(s: &Store, user_id: &str, device_id: &str) {
    let n = now();
    s.create_device(&Device {
        registration_token_hash: format!("rh-{}", device_id),
        device_token_hash: format!("dh-{}", device_id),
        ..crate::test_support::device(device_id, user_id, n)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_mark_device_sessions_offline_transitions_correctly() {
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-off", "dev-off").await;

    // Disconnect cleanup is no longer a liveness signal.
    create_session_with_status(&s, "u-off", "dev-off", "sess-run", "running").await;
    create_session_with_status(&s, "u-off", "dev-off", "sess-start", "starting").await;
    // One exited → should stay exited
    create_session_with_status(&s, "u-off", "dev-off", "sess-done", "exited").await;
    // One already offline → should stay offline
    create_session_with_status(&s, "u-off", "dev-off", "sess-off", "offline").await;

    let (offlined, tombed) = s.mark_device_sessions_offline("dev-off").await.unwrap();
    assert_eq!(
        offlined, 0,
        "disconnect must not mark running sessions offline"
    );
    assert_eq!(tombed, 0, "disconnect must not exit starting sessions");

    assert_eq!(
        s.get_terminal_session_unscoped("sess-run")
            .await
            .unwrap()
            .status,
        "running"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-start")
            .await
            .unwrap()
            .status,
        "starting"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-done")
            .await
            .unwrap()
            .status,
        "exited"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-off")
            .await
            .unwrap()
            .status,
        "offline"
    );
}

#[tokio::test]
async fn test_reconcile_reclaims_offline_to_running() {
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-rec2", "dev-rec2").await;

    // Two sessions offline (device was disconnected)
    create_session_with_status(&s, "u-rec2", "dev-rec2", "sess-a", "offline").await;
    create_session_with_status(&s, "u-rec2", "dev-rec2", "sess-b", "offline").await;
    // One session starting (race: just created pre-disconnect)
    create_session_with_status(&s, "u-rec2", "dev-rec2", "sess-c", "starting").await;

    // Client reconnects and reports all three still alive
    let live = vec![
        "sess-a".to_string(),
        "sess-b".to_string(),
        "sess-c".to_string(),
    ];
    let (reclaimed, tombstoned, offlined) = s
        .reconcile_terminal_sessions("dev-rec2", &live, &[])
        .await
        .unwrap();
    assert_eq!(reclaimed, 3, "all three offline/starting → running");
    assert_eq!(tombstoned, 0);
    assert_eq!(offlined, 0);

    for id in ["sess-a", "sess-b", "sess-c"] {
        assert_eq!(
            s.get_terminal_session_unscoped(id).await.unwrap().status,
            "running",
            "{} should be running after reconcile",
            id
        );
    }
}

#[tokio::test]
async fn test_reconcile_keeps_missing_running() {
    // Missing-from-live rows are not an explicit omtc close signal. They must
    // keep their current state; session exit is reported via recently_exited
    // or a live TypeStatus exited frame.
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-rec3", "dev-rec3").await;

    // One offline session client reports → reclaimed to running
    create_session_with_status(&s, "u-rec3", "dev-rec3", "sess-alive", "offline").await;
    // One offline session client does NOT report → stays offline (unchanged)
    create_session_with_status(&s, "u-rec3", "dev-rec3", "sess-gone", "offline").await;
    // A running one not in live_ids → offline (was: exited)
    create_session_with_status(&s, "u-rec3", "dev-rec3", "sess-orphan", "running").await;
    // An already-exited one — must not be touched
    create_session_with_status(&s, "u-rec3", "dev-rec3", "sess-old", "exited").await;

    let live = vec!["sess-alive".to_string()];
    let (reclaimed, tombstoned, offlined) = s
        .reconcile_terminal_sessions("dev-rec3", &live, &[])
        .await
        .unwrap();
    assert_eq!(reclaimed, 1);
    assert_eq!(tombstoned, 0);
    assert_eq!(offlined, 0, "missing running session must stay running");

    assert_eq!(
        s.get_terminal_session_unscoped("sess-alive")
            .await
            .unwrap()
            .status,
        "running"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-gone")
            .await
            .unwrap()
            .status,
        "offline"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-orphan")
            .await
            .unwrap()
            .status,
        "running"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-old")
            .await
            .unwrap()
            .status,
        "exited"
    );
}

#[tokio::test]
async fn test_reconcile_empty_live_ids_keeps_running_and_starting() {
    // Empty live list with empty recently_exited is not an explicit close.
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-rec4", "dev-rec4").await;

    create_session_with_status(&s, "u-rec4", "dev-rec4", "sess-r", "running").await;
    create_session_with_status(&s, "u-rec4", "dev-rec4", "sess-o", "offline").await;
    create_session_with_status(&s, "u-rec4", "dev-rec4", "sess-s", "starting").await;

    let (reclaimed, tombstoned, offlined) = s
        .reconcile_terminal_sessions("dev-rec4", &[], &[])
        .await
        .unwrap();
    assert_eq!(reclaimed, 0);
    assert_eq!(tombstoned, 0);
    assert_eq!(offlined, 0);

    assert_eq!(
        s.get_terminal_session_unscoped("sess-r")
            .await
            .unwrap()
            .status,
        "running"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-o")
            .await
            .unwrap()
            .status,
        "offline"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-s")
            .await
            .unwrap()
            .status,
        "starting"
    );
}

#[tokio::test]
async fn test_force_exit_offline_session_only_works_on_offline() {
    let (s, _db) = new_test_store().await;
    create_device_for_offline_tests(&s, "u-fx", "dev-fx").await;

    create_session_with_status(&s, "u-fx", "dev-fx", "sess-off", "offline").await;
    create_session_with_status(&s, "u-fx", "dev-fx", "sess-run", "running").await;
    create_session_with_status(&s, "u-fx", "dev-fx", "sess-sta", "starting").await;
    create_session_with_status(&s, "u-fx", "dev-fx", "sess-end", "exited").await;

    assert!(
        s.force_exit_offline_session("sess-off").await.unwrap(),
        "offline → exit allowed"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-off")
            .await
            .unwrap()
            .status,
        "exited"
    );

    assert!(
        !s.force_exit_offline_session("sess-run").await.unwrap(),
        "running refused"
    );
    assert_eq!(
        s.get_terminal_session_unscoped("sess-run")
            .await
            .unwrap()
            .status,
        "running"
    );

    assert!(
        !s.force_exit_offline_session("sess-sta").await.unwrap(),
        "starting refused"
    );
    assert!(
        !s.force_exit_offline_session("sess-end").await.unwrap(),
        "already-exited refused"
    );
    assert!(
        !s.force_exit_offline_session("sess-nope").await.unwrap(),
        "missing refused"
    );
}

// =========================================================================
// PR 3: redirect_uri rebuild migration — idempotent SQL fixup so admins
// don't have to hand-edit oauth_providers after changing the server's
// base URL (port change, url_prefix addition, hostname change).
// =========================================================================

/// Seed a raw oauth_providers row (migration shape, no Store method).
async fn insert_oauth_provider_row(
    s: &Store,
    id: &str,
    display_name: &str,
    provider_type: &str,
    app_id: &str,
    app_secret: &str,
    redirect_uri: &str,
) {
    let n = now();
    sqlx::query(
        "INSERT INTO oauth_providers \
         (id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, \
          redirect_uris_json, native_callback_supported, native_callback_registered, \
          enabled, config_json, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, '{}', 0, 0, 1, '{}', ?, ?)",
    )
    .bind(id)
    .bind(display_name)
    .bind(provider_type)
    .bind(app_id)
    .bind(app_secret)
    .bind(redirect_uri)
    .bind(to_db(&n))
    .bind(to_db(&n))
    .execute(s.pool())
    .await
    .unwrap();
}

async fn fetch_provider_rows(s: &Store) -> Vec<(String, String, String)> {
    sqlx::query("SELECT id, provider_type, redirect_uri FROM oauth_providers ORDER BY id")
        .fetch_all(s.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.try_get::<String, _>(0).unwrap(),
                r.try_get::<String, _>(1).unwrap(),
                r.try_get::<String, _>(2).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn redirect_uri_rebuild_migration_idempotent() {
    let (store, _db) = new_test_store().await;
    insert_oauth_provider_row(
        &store,
        "feishu-legacy",
        "Feishu",
        "feishu",
        "app",
        "enc",
        "https://app.example.com:6443/auth/callback",
    )
    .await;
    insert_oauth_provider_row(
        &store,
        "feishu-already",
        "Feishu2",
        "feishu",
        "app",
        "enc",
        "https://app.example.com/omt-prod/auth/callback",
    )
    .await;
    insert_oauth_provider_row(
        &store,
        "feishu-empty",
        "Feishu3",
        "feishu",
        "app",
        "enc",
        "",
    )
    .await;
    insert_oauth_provider_row(
        &store,
        "google-x",
        "Google",
        "google",
        "gapp",
        "genc",
        "https://other.example/cb",
    )
    .await;

    let canonical = "https://app.example.com/omt-prod/auth/callback";
    let n_changed = store
        .migrate_redirect_uri("feishu", canonical)
        .await
        .unwrap();
    assert_eq!(n_changed, 3, "three feishu rows should be rewritten");

    // Re-query
    let rows = fetch_provider_rows(&store).await;
    assert_eq!(
        rows[0],
        (
            "feishu-already".to_string(),
            "feishu".to_string(),
            canonical.to_string()
        )
    );
    assert_eq!(
        rows[1],
        (
            "feishu-empty".to_string(),
            "feishu".to_string(),
            canonical.to_string()
        )
    );
    assert_eq!(
        rows[2],
        (
            "feishu-legacy".to_string(),
            "feishu".to_string(),
            canonical.to_string()
        )
    );
    // Google row unchanged.
    assert_eq!(
        rows[3],
        (
            "google-x".to_string(),
            "google".to_string(),
            "https://other.example/cb".to_string()
        )
    );

    // Idempotent re-run. sqlx negotiates CLIENT_FOUND_ROWS, so MySQL reports
    // *matched* rows: the rerun still returns 3 even though nothing actually
    // changes anymore (matched 3, changed 0). Idempotency is proven by the
    // unchanged content below, not by the count.
    let n2 = store
        .migrate_redirect_uri("feishu", canonical)
        .await
        .unwrap();
    assert_eq!(
        n2, 3,
        "rerun matches the same 3 rows (matched 3, changed 0 — CLIENT_FOUND_ROWS)"
    );
    let rows2 = fetch_provider_rows(&store).await;
    assert_eq!(rows, rows2);
}

#[tokio::test]
async fn redirect_uri_migration_guard_runs_once() {
    // If the migration guard-table is set, the helper must not run a
    // second time (no-op on status).
    let (store, _db) = new_test_store().await;
    assert!(
        !store
            .has_migration("redirect_uri_rebuild_v1")
            .await
            .unwrap(),
        "fresh DB must have no migration rows"
    );
    store
        .mark_migration("redirect_uri_rebuild_v1")
        .await
        .unwrap();
    assert!(
        store
            .has_migration("redirect_uri_rebuild_v1")
            .await
            .unwrap(),
        "mark_migration should persist"
    );
    // Re-marking is a no-op (ON DUPLICATE KEY UPDATE).
    store
        .mark_migration("redirect_uri_rebuild_v1")
        .await
        .unwrap();
    assert!(
        store
            .has_migration("redirect_uri_rebuild_v1")
            .await
            .unwrap()
    );
}

// Reconcile recently_exited semantics (PROTOCOL 3.21.0+)

mod reconcile_recently_exited_tests {
    use super::*;
    use chrono::Utc;
    use omt_common::reconcile::ExitRecord;

    /// Each call returns a fresh per-test-database Store seeded with one
    /// device row, so hardcoded IDs ("dev", "u", …) cannot collide across tests.
    async fn fresh_store() -> (Store, crate::test_support::TestDb) {
        let (s, d) = new_test_store().await;
        let n = now();
        s.create_device(&Device {
            name: "Dev".into(),
            registration_token_hash: "rh".into(),
            device_token_hash: "dh".into(),
            ..crate::test_support::device("dev", "u", n)
        })
        .await
        .unwrap();
        (s, d)
    }

    async fn insert_session(store: &Store, id: &str, device_id: &str, status: &str) {
        let n = now();
        store
            .create_terminal_session(&TerminalSession {
                status: status.into(),
                ..crate::test_support::session(id, "u", device_id, n)
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn reclaims_live_offline_to_running() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "offline").await;
        insert_session(&s, "b", "dev", "starting").await;
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &["a".into(), "b".into()], &[])
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (2, 0, 0));
        assert_eq!(
            s.list_terminal_sessions_by_device("dev")
                .await
                .unwrap()
                .iter()
                .filter(|t| t.status == "running")
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn recently_exited_tombstones_running() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "running").await;
        let exits = vec![ExitRecord {
            id: "a".into(),
            exit_code: 137,
            exited_at: Utc::now(),
        }];
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &exits)
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 1, 0));
        let row = s
            .list_terminal_sessions_by_device("dev")
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(row.status, "exited");
        assert_eq!(
            row.exit_code, 137,
            "exit_code must propagate from ExitRecord"
        );
    }

    #[tokio::test]
    async fn recently_exited_tombstones_pending_close() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "running").await;
        s.mark_terminal_session_pending_close("u", "a")
            .await
            .unwrap();
        let exits = vec![ExitRecord {
            id: "a".into(),
            exit_code: 0,
            exited_at: Utc::now(),
        }];
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &exits)
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 1, 0));
        let row = s
            .list_terminal_sessions_by_device("dev")
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(row.status, "exited");
    }

    #[tokio::test]
    async fn missing_from_both_lists_keeps_running() {
        // Missing from a reconcile snapshot is not an explicit omtc close.
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "running").await;
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &[])
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 0, 0));
        let row = s
            .list_terminal_sessions_by_device("dev")
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(row.status, "running");
    }

    #[tokio::test]
    async fn missing_from_both_lists_keeps_offline_offline() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "offline").await;
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &[])
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 0, 0));
    }

    #[tokio::test]
    async fn missing_from_both_lists_does_not_resurrect_exited() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "exited").await;
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &[])
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 0, 0));
        assert_eq!(
            s.list_terminal_sessions_by_device("dev").await.unwrap()[0].status,
            "exited"
        );
    }

    #[tokio::test]
    async fn recently_exited_overrides_live() {
        // Defensive: if a sid is in both lists, recently_exited wins (it's the
        // explicit signal; live can be a stale snapshot during a fast bash exit).
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "running").await;
        let exits = vec![ExitRecord {
            id: "a".into(),
            exit_code: 0,
            exited_at: Utc::now(),
        }];
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &["a".into()], &exits)
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 1, 0));
        assert_eq!(
            s.list_terminal_sessions_by_device("dev").await.unwrap()[0].status,
            "exited"
        );
    }

    #[tokio::test]
    async fn empty_lists_keep_all_running_starting() {
        let (s, _d) = fresh_store().await;
        insert_session(&s, "a", "dev", "running").await;
        insert_session(&s, "b", "dev", "starting").await;
        let (rec, tomb, off) = s
            .reconcile_terminal_sessions("dev", &[], &[])
            .await
            .unwrap();
        assert_eq!((rec, tomb, off), (0, 0, 0));
        let rows = s.list_terminal_sessions_by_device("dev").await.unwrap();
        assert!(rows.iter().any(|r| r.id == "a" && r.status == "running"));
        assert!(rows.iter().any(|r| r.id == "b" && r.status == "starting"));
    }
}

#[tokio::test]
async fn test_trust_tokens_revoked_on_credential_rotation() {
    async fn seed(s: &crate::Store, user: &str, hash: &str) {
        let n = now();
        s.create_trusted_device(&TrustedDevice {
            id: 0,
            user_id: user.into(),
            display_name: "browser".into(),
            trust_token_hash: hash.into(),
            user_agent_summary: "ua".into(),
            ip: "1.2.3.4".into(),
            expires_at: n + Duration::hours(24),
            created_at: n,
            last_used_at: n,
        })
        .await
        .unwrap();
    }

    let (s, _db) = new_test_store().await;
    s.create_user(&make_user("u1", "alice")).await.unwrap();

    // password rotation (also covers the admin reset path)
    seed(&s, "u1", "h-rotate").await;
    s.update_user_password("u1", "new-hash").await.unwrap();
    assert!(s.get_trusted_device_by_hash("h-rotate").await.is_err());

    // logout-all
    seed(&s, "u1", "h-logout").await;
    s.revoke_user_sessions("u1").await.unwrap();
    assert!(s.get_trusted_device_by_hash("h-logout").await.is_err());

    // account status change (disable)
    seed(&s, "u1", "h-disable").await;
    s.update_user_status("u1", "disabled").await.unwrap();
    assert!(s.get_trusted_device_by_hash("h-disable").await.is_err());
}

/// Issue #182: a pending-device registration token must stop working once it
/// is older than the TTL — it used to be valid forever.
#[tokio::test]
async fn test_pending_reg_token_expires() {
    let (s, _db) = new_test_store().await;
    let stale = now() - Duration::hours(2);
    s.create_device(&Device {
        id: "dev-stale".into(),
        user_id: String::new(),
        name: "stale".into(),
        registration_token_hash: "stale-reg".into(),
        device_token_hash: String::new(),
        registered_ip: String::new(),
        status: "pending".into(),
        created_at: stale,
        last_seen_at: stale,
        client_version: String::new(),
        client_os: String::new(),
    })
    .await
    .unwrap();

    assert!(
        s.get_device_by_reg_token_hash("stale-reg").await.is_err(),
        "expired pending reg token must not resolve"
    );
    assert!(
        s.activate_pending_device("dev-stale", "dh", "1.2.3.4", "stale")
            .await
            .is_err(),
        "expired pending reg token must not activate"
    );

    // A fresh one still works end to end.
    let fresh = now();
    s.create_device(&Device {
        id: "dev-fresh".into(),
        user_id: String::new(),
        name: "fresh".into(),
        registration_token_hash: "fresh-reg".into(),
        device_token_hash: String::new(),
        registered_ip: String::new(),
        status: "pending".into(),
        created_at: fresh,
        last_seen_at: fresh,
        client_version: String::new(),
        client_os: String::new(),
    })
    .await
    .unwrap();
    assert!(s.get_device_by_reg_token_hash("fresh-reg").await.is_ok());
    assert!(
        s.activate_pending_device("dev-fresh", "dh2", "1.2.3.4", "fresh")
            .await
            .is_ok()
    );
}

/// Concurrency contract tests for the MySQL rewrite (design doc §17 / review
/// P1-4, #197). The FOR UPDATE / ODKU / GET_LOCK machinery is what separates
/// this rewrite from the SQLite Mutex-serialized original — pin each claim
/// with an actual race.
mod concurrency_tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_consume_of_one_registration_token_has_single_winner() {
        let (store, _db) = new_test_store().await;
        let exp = Utc::now() + chrono::Duration::hours(1);
        store
            .create_registration_token("race-reg", "u-race", &exp)
            .await
            .unwrap();

        let a = store.clone();
        let b = store.clone();
        let (ra, rb) = tokio::join!(
            async move { a.consume_registration_token("race-reg").await },
            async move { b.consume_registration_token("race-reg").await },
        );
        let winners = ra.is_ok() as u8 + rb.is_ok() as u8;
        assert_eq!(
            winners, 1,
            "one-shot token consumed twice: {ra:?} vs {rb:?}"
        );
    }

    /// Concurrent first inserts of the same signed-meta key with different
    /// revs: the stored row must end at the higher rev, monotonically — the
    /// ODKU IF-guard, not arrival order, decides.
    #[tokio::test]
    async fn concurrent_signed_meta_first_insert_keeps_higher_rev() {
        use crate::signed_meta::{SignedMetaRow, UpsertOutcome};
        let (store, _db) = new_test_store().await;

        let mk = |rev: u64, val: &[u8]| SignedMetaRow {
            scope: "session".into(),
            scope_id: "sess-race".into(),
            field: "name".into(),
            value: val.to_vec(),
            rev,
            issued_at: 1,
            signer_fp: "SHA256:t".into(),
            sig: vec![0u8; 64],
        };
        let a = store.clone();
        let b = store.clone();
        let (ra, rb) = tokio::join!(
            async move {
                a.signed_meta_upsert_if_newer(&mk(5, b"high"))
                    .await
                    .unwrap()
            },
            async move { b.signed_meta_upsert_if_newer(&mk(3, b"low")).await.unwrap() },
        );
        // Whichever landed first, the stored row must show rev 5 / "high".
        let got = store
            .signed_meta_get("session", "sess-race", "name")
            .await
            .unwrap()
            .expect("row exists");
        assert_eq!(got.rev, 5, "outcomes: {ra:?} / {rb:?}");
        assert_eq!(got.value, b"high");
        // And a stale replay afterwards is classified as StaleRev.
        assert!(matches!(
            store
                .signed_meta_upsert_if_newer(&mk(4, b"mid"))
                .await
                .unwrap(),
            UpsertOutcome::StaleRev { stored_rev: 5 }
        ));
    }
}

/// Self-service hard account deletion (#215-3): one-transaction cascade,
/// final-admin guard on all three reduction paths, orphan sweep.
mod account_deletion_tests {
    use super::*;
    use omt_common::models::{Device, TerminalSession};

    async fn seed_device(s: &Store, device_id: &str, user_id: &str) {
        let n = now();
        s.create_device(&Device {
            name: format!("device {device_id}"),
            registration_token_hash: format!("rh-{device_id}"),
            device_token_hash: format!("dh-{device_id}"),
            ..crate::test_support::device(device_id, user_id, n)
        })
        .await
        .unwrap();
    }

    async fn seed_session(s: &Store, session_id: &str, user_id: &str, device_id: &str) {
        let n = now();
        s.create_terminal_session(&TerminalSession {
            name: "session".into(),
            ..crate::test_support::session(session_id, user_id, device_id, n)
        })
        .await
        .unwrap();
    }

    /// Seed one row in every user-keyed side table via raw SQL (these have
    /// no dedicated create helpers).
    async fn seed_side_tables(s: &Store, user_id: &str, suffix: &str) {
        let n = to_db(&now());
        sqlx::query("INSERT INTO user_prefs (user_id, pref_key, value) VALUES (?, ?, ?)")
            .bind(user_id)
            .bind("sort_order")
            .bind("[]")
            .execute(s.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO user_oauth_links (id, user_id, provider_id, external_user_id, external_username, created_at) \
             VALUES (?, ?, 'github', ?, ?, ?)",
        )
        .bind(format!("link-{suffix}"))
        .bind(user_id)
        .bind(format!("ext-{suffix}"))
        .bind(format!("extname-{suffix}"))
        .bind(n)
        .execute(s.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO trusted_devices (user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at) \
             VALUES (?, 'browser', ?, 'ua', '', DATE_ADD(NOW(), INTERVAL 30 DAY))",
        )
        .bind(user_id)
        .bind(format!("th-{suffix}"))
        .execute(s.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO login_tickets (ticket_hash, user_id, role, auth_version, expires_at) VALUES (?, ?, 'user', 0, DATE_ADD(NOW(), INTERVAL 5 MINUTE))")
            .bind(format!("lt-{suffix}"))
            .bind(user_id)
            .execute(s.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO registration_tokens (token_hash, user_id, expires_at) VALUES (?, ?, DATE_ADD(NOW(), INTERVAL 1 HOUR))")
            .bind(format!("rt-{suffix}"))
            .bind(user_id)
            .execute(s.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO setup_tokens (token_hash, user_id, public_key, server_url, expires_at) VALUES (?, ?, 'pk', 'https://omt.example', DATE_ADD(NOW(), INTERVAL 1 HOUR))")
            .bind(format!("st-{suffix}"))
            .bind(user_id)
            .execute(s.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO setup_sessions (setup_id, setup_token_hash, user_id, state, device_name, expires_at) \
             VALUES (?, ?, ?, 'pending', 'setup device', DATE_ADD(NOW(), INTERVAL 1 HOUR))",
        )
        .bind(format!("ss-{suffix}"))
        .bind(format!("ssh-{suffix}"))
        .bind(user_id)
        .execute(s.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO pubkey_fp_change_log (user_id, device_id, changed_at) VALUES (?, 'dev-x', ?)")
            .bind(user_id)
            .bind(n)
            .execute(s.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO audit_log (user_id, action, details) VALUES (?, 'login', '{}')")
            .bind(user_id)
            .execute(s.pool())
            .await
            .unwrap();
    }

    async fn seed_signed_meta(s: &Store, scope: &str, scope_id: &str, field: &str) {
        sqlx::query(
            "INSERT INTO signed_meta (scope, scope_id, field, value, rev, issued_at, signer_fp, sig) \
             VALUES (?, ?, ?, 'v', 1, 1, 'fp', ?)",
        )
        .bind(scope)
        .bind(scope_id)
        .bind(field)
        .bind(b"sig".as_slice())
        .execute(s.pool())
        .await
        .unwrap();
    }

    async fn seed_oauth_state(s: &Store, state_key: &str, payload_user_id: Option<&str>) {
        let payload = match payload_user_id {
            Some(uid) => format!(r#"{{"user_id":"{uid}","nonce":"n"}}"#),
            None => r#"{"nonce":"n"}"#.to_string(),
        };
        sqlx::query("INSERT INTO oauth_states (state_key, kind, payload, expires_at) VALUES (?, 'link', ?, DATE_ADD(NOW(), INTERVAL 10 MINUTE))")
            .bind(state_key)
            .bind(payload)
            .execute(s.pool())
            .await
            .unwrap();
    }

    async fn count_where(s: &Store, sql: &'static str, user_id: &str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(user_id)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn cascade_removes_all_user_rows_and_leaves_anonymous_marker() {
        let (s, _db) = new_test_store().await;
        let victim = make_user("del-victim", "victim");
        let other = make_user("del-other", "other");
        s.create_user(&victim).await.unwrap();
        s.create_user(&other).await.unwrap();

        seed_device(&s, "del-dev", "del-victim").await;
        seed_session(&s, "del-sess", "del-victim", "del-dev").await;
        seed_side_tables(&s, "del-victim", "v").await;
        seed_side_tables(&s, "del-other", "o").await;
        seed_signed_meta(&s, "session", "del-sess", "name").await;
        seed_signed_meta(&s, "device", "del-dev", "name").await;
        seed_signed_meta(&s, "session", "other-sess", "name").await;
        seed_oauth_state(&s, "state-victim", Some("del-victim")).await;
        seed_oauth_state(&s, "state-other", Some("del-other")).await;
        seed_oauth_state(&s, "state-anon", None).await;

        let stats = s.delete_user_cascade("del-victim").await.unwrap();
        assert_eq!(stats.users, 1);
        assert_eq!(stats.devices, 1);
        assert_eq!(stats.terminal_sessions, 1);
        assert_eq!(stats.user_prefs, 1);
        assert_eq!(stats.user_oauth_links, 1);
        assert_eq!(stats.trusted_devices, 1);
        assert_eq!(stats.audit_log, 1);
        assert_eq!(stats.signed_meta, 2, "victim session + device scoped rows");
        assert_eq!(stats.oauth_states, 1, "only the state bound to the victim");

        // Victim fully gone.
        assert!(s.get_user_by_id("del-victim").await.is_err());
        for (sql, label) in [
            ("SELECT COUNT(*) FROM user_prefs WHERE user_id = ?", "prefs"),
            (
                "SELECT COUNT(*) FROM user_oauth_links WHERE user_id = ?",
                "oauth links",
            ),
            (
                "SELECT COUNT(*) FROM trusted_devices WHERE user_id = ?",
                "trusted devices",
            ),
            (
                "SELECT COUNT(*) FROM login_tickets WHERE user_id = ?",
                "login tickets",
            ),
            (
                "SELECT COUNT(*) FROM registration_tokens WHERE user_id = ?",
                "registration tokens",
            ),
            (
                "SELECT COUNT(*) FROM setup_tokens WHERE user_id = ?",
                "setup tokens",
            ),
            (
                "SELECT COUNT(*) FROM setup_sessions WHERE user_id = ?",
                "setup sessions",
            ),
            (
                "SELECT COUNT(*) FROM pubkey_fp_change_log WHERE user_id = ?",
                "pubkey log",
            ),
            (
                "SELECT COUNT(*) FROM audit_log WHERE user_id = ?",
                "audit rows",
            ),
            (
                "SELECT COUNT(*) FROM terminal_sessions WHERE user_id = ?",
                "sessions",
            ),
            ("SELECT COUNT(*) FROM devices WHERE user_id = ?", "devices"),
        ] {
            assert_eq!(
                count_where(&s, sql, "del-victim").await,
                0,
                "{label} must be gone"
            );
        }
        assert!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM signed_meta WHERE scope_id IN ('del-sess', 'del-dev')"
            )
            .fetch_one(s.pool())
            .await
            .unwrap()
                == 0
        );

        // Other user untouched (their signed_meta included).
        assert!(s.get_user_by_id("del-other").await.is_ok());
        assert_eq!(
            count_where(
                &s,
                "SELECT COUNT(*) FROM user_prefs WHERE user_id = ?",
                "del-other"
            )
            .await,
            1
        );
        assert_eq!(
            count_where(
                &s,
                "SELECT COUNT(*) FROM audit_log WHERE user_id = ?",
                "del-other"
            )
            .await,
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM signed_meta WHERE scope_id = 'other-sess'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            count_where(
                &s,
                "SELECT COUNT(*) FROM user_prefs WHERE user_id = ?",
                "del-other"
            )
            .await,
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM oauth_states WHERE state_key = 'state-other'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            1,
            "another user's oauth state survives"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM oauth_states WHERE state_key = 'state-anon'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            1,
            "an unbound oauth state survives"
        );

        // Anonymous deletion marker, counts only.
        let (marker_action, marker_details): (String, String) =
            sqlx::query_as("SELECT action, details FROM audit_log WHERE user_id = '' AND action = 'account_deleted'")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(marker_action, "account_deleted");
        assert!(
            !marker_details.contains("victim"),
            "marker must not carry the username: {marker_details}"
        );
        assert!(marker_details.contains("\"devices\":1"));
    }

    #[tokio::test]
    async fn cascade_on_unknown_user_is_a_counted_noop() {
        let (s, _db) = new_test_store().await;
        let stats = s.delete_user_cascade("no-such-user").await.unwrap();
        assert_eq!(stats.users, 0);
        let markers: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'account_deleted'")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(markers, 0, "no marker without an actual deletion");
    }

    #[tokio::test]
    async fn deletion_refuses_the_last_active_admin() {
        let (s, _db) = new_test_store().await;
        let mut admin = make_user("del-admin", "admin");
        admin.role = "admin".into();
        s.create_user(&admin).await.unwrap();
        s.create_user(&make_user("del-peasant", "peasant"))
            .await
            .unwrap();

        let err = s.delete_user_cascade("del-admin").await.unwrap_err();
        assert!(matches!(err, StorageError::LastActiveAdmin));
        assert!(
            s.get_user_by_id("del-admin").await.is_ok(),
            "admin must survive"
        );

        // A second active admin makes the deletion legal.
        let mut admin2 = make_user("del-admin2", "admin2");
        admin2.role = "admin".into();
        s.create_user(&admin2).await.unwrap();
        s.delete_user_cascade("del-admin").await.unwrap();
        assert!(s.get_user_by_id("del-admin").await.is_err());
    }

    #[tokio::test]
    async fn demotion_and_deactivation_share_the_final_admin_guard() {
        let (s, _db) = new_test_store().await;
        let mut admin = make_user("guard-admin", "guardadmin");
        admin.role = "admin".into();
        s.create_user(&admin).await.unwrap();

        // Demoting the sole admin is refused, and the row is unchanged.
        assert!(matches!(
            s.update_user_role("guard-admin", "user").await,
            Err(StorageError::LastActiveAdmin)
        ));
        assert_eq!(s.get_user_by_id("guard-admin").await.unwrap().role, "admin");

        // Disabling the sole admin is refused too.
        assert!(matches!(
            s.update_user_status("guard-admin", "disabled").await,
            Err(StorageError::LastActiveAdmin)
        ));
        assert_eq!(
            s.get_user_by_id("guard-admin").await.unwrap().status,
            "active"
        );

        // With a second active admin the demotion goes through…
        let mut admin2 = make_user("guard-admin2", "guardadmin2");
        admin2.role = "admin".into();
        s.create_user(&admin2).await.unwrap();
        s.update_user_role("guard-admin", "user").await.unwrap();
        assert_eq!(s.get_user_by_id("guard-admin").await.unwrap().role, "user");

        // …but disabling the now-sole remaining admin is refused again.
        assert!(matches!(
            s.update_user_status("guard-admin2", "disabled").await,
            Err(StorageError::LastActiveAdmin)
        ));

        // Re-promote, then the deactivation goes through.
        s.update_user_role("guard-admin", "admin").await.unwrap();
        s.update_user_status("guard-admin2", "disabled")
            .await
            .unwrap();
        assert_eq!(
            s.get_user_by_id("guard-admin2").await.unwrap().status,
            "disabled"
        );
    }

    #[tokio::test]
    async fn demotion_guard_spares_disabled_admin_target() {
        // A disabled admin is not part of the active-admin set: demoting
        // them must not trip the guard.
        let (s, _db) = new_test_store().await;
        let mut admin = make_user("off-admin", "offadmin");
        admin.role = "admin".into();
        admin.status = "disabled".into();
        s.create_user(&admin).await.unwrap();
        s.update_user_role("off-admin", "user").await.unwrap();
        assert_eq!(s.get_user_by_id("off-admin").await.unwrap().role, "user");
    }

    #[tokio::test]
    async fn orphan_sweep_removes_only_unowned_rows() {
        let (s, _db) = new_test_store().await;
        s.create_user(&make_user("sweep-alive", "sweepalive"))
            .await
            .unwrap();
        seed_side_tables(&s, "sweep-alive", "a").await;
        seed_side_tables(&s, "sweep-ghost", "g").await;
        seed_signed_meta(&s, "session", "ghost-sess", "name").await;
        seed_device(&s, "sweep-dev", "sweep-alive").await;
        seed_session(&s, "sweep-sess", "sweep-alive", "sweep-dev").await;
        // An in-flight set-password can re-insert an audit row after the
        // cascade commits (codex impl r1 P1-2)…
        sqlx::query("INSERT INTO audit_log (user_id, action, details) VALUES ('sweep-ghost', 'password_set_via_reauth', '{}')")
            .execute(s.pool())
            .await
            .unwrap();
        // …while the anonymized deletion marker must survive the sweep.
        sqlx::query(
            "INSERT INTO audit_log (user_id, action, details) VALUES ('', 'account_deleted', '{}')",
        )
        .execute(s.pool())
        .await
        .unwrap();

        let swept = s.sweep_orphan_user_data().await.unwrap();
        assert!(
            swept >= 10,
            "8 user-keyed ghost rows + ghost audit + 1 ghost signed_meta, got {swept}"
        );

        // Ghost rows gone…
        assert_eq!(
            count_where(
                &s,
                "SELECT COUNT(*) FROM user_prefs WHERE user_id = ?",
                "sweep-ghost"
            )
            .await,
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM signed_meta WHERE scope_id = 'ghost-sess'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM audit_log WHERE user_id = 'sweep-ghost'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            0,
            "orphan audit row must be swept"
        );
        // …the deletion marker survives…
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM audit_log WHERE user_id = '' AND action = 'account_deleted'"
            )
            .fetch_one(s.pool())
            .await
            .unwrap(),
            1,
            "anonymized deletion markers are the deletion record"
        );
        // …live user's rows untouched.
        assert_eq!(
            count_where(
                &s,
                "SELECT COUNT(*) FROM user_prefs WHERE user_id = ?",
                "sweep-alive"
            )
            .await,
            1
        );
        assert!(s.get_user_by_id("sweep-alive").await.is_ok());
    }
}

// #28 inactivity lifecycle

#[tokio::test]
async fn complete_login_recovers_disabled_inactive_and_bumps_version() {
    let (s, _db) = new_test_store().await;
    let mut u = make_user("in-1", "inactive-one");
    u.status = "disabled_inactive".into();
    u.disabled_at = Some(chrono::Utc::now() - Duration::days(10));
    s.create_user(&u).await.unwrap();

    // Same auth_version as the credential check saw -> recovery.
    let out = s.complete_login("in-1", 0).await.unwrap();
    match out {
        CompleteLoginOutcome::Allowed {
            user,
            recovered,
            recovered_disabled_at,
        } => {
            assert!(recovered);
            // The hint parked for omta carries the pre-recovery disabled_at
            // so the device list can be filtered by last_seen < disabled_at.
            assert!(recovered_disabled_at.is_some());
            assert_eq!(user.status, "active");
            assert!(user.disabled_at.is_none());
            assert!(user.last_login_at.is_some());
            assert_eq!(user.auth_version, 1);
        }
        other => panic!("expected recovery, got {other:?}"),
    }
    // Idempotent second login: plain active refresh, no recovery flag.
    match s.complete_login("in-1", 1).await.unwrap() {
        CompleteLoginOutcome::Allowed { recovered, .. } => assert!(!recovered),
        other => panic!("expected allowed, got {other:?}"),
    }
}

#[tokio::test]
async fn complete_login_rejects_admin_disabled_and_stale_auth_version() {
    let (s, _db) = new_test_store().await;
    let mut admin_disabled = make_user("in-2", "admin-disabled");
    admin_disabled.status = "disabled".into();
    s.create_user(&admin_disabled).await.unwrap();
    assert!(matches!(
        s.complete_login("in-2", 0).await.unwrap(),
        CompleteLoginOutcome::Rejected
    ));

    // auth_version moved between the credential check and the finish
    // transaction (admin acted mid-login) -> the DB verdict wins.
    let mut raced = make_user("in-3", "raced");
    raced.status = "disabled_inactive".into();
    raced.disabled_at = Some(chrono::Utc::now() - Duration::days(1));
    s.create_user(&raced).await.unwrap();
    s.update_user_status("in-3", "disabled").await.unwrap(); // bumps to 1
    assert!(matches!(
        s.complete_login("in-3", 0).await.unwrap(),
        CompleteLoginOutcome::Rejected
    ));
}

#[tokio::test]
async fn sweep_disable_inactive_hits_null_last_login_via_created_at() {
    let (s, _db) = new_test_store().await;
    // NULL last_login_at (older binaries / fresh registrations) counts
    // from created_at — the GREATEST()-with-NULL trap never returns.
    let mut stale = make_user("sw-1", "stale-null-login");
    stale.created_at = chrono::Utc::now() - Duration::days(400);
    stale.updated_at = stale.created_at;
    // last_login_at stays None on purpose.
    s.create_user(&stale).await.unwrap();

    let mut fresh = make_user("sw-2", "fresh");
    fresh.created_at = chrono::Utc::now() - Duration::days(400);
    fresh.updated_at = fresh.created_at;
    fresh.last_login_at = Some(chrono::Utc::now());
    s.create_user(&fresh).await.unwrap();

    let mut admin = make_user("sw-3", "admin-exempt");
    admin.role = "admin".into();
    admin.created_at = chrono::Utc::now() - Duration::days(400);
    admin.updated_at = admin.created_at;
    s.create_user(&admin).await.unwrap();

    let mut whitelisted = make_user("sw-4", "whitelisted");
    whitelisted.inactivity_exempt = true;
    whitelisted.created_at = chrono::Utc::now() - Duration::days(400);
    whitelisted.updated_at = whitelisted.created_at;
    s.create_user(&whitelisted).await.unwrap();

    let disabled = s
        .sweep_disable_inactive(chrono::Utc::now() - Duration::days(180))
        .await
        .unwrap();
    assert_eq!(disabled, vec!["sw-1".to_string()]);
    let u = s.get_user_by_id("sw-1").await.unwrap();
    assert_eq!(u.status, "disabled_inactive");
    assert!(u.disabled_at.is_some());
    assert_eq!(u.auth_version, 1); // revocation bump
    for id in ["sw-2", "sw-3", "sw-4"] {
        assert_eq!(s.get_user_by_id(id).await.unwrap().status, "active");
    }
}

#[tokio::test]
async fn sweep_delete_inactive_rechecks_eligibility_under_lock() {
    let (s, _db) = new_test_store().await;
    let mut gone = make_user("del-1", "long-gone");
    gone.status = "disabled_inactive".into();
    gone.disabled_at = Some(chrono::Utc::now() - Duration::days(400));
    s.create_user(&gone).await.unwrap();

    let mut recovered = make_user("del-2", "recovered-mid-scan");
    recovered.status = "disabled_inactive".into();
    recovered.disabled_at = Some(chrono::Utc::now() - Duration::days(400));
    s.create_user(&recovered).await.unwrap();
    // The account recovered AFTER the candidate SELECT — the deletion
    // transaction must re-verify and skip it.
    s.complete_login("del-2", 0).await.unwrap();

    let cutoff = chrono::Utc::now() - Duration::days(90);
    assert!(
        s.sweep_delete_inactive("del-1", cutoff)
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        s.get_user_by_id("del-1").await,
        Err(StorageError::NotFound)
    ));
    assert!(
        s.sweep_delete_inactive("del-2", cutoff)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(s.get_user_by_id("del-2").await.unwrap().status, "active");
}

#[tokio::test]
async fn recovery_hint_is_claim_once() {
    let (s, _db) = new_test_store().await;
    let u = make_user("hint-1", "hint-user");
    s.create_user(&u).await.unwrap();
    assert_eq!(s.take_recovery_hint("hint-1").await.unwrap(), None);
    s.set_pending_recovery_hint("hint-1", "{\"devices\":[{\"device_id\":\"d1\"}]}")
        .await
        .unwrap();
    let first = s.take_recovery_hint("hint-1").await.unwrap();
    assert!(first.unwrap().contains("d1"));
    assert_eq!(s.take_recovery_hint("hint-1").await.unwrap(), None);
}

#[tokio::test]
async fn staging_a_totp_secret_leaves_an_enabled_second_factor_alone() {
    // issue #16 W1-07 (codex p3): setup's write is conditional on 2FA being
    // off, so a `setup` that read "off" before a concurrent `enable` cannot
    // overwrite the enrolled secret and turn the second factor back off.
    let (s, _db) = new_test_store().await;
    s.create_user(&make_user("user-totp-stage", "totp-stage"))
        .await
        .unwrap();

    assert!(s.stage_user_totp_secret("user-totp-stage", "secret-1").await.unwrap());
    assert!(s.enable_user_totp_consuming("user-totp-stage", 7, "secret-1").await.unwrap());

    // The late setup: refused, and the row still carries what enable left.
    assert!(!s.stage_user_totp_secret("user-totp-stage", "secret-2").await.unwrap());
    let got = s.get_user_by_id("user-totp-stage").await.unwrap();
    assert!(got.totp_enabled);
    assert_eq!(got.totp_secret_encrypted, "secret-1");
    // The enabling step is still spent: the replay ledger was not reset.
    assert!(!s.record_totp_step("user-totp-stage", 7, "secret-1").await.unwrap());
    assert!(s.record_totp_step("user-totp-stage", 8, "secret-1").await.unwrap());

    // No such user: nothing written either.
    assert!(!s.stage_user_totp_secret("nobody", "secret-x").await.unwrap());

    // After an explicit disable, setup stages again — with a fresh ledger.
    s.update_user_totp("user-totp-stage", "", false).await.unwrap();
    assert!(s.stage_user_totp_secret("user-totp-stage", "secret-3").await.unwrap());
    let got = s.get_user_by_id("user-totp-stage").await.unwrap();
    assert!(!got.totp_enabled);
    assert_eq!(got.totp_secret_encrypted, "secret-3");
    let step: Option<i64> = sqlx::query_scalar(
        "SELECT totp_last_consumed_step FROM users WHERE id = ?",
    )
    .bind("user-totp-stage")
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(step, None, "a new secret starts a fresh replay ledger");
}
