//! Server handlers for signed-meta Put/Query/Digest. Server does NOT verify
//! signatures (it has no authoritative pubkey — that's the browser's job);
//! it only enforces rev monotonicity and echoes the stored entry on conflict
//! (TOCTOU fix — §6.2).

use omt_common::proto::v3::{
    SignedMetaEntry, SignedMetaPutAckBody, SignedMetaPutBody, SignedMetaQueryBody,
    SignedMetaQueryReplyBody, SignedMetaRejection,
};
use omts_storage::signed_meta::{SignedMetaRow, UpsertOutcome};
use omts_storage::Store;

pub async fn handle_put(store: &Store, req: &SignedMetaPutBody) -> SignedMetaPutAckBody {
    let mut stored = Vec::new();
    let mut rejected = Vec::new();

    for e in &req.entries {
        let row = SignedMetaRow {
            scope: e.scope.clone(),
            scope_id: e.scope_id.clone(),
            field: e.field.clone(),
            value: e.value.clone(),
            rev: e.rev,
            issued_at: e.issued_at,
            signer_fp: e.signer_fp.clone(),
            sig: e.sig.clone(),
        };
        match store.signed_meta_upsert_if_newer(&row).await {
            Ok(UpsertOutcome::Inserted) | Ok(UpsertOutcome::Updated) => {
                // Echo the stored entry — server-authoritative view.
                let got = store
                    .signed_meta_get(&e.scope, &e.scope_id, &e.field)
                    .await
                    .ok()
                    .flatten();
                if let Some(r) = got {
                    stored.push(row_to_entry(&r));
                }
            }
            Ok(UpsertOutcome::StaleRev { stored_rev }) => {
                rejected.push(SignedMetaRejection {
                    scope: e.scope.clone(),
                    scope_id: e.scope_id.clone(),
                    field: e.field.clone(),
                    reason: "stale_rev".into(),
                    stored_rev,
                });
                // TOCTOU echo: include the authoritative stored row so the
                // client doesn't have to issue a separate Query.
                if let Some(r) = store
                    .signed_meta_get(&e.scope, &e.scope_id, &e.field)
                    .await
                    .ok()
                    .flatten()
                {
                    stored.push(row_to_entry(&r));
                }
            }
            Err(err) => {
                rejected.push(SignedMetaRejection {
                    scope: String::new(),
                    scope_id: String::new(),
                    field: String::new(),
                    reason: format!("db_error: {}", err),
                    stored_rev: 0,
                });
            }
        }
    }

    SignedMetaPutAckBody { stored, rejected }
}

pub async fn handle_put_for_device(
    store: &Store,
    device_id: &str,
    req: &SignedMetaPutBody,
) -> SignedMetaPutAckBody {
    let mut allowed = Vec::new();
    let mut rejected = Vec::new();

    for e in &req.entries {
        if entry_belongs_to_device(store, device_id, e).await {
            allowed.push(e.clone());
        } else {
            rejected.push(SignedMetaRejection {
                scope: e.scope.clone(),
                scope_id: e.scope_id.clone(),
                field: e.field.clone(),
                reason: "scope_forbidden".into(),
                stored_rev: 0,
            });
        }
    }

    let mut ack = handle_put(store, &SignedMetaPutBody { entries: allowed }).await;
    ack.rejected.extend(rejected);
    ack
}

#[cfg(test)]
pub async fn handle_query(store: &Store, req: &SignedMetaQueryBody) -> SignedMetaQueryReplyBody {
    let scope_id = if req.scope_id.is_empty() {
        None
    } else {
        Some(req.scope_id.as_str())
    };
    let rows = store
        .signed_meta_list_scope(&req.scope, scope_id)
        .await
        .unwrap_or_default();
    SignedMetaQueryReplyBody {
        entries: rows.iter().map(row_to_entry).collect(),
    }
}

pub async fn handle_query_for_user(
    store: &Store,
    user_id: &str,
    req: &SignedMetaQueryBody,
) -> SignedMetaQueryReplyBody {
    let scope_id = if req.scope_id.is_empty() {
        None
    } else {
        Some(req.scope_id.as_str())
    };
    let rows = store
        .signed_meta_list_scope_for_user(user_id, &req.scope, scope_id)
        .await
        .unwrap_or_default();
    SignedMetaQueryReplyBody {
        entries: rows.iter().map(row_to_entry).collect(),
    }
}

