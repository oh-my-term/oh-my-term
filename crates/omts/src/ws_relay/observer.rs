//! Observer resume/replay channels: fresh channel creation, resume with
//! buffered-frame replay, and observer ack cursor handling.

use super::*;

impl RelayHub {
    fn fresh_observer_channel(
        &self,
        session_id: &str,
        conn_id: &str,
        requested_last_acked_seq: u64,
    ) -> Option<(omt_common::proto::v3::ObserverHelloAckBody, Vec<Vec<u8>>)> {
        use uuid::Uuid;

        let mut inner = self.inner.write().unwrap();
        inner.prune_expired_observer_channels(session_id);
        let user_id = inner
            .browsers
            .get(session_id)
            .and_then(|session_map| session_map.get(conn_id))
            .map(|entry| entry.user_id.clone())?;
        // A connection re-sending hello replaces its own channel rather than
        // stacking new ones — otherwise one WebSocket could create unlimited
        // entries simply by re-helloing.
        let own_channel_id = inner
            .browsers
            .get(session_id)
            .and_then(|session_map| session_map.get(conn_id))
            .and_then(|entry| entry.channel_id.clone());
        if let Some(own) = &own_channel_id {
            if let Some(channel_map) = inner.observer_channels.get_mut(session_id) {
                channel_map.remove(own);
            }
        }
        // Reject (with an ack, not silence) once the session holds too many
        // channels: the attacker's own connection is the one spamming hellos,
        // so this bounds their footprint without touching anyone else's
        // channels.
        if let Some(channel_map) = inner.observer_channels.get(session_id) {
            if channel_map.len() >= MAX_OBSERVER_CHANNELS_PER_SESSION {
                tracing::warn!(
                    session_id,
                    count = channel_map.len(),
                    "observer channel cap reached; rejecting fresh channel"
                );
                return Some((
                    omt_common::proto::v3::ObserverHelloAckBody {
                        channel_id: String::new(),
                        resume_token: Vec::new(),
                        connection_epoch: 0,
                        result: omt_common::proto::v3::ObserverResumeResult::Rejected as i32,
                        replay_from_seq: 0,
                        replay_to_seq: 0,
                        // #208: the channel itself was rejected; no P2P grant
                        // can attach to it.
                        p2p_decision: "deny".into(),
                        p2p_stun_addr: String::new(),
                        // deny/defer express no relay policy: flags 0 = pre-allowlist default (fallback allowed) — irrelevant here, no channel exists.
                        p2p_policy_flags: 0,
                        relay_probe: true,
                        active_p2p_preserved: false,
                        relay_node_id: u32::from(self.relay_node_id),
                    },
                    Vec::new(),
                ));
            }
        }
        let channel_id = Uuid::new_v4().to_string();
        let resume_token = *Uuid::new_v4().as_bytes();
        let last_acked_seq = inner
            .observer_streams
            .get(session_id)
            .and_then(SessionObserverStream::high_seq)
            .unwrap_or(requested_last_acked_seq);
        inner
            .observer_channels
            .entry(session_id.to_string())
            .or_default()
            .insert(
                channel_id.clone(),
                ObserverChannel {
                    user_id,
                    resume_token: resume_token.to_vec(),
                    connection_epoch: 1,
                    last_acked_seq,
                    conn_id: Some(conn_id.to_string()),
                    expires_at: None,
                },
            );
        if let Some(entry) = inner
            .browsers
            .get_mut(session_id)
            .and_then(|session_map| session_map.get_mut(conn_id))
        {
            entry.channel_id = Some(channel_id.clone());
        }
        Self::refresh_observer_metrics_locked(&inner, session_id);
        Some((
            omt_common::proto::v3::ObserverHelloAckBody {
                channel_id,
                resume_token: resume_token.to_vec(),
                connection_epoch: 1,
                result: omt_common::proto::v3::ObserverResumeResult::Fresh as i32,
                replay_from_seq: 0,
                replay_to_seq: 0,
                // #208 §4 grant protocol: hello-time evaluation stays cheap
                // and synchronous — an explicit "defer" (never silence, never
                // a false grant). The viewer re-queries via TYPE_P2P_GRANT
                // after E2E-ready, where the async store/hub lookups happen.
                p2p_decision: "defer".into(),
                p2p_stun_addr: String::new(),
                // deny/defer express no relay policy: flags 0 = pre-allowlist default (fallback allowed) — irrelevant here, no channel exists.
                p2p_policy_flags: 0,
                relay_probe: true,
                active_p2p_preserved: false,
                relay_node_id: u32::from(self.relay_node_id),
            },
            Vec::new(),
        ))
    }

