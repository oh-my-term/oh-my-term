//! Shared helpers for ws_relay unit tests (hub/store fixtures and frame
//! forgers). Test-only.

use super::*;

pub(crate) fn test_hub() -> RelayHub {
    RelayHub::new()
}

pub(crate) fn forge_seq_frame(
    msg_type: omt_common::proto::v3::MsgType,
    sid: &str,
    seq: u64,
    body: &[u8],
) -> Vec<u8> {
    let header = omt_common::proto::Header {
        sid: sid.into(),
        r#type: msg_type as i32,
        kv: 1,
        sender_id: 0,
        seq,
        ..Default::default()
    };
    omt_common::proto::encode_frame(&header, body).unwrap()
}

pub(crate) fn observer_hello_frame(
    sid: &str,
    channel_id: &str,
    resume_token: &[u8],
    last_acked_seq: u64,
) -> Vec<u8> {
    use omt_common::proto::v3::{MsgType, ObserverHelloBody};
    use prost::Message;

    let header = omt_common::proto::Header {
        sid: sid.into(),
        r#type: MsgType::TypeObserverHello as i32,
        ..Default::default()
    };
    let body = ObserverHelloBody {
        keep_active_p2p: false,
        resume_active_p2p: false,
        channel_id: channel_id.into(),
        resume_token: resume_token.to_vec(),
        last_acked_seq,
        session_epoch_hint: 0,
    }
    .encode_to_vec();
    omt_common::proto::encode_frame(&header, &body).unwrap()
}

pub(crate) fn observer_ack_frame(
    sid: &str,
    channel_id: &str,
    connection_epoch: u64,
    acked_seq: u64,
) -> Vec<u8> {
    use omt_common::proto::v3::{MsgType, ObserverAckBody};
    use prost::Message;

    let header = omt_common::proto::Header {
        sid: sid.into(),
        r#type: MsgType::TypeObserverAck as i32,
        ..Default::default()
    };
    let body = ObserverAckBody {
        channel_id: channel_id.into(),
        connection_epoch,
        acked_seq,
    }
    .encode_to_vec();
    omt_common::proto::encode_frame(&header, &body).unwrap()
}

pub(crate) fn decode_observer_hello_ack(
    frame: &[u8],
) -> (
    omt_common::proto::Header,
    omt_common::proto::v3::ObserverHelloAckBody,
) {
    use omt_common::proto::v3::ObserverHelloAckBody;
    use prost::Message;

    let (header, body) = omt_common::proto::decode_frame(frame).unwrap();
    let decoded = ObserverHelloAckBody::decode(body).unwrap();
    (header, decoded)
}

pub(crate) async fn mk_store() -> (omts_storage::Store, omts_storage::test_support::TestDb) {
    omts_storage::test_support::test_store().await
}

pub(crate) async fn claim_through_epoch(
    store: &omts_storage::Store,
    device_id: &str,
    expected: i64,
) {
    loop {
        let epoch = store
            .claim_device_connection(device_id, 1, "", "", "")
            .await
            .unwrap();
        assert!(
            epoch <= expected,
            "test setup exceeded expected transport epoch"
        );
        if epoch == expected {
            break;
        }
    }
}

pub(crate) async fn seed_device_and_session(
    store: &omts_storage::Store,
    device_id: &str,
    sid: &str,
    status: &str,
) {
    seed_device_and_session_for_user(store, "u1", device_id, sid, status).await;
}

/// Seed one more session on a device that `seed_device_and_session` (or
/// `..._for_user`) already created — multi-session tests.
pub(crate) async fn seed_session_on_device(
    store: &omts_storage::Store,
    device_id: &str,
    sid: &str,
    status: &str,
) {
    use chrono::Utc;
    use omt_common::models::TerminalSession;
    let now = Utc::now();
    store
        .create_terminal_session(&TerminalSession {
            status: status.into(),
            ..omts_storage::test_support::session(sid, "u1", device_id, now)
        })
        .await
        .unwrap();
}

pub(crate) async fn seed_device_and_session_for_user(
    store: &omts_storage::Store,
    user_id: &str,
    device_id: &str,
    sid: &str,
    status: &str,
) {
    use chrono::Utc;
    use omt_common::models::{Device, TerminalSession};
    let now = Utc::now();
    store
        .create_device(&Device {
            registration_token_hash: format!("rh-{device_id}"),
            device_token_hash: format!("dh-{device_id}"),
            ..omts_storage::test_support::device(device_id, user_id, now)
        })
        .await
        .unwrap();
    store
        .create_terminal_session(&TerminalSession {
            status: status.into(),
            ..omts_storage::test_support::session(sid, user_id, device_id, now)
        })
        .await
        .unwrap();
}

pub(crate) fn forge_relay_frame(
    msg_type: omt_common::proto::v3::MsgType,
    sid: &str,
    body: &[u8],
) -> Vec<u8> {
    let header = omt_common::proto::Header {
        sid: sid.into(),
        r#type: msg_type as i32,
        ..Default::default()
    };
    omt_common::proto::encode_frame(&header, body).unwrap()
}