async fn entry_belongs_to_device(store: &Store, device_id: &str, e: &SignedMetaEntry) -> bool {
    match e.scope.as_str() {
        "device" => {
            e.scope_id == device_id && store.get_device_by_id_unscoped(device_id).await.is_ok()
        }
        "session" => store
            .get_terminal_session_unscoped(&e.scope_id)
            .await
            .map(|ts| ts.device_id == device_id)
            .unwrap_or(false),
        _ => false,
    }
}

fn row_to_entry(r: &SignedMetaRow) -> SignedMetaEntry {
    SignedMetaEntry {
        scope: r.scope.clone(),
        scope_id: r.scope_id.clone(),
        field: r.field.clone(),
        value: r.value.clone(),
        rev: r.rev,
        issued_at: r.issued_at,
        signer_fp: r.signer_fp.clone(),
        sig: r.sig.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_common::proto::v3::SignedMetaEntry;

    async fn mk_store() -> (Store, omts_storage::test_support::TestDb) {
        omts_storage::test_support::test_store().await
    }

    fn mk_entry(scope_id: &str, field: &str, v: &[u8], rev: u64) -> SignedMetaEntry {
        SignedMetaEntry {
            scope: "session".into(),
            scope_id: scope_id.into(),
            field: field.into(),
            value: v.to_vec(),
            rev,
            issued_at: 100,
            signer_fp: "SHA256:x".into(),
            sig: vec![0u8; 64],
        }
    }

    #[tokio::test]
    async fn put_inserts_first_time_and_echoes_stored() {
        let (store, _tmp) = mk_store().await;
        let req = SignedMetaPutBody {
            entries: vec![mk_entry("s1", "name", b"v1", 1)],
        };
        let ack = handle_put(&store, &req).await;
        assert_eq!(ack.rejected.len(), 0);
        assert_eq!(ack.stored.len(), 1);
        assert_eq!(ack.stored[0].value, b"v1");
        assert_eq!(ack.stored[0].rev, 1);
    }

    #[tokio::test]
    async fn put_race_loser_receives_stored_rev_and_authoritative_entry() {
        // Two "tabs" compute new_rev = 2 from a seen rev of 1; the one that
        // lands second is a stale-rev loser and MUST see the winner's entry
        // in ack.stored for a one-click retry.
        let (store, _tmp) = mk_store().await;

        // Seed: rev 1
        handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![mk_entry("s1", "name", b"v1", 1)],
            },
        )
        .await;

        // Winner lands at rev 2
        handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![mk_entry("s1", "name", b"winner", 2)],
            },
        )
        .await;

        // Loser also tries rev 2
        let ack = handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![mk_entry("s1", "name", b"loser", 2)],
            },
        )
        .await;
        assert_eq!(ack.rejected.len(), 1);
        assert_eq!(ack.rejected[0].reason, "stale_rev");
        assert_eq!(ack.rejected[0].stored_rev, 2);
        assert_eq!(
            ack.stored.len(),
            1,
            "loser must receive the authoritative entry"
        );
        assert_eq!(ack.stored[0].value, b"winner");
    }

    #[tokio::test]
    async fn query_filters_by_scope_id() {
        let (store, _tmp) = mk_store().await;
        handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![
                    mk_entry("s1", "name", b"a", 1),
                    mk_entry("s2", "name", b"b", 1),
                ],
            },
        )
        .await;

        let all = handle_query(
            &store,
            &SignedMetaQueryBody {
                scope: "session".into(),
                scope_id: "".into(),
            },
        )
        .await;
        assert_eq!(all.entries.len(), 2);
        let only = handle_query(
            &store,
            &SignedMetaQueryBody {
                scope: "session".into(),
                scope_id: "s1".into(),
            },
        )
        .await;
        assert_eq!(only.entries.len(), 1);
        assert_eq!(only.entries[0].value, b"a");
    }

    /// End-to-end: a Put that succeeds MUST return an ack whose `stored` field
    /// contains the server-authoritative entry, so ws_relay can broadcast it
    /// verbatim to all browsers of the owning user.
    #[tokio::test]
    async fn put_success_ack_is_suitable_for_broadcast() {
        let (store, _tmp) = mk_store().await;
        let req = SignedMetaPutBody {
            entries: vec![mk_entry("s1", "name", b"prod", 1)],
        };
        let ack = handle_put(&store, &req).await;
        assert_eq!(ack.stored.len(), 1);
        // Broadcast payload = ack.stored re-wrapped as SignedMetaPutBody
        let broadcast = SignedMetaPutBody {
            entries: ack.stored.clone(),
        };
        assert_eq!(broadcast.entries[0].scope, "session");
        assert_eq!(broadcast.entries[0].value, b"prod");
    }

    /// Worked example of the rename flow (§6.2):
    ///   browser user_sig -> omts -> omtc verify -> omtc sign meta -> omts store -> broadcast
    ///
    /// This test exercises the full happy path end-to-end without a real
    /// WebSocket — it stitches together user_sig build & verify, meta signing,
    /// rev-monotonic upsert, and broadcast-ready ack.
    #[tokio::test]
    async fn rename_flow_end_to_end() {
        use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
        use omt_common::signed_meta::verify_entry;
        use omtc_lib::signed_meta::make_entry;

        /// User-intent domain tag for the rename flow (distinct from signed-meta domain tag).
        const RENAME_TAG: &[u8] = b"omt-v3-rename\0";

        fn build_user_sig(user_sk: &SigningKey, sid: &str, new_name: &[u8]) -> Vec<u8> {
            let mut msg = Vec::new();
            msg.extend_from_slice(RENAME_TAG);
            msg.extend_from_slice(sid.as_bytes());
            msg.extend_from_slice(new_name);
            user_sk.sign(&msg).to_bytes().to_vec()
        }

        fn verify_user_sig(
            user_vk: &ed25519_dalek::VerifyingKey,
            sid: &str,
            new_name: &[u8],
            sig: &[u8],
        ) -> bool {
            let mut msg = Vec::new();
            msg.extend_from_slice(RENAME_TAG);
            msg.extend_from_slice(sid.as_bytes());
            msg.extend_from_slice(new_name);
            let sig_bytes: [u8; 64] = match sig.try_into() {
                Ok(b) => b,
                Err(_) => return false,
            };
            user_vk
                .verify(&msg, &Signature::from_bytes(&sig_bytes))
                .is_ok()
        }

        // Setup keys
        let user_sk = SigningKey::from_bytes(&[0xAAu8; 32]);
        let user_vk = user_sk.verifying_key();
        let omtc_sk = SigningKey::from_bytes(&[0xBBu8; 32]);
        let omtc_vk = omtc_sk.verifying_key();
        let omtc_fp = "SHA256:omtc-test".to_string();

        let sid = "sess-42";
        let new_name = b"prod-db";

        // Step 1: browser computes user_sig over "omt-v3-rename\0" || sid || new_name.
        let user_sig = build_user_sig(&user_sk, sid, new_name);

        // Step 2 (shape-only, no wire): omts relays to omtc — we skip the wire.

        // Step 3: omtc verifies user_sig (simulated authorized_keys check = true).
        assert!(
            verify_user_sig(&user_vk, sid, new_name, &user_sig),
            "omtc MUST verify user intent"
        );

        // Step 4: omtc signs the metadata entry at rev = current + 1 = 1 (first time).
        let issued_at = 1_700_000_000_000i64;
        let entry = make_entry(
            &omtc_sk, &omtc_fp, "session", sid, "name", new_name, 1, issued_at,
        )
        .expect("meta sign");

        // Step 5: omts upserts + acks.
        let (store, _tmp) = mk_store().await;
        let ack = handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![entry.clone()],
            },
        )
        .await;
        assert!(ack.rejected.is_empty());
        assert_eq!(ack.stored.len(), 1);

        // Step 6: receiving browser verifies.
        let stored = &ack.stored[0];
        assert!(verify_entry(
            &omtc_vk,
            &stored.scope,
            &stored.scope_id,
            &stored.field,
            &stored.value,
            stored.rev,
            stored.issued_at,
            &stored.sig
        )
        .is_ok());

        // Bonus: a replay of the same entry is rejected as stale, but server
        // still echoes the authoritative entry (TOCTOU fix).
        let replay = handle_put(
            &store,
            &SignedMetaPutBody {
                entries: vec![entry.clone()],
            },
        )
        .await;
        assert_eq!(replay.rejected.len(), 1);
        assert_eq!(replay.rejected[0].reason, "stale_rev");
        assert_eq!(
            replay.stored.len(),
            1,
            "server must echo authoritative entry on stale"
        );
    }
}