    pub(super) fn handle_observer_hello(
        &self,
        session_id: &str,
        conn_id: &str,
        frame_bytes: &[u8],
    ) {
        use omt_common::proto::v3::{
            MsgType, ObserverHelloAckBody, ObserverHelloBody, ObserverReplayDoneBody,
            ObserverResumeResult,
        };
        use prost::Message;

        if conn_id.is_empty() {
            return;
        }
        let (_header, body) = match decode_frame(frame_bytes) {
            Ok(parts) => parts,
            Err(_) => return,
        };
        let hello = match ObserverHelloBody::decode(body) {
            Ok(body) => body,
            Err(_) => return,
        };

        let mut revoke = None;
        let outcome = {
            let mut inner = self.inner.write().unwrap();
            inner.prune_expired_observer_channels(session_id);
            if let Some(entry) = inner
                .browsers
                .get_mut(session_id)
                .and_then(|entries| entries.get_mut(conn_id))
            {
                entry.keep_active_p2p = hello.keep_active_p2p;
            }

            let resume_requested = !hello.channel_id.is_empty() && !hello.resume_token.is_empty();
            if !resume_requested {
                None
            } else {
                let user_id = match inner
                    .browsers
                    .get(session_id)
                    .and_then(|session_map| session_map.get(conn_id))
                    .map(|entry| entry.user_id.clone())
                {
                    Some(user_id) => user_id,
                    None => return,
                };

                if let Some(channel_map) = inner.observer_channels.get(session_id) {
                    if let Some(existing) = channel_map.get(&hello.channel_id) {
                        if existing.resume_token != hello.resume_token
                            || existing.user_id != user_id
                        {
                            None
                        } else {
                            let previous_conn_id = existing.conn_id.clone();
                            let next_epoch = existing.connection_epoch.saturating_add(1);
                            let next_last_acked_seq =
                                existing.last_acked_seq.max(hello.last_acked_seq);
                            let resume_token = existing.resume_token.clone();

                            // The replacement can finish its hello before the old
                            // read pump sees EOF. Move the viewer atomically in
                            // either order, or revoke the old binding before the
                            // other pump can lose its ownership information.
                            let previous = previous_conn_id
                                .as_deref()
                                .filter(|previous| *previous != conn_id);
                            if let Some(previous) = previous {
                                if hello.resume_active_p2p {
                                    Self::suspend_p2p_locked(&mut inner, session_id, previous);
                                }
                            }
                            let p2p_preserved = hello.resume_active_p2p
                                && Self::resume_p2p_locked(
                                    &mut inner,
                                    session_id,
                                    conn_id,
                                    &hello.channel_id,
                                );
                            if !p2p_preserved {
                                let superseded = previous.map(str::to_owned).or_else(|| {
                                    inner.p2p.get(session_id)?.suspended.iter()
                                        .find(|(_, viewer)| viewer.channel_id == hello.channel_id)
                                        .map(|(conn_id, _)| conn_id.clone())
                                });
                                if let Some(previous) = superseded {
                                    revoke = Self::take_p2p_revoke_info_locked(
                                        &mut inner, session_id, &previous,
                                    )
                                    .map(|sender_id| {
                                        let tx = Self::prepare_p2p_revoke_locked(
                                            &mut inner, session_id, &previous, sender_id,
                                        );
                                        (previous, sender_id, tx)
                                    });
                                }
                            }

                            let mut replay_frames = Vec::new();
                            let mut replay_from_seq = 0;
                            let mut replay_to_seq = 0;
                            // #208 §5.2: ever-P2P sessions never replay from
                            // the server ring — the ring may be hole-y
                            // (filtered broadcasts) and its watermark lineage
                            // is untrustworthy. Unconditional snapshot-resume.
                            let ring_degraded =
                                inner.p2p.get(session_id).is_some_and(|s| s.ever_p2p);
                            let result = if p2p_preserved {
                                // Continuity was provided by the same direct
                                // viewer. There are no relay frames to replay.
                                ObserverResumeResult::Replay
                            } else if ring_degraded {
                                ObserverResumeResult::SnapshotRequired
                            } else if let Some(stream) = inner.observer_streams.get(session_id) {
                                let expected_next = next_last_acked_seq.saturating_add(1);
                                let high_seq = stream.high_seq().unwrap_or(next_last_acked_seq);
                                if high_seq <= next_last_acked_seq {
                                    ObserverResumeResult::Replay
                                } else if stream.truncated
                                    && stream
                                        .low_seq()
                                        .map(|low_seq| expected_next < low_seq)
                                        .unwrap_or(false)
                                {
                                    ObserverResumeResult::SnapshotRequired
                                } else {
                                    for frame in stream.frames.iter() {
                                        if frame.seq > next_last_acked_seq {
                                            if replay_from_seq == 0 {
                                                replay_from_seq = frame.seq;
                                            }
                                            replay_to_seq = frame.seq;
                                            replay_frames.push(frame.frame.clone());
                                        }
                                    }
                                    ObserverResumeResult::Replay
                                }
                            } else {
                                ObserverResumeResult::Replay
                            };

                            if let Some(previous_conn_id) = previous_conn_id {
                                if previous_conn_id != conn_id {
                                    if let Some(session_map) = inner.browsers.get_mut(session_id) {
                                        session_map.remove(&previous_conn_id);
                                    }
                                }
                            }

                            if let Some(entry) = inner
                                .browsers
                                .get_mut(session_id)
                                .and_then(|session_map| session_map.get_mut(conn_id))
                            {
                                entry.channel_id = Some(hello.channel_id.clone());
                            }
                            if let Some(channel) = inner
                                .observer_channels
                                .get_mut(session_id)
                                .and_then(|channel_map| channel_map.get_mut(&hello.channel_id))
                            {
                                channel.connection_epoch = next_epoch;
                                channel.conn_id = Some(conn_id.to_string());
                                channel.expires_at = None;
                                channel.last_acked_seq = next_last_acked_seq;
                            }
                            Self::refresh_observer_metrics_locked(&inner, session_id);

                            let replay_done_seq = if matches!(result, ObserverResumeResult::Replay)
                            {
                                Some(replay_to_seq.max(next_last_acked_seq))
                            } else {
                                None
                            };
                            Some((
                                ObserverHelloAckBody {
                                    channel_id: hello.channel_id.clone(),
                                    resume_token,
                                    connection_epoch: next_epoch,
                                    result: result as i32,
                                    replay_from_seq,
                                    replay_to_seq,
                                    // #208: same defer semantics as the fresh
                                    // path — the viewer re-queries after its
                                    // E2E reconnect settles.
                                    p2p_decision: "defer".into(),
                                    p2p_stun_addr: String::new(),
                                    // deny/defer express no relay policy: flags 0 = pre-allowlist default (fallback allowed) — irrelevant here, no channel exists.
                                    p2p_policy_flags: 0,
                                    relay_probe: true,
                                    active_p2p_preserved: p2p_preserved,
                                    relay_node_id: u32::from(self.relay_node_id),
                                },
                                replay_frames,
                                replay_done_seq,
                            ))
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        };
        if let Some((previous, sender_id, tx)) = revoke {
            Self::send_p2p_revoke(session_id, &previous, sender_id, tx);
        }

        let Some((ack_body, replay_frames, replay_done_seq)) = outcome.or_else(|| {
            self.fresh_observer_channel(session_id, conn_id, hello.last_acked_seq)
                .map(|(ack, frames)| (ack, frames, None))
        }) else {
            return;
        };
        {
            let inner = self.inner.read().unwrap();
            let device_id = inner
                .session_routes
                .get(session_id)
                .map(|route| route.device_id.clone())
                .unwrap_or_default();
            let result_label = match ack_body.result {
                x if x == ObserverResumeResult::Fresh as i32 => "fresh",
                x if x == ObserverResumeResult::Replay as i32 => "replay",
                x if x == ObserverResumeResult::SnapshotRequired as i32 => "snapshot_required",
                _ => "rejected",
            };
            metrics::observe_resume(result_label);
            tracing::info!(
                session_id = session_id,
                device_id = %device_id,
                channel_id = %ack_body.channel_id,
                connection_epoch = ack_body.connection_epoch,
                result = result_label,
                last_acked_seq = hello.last_acked_seq,
                replay_from_seq = ack_body.replay_from_seq,
                replay_to_seq = ack_body.replay_to_seq,
                "observer resume"
            );
        }

        let ack_frame = match omt_common::proto::encode_frame(
            &omt_common::proto::Header {
                sid: session_id.to_string(),
                r#type: MsgType::TypeObserverHelloAck as i32,
                ..Default::default()
            },
            &ack_body.encode_to_vec(),
        ) {
            Ok(frame) => frame,
            Err(_) => return,
        };
        let _ = self.send_to_browser_conn(session_id, conn_id, ack_frame);
        for frame in replay_frames {
            let _ = self.send_to_browser_conn(session_id, conn_id, frame);
        }
        if let Some(acked_seq) = replay_done_seq {
            let done_body = ObserverReplayDoneBody {
                channel_id: ack_body.channel_id.clone(),
                connection_epoch: ack_body.connection_epoch,
                acked_seq,
            };
            if let Ok(frame) = omt_common::proto::encode_frame(
                &omt_common::proto::Header {
                    sid: session_id.to_string(),
                    r#type: MsgType::TypeObserverReplayDone as i32,
                    ..Default::default()
                },
                &done_body.encode_to_vec(),
            ) {
                let _ = self.send_to_browser_conn(session_id, conn_id, frame);
            }
        }
    }

    pub(super) fn handle_observer_ack(&self, session_id: &str, conn_id: &str, frame_bytes: &[u8]) {
        use omt_common::proto::v3::ObserverAckBody;
        use prost::Message;

        if conn_id.is_empty() {
            return;
        }
        let (_header, body) = match decode_frame(frame_bytes) {
            Ok(parts) => parts,
            Err(_) => return,
        };
        let ack = match ObserverAckBody::decode(body) {
            Ok(body) => body,
            Err(_) => return,
        };
        let mut inner = self.inner.write().unwrap();
        inner.prune_expired_observer_channels(session_id);
        let Some(channel) = inner
            .observer_channels
            .get_mut(session_id)
            .and_then(|channel_map| channel_map.get_mut(&ack.channel_id))
        else {
            return;
        };
        if channel.conn_id.as_deref() != Some(conn_id) {
            return;
        }
        if channel.connection_epoch != ack.connection_epoch {
            return;
        }
        if ack.acked_seq <= channel.last_acked_seq {
            return;
        }
        channel.last_acked_seq = ack.acked_seq;
    }
}

#[cfg(test)]
mod tests {
    use crate::ws_relay::test_support::*;

    #[test]
    fn a_suspended_direct_viewer_is_only_resumed_by_its_current_observer() {
        use omt_common::proto::v3::{MsgType, ObserverHelloBody};
        use omt_common::proto::{Header, encode_frame};
        use prost::Message;

        let hello = |channel_id: String, resume_token: Vec<u8>, resume_active_p2p| {
            let header = Header {
                sid: "sess1".into(),
                r#type: MsgType::TypeObserverHello as i32,
                ..Default::default()
            };
            let body = ObserverHelloBody {
                channel_id,
                resume_token,
                keep_active_p2p: true,
                resume_active_p2p,
                ..Default::default()
            };
            encode_frame(&header, &body.encode_to_vec()).unwrap()
        };

        for transition in [
            "resume",
            "logout",
            "transport_lost_after_hello",
            "stale_auth",
            "expired_grant",
            "relay_only",
        ] {
            let hub = test_hub();
            let mut device = hub.register_client("dev1", "key1", "127.0.0.1", "", "");
            hub.set_client_conn_epoch("dev1", "key1", 1);
            hub.set_session_route("sess1", "dev1", "key1");
            let (old, mut rx) = hub.register_browser_verified("sess1", "user", "user", 1);
            hub.handle_observer_hello("sess1", &old, &hello(String::new(), vec![], false));
            let (_, ack) = decode_observer_hello_ack(&rx.try_recv().unwrap());
            hub.set_p2p_grant("sess1", &old);
            assert!(hub.note_browser_sender_id("sess1", &old, 7));
            hub.note_p2p_state("sess1", 7, true, "", "", 0);
            let old_still_open = transition == "transport_lost_after_hello";
            if !old_still_open {
                hub.unregister_browser_transport_lost("sess1", &old);
                assert!(
                    hub.verified_browser_snapshot()
                        .iter()
                        .any(|item| item.1 == old)
                );
                assert!(device.try_recv().is_err());
            }
            if transition == "expired_grant" {
                hub.inner
                    .write()
                    .unwrap()
                    .p2p
                    .get_mut("sess1")
                    .unwrap()
                    .grants
                    .get_mut(&old)
                    .unwrap()
                    .expires_at = std::time::Instant::now();
                hub.renew_p2p_grants(&[("sess1".into(), old.clone())]);
            }
            if transition == "logout" {
                assert_eq!(hub.disconnect_browsers_for_user_auth_version("user", 1), 1);
                assert!(device.try_recv().is_ok());
            }
            let auth = if transition == "stale_auth" { 2 } else { 1 };
            let (new, mut rx) = hub.register_browser_verified("sess1", "user", "user", auth);
            hub.handle_observer_hello(
                "sess1",
                &new,
                &hello(ack.channel_id, ack.resume_token, transition != "relay_only"),
            );
            let (_, resumed) = decode_observer_hello_ack(&rx.try_recv().unwrap());
            if transition == "resume" || old_still_open {
                assert!(resumed.active_p2p_preserved, "{transition}");
                assert_eq!(hub.browser_bound_sender_id("sess1", &new), Some(7));
                hub.unregister_browser("sess1", &old);
                assert!(device.try_recv().is_err());
            } else {
                assert!(!resumed.active_p2p_preserved, "{transition}");
                assert!(hub.browser_bound_sender_id("sess1", &new).is_none());
                if transition != "logout" {
                    assert!(device.try_recv().is_ok(), "{transition} must revoke immediately");
                }
                assert!(hub.inner.read().unwrap().p2p["sess1"].suspended.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn observer_resume_replays_buffered_frames() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);
        assert_eq!(fresh_ack_body.result, ObserverResumeResult::Fresh as i32);
        assert!(!fresh_ack_body.channel_id.is_empty());
        assert!(!fresh_ack_body.resume_token.is_empty());

        let frame7 = forge_seq_frame(MsgType::TypeOutput, "sess1", 7, b"frame-7");
        let frame8 = forge_seq_frame(MsgType::TypeOutput, "sess1", 8, b"frame-8");
        hub.send_to_browser("sess1", frame7.clone()).unwrap();
        hub.send_to_browser("sess1", frame8.clone()).unwrap();

        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let resume_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(resume_ack_body.result, ObserverResumeResult::Replay as i32);
        assert_eq!(resume_ack_body.replay_from_seq, 7);
        assert_eq!(resume_ack_body.replay_to_seq, 8);

        assert_eq!(rx2.try_recv().unwrap(), frame7);
        assert_eq!(rx2.try_recv().unwrap(), frame8);

        let replay_done = rx2.try_recv().expect("resume should end with replay_done");
        let (done_header, done_body) = omt_common::proto::decode_frame(&replay_done).unwrap();
        assert_eq!(done_header.r#type, MsgType::TypeObserverReplayDone as i32);
        let done =
            <omt_common::proto::v3::ObserverReplayDoneBody as prost::Message>::decode(done_body)
                .unwrap();
        assert_eq!(done.channel_id, fresh_ack_body.channel_id);
        assert_eq!(done.connection_epoch, resume_ack_body.connection_epoch);
        assert_eq!(done.acked_seq, 8);
    }

    /// #208 §5.2: a session that has ever been P2P-active never replays from
    /// the server ring — resume answers SnapshotRequired unconditionally,
    /// with no replay frames and no replay_done.
    #[tokio::test]
    async fn ever_p2p_session_resume_answers_snapshot_required() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        let frame7 = forge_seq_frame(MsgType::TypeOutput, "sess1", 7, b"frame-7");
        hub.send_to_browser("sess1", frame7.clone()).unwrap();

        // The session goes P2P-active (omtc-reported STATE) — ring degrades
        // permanently, even after the viewer falls back. The active
        // assertion lands while the conn is still bound (an active STATE
        // for a viewer with no bound conn is refused — see note_p2p_state).
        hub.note_browser_sender_id("sess1", &conn1, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        hub.note_p2p_state("sess1", 7, false, "", "", 0);
        assert!(hub.p2p_ring_degraded("sess1"));

        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let resume_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(
            resume_ack_body.result,
            ObserverResumeResult::SnapshotRequired as i32
        );
        assert_eq!(resume_ack_body.replay_from_seq, 0);
        assert_eq!(resume_ack_body.replay_to_seq, 0);
        assert!(
            rx2.try_recv().is_err(),
            "degraded ring must deliver no replay frames"
        );
    }

    #[tokio::test]
    async fn observer_resume_replays_two_hundred_small_frames() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        let mut expected = Vec::new();
        for seq in 1..=200 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess1", seq, b"x");
            hub.send_to_browser("sess1", frame.clone()).unwrap();
            expected.push(frame);
        }

        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let resume_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(resume_ack_body.result, ObserverResumeResult::Replay as i32);
        assert_eq!(resume_ack_body.replay_from_seq, 1);
        assert_eq!(resume_ack_body.replay_to_seq, 200);

        for frame in expected {
            assert_eq!(rx2.try_recv().unwrap(), frame);
        }

        let replay_done = rx2.try_recv().expect("resume should end with replay_done");
        let (done_header, done_body) = omt_common::proto::decode_frame(&replay_done).unwrap();
        assert_eq!(done_header.r#type, MsgType::TypeObserverReplayDone as i32);
        let done =
            <omt_common::proto::v3::ObserverReplayDoneBody as prost::Message>::decode(done_body)
                .unwrap();
        assert_eq!(done.channel_id, fresh_ack_body.channel_id);
        assert_eq!(done.connection_epoch, resume_ack_body.connection_epoch);
        assert_eq!(done.acked_seq, 200);
    }

    #[tokio::test]
    async fn observer_resume_honors_frame_cap_boundary() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        for seq in 1..=256 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess1", seq, b"x");
            hub.send_to_browser("sess1", frame).unwrap();
        }

        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let replay_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, replay_ack_body) = decode_observer_hello_ack(&replay_ack);
        assert_eq!(replay_ack_body.result, ObserverResumeResult::Replay as i32);
        assert_eq!(replay_ack_body.replay_from_seq, 1);
        assert_eq!(replay_ack_body.replay_to_seq, 256);

        for seq in 1..=256 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess1", seq, b"x");
            assert_eq!(rx2.try_recv().unwrap(), frame);
        }
        let replay_done = rx2.try_recv().expect("resume should end with replay_done");
        let (done_header, done_body) = omt_common::proto::decode_frame(&replay_done).unwrap();
        assert_eq!(done_header.r#type, MsgType::TypeObserverReplayDone as i32);
        let done =
            <omt_common::proto::v3::ObserverReplayDoneBody as prost::Message>::decode(done_body)
                .unwrap();
        assert_eq!(done.acked_seq, 256);

        let (conn3, mut rx3) = hub.register_browser_as_user("sess2", "u1");
        let fresh2 = observer_hello_frame("sess2", "", &[], 0);
        hub.handle_browser_message_for_conn("sess2", &conn3, &fresh2, &store)
            .await;
        let fresh_ack2 = rx3
            .try_recv()
            .expect("second fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body2) = decode_observer_hello_ack(&fresh_ack2);

        for seq in 1..=257 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess2", seq, b"x");
            hub.send_to_browser("sess2", frame).unwrap();
        }

        hub.unregister_browser("sess2", &conn3);

        let (conn4, mut rx4) = hub.register_browser_as_user("sess2", "u1");
        let resume2 = observer_hello_frame(
            "sess2",
            &fresh_ack_body2.channel_id,
            &fresh_ack_body2.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess2", &conn4, &resume2, &store)
            .await;

        let snapshot_ack = rx4.try_recv().expect("resume should receive hello ack");
        let (_hdr, snapshot_ack_body) = decode_observer_hello_ack(&snapshot_ack);
        assert_eq!(
            snapshot_ack_body.result,
            ObserverResumeResult::SnapshotRequired as i32
        );
        assert_eq!(snapshot_ack_body.replay_from_seq, 0);
        assert_eq!(snapshot_ack_body.replay_to_seq, 0);
        assert!(
            rx4.try_recv().is_err(),
            "snapshot_required must not replay partial buffered frames at the frame cap boundary"
        );
    }

    #[tokio::test]
    async fn observer_resume_requests_snapshot_after_buffer_eviction() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        for seq in 1..=512 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess1", seq, b"x");
            hub.send_to_browser("sess1", frame).unwrap();
        }

        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let resume_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(
            resume_ack_body.result,
            ObserverResumeResult::SnapshotRequired as i32
        );
        assert_eq!(resume_ack_body.replay_from_seq, 0);
        assert_eq!(resume_ack_body.replay_to_seq, 0);
        assert!(
            rx2.try_recv().is_err(),
            "snapshot_required must not replay partial buffered frames"
        );
    }

    #[tokio::test]
    async fn observer_ack_from_stale_epoch_does_not_advance_resume_cursor() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        let ack7 = observer_ack_frame("sess1", &fresh_ack_body.channel_id, 1, 7);
        hub.handle_browser_message_for_conn("sess1", &conn1, &ack7, &store)
            .await;
        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            7,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;
        let resume_ack = rx2.try_recv().expect("resume should receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(resume_ack_body.result, ObserverResumeResult::Replay as i32);
        while rx2.try_recv().is_ok() {}

        let frame8 = forge_seq_frame(MsgType::TypeOutput, "sess1", 8, b"frame-8");
        let frame9 = forge_seq_frame(MsgType::TypeOutput, "sess1", 9, b"frame-9");
        hub.send_to_browser("sess1", frame8.clone()).unwrap();
        hub.send_to_browser("sess1", frame9.clone()).unwrap();

        let stale_ack = observer_ack_frame("sess1", &fresh_ack_body.channel_id, 1, 9);
        hub.handle_browser_message_for_conn("sess1", &conn2, &stale_ack, &store)
            .await;
        hub.unregister_browser("sess1", &conn2);

        let (conn3, mut rx3) = hub.register_browser_as_user("sess1", "u1");
        let resume2 = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            7,
        );
        hub.handle_browser_message_for_conn("sess1", &conn3, &resume2, &store)
            .await;
        let resume2_ack = rx3
            .try_recv()
            .expect("second resume should receive hello ack");
        let (_hdr, resume2_ack_body) = decode_observer_hello_ack(&resume2_ack);
        assert_eq!(resume2_ack_body.result, ObserverResumeResult::Replay as i32);
        assert_eq!(resume2_ack_body.replay_from_seq, 8);
        assert_eq!(resume2_ack_body.replay_to_seq, 9);
        assert_eq!(rx3.try_recv().unwrap(), frame8);
        assert_eq!(rx3.try_recv().unwrap(), frame9);
    }

    #[tokio::test]
    async fn observer_resume_with_wrong_token_falls_back_to_fresh_channel() {
        use omt_common::proto::v3::ObserverResumeResult;

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);
        hub.unregister_browser("sess1", &conn1);

        let (conn2, mut rx2) = hub.register_browser_as_user("sess1", "u1");
        let resume = observer_hello_frame(
            "sess1",
            &fresh_ack_body.channel_id,
            b"wrong-token",
            fresh_ack_body.replay_to_seq,
        );
        hub.handle_browser_message_for_conn("sess1", &conn2, &resume, &store)
            .await;

        let resume_ack = rx2
            .try_recv()
            .expect("bad token should still receive hello ack");
        let (_hdr, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(resume_ack_body.result, ObserverResumeResult::Fresh as i32);
        assert_ne!(resume_ack_body.channel_id, fresh_ack_body.channel_id);
        assert_ne!(resume_ack_body.resume_token, fresh_ack_body.resume_token);
    }

    #[tokio::test]
    async fn observer_resume_logs_result_details() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn, mut rx) = hub.register_browser_as_user("sess-log", "u1");
        let fresh = observer_hello_frame("sess-log", "", &[], 0);
        let (_, logs) = crate::test_tracing::capture_infos_async(|_buf| async {
            hub.handle_browser_message_for_conn("sess-log", &conn, &fresh, &store)
                .await;
        })
        .await;
        let _fresh_ack = rx
            .try_recv()
            .expect("fresh attach should receive hello ack");
        assert!(
            logs.iter().any(|line| {
                line.contains("observer resume")
                    && line.contains("result=fresh")
                    && line.contains("session_id=sess-log")
            }),
            "observer resume path must log session/result details: {logs:#?}"
        );
    }

    #[tokio::test]
    async fn unregister_browser_logs_channel_recovery_details() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn, mut rx) = hub.register_browser_as_user("sess-log", "u1");
        let fresh = observer_hello_frame("sess-log", "", &[], 0);
        hub.handle_browser_message_for_conn("sess-log", &conn, &fresh, &store)
            .await;
        let fresh_ack = rx
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        let (_, logs) = crate::test_tracing::capture_infos(|_buf| {
            hub.unregister_browser("sess-log", &conn);
        });
        assert!(
            logs.iter().any(|line| {
                line.contains("browser disconnected")
                    && line.contains("session_id=sess-log")
                    && line.contains("recovery_window_started=true")
                    && line.contains(&format!("channel_id={}", fresh_ack_body.channel_id))
            }),
            "browser disconnect path must log recovery details: {logs:#?}"
        );
    }

    /// Issue #182: a single authenticated WebSocket could create unlimited
    /// observer channels by re-sending hellos with fresh channel ids (each
    /// never expires on its own) — verified live at 300 channels in seconds.
    /// Re-helloing must replace the connection's own channel, and the session
    /// cap must return an explicit REJECTED ack, not silence.
    #[tokio::test]
    async fn observer_channel_count_is_capped_and_rehello_replaces() {
        use omt_common::proto::v3::{MsgType, ObserverResumeResult};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        // Spamming hellos on ONE connection: each hello replaces the conn's
        // own previous channel, so the map never grows past 1.
        for _ in 0..100 {
            let frame = observer_hello_frame("sess1", "", &[], 0);
            hub.handle_browser_message_for_conn("sess1", &conn1, &frame, &store)
                .await;
            let _ = rx1.try_recv();
        }
        {
            let inner = hub.inner.read().unwrap();
            let count = inner
                .observer_channels
                .get("sess1")
                .map(|m| m.len())
                .unwrap_or(0);
            assert_eq!(count, 1, "re-hello must replace, not stack");
        }

        // Distinct connections each hold one channel until the cap rejects.
        let mut last_result = ObserverResumeResult::Fresh as i32;
        for _ in 0..(crate::ws_relay::MAX_OBSERVER_CHANNELS_PER_SESSION + 4) {
            let (conn, mut rx) = hub.register_browser_as_user("sess1", "u1");
            let frame = observer_hello_frame("sess1", "", &[], 0);
            hub.handle_browser_message_for_conn("sess1", &conn, &frame, &store)
                .await;
            if let Ok(ack) = rx.try_recv() {
                let (_hdr, body) = decode_observer_hello_ack(&ack);
                last_result = body.result;
            }
        }
        assert_eq!(
            last_result,
            ObserverResumeResult::Rejected as i32,
            "past the cap the ack must be REJECTED"
        );
        {
            let inner = hub.inner.read().unwrap();
            let count = inner
                .observer_channels
                .get("sess1")
                .map(|m| m.len())
                .unwrap_or(0);
            assert!(
                count <= crate::ws_relay::MAX_OBSERVER_CHANNELS_PER_SESSION,
                "session channel count {count} exceeds the cap"
            );
        }
        let _ = MsgType::TypeOutput as i32;
    }

    #[tokio::test]
    async fn browser_buffer_overflow_detaches_channel_into_recovery_window() {
        use omt_common::proto::v3::MsgType;

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        for seq in 1..=4097 {
            let frame = forge_seq_frame(MsgType::TypeOutput, "sess1", seq, b"x");
            hub.send_to_browser("sess1", frame).unwrap();
        }

        let inner = hub.inner.read().unwrap();
        let channel = inner
            .observer_channels
            .get("sess1")
            .and_then(|channels| channels.get(&fresh_ack_body.channel_id))
            .expect("observer channel should remain for recovery");
        assert!(
            channel.conn_id.is_none(),
            "overflowed browser must detach from the logical channel"
        );
        assert!(
            channel.expires_at.is_some(),
            "overflowed browser must start the recovery window"
        );
    }

    #[tokio::test]
    async fn disconnect_browsers_for_user_detaches_observer_channels() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        assert_eq!(hub.disconnect_browsers_for_user("u1"), 1);

        let inner = hub.inner.read().unwrap();
        let channel = inner
            .observer_channels
            .get("sess1")
            .and_then(|channels| channels.get(&fresh_ack_body.channel_id))
            .expect("observer channel should remain for recovery");
        assert!(
            channel.conn_id.is_none(),
            "disconnect_browsers_for_user must detach the logical channel"
        );
        assert!(
            channel.expires_at.is_some(),
            "disconnect_browsers_for_user must start the recovery window"
        );
    }

    #[tokio::test]
    async fn device_reconnected_overflow_detaches_observer_channels() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let (conn1, mut rx1) = hub.register_browser_as_user("sess1", "u1");
        hub.set_session_route("sess1", "dev1", "key1");

        let fresh = observer_hello_frame("sess1", "", &[], 0);
        hub.handle_browser_message_for_conn("sess1", &conn1, &fresh, &store)
            .await;
        let fresh_ack = rx1
            .try_recv()
            .expect("fresh attach should receive hello ack");
        let (_hdr, fresh_ack_body) = decode_observer_hello_ack(&fresh_ack);

        for _ in 0..4096 {
            hub.send_to_browser_conn("sess1", &conn1, vec![1]).unwrap();
        }
        hub.notify_browsers_device_reconnected("dev1", false);

        let inner = hub.inner.read().unwrap();
        let channel = inner
            .observer_channels
            .get("sess1")
            .and_then(|channels| channels.get(&fresh_ack_body.channel_id))
            .expect("observer channel should remain for recovery");
        assert!(
            channel.conn_id.is_none(),
            "device_reconnected overflow must detach the logical channel"
        );
        assert!(
            channel.expires_at.is_some(),
            "device_reconnected overflow must start the recovery window"
        );
    }
}
