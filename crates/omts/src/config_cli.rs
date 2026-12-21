//! `omts config set` — writes directly to the `config` table in MySQL,
//! bypassing the HTTP admin API, using the same validators as admin
//! handlers.

pub async fn run(action: crate::ConfigAction) -> i32 {
    match action {
        crate::ConfigAction::Set {
            key,
            value,
            db_url,
            dry_run,
        } => run_set(&key, &value, &db_url, dry_run).await,
    }
}

async fn run_set(key: &str, value: &str, db_url: &str, dry_run: bool) -> i32 {
    let canonical = match validate(key, value) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("validation error for key {}: {}", key, e);
            return 2;
        }
    };

    if dry_run {
        println!("OK (dry-run): would set {} = {}", key, canonical);
        return 0;
    }

    let store = match omts_storage::Store::connect(db_url).await {
        Ok(s) => s,
        Err(e) => {
            // Redact the password: the DSN travels on the command line/env
            // and must not be echoed back into logs (#184 P3).
            eprintln!("cannot open db at {}: {}", redact_dsn(db_url), e);
            return 3;
        }
    };

    if let Err(e) = store.set_config(key, &canonical).await {
        eprintln!("write failed: {}", e);
        return 4;
    }

    println!("OK: set {} = {}", key, canonical);
    0
}

/// `mysql://user:***@host:port/db` — keep enough context to debug the
/// connection while never echoing the password.
fn redact_dsn(dsn: &str) -> String {
    if let Some(scheme_end) = dsn.find("://") {
        let rest = &dsn[scheme_end + 3..];
        if let Some(at) = rest.rfind('@') {
            let (userinfo, host_part) = rest.split_at(at);
            let user = userinfo.split(':').next().unwrap_or("");
            return format!("{}{}{}@{}", &dsn[..scheme_end], "://", user, host_part);
        }
    }
    dsn.to_string()
}

fn validate(key: &str, value: &str) -> Result<String, String> {
    match key {
        // Relay master switch §5: canonicalized by the same validator the
        // admin settings API uses. Per-user relay policy lives on the users
        // row now (see p2p_policy) — not settable here.
        "p2p_relay_enabled" => match value.trim() {
            "1" | "true" => Ok("1".to_string()),
            "0" | "false" | "" => Ok("0".to_string()),
            other => Err(format!(
                "invalid p2p_relay_enabled '{}': expected 1 | 0",
                other
            )),
        },
        other => Err(format!("unknown or non-settable config key: {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_unknown_key() {
        assert!(validate("oauth_allowed_origins", "https://example.org").is_err());
        assert!(validate("some_random_key", "any").is_err());
    }

    #[tokio::test]
    async fn dry_run_does_not_write() {
        let (store, db) = omts_storage::test_support::test_store().await;
        let dsn = db.dsn();

        let rc = run_set("p2p_relay_enabled", "1", &dsn, true).await;
        assert_eq!(rc, 0);

        assert_eq!(
            store
                .get_config("p2p_relay_enabled")
                .await
                .unwrap_or_default(),
            ""
        );
    }

    #[tokio::test]
    async fn set_writes_through() {
        let (store, db) = omts_storage::test_support::test_store().await;
        let dsn = db.dsn();

        let rc = run_set(
            "p2p_relay_enabled",
            "1",
            &dsn,
            false,
        )
        .await;
        assert_eq!(rc, 0);

        assert_eq!(
            store.get_config("p2p_relay_enabled").await.unwrap(),
            "1"
        );
    }
}
