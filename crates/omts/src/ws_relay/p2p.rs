//! Hub-side P2P data plane state (#208): per-viewer path state (omtc is the
//! reporting authority), grant memos, SIGNAL attempt routing, and the two
//! relay-behavior gates from the design record (§5.2/§5.3):
//!
//! - **Broadcast filter**: `send_to_browser` skips kv>0 frames for
//!   P2P-active conns — those conns receive the stream directly from omtc's
//!   fan-out, and relaying duplicates would burn the exact server bandwidth
//!   this feature exists to save (duplicates are watermark-safe, just wasted).
//! - **Ring degradation**: once a session has EVER had a P2P-active viewer,
//!   the server-side observer ring is permanently degraded to
//!   snapshot-resume for the rest of the session. This closes, in one stroke:
//!   heartbeats creating a fake-advancing hole-y stream, the
//!   `high <= last_acked` empty-REPLAY branch surviving a fallback, and
//!   re-auth watermark resets replaying stale ring content (content
//!   rollback).
//!
//! SIGNAL routing notes: the SIGNAL body is E2E-encrypted, so the attempt id
//! rides the plaintext `header.req_id` (its native purpose — request
//! correlation). omts records attempt → originating conn when relaying
//! browser→omtc and routes omtc's replies back to that conn only; a
//! broadcast reply would push an omtc-seq'd frame through WS to a
//! P2P-active viewer and murder its watermark (design record §4).

use super::*;
use omt_common::proto::MsgType;
use std::time::{Duration, Instant};

/// Attempt map bound per session (#182 hygiene): one negotiation is a handful
/// of SIGNAL exchanges; anything beyond this is a misbehaving viewer.
const MAX_P2P_ATTEMPTS_PER_SESSION: usize = 32;
/// Attempt routing entries expire — a reply arriving later than this is for a
/// dead negotiation and gets dropped.
const P2P_ATTEMPT_TTL: Duration = Duration::from_secs(30);
/// STATE entries older than this without a re-assert are treated as stale by
/// the reconciliation sweep (omtc re-asserts every 30s while active).
pub(crate) const P2P_STATE_STALE_AFTER: Duration = Duration::from_secs(90);
/// Grant leases expire this long after the last proof that the viewer's
/// browser conn is still registered AND its credentials are still current
/// (node_tick recheck every 5 s, or a lease_check round-trip). A revoked
/// viewer's conn disappears → no renewal → the lease lapses and the SIGNAL
/// gate closes (design record §5.6).
pub(crate) const P2P_GRANT_TTL: Duration = Duration::from_secs(120);
/// Revocation frames are fire-and-forget over the device WS; if that send
/// fails — or omtc never confirmed the teardown — the sweep re-fires the
/// revoke until omtc answers STATE(fallback) for the viewer. Re-fires start
/// at [`P2P_REVOKE_RETRY`] and double up to [`P2P_REVOKE_RETRY_MAX`]; a
/// pending entry older than [`P2P_REVOKE_GIVE_UP`] is dropped (gitea#16 —
/// a device WS that never returns must not pin the entry, and its per-tick
/// log line, forever).
const P2P_REVOKE_RETRY: Duration = Duration::from_secs(5);
const P2P_REVOKE_RETRY_MAX: Duration = Duration::from_secs(60);
const P2P_REVOKE_GIVE_UP: Duration = Duration::from_secs(600);

/// Delay before the next re-fire after `attempts` sends: 5s doubling to the
/// 60s cap (5, 10, 20, 40, 60, 60, …).
fn revoke_retry_delay(attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(4);
    P2P_REVOKE_RETRY
        .saturating_mul(1u32 << shift)
        .min(P2P_REVOKE_RETRY_MAX)
}

#[derive(Debug, Clone)]
pub(crate) struct P2pViewerState {
    pub(crate) active: bool,
    pub(crate) last_update: Instant,
}

/// Per-conn grant lease (§5.6): the direct-channel negotiation permission is
/// a LIVING record, not a sticky boolean — it must be renewed by evidence
/// that the viewer is still legitimately connected, and it dies when that
/// evidence stops.
#[derive(Debug, Clone)]
pub(crate) struct P2pGrantLease {
    pub(crate) expires_at: Instant,
}

/// An unconfirmed revocation: when it was first sent and last (re)sent, how
/// many times it went out (drives the re-fire backoff), and to which omtc
/// transport epoch — key AND conn_epoch, because a same-pid reconnect
/// replaces the map entry under the SAME key (r3 #9 fix round).
#[derive(Debug, Clone)]
pub(crate) struct P2pPendingRevoke {
    pub(crate) first_sent: Instant,
    pub(crate) last_sent: Instant,
    pub(crate) attempts: u32,
    pub(crate) target_key: String,
    pub(crate) target_epoch: i64,
}

/// Reply route for one SIGNAL attempt id (r3 #14): the originating conn,
/// when it was last seen, and whether the negotiation has already been
/// counted (set only after a successful forward).
#[derive(Debug, Clone)]
pub(crate) struct P2pAttemptRoute {
    pub(crate) conn_id: String,
    pub(crate) seen_at: Instant,
    pub(crate) counted: bool,
}

/// Outcome of registering a SIGNAL attempt id (r3 #14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum P2pAttemptRecord {
    /// First sighting by this conn: the route is armed.
    Fresh,
    /// Known attempt re-sent by its owner (a retry): route refreshed.
    Duplicate,
    /// The attempt id belongs to a DIFFERENT conn — the caller must
    /// drop the frame rather than let it steal (or split) the reply
    /// routing.
    Conflict,
}

/// Class B header-only TYPE_P2P_GRANT frame. `status` is
/// `grant` / `deny:<reason>` / `defer`; `stun_addr` rides `header.name`
/// (its documented "present only on relevant types" slot). Pure encoding —
/// the browser dispatch (`browser_message::handle_p2p_grant_query`) sends it,
/// keeping this module free of the browser-transport dependency.
fn p2p_grant_frame(
    session_id: &str,
    status: &str,
    stun_addr: &str,
    policy_flags: u32,
) -> Option<Vec<u8>> {
    let header = omt_common::proto::Header {
        sid: session_id.to_string(),
        r#type: MsgType::TypeP2pGrant as i32,
        status: status.to_string(),
        name: stun_addr.to_string(),
        policy_flags,
        ..Default::default()
    };
    let frame = omt_common::proto::encode_frame(&header, &[]).unwrap_or_default();
    (!frame.is_empty()).then_some(frame)
}

#[derive(Debug, Default)]
pub(crate) struct P2pSessionState {
    /// viewer sender_id → path state (omtc-reported).
    pub(crate) viewers: HashMap<u32, P2pViewerState>,
    /// Sticky: set on the first active STATE, never cleared (ring degrade).
    pub(crate) ever_p2p: bool,
    /// Per-conn grant leases, keyed by the conn id that was granted. SIGNAL
    /// forwarding requires an unexpired lease for the forwarding conn.
    pub(crate) grants: HashMap<String, P2pGrantLease>,
    /// sender_id → in-flight revocation. Revocation frames are
    /// fire-and-forget; entries stay until omtc confirms the teardown
    /// (STATE(fallback) for that viewer), the retry budget is exhausted
    /// (gitea#16), or the session clears. The target client_key records the
    /// owning omtc transport epoch the revoke was sent to (r3 #9): a
    /// fallback confirmation from a different, still-living epoch is stale
    /// and must not settle the entry.
    pub(crate) pending_revokes: HashMap<u32, P2pPendingRevoke>,
    pub(super) suspended: HashMap<String, SuspendedViewer>,
    /// SIGNAL attempt id (header.req_id) → reply route.
    attempts: HashMap<String, P2pAttemptRoute>,
}

const P2P_RESUME_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SuspendedViewer {
    pub(super) channel_id: String,
    sender_id: u32,
    pub(super) user_id: String,
    pub(super) auth: BrowserAuthExpectation,
    transport: (String, String, i64),
    expires_at: Instant,
}

impl RelayHub {
    fn p2p_transport(inner: &HubInner, session_id: &str) -> Option<(String, String, i64)> {
        let route = inner.session_routes.get(session_id)?;
        let conn = inner
            .clients
            .get(&route.device_id)?
            .get(&route.client_key)?;
        Some((
            route.device_id.clone(),
            route.client_key.clone(),
            conn.conn_epoch,
        ))
    }

    pub(super) fn suspend_p2p_locked(
        inner: &mut HubInner,
        session_id: &str,
        conn_id: &str,
    ) -> bool {
        let Some(entry) = inner.browsers.get(session_id).and_then(|m| m.get(conn_id)) else {
            return false;
        };
        if !entry.keep_active_p2p || entry.sender_id == 0 {
            return false;
        }
        let (Some(channel_id), Some(auth), Some(transport)) = (
            entry.channel_id.as_ref(),
            entry.expected_auth.as_ref(),
            Self::p2p_transport(inner, session_id),
        ) else {
            return false;
        };
        if inner
            .observer_channels
            .get(session_id)
            .and_then(|m| m.get(channel_id))
            .is_none_or(|c| c.conn_id.as_deref() != Some(conn_id))
        {
            return false;
        }
        let Some(state) = inner.p2p.get_mut(session_id) else {
            return false;
        };
        if !state
            .viewers
            .get(&entry.sender_id)
            .is_some_and(|viewer| viewer.active)
            || state.pending_revokes.contains_key(&entry.sender_id)
            || state
                .grants
                .get(conn_id)
                .is_none_or(|grant| grant.expires_at <= Instant::now())
        {
            return false;
        }
        state
            .attempts
            .retain(|_, attempt| attempt.conn_id != conn_id);
        state.suspended.insert(
            conn_id.to_string(),
            SuspendedViewer {
                channel_id: channel_id.clone(),
                sender_id: entry.sender_id,
                user_id: entry.user_id.clone(),
                auth: auth.clone(),
                transport,
                expires_at: Instant::now() + P2P_RESUME_GRACE,
            },
        );
        true
    }

    // Called only after the observer token and owner have been verified.
    pub(super) fn resume_p2p_locked(
        inner: &mut HubInner,
        session_id: &str,
        conn_id: &str,
        channel_id: &str,
    ) -> bool {
        let transport = Self::p2p_transport(inner, session_id);
        let Some(state) = inner.p2p.get_mut(session_id) else {
            return false;
        };
        let Some((old_conn, suspended)) = state
            .suspended
            .iter()
            .find(|(_, viewer)| viewer.channel_id == channel_id)
        else {
            return false;
        };
        let Some(entry) = inner
            .browsers
            .get_mut(session_id)
            .and_then(|m| m.get_mut(conn_id))
        else {
            return false;
        };
        let now = Instant::now();
        if !entry.keep_active_p2p
            || entry.sender_id != 0
            || entry.user_id != suspended.user_id
            || entry.expected_auth.as_ref() != Some(&suspended.auth)
            || transport.as_ref() != Some(&suspended.transport)
            || now >= suspended.expires_at
            || state.pending_revokes.contains_key(&suspended.sender_id)
            || !state
                .viewers
                .get(&suspended.sender_id)
                .is_some_and(|viewer| viewer.active)
            || state
                .grants
                .get(old_conn)
                .is_none_or(|grant| grant.expires_at <= now)
        {
            return false;
        }
        entry.sender_id = suspended.sender_id;
        let old_conn = old_conn.clone();
        state.suspended.remove(&old_conn);
        if let Some(grant) = state.grants.remove(&old_conn) {
            state.grants.insert(conn_id.to_string(), grant);
        }
        true
    }

    pub(super) fn schedule_p2p_resume_expiry(&self, session_id: &str, conn_id: &str) {
        let Some(hub) = self.self_weak.get().cloned() else {
            return;
        };
        let (session_id, conn_id) = (session_id.to_string(), conn_id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(P2P_RESUME_GRACE).await;
            if let Some(hub) = hub.upgrade() {
                hub.expire_p2p_resume(&session_id, &conn_id);
            }
        });
    }

    fn expire_p2p_resume(&self, session_id: &str, conn_id: &str) {
        self.revoke_p2p_suspension_if(session_id, conn_id, |_, viewer| {
            viewer.expires_at <= Instant::now()
        });
    }

    fn revoke_p2p_suspension_if(
        &self,
        session_id: &str,
        conn_id: &str,
        should_revoke: impl FnOnce(&HubInner, &SuspendedViewer) -> bool,
    ) {
        let revoked = {
            let mut inner = self.inner.write().unwrap();
            let Some(viewer) = inner
                .p2p
                .get(session_id)
                .and_then(|state| state.suspended.get(conn_id))
            else {
                return;
            };
            if !should_revoke(&inner, viewer) {
                return;
            }
            let sender_id = viewer.sender_id;
            inner
                .p2p
                .get_mut(session_id)
                .unwrap()
                .suspended
                .remove(conn_id);
            let tx = Self::prepare_p2p_revoke_locked(&mut inner, session_id, conn_id, sender_id);
            (sender_id, tx)
        };
        Self::send_p2p_revoke(session_id, conn_id, revoked.0, revoked.1);
    }

    // ── STATE (omtc → omts) ─────────────────────────────────

    /// Record an omtc-authored per-viewer path state. Caller has already
    /// verified the frame came from the session's owning device;
    /// `confirming_key`/`confirming_epoch` identify the omtc transport
    /// epoch the frame arrived on (r3 #9, fix round: the key alone is not
    /// an epoch — a same-pid reconnect reuses it): only the addressed
    /// epoch — or the current epoch after the addressed one died — may
    /// settle a pending revocation. An "active" assertion is refused
    /// outright while a revoke is pending (no filter revival, no opened
    /// count), and refused whenever no live conn is bound to the viewer
    /// (a late assertion from a stale epoch after the viewer's conn died).
    pub(crate) fn note_p2p_state(
        &self,
        session_id: &str,
        viewer_sender_id: u32,
        active: bool,
        confirming_device: &str,
        confirming_key: &str,
        confirming_epoch: i64,
    ) {
        if viewer_sender_id == 0 {
            return;
        }
        let mut inner = self.inner.write().unwrap();
        // The live-conn binding read must precede the p2p entry borrow
        // (disjoint fields, but the entry() mutable borrow is sticky).
        let conn_bound = inner
            .browsers
            .get(session_id)
            .is_some_and(|m| m.values().any(|e| e.sender_id == viewer_sender_id));
        // Batch 3b (§5.6 closure 4): an ACTIVE assertion from a superseded
        // transport is refused — the epoch now bound for its (device, key)
        // owns the state machine. Unknown keys/entries (tests, unregistered
        // routes) are not judged; the ownership and conn_bound gates stay
        // the authority there. Fallbacks are never refused on this ground:
        // a teardown report is true for the viewer whatever transport
        // delivered it.
        // The confirming transport must still be REGISTERED as the authoring
        // (device, key), with the same epoch, AND must still own the session
        // route. An entry that disappeared (device transport removed), an
        // epoch that moved (same key re-registered), a route re-bound to
        // another transport, or NO route at all (removal deletes it; a
        // route-less active could never be attributed or demoted later) is
        // just as superseded as an epoch mismatch. Treating any of those as
        // "not superseded" let a late active re-arm the relay filter after
        // the demote or after the device leg was replaced. The authoring
        // device matters: two devices can share a PID-like key, so a
        // matching (key, epoch) on SOME OTHER device proves nothing. An
        // empty confirming device (tests / unregistered callers) stays
        // unjudged; production always passes one.
        let transport_superseded = if confirming_device.is_empty() {
            false
        } else {
            let registered = inner
                .clients
                .get(confirming_device)
                .and_then(|m| m.get(confirming_key))
                .is_some_and(|e| e.conn_epoch == confirming_epoch);
            let route_owned = inner.session_routes.get(session_id).is_some_and(|route| {
                route.device_id == confirming_device && route.client_key == confirming_key
            });
            !(registered && route_owned)
        };
        let state = inner.p2p.entry(session_id.to_string()).or_default();
        if active {
            let refusal = if state.pending_revokes.contains_key(&viewer_sender_id) {
                Some("revoke_pending")
            } else if !conn_bound {
                Some("no_bound_conn")
            } else if transport_superseded {
                Some("superseded_transport")
            } else {
                None
            };
            if let Some(reason) = refusal {
                tracing::info!(
                    session_id,
                    sender_id = viewer_sender_id,
                    reason,
                    conn_bound,
                    "p2p state active refused"
                );
                crate::metrics::inc_p2p_ingress_rejected("state", reason);
                return;
            }
            state.ever_p2p = true;
        }
        let pending_target = state
            .pending_revokes
            .get(&viewer_sender_id)
            .map(|p| (p.target_key.clone(), p.target_epoch));
        let changed = match state.viewers.get_mut(&viewer_sender_id) {
            Some(v) => {
                let c = v.active != active;
                if c {
                    if active {
                        metrics::inc_p2p_channel_opened();
                    } else {
                        metrics::inc_p2p_fallback("omtc_fallback");
                    }
                }
                v.active = active;
                v.last_update = Instant::now();
                c
            }
            None => {
                if active {
                    metrics::inc_p2p_channel_opened();
                }
                state.viewers.insert(
                    viewer_sender_id,
                    P2pViewerState {
                        active,
                        last_update: Instant::now(),
                    },
                );
                true
            }
        };
        if !active {
            // omtc confirmed the teardown: the revoke (if any) is settled —
            // but only by the epoch it was addressed to (key AND
            // conn_epoch), or by the current epoch once the addressed one
            // is gone (a still-living foreign epoch echoing an old fallback
            // must not clear the entry).
            let settled = match pending_target {
                Some((t_key, t_epoch)) => {
                    (t_key == confirming_key && t_epoch == confirming_epoch)
                        || !Self::client_epoch_alive(&inner, session_id, &t_key, t_epoch)
                }
                None => false,
            };
            if settled {
                if let Some(state) = inner.p2p.get_mut(session_id) {
                    state.pending_revokes.remove(&viewer_sender_id);
                }
            }
        }
        if changed {
            Self::refresh_p2p_metrics_locked(&inner);
        }
    }

    /// Is this omtc transport epoch still connected for the session's
    /// owning device? (r3 #9 — decides whether a fallback from another
    /// epoch may settle a pending revocation. The epoch is key AND
    /// conn_epoch: a same-pid reconnect replaces the entry under the same
    /// key, so the key alone would let the old transport's echo confirm.)
    fn client_epoch_alive(
        inner: &HubInner,
        session_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        let Some(route) = inner.session_routes.get(session_id) else {
            return false;
        };
        inner
            .clients
            .get(&route.device_id)
            .and_then(|m| m.get(client_key))
            .is_some_and(|e| e.conn_epoch == conn_epoch)
    }

    /// Design record §5.2: sessions that have ever been P2P never use the
    /// server-side replay ring again.
    pub(crate) fn p2p_ring_degraded(&self, session_id: &str) -> bool {
        let inner = self.inner.read().unwrap();
        inner.p2p.get(session_id).is_some_and(|s| s.ever_p2p)
    }

    /// Is this observer conn's viewer currently P2P-active? (Broadcast
    /// filter predicate; production callers inline this under a single lock
    /// — see `p2p_signal_eligible` — so it now serves the tests.)
    #[cfg(test)]
    pub(crate) fn p2p_conn_active(&self, session_id: &str, conn_id: &str) -> bool {
        let inner = self.inner.read().unwrap();
        let Some(state) = inner.p2p.get(session_id) else {
            return false;
        };
        let Some(session_map) = inner.browsers.get(session_id) else {
            return false;
        };
        let Some(entry) = session_map.get(conn_id) else {
            return false;
        };
        entry.sender_id != 0
            && state
                .viewers
                .get(&entry.sender_id)
                .is_some_and(|v| v.active)
    }

    /// Learn a conn's viewer sender_id from its own frame headers (#208).
    /// Review hardening: caller gates on kv>0 (encrypted frames only) — a
    /// plaintext Class B frame must never seed this table. First-claimer
    /// wins: omtc assigns viewer sender_ids uniquely per AUTH, so a second
    /// conn claiming an already-claimed id is a forgery (the cross-viewer
    /// revoke attack surface), and a conn trying to SWITCH its own claimed
    /// id mid-conn is just as forged. Returns false when the claim was
    /// refused — the caller must then not act on this frame's sender
    /// identity at all (r3 #1: the refused claim used to be log-only, and
    /// the SIGNAL/lease flow still ran with the forged id).
    pub(crate) fn note_browser_sender_id(
        &self,
        session_id: &str,
        conn_id: &str,
        sender_id: u32,
    ) -> bool {
        if sender_id == 0 {
            return false;
        }
        let mut inner = self.inner.write().unwrap();
        if inner.p2p.get(session_id).is_some_and(|state| {
            state.pending_revokes.contains_key(&sender_id)
                || state
                    .suspended
                    .values()
                    .any(|viewer| viewer.sender_id == sender_id)
        }) {
            return false;
        }
        let Some(session_map) = inner.browsers.get_mut(session_id) else {
            return false;
        };
        if let Some((other_conn, _)) = session_map
            .iter()
            .find(|(c, e)| **c != conn_id && e.sender_id == sender_id)
        {
            tracing::warn!(
                session_id,
                conn_id,
                other_conn = %other_conn,
                sender_id,
                "p2p sender_id claimed by two conns — refusing rebind (possible forgery)"
            );
            return false;
        }
        match session_map.get_mut(conn_id) {
            Some(entry) if entry.sender_id == sender_id => true,
            Some(entry) if entry.sender_id == 0 => {
                entry.sender_id = sender_id;
                true
            }
            Some(entry) => {
                tracing::warn!(
                    session_id,
                    conn_id,
                    bound = entry.sender_id,
                    claimed = sender_id,
                    "p2p conn tried to switch its claimed sender_id — refusing (possible forgery)"
                );
                false
            }
            None => false,
        }
    }

    /// Read side of `note_browser_sender_id`: the AUTH-learned viewer
    /// sender id bound to this conn, if any. Class B headers are
    /// client-forgeable, so attribution checks must compare against what
    /// the conn PROVED on its encrypted stream — never seed from them.
    pub(crate) fn browser_bound_sender_id(&self, session_id: &str, conn_id: &str) -> Option<u32> {
        let inner = self.inner.read().unwrap();
        inner
            .browsers
            .get(session_id)
            .and_then(|m| m.get(conn_id))
            .map(|e| e.sender_id)
            .filter(|s| *s != 0)
    }

    // ── Grant leases (§5.6) ─────────────────────────────────

    /// Record (or renew) a conn's grant lease after a successful grant
    /// evaluation. The lease is per-conn: one viewer's deny must not flip
    /// another viewer's grant (the old session-level boolean had exactly
    /// that bug).
    pub(crate) fn set_p2p_grant(&self, session_id: &str, conn_id: &str) {
        let mut inner = self.inner.write().unwrap();
        inner
            .p2p
            .entry(session_id.to_string())
            .or_default()
            .grants
            .insert(
                conn_id.to_string(),
                P2pGrantLease {
                    expires_at: Instant::now() + P2P_GRANT_TTL,
                },
            );
    }

    /// node_tick renewal: the credential recheck just OK'd these conns —
    /// refresh their grant leases. Called with (session_id, conn_id) pairs.
    pub(crate) fn renew_p2p_grants(&self, renewed: &[(String, String)]) {
        if renewed.is_empty() {
            return;
        }
        let mut inner = self.inner.write().unwrap();
        for (session_id, conn_id) in renewed {
            // Suspended viewers are included in credential checks for revocation,
            // but only the live owner may renew after the database await.
            if !inner
                .browsers
                .get(session_id)
                .is_some_and(|map| map.contains_key(conn_id))
            {
                continue;
            }
            let lease = inner
                .p2p
                .get_mut(session_id)
                .and_then(|state| state.grants.get_mut(conn_id));
            if let Some(lease) = lease {
                lease.expires_at = Instant::now() + P2P_GRANT_TTL;
            }
        }
    }

    /// Is this conn's grant lease still alive?
    fn p2p_grant_current(inner: &HubInner, session_id: &str, conn_id: &str) -> bool {
        inner
            .p2p
            .get(session_id)
            .and_then(|s| s.grants.get(conn_id))
            .is_some_and(|g| g.expires_at > Instant::now())
    }

    /// Close a conn's grant lease (r3 #8): a deny/defer decision, a
    /// revocation, or an authorization loss must take an existing lease
    /// with it — the gate follows the freshest decision, never a stale
    /// grant.
    pub(crate) fn remove_p2p_grant(&self, session_id: &str, conn_id: &str) {
        if conn_id.is_empty() {
            return;
        }
        let mut inner = self.inner.write().unwrap();
        if let Some(state) = inner.p2p.get_mut(session_id) {
            state.grants.remove(conn_id);
        }
    }

    /// SIGNAL forward gate, evaluated under one read lock (r3 #1/#8): the
    /// conn must still exist, be the registered owner of the claimed
    /// sender id, hold a current grant lease, have no revocation pending
    /// for that viewer, and its viewer must still be in relay state
    /// (SIGNAL is only legal pre-switch, design record §4). The old shape
    /// answered true for a vanished conn (its "active" check inverted) and
    /// never tied the frame's sender to the conn.
    pub(crate) fn p2p_signal_eligible(
        &self,
        session_id: &str,
        conn_id: &str,
        sender_id: u32,
    ) -> bool {
        let inner = self.inner.read().unwrap();
        let Some(state) = inner.p2p.get(session_id) else {
            return false;
        };
        if !Self::p2p_grant_current(&inner, session_id, conn_id) {
            return false;
        }
        let Some(entry) = inner.browsers.get(session_id).and_then(|m| m.get(conn_id)) else {
            return false;
        };
        if sender_id == 0 || entry.sender_id != sender_id {
            return false;
        }
        if state.pending_revokes.contains_key(&sender_id) {
            return false;
        }
        !state.viewers.get(&sender_id).is_some_and(|v| v.active)
    }

    // ── SIGNAL attempt routing ──────────────────────────────

    /// Arm (or refresh) the reply route for a SIGNAL attempt id. Empty ids
    /// are rejected; an id already owned by another conn is a Conflict —
    /// first owner wins. Negotiation counting is NOT done here: it commits
    /// only when the forward actually succeeded, via
    /// `mark_p2p_attempt_forwarded`.
    pub(crate) fn record_p2p_attempt(
        &self,
        session_id: &str,
        attempt: &str,
        conn_id: &str,
    ) -> P2pAttemptRecord {
        if attempt.is_empty() {
            return P2pAttemptRecord::Conflict;
        }
        let mut inner = self.inner.write().unwrap();
        let state = inner.p2p.entry(session_id.to_string()).or_default();
        let now = Instant::now();
        state
            .attempts
            .retain(|_, v| now.duration_since(v.seen_at) < P2P_ATTEMPT_TTL);
        if let Some(existing) = state.attempts.get_mut(attempt) {
            if existing.conn_id != conn_id {
                return P2pAttemptRecord::Conflict;
            }
            existing.seen_at = now;
            return P2pAttemptRecord::Duplicate;
        }
        if state.attempts.len() >= MAX_P2P_ATTEMPTS_PER_SESSION {
            // Evict the oldest entry rather than refusing: a stuck viewer
            // spamming attempts must not lock out a legit renegotiation.
            if let Some(oldest) = state
                .attempts
                .iter()
                .min_by_key(|(_, v)| v.seen_at)
                .map(|(k, _)| k.clone())
            {
                state.attempts.remove(&oldest);
            }
        }
        state.attempts.insert(
            attempt.to_string(),
            P2pAttemptRoute {
                conn_id: conn_id.to_string(),
                seen_at: now,
                counted: false,
            },
        );
        P2pAttemptRecord::Fresh
    }

    /// Commit the negotiation count after the SIGNAL was successfully
    /// enqueued to the exact omtc epoch (r3 #14). Returns true when this
    /// call flipped the attempt's counted flag — i.e. the caller should
    /// `inc_p2p_negotiation()`. A failed forward leaves the flag unset so
    /// a later retry with the same req_id still counts exactly once.
    pub(crate) fn mark_p2p_attempt_forwarded(&self, session_id: &str, attempt: &str) -> bool {
        if attempt.is_empty() {
            return false;
        }
        let mut inner = self.inner.write().unwrap();
        inner
            .p2p
            .get_mut(session_id)
            .and_then(|s| s.attempts.get_mut(attempt))
            .map(|route| {
                let first = !route.counted;
                route.counted = true;
                first
            })
            .unwrap_or(false)
    }

    /// The conn that initiated an omtc SIGNAL attempt, while the attempt is
    /// still live. `None` means unknown/expired (the reply is dropped).
    ///
    /// Delivery deliberately lives with the message dispatch
    /// (`client_message::route_p2p_signal_reply`): `send_to_browser_conn`
    /// unregisters the viewer on a failed enqueue, which triggers the P2P
    /// revocation path — keeping that call out of this module breaks the
    /// `p2p ↔ browsers` dependency cycle without moving the lock protocol.
    pub(crate) fn p2p_reply_conn(&self, session_id: &str, attempt: &str) -> Option<String> {
        let inner = self.inner.read().unwrap();
        let now = Instant::now();
        let state = inner.p2p.get(session_id)?;
        match state.attempts.get(attempt) {
            Some(v) if now.duration_since(v.seen_at) < P2P_ATTEMPT_TTL => Some(v.conn_id.clone()),
            _ => None,
        }
    }

    // ── Grant evaluation helpers ────────────────────────────

    /// Browser → omts TYPE_P2P_GRANT query (post-E2E-ready re-evaluation,
    /// design record §4). Combines the config-table policy, the owning
    /// omtc's advertised PROTOCOL, and this node's advertised STUN endpoint
    /// into an explicit decision for THIS conn, memoized on the session for
    /// the SIGNAL forward gate.
    ///
    /// Returns the frame to send to `conn_id`, or `None` when the conn
    /// vanished across the DB awaits (no lease, no frame). Delivery lives
    /// with the browser dispatch (`browser_message::handle_p2p_grant_query`)
    /// so this module does not depend on the browser-transport module.
    pub(crate) async fn evaluate_p2p_grant_reply(
        &self,
        session_id: &str,
        conn_id: &str,
        device_id: &str,
        store: &omts_storage::Store,
    ) -> Option<Vec<u8>> {
        let user_id = self
            .browser_conn_user_id(session_id, conn_id)
            .unwrap_or_default();
        let user = if user_id.is_empty() {
            None
        } else {
            store.get_user_access(&user_id).await.ok()
        };
        let username = user.as_ref().map(|u| u.username.as_str());
        let user_active = user.as_ref().map(|u| u.status == "active");
        // Final r3 #8: the conn's AUTH snapshot must still match the user
        // record — a role change or an auth_version bump (logout/rotation
        // elsewhere) is a deny, exactly like the lease_check revalidation.
        let auth_current = match (user.as_ref(), self.browser_conn_auth(session_id, conn_id)) {
            (Some(u), Some(exp)) => u.role == exp.0 && u.auth_version == exp.1,
            _ => false,
        };
        let policy = crate::p2p_policy::P2pPolicy::load(store).await;
        // Relay policy §5: the direct channel itself is not user-gated —
        // only the RELAYED fallback is. The permission rides the grant so
        // the viewer knows whether a failed negotiation may fall back.
        // The per-user deny flag comes straight off the user row loaded
        // above for the auth re-check — fresh on every evaluation.
        let relay_allowed =
            policy.relay_allowed(user.as_ref().map(|u| u.p2p_relay_deny).unwrap_or(false));
        let capable = self.omtc_p2p_capable(device_id);
        tracing::info!(
            session_id,
            conn_id,
            ?capable,
            username = username.unwrap_or(""),
            relay_allowed,
            auth_current,
            "p2p grant inputs"
        );

        let stun = self.stun_public_addr.get().cloned().unwrap_or_default();
        let (status, stun_out, granted) = match capable {
            // r3 #8 (fix round): a conn whose user is no longer active never
            // gets a grant — node_tick closes that WS within a tick, but the
            // disable→close window must not serve fresh negotiations either.
            // Same for a stale AUTH snapshot (role/auth_version moved).
            Some(true) if user_active != Some(true) || !auth_current => {
                ("deny:auth".to_string(), String::new(), false)
            }
            // r3 (fix round, empty-route-key regression): grant only when
            // the session's omtc route resolves to a CONNECTED transport —
            // the lease notice and SIGNAL are epoch-pinned now and would
            // otherwise be undeliverable. The route-not-settled class
            // defers, like the attach race.
            Some(true) => match self.route_transport_tx(session_id) {
                Some(_) => {
                    // Multi-node tolerance (#208): a node without a STUN
                    // endpoint must not kill P2P for its viewers — grant
                    // with an EMPTY hint; the viewer negotiates
                    // host-candidates only (same-network direct paths work,
                    // cross-NAT falls back to relay). deny:no-stun
                    // hard-denied every session that happened to land on
                    // the STUN-less node.
                    ("grant".to_string(), stun, true)
                }
                None => ("defer".to_string(), String::new(), false),
            },
            // No live device route yet (attach raced device registration —
            // the stale-list create-skip class): never a hard deny, the
            // viewer retries after its next settle.
            None => ("defer".to_string(), String::new(), false),
            Some(false) => ("deny:omtc-protocol".to_string(), String::new(), false),
        };
        // r3 #8: re-verify the conn after the DB awaits above — it may have
        // closed mid-query, and a vanished conn gets neither a lease nor a
        // decision frame.
        if !self.browser_conn_exists(session_id, conn_id) {
            tracing::info!(
                session_id,
                conn_id,
                "p2p grant query: conn gone after awaits"
            );
            return None;
        }
        metrics::inc_p2p_grant_decision(if granted {
            "grant"
        } else {
            status.split(':').next().unwrap_or("deny")
        });
        if granted {
            // §5.6: the grant is a LIVING lease — it lapses unless node_tick
            // (credential recheck) or a lease_check round-trip keeps
            // renewing it. The conn was re-verified below before this point.
            self.set_p2p_grant(session_id, conn_id);
        } else {
            // deny AND defer alike close any lease this conn still holds
            // (r3 #8): the gate follows the freshest decision. defer keeps
            // no residual TTL — the viewer re-queries after its next
            // settle, and only an unexpired, freshly-evaluated grant opens
            // the SIGNAL gate.
            self.remove_p2p_grant(session_id, conn_id);
        }
        tracing::info!(
            session_id,
            conn_id,
            status = %status,
            relay_allowed,
            "p2p grant decision"
        );
        let policy_flags = if granted {
            crate::p2p_policy::policy_flags_word(relay_allowed)
        } else {
            0
        };
        p2p_grant_frame(session_id, &status, &stun_out, policy_flags)
    }

    pub(crate) fn browser_conn_user_id(&self, session_id: &str, conn_id: &str) -> Option<String> {
        let inner = self.inner.read().unwrap();
        inner
            .browsers
            .get(session_id)
            .and_then(|m| m.get(conn_id))
            .map(|e| e.user_id.clone())
    }

    pub(crate) fn browser_conn_exists(&self, session_id: &str, conn_id: &str) -> bool {
        let inner = self.inner.read().unwrap();
        inner
            .browsers
            .get(session_id)
            .is_some_and(|m| m.contains_key(conn_id))
    }

    /// The conn's AUTH snapshot (role, auth_version) — None when the conn
    /// never completed E2E-auth.
    pub(crate) fn browser_conn_auth(
        &self,
        session_id: &str,
        conn_id: &str,
    ) -> Option<(String, u64)> {
        let inner = self.inner.read().unwrap();
        inner
            .browsers
            .get(session_id)?
            .get(conn_id)?
            .expected_auth
            .as_ref()
            .map(|exp| (exp.role.clone(), exp.auth_version))
    }

    /// The pinned outbound sender for the session's CURRENT omtc route,
    /// when that exact transport is connected (r3 fix round): the epoch
    /// the lease notice (and then the SIGNAL) will ride.
    pub(crate) fn route_transport_tx(&self, session_id: &str) -> Option<mpsc::Sender<OutFrame>> {
        let inner = self.inner.read().unwrap();
        let route = inner.session_routes.get(session_id)?;
        inner
            .clients
            .get(&route.device_id)?
            .get(&route.client_key)
            .map(|e| e.tx.clone())
    }

    /// Re-checkable authorization snapshot for the lease_check write-back
    /// (r3 #8 fix round): conn present, sender binding unchanged, credential
    /// expectations unchanged, and no revocation pending for the viewer.
    /// Final round: the verdict AND the lease re-arm happen in one write
    /// lock — the check-then-act window is gone.
    #[allow(clippy::too_many_arguments)]
    fn rearm_grant_if_current(
        &self,
        session_id: &str,
        conn_id: &str,
        viewer_sender_id: u32,
        role: &str,
        auth_version: u64,
        reporting_device: &str,
        reporting_key: &str,
        reporting_epoch: i64,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        // Batch 3b (§5.6 closure 4): the arrival-transport check rides the
        // SAME write lock as the verdict — a transport superseded while the
        // DB/policy awaits ran can neither renew the grant nor (via the
        // caller's pinned reply) draw a lease_ok for it.
        let arrival_current = inner
            .clients
            .get(reporting_device)
            .and_then(|m| m.get(reporting_key))
            .is_some_and(|e| e.conn_epoch == reporting_epoch);
        if !arrival_current {
            return false;
        }
        let conn_ok = inner
            .browsers
            .get(session_id)
            .and_then(|m| m.get(conn_id))
            .is_some_and(|e| {
                e.sender_id == viewer_sender_id
                    && e.expected_auth
                        .as_ref()
                        .is_some_and(|exp| exp.role == role && exp.auth_version == auth_version)
            });
        let no_pending = inner
            .p2p
            .get(session_id)
            .is_none_or(|s| !s.pending_revokes.contains_key(&viewer_sender_id));
        if !(conn_ok && no_pending) {
            return false;
        }
        inner
            .p2p
            .entry(session_id.to_string())
            .or_default()
            .grants
            .insert(
                conn_id.to_string(),
                P2pGrantLease {
                    expires_at: Instant::now() + P2P_GRANT_TTL,
                },
            );
        true
    }
    fn lease_check_snapshot_current(
        &self,
        session_id: &str,
        conn_id: &str,
        viewer_sender_id: u32,
        role: &str,
        auth_version: u64,
    ) -> bool {
        let inner = self.inner.read().unwrap();
        let conn_ok = inner
            .browsers
            .get(session_id)
            .and_then(|m| m.get(conn_id))
            .is_some_and(|e| {
                e.sender_id == viewer_sender_id
                    && e.expected_auth
                        .as_ref()
                        .is_some_and(|exp| exp.role == role && exp.auth_version == auth_version)
            });
        let no_pending = inner
            .p2p
            .get(session_id)
            .is_none_or(|s| !s.pending_revokes.contains_key(&viewer_sender_id));
        conn_ok && no_pending
    }

    /// Tell omtc (before a SIGNAL of this viewer is forwarded) that grant
    /// leases and lease_check revalidation are in force for this
    /// (session, viewer) on this transport epoch (#210, §5.6). Class B
    /// header-only over the device WS; old omtc ignores the unknown
    /// status. NOT best-effort (r3 #2): the caller pins the omtc transport
    /// FIRST (`route_transport_tx` / `client_tx_for`) and pushes the notice
    /// AND the SIGNAL through the same cloned sender, refusing both when
    /// the notice cannot be queued — an omtc that never learned the lease
    /// would run the whole negotiation without its local expiry backstop.
    pub(crate) fn send_p2p_lease_notice_via(
        tx: &mpsc::Sender<OutFrame>,
        session_id: &str,
        sender_id: u32,
    ) -> bool {
        if sender_id == 0 {
            return false;
        }
        let header = omt_common::proto::Header {
            sid: session_id.to_string(),
            r#type: MsgType::TypeP2pState as i32,
            status: "lease".to_string(),
            sender_id,
            ..Default::default()
        };
        match omt_common::proto::encode_frame(&header, &[]) {
            Ok(frame) => tx.try_send(OutFrame::Binary(frame)).is_ok(),
            Err(_) => false,
        }
    }

    /// omtc's lease_check round-trip (#210, §5.6): prove the viewer still
    /// has a registered, credential-current browser conn. On success renew
    /// that conn's grant lease and answer `lease_ok` (policy word carries
    /// the relay-fallback permission for the viewer). On any failure fire
    /// the revocation instead — the revoke (with its retry discipline) is
    /// the answer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn handle_p2p_lease_check(
        &self,
        session_id: &str,
        viewer_sender_id: u32,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
        reply_tx: Option<mpsc::Sender<OutFrame>>,
        store: &omts_storage::Store,
    ) {
        if viewer_sender_id == 0 {
            return;
        }
        // Batch 3b (§5.6 closure 4): validate the REPORTING transport, and
        // re-validate after every await below. A superseded (same-key
        // takeover) transport's lease_check must neither renew a grant nor
        // fire the failure revoke: the current transport owns the lease
        // cycle, and a stale ingress acting on stale views could tear down
        // a viewer channel the new transport just re-established.
        let arrival_current =
            |hub: &Self| hub.client_conn_epoch(device_id, client_key) == Some(conn_epoch);
        if !arrival_current(self) {
            tracing::info!(
                session_id,
                device_id,
                client_key,
                conn_epoch,
                "p2p lease_check from a superseded transport — ignored"
            );
            crate::metrics::inc_p2p_ingress_rejected("lease_check", "superseded_transport");
            return;
        }
        // `reply_tx` is the asking CONNECTION's own sender, captured at
        // registration and passed through the read pump (codex round 6):
        // the lease_ok answer can only reach the transport that actually
        // asked, whatever reconnects happen during the lookups below.
        // Map the viewer sender_id back to its conn and credential
        // expectations. Only the AUTH-established expectations count — a
        // conn that never completed E2E-auth has nothing to revalidate.
        let (expectations, suspended) = {
            let inner = self.inner.read().unwrap();
            let expectations = inner
                .browsers
                .get(session_id)
                .and_then(|m| m.iter().find(|(_, e)| e.sender_id == viewer_sender_id))
                .and_then(|(conn_id, e)| {
                    e.expected_auth.as_ref().map(|exp| {
                        (
                            conn_id.clone(),
                            e.user_id.clone(),
                            exp.role.clone(),
                            exp.auth_version,
                        )
                    })
                });
            // Read both owners at once because a hello can move the viewer
            // from grace to a live socket while a lease check is running.
            let suspended = inner.p2p.get(session_id).and_then(|state| {
                state
                    .suspended
                    .iter()
                    .find(|(_, viewer)| {
                        viewer.sender_id == viewer_sender_id
                            && viewer.expires_at > Instant::now()
                            && viewer.transport.0 == device_id
                            && viewer.transport.1 == client_key
                            && viewer.transport.2 == conn_epoch
                    })
                    .map(|(conn, viewer)| (conn.clone(), viewer.clone()))
            });
            (expectations, suspended)
        };
        let Some((conn_id, user_id, role, auth_version)) = expectations else {
            // A suspended viewer cannot renew its lease. Re-check the
            // credentials during grace without extending the deadline.
            if let Some((conn, viewer)) = suspended {
                match store.get_user_access(&viewer.user_id).await {
                    Ok(user)
                        if user.matches_session(&viewer.auth.role, viewer.auth.auth_version) => {}
                    Ok(_) | Err(omts_storage::StorageError::NotFound) => {
                        // A confirmed auth failure can close the same slot
                        // before its deadline, never a replacement owner.
                        self.revoke_p2p_suspension_if(session_id, &conn, |inner, current| {
                            current == &viewer
                                && Self::p2p_transport(inner, session_id).as_ref()
                                    == Some(&viewer.transport)
                        });
                    }
                    Err(error) => {
                        tracing::warn!(
                            session_id,
                            sender_id = viewer_sender_id,
                            %error,
                            "could not revalidate the suspended P2P viewer"
                        );
                    }
                }
                return;
            }
            if !arrival_current(self) {
                tracing::info!(
                    session_id,
                    sender_id = viewer_sender_id,
                    "p2p lease_check: superseded mid-check — current transport owns the cycle"
                );
                crate::metrics::inc_p2p_ingress_rejected("lease_check", "superseded_transport");
                return;
            }
            tracing::info!(
                session_id,
                sender_id = viewer_sender_id,
                "p2p lease_check: no credentialed conn for viewer — revoking"
            );
            self.fire_p2p_revoke(session_id, "", viewer_sender_id);
            return;
        };
        let user = store.get_user_access(&user_id).await.ok();
        let ok = user
            .as_ref()
            .is_some_and(|u| u.matches_session(&role, auth_version));
        if !ok {
            if !arrival_current(self) {
                tracing::info!(
                    session_id,
                    sender_id = viewer_sender_id,
                    "p2p lease_check: superseded mid-check — no revoke from a stale ingress"
                );
                crate::metrics::inc_p2p_ingress_rejected("lease_check", "superseded_transport");
                return;
            }
            tracing::info!(
                session_id,
                sender_id = viewer_sender_id,
                "p2p lease_check: credentials no longer current — revoking"
            );
            self.fire_p2p_revoke(session_id, &conn_id, viewer_sender_id);
            return;
        }
        // Final authorization snapshot before any write-back (r3 #8 fix
        // round): after the DB awaits, the conn must still exist, still own
        // this sender id, still carry the SAME credential expectations —
        // and no revocation may be pending for this viewer (a revoke
        // stands until omtc confirms; lease_check must not outrun it and
        // re-arm the grant behind the retry loop).
        if !self.lease_check_snapshot_current(
            session_id,
            &conn_id,
            viewer_sender_id,
            &role,
            auth_version,
        ) {
            tracing::info!(
                session_id,
                conn_id,
                sender_id = viewer_sender_id,
                "p2p lease_check: authorization snapshot changed mid-check — no renewal"
            );
            return;
        }
        // Renew the lease and re-derive the relay policy so the answer
        // reflects CURRENT admin settings, not grant-time state. The
        // per-user deny flag comes straight off the user row loaded above
        // for the auth re-check.
        let relay_allowed = crate::p2p_policy::P2pPolicy::load(store)
            .await
            .relay_allowed(user.map(|u| u.p2p_relay_deny).unwrap_or(false));
        // Second re-check after the policy await (same race, later edge) —
        // and the verdict + lease re-arm are ONE write-lock section (final
        // r3 #8): no window for a revoke or conn death to land between the
        // verdict and the fresh grant.
        if !self.rearm_grant_if_current(
            session_id,
            &conn_id,
            viewer_sender_id,
            &role,
            auth_version,
            device_id,
            client_key,
            conn_epoch,
        ) {
            tracing::info!(
                session_id,
                conn_id,
                "p2p lease_check: authorization snapshot changed after policy load — no renewal"
            );
            return;
        }
        // The lease_ok answer goes back through the PINNED requester
        // sender (final round) — a route re-resolution here could hand a
        // fresh lease_ok to a brand-new omtc connection that never asked.
        let header = omt_common::proto::Header {
            sid: session_id.to_string(),
            r#type: MsgType::TypeP2pState as i32,
            status: "lease_ok".to_string(),
            sender_id: viewer_sender_id,
            policy_flags: crate::p2p_policy::policy_flags_word(relay_allowed),
            ..Default::default()
        };
        if let Some(tx) = reply_tx {
            if let Ok(frame) = omt_common::proto::encode_frame(&header, &[]) {
                let _ = tx.try_send(OutFrame::Binary(frame));
            }
        }
    }

    /// P2P capability of the session's owning device, judged by its live
    /// transports' advertised PROTOCOL version (`P2P_DATA_PLANE_PROTOCOL`
    /// gate, design record §2). Deliberately keyed by device_id, NOT the
    /// session route's client_key: API-created sessions bind an empty
    /// client_key until the device's claim/reconcile lands (design §6.1 —
    /// the browser emits the real TypeCreate after E2E), so a route-keyed
    /// probe would answer None for every freshly created session.
    /// `None` = no live transport for the device (caller answers defer).
    pub(crate) fn omtc_p2p_capable(&self, device_id: &str) -> Option<bool> {
        fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
            let mut parts = version.split('.');
            let (major, minor, patch) = (parts.next()?, parts.next()?, parts.next()?);
            Some((
                major.parse().ok()?,
                minor.parse().ok()?,
                patch.parse().ok()?,
            ))
        }
        let min = parse_version(omt_common::version::P2P_DATA_PLANE_PROTOCOL)?;
        // protocol_for_device picks a live transport for the device; an empty
        // protocol (pre-#182 legacy registration path) parses to None → false.
        self.protocol_for_device(device_id)
            .and_then(|p| parse_version(&p))
            .map(|v| v >= min)
    }

    // ── Revocation / cleanup ────────────────────────────────

    /// Lock-held half of the revocation: read (and consume) the closing
    /// conn's learned sender_id and drop its pending SIGNAL attempt routes.
    /// Returns None when the conn never learned an id (nothing to revoke).
    /// Usable from loops that already hold the write lock; pair the Some
    /// result with `fire_p2p_revoke` OUTSIDE the lock.
    pub(super) fn take_p2p_revoke_info_locked(
        inner: &mut HubInner,
        session_id: &str,
        conn_id: &str,
    ) -> Option<u32> {
        if let Some(viewer) = inner
            .p2p
            .get_mut(session_id)
            .and_then(|state| state.suspended.remove(conn_id))
        {
            return Some(viewer.sender_id);
        }
        let sender_id = inner
            .browsers
            .get(session_id)
            .and_then(|m| m.get(conn_id))
            .map(|e| e.sender_id)
            .filter(|id| *id != 0)?;
        // Review: no `active` gate — a conn that dies mid-negotiation
        // (SIGNAL exchanged, STATE not yet) must still revoke: omtc may
        // already be punching for this viewer. Also drop this conn's
        // pending attempt routes so late replies don't chase a dead conn.
        if let Some(state) = inner.p2p.get_mut(session_id) {
            state.attempts.retain(|_, v| v.conn_id != conn_id);
        }
        Some(sender_id)
    }

    /// Lock-free half of the revocation: demote the hub-side viewer state
    /// and emit the §5.6 omts→omtc revoke frame. The revoke is now ALSO
    /// tracked as pending (#210): the sweep re-fires it every node tick
    /// until omtc confirms the teardown (STATE(fallback) for this viewer) —
    /// a fire-and-forget send into a momentarily-dead device WS used to
    /// drop the revocation on the floor and let the channel outlive its
    /// grant.
    pub(crate) fn fire_p2p_revoke(&self, session_id: &str, conn_id: &str, sender_id: u32) {
        // Everything — delivery epoch (key AND conn_epoch), pinned outbound
        // sender, pending entry, lease closure, viewer demotion — happens
        // in ONE write-lock section; the frame goes out afterwards through
        // the pinned sender (r3 #9/#10 fix round).
        let send_via: Option<mpsc::Sender<OutFrame>> = {
            let mut inner = self.inner.write().unwrap();
            Self::prepare_p2p_revoke_locked(&mut inner, session_id, conn_id, sender_id)
        };
        Self::send_p2p_revoke(session_id, conn_id, sender_id, send_via);
    }

    pub(super) fn prepare_p2p_revoke_locked(
        inner: &mut HubInner,
        session_id: &str,
        conn_id: &str,
        sender_id: u32,
    ) -> Option<mpsc::Sender<OutFrame>> {
        // Route + delivery epoch resolved from the SAME lock section
        // (never via get_session_route here — it takes its own lock).
        let (device_id, client_key) = match inner.session_routes.get(session_id) {
            Some(r) => (r.device_id.clone(), r.client_key.clone()),
            None => (String::new(), String::new()),
        };
        let target = inner
            .clients
            .get(&device_id)
            .and_then(|m| m.get(&client_key));
        let (target_epoch, pinned_tx) = match target {
            Some(entry) => (entry.conn_epoch, Some(entry.tx.clone())),
            None => (0, None),
        };
        let state = inner.p2p.entry(session_id.to_string()).or_default();
        let now = Instant::now();
        state.pending_revokes.insert(
            sender_id,
            P2pPendingRevoke {
                first_sent: now,
                last_sent: now,
                attempts: 1,
                target_key: client_key,
                target_epoch,
            },
        );
        // r3 #8: the revocation closes the originating conn's grant
        // lease with it — a revoke that left a live lease would let the
        // conn SIGNAL straight back through the gate.
        if !conn_id.is_empty() {
            state.grants.remove(conn_id);
        }
        // The hub-side state demotes here (not via note_p2p_state — that
        // would treat the demotion as omtc's confirmation and clear the
        // pending revoke we just recorded).
        let changed = match state.viewers.get_mut(&sender_id) {
            Some(v) if v.active => {
                v.active = false;
                v.last_update = Instant::now();
                metrics::inc_p2p_fallback("revoke");
                true
            }
            Some(_) => false,
            None => {
                state.viewers.insert(
                    sender_id,
                    P2pViewerState {
                        active: false,
                        last_update: Instant::now(),
                    },
                );
                true
            }
        };
        if changed {
            Self::refresh_p2p_metrics_locked(inner);
        }
        pinned_tx
    }

    pub(super) fn send_p2p_revoke(
        session_id: &str,
        conn_id: &str,
        sender_id: u32,
        send_via: Option<mpsc::Sender<OutFrame>>,
    ) {
        tracing::info!(
            session_id,
            conn_id,
            sender_id,
            "p2p revocation: browser conn closed with a learned sender_id"
        );
        // §5.6 revocation frame: TYPE_P2P_STATE in the omts→omtc direction
        // with status=revoke — Class B header-only, sender_id names the
        // viewer whose channel omtc must drop. STATE authored by browsers
        // does not exist (they report through omtc), so omtc receiving this
        // frame on its device WS is unambiguously a server assertion.
        let Some(tx) = send_via else {
            return;
        };
        let header = omt_common::proto::Header {
            sid: session_id.to_string(),
            r#type: MsgType::TypeP2pState as i32,
            status: "revoke".to_string(),
            sender_id,
            ..Default::default()
        };
        if let Ok(frame) = omt_common::proto::encode_frame(&header, &[]) {
            let _ = tx.try_send(OutFrame::Binary(frame));
        }
    }

    /// Drop all P2P state for a session gated on the reporting transport
    /// still being the current registration, checked under the SAME hub
    /// write lock as the clear. A status frame that passed its pre-check and
    /// then awaited the DB must not wipe the P2P state of a session a
    /// takeover transport now owns (its viewer gating would be lost).
    /// Returns false when the frame's transport is no longer current.
    pub(crate) fn clear_p2p_session_if_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        if !Self::transport_epoch_is_current_locked(&inner, device_id, client_key, conn_epoch) {
            return false;
        }
        if inner.p2p.remove(session_id).is_some() {
            Self::refresh_p2p_metrics_locked(&inner);
        }
        true
    }

    /// [`Self::clear_p2p_session_if_current`] gated on channel identity
    /// (gitea#22) — same reasoning as
    /// `remove_session_route_if_sender_current`: a terminal-status teardown
    /// that `.await`ed the DB must not wipe the P2P state of a session a
    /// successor registration (which may have re-obtained the same epoch
    /// after a full disconnect→reconnect cycle) now owns. `None` degrades to
    /// the epoch gate.
    pub(crate) fn clear_p2p_session_if_sender_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_tx: Option<&mpsc::Sender<OutFrame>>,
        conn_epoch: i64,
    ) -> bool {
        if let Some(conn_tx) = conn_tx {
            let mut inner = self.inner.write().unwrap();
            let is_current = inner
                .clients
                .get(device_id)
                .and_then(|device_map| device_map.get(client_key))
                .map(|entry| entry.tx.same_channel(conn_tx))
                .unwrap_or(false);
            if !is_current {
                return false;
            }
            if inner.p2p.remove(session_id).is_some() {
                Self::refresh_p2p_metrics_locked(&inner);
            }
            true
        } else {
            self.clear_p2p_session_if_current(session_id, device_id, client_key, conn_epoch)
        }
    }

    /// Reconciliation sweep, run from the 5 s node tick:
    /// - viewers whose STATE went stale are demoted to inactive (omtc
    ///   re-asserts every 30s; silence this long means the reporting path
    ///   died — degrade to relay delivery rather than keep filtering
    ///   broadcasts into a black hole);
    /// - grant leases that stopped being renewed (conn gone / credentials
    ///   stale) are dropped, closing the SIGNAL gate (§5.6);
    /// - unconfirmed revocations are re-fired until omtc answers
    ///   STATE(fallback) — the device WS being down at revoke time no
    ///   longer loses the teardown (#210) — with exponential backoff and a
    ///   give-up budget: an entry whose device WS never returns is dropped
    ///   instead of re-firing forever (gitea#16). Safety on a late
    ///   reconnect is unchanged: the viewer was demoted to relay delivery
    ///   when the revoke fired, and the omtc lease watchdog / ICE consent
    ///   loss still kill any channel the device holds.
    pub(crate) fn sweep_stale_p2p_states(&self) {
        type DueRevoke = (String, u32);
        type GivenUpRevoke = (String, u32, u32); // (session, viewer, attempts)
        let mut changed = false;
        let mut expired_suspensions = Vec::new();
        let (due_revokes, give_ups): (Vec<DueRevoke>, Vec<GivenUpRevoke>) = {
            let mut inner = self.inner.write().unwrap();
            let now = Instant::now();
            for (session_id, state) in &mut inner.p2p {
                expired_suspensions.extend(
                    state.suspended.iter()
                        .filter(|(_, viewer)| viewer.expires_at <= now)
                        .map(|(conn_id, _)| (session_id.clone(), conn_id.clone()))
                );
                for v in state.viewers.values_mut() {
                    if v.active && v.last_update.elapsed() > P2P_STATE_STALE_AFTER {
                        v.active = false;
                        changed = true;
                        metrics::inc_p2p_fallback("stale_state");
                        tracing::warn!("p2p state stale: demoting viewer to relay delivery");
                    }
                }
                let before = state.grants.len();
                state.grants.retain(|_, g| g.expires_at > Instant::now());
                if state.grants.len() != before {
                    changed = true;
                }
            }
            let mut due = Vec::new();
            let mut give_ups = Vec::new();
            for (session_id, state) in inner.p2p.iter_mut() {
                state.pending_revokes.retain(|&sender_id, pending| {
                    if now.duration_since(pending.first_sent) >= P2P_REVOKE_GIVE_UP {
                        give_ups.push((session_id.clone(), sender_id, pending.attempts));
                        false
                    } else {
                        true
                    }
                });
                for (&sender_id, pending) in &state.pending_revokes {
                    if now.duration_since(pending.last_sent) >= revoke_retry_delay(pending.attempts)
                    {
                        due.push((session_id.clone(), sender_id));
                    }
                }
            }
            (due, give_ups)
        };
        for (session_id, conn_id) in expired_suspensions {
            self.expire_p2p_resume(&session_id, &conn_id);
        }
        for (session_id, sender_id, attempts) in give_ups {
            metrics::inc_p2p_fallback("revoke_give_up");
            tracing::warn!(
                session_id = %session_id,
                sender_id,
                attempts,
                "p2p revoke unconfirmed — giving up: retry budget exhausted, \
                 relay delivery already active (§5.6)"
            );
        }
        for (session_id, sender_id) in due_revokes {
            tracing::debug!(
                session_id = %session_id,
                sender_id,
                "p2p revoke unconfirmed — re-firing (§5.6 retry)"
            );
            // Re-fire to the recorded epoch; when that epoch has died,
            // re-target the session's current route (the successor omtc
            // must still learn the teardown). All bookkeeping happens in
            // one write-lock section, and the outbound sender is PINNED
            // inside it (r3 #10 fix round): a confirmation landing between
            // the decision and the physical send can only be beaten by
            // microseconds, the same as a revoke fired just before it —
            // which the re-grant flow already tolerates.
            let send_via: Option<mpsc::Sender<OutFrame>> = {
                let mut inner = self.inner.write().unwrap();
                // Immutable reads first (route + delivery epoch), then the
                // p2p map gets its mutable borrow — disjoint fields, but
                // ordering keeps client_epoch_alive(&inner) borrow-safe.
                let route = inner
                    .session_routes
                    .get(&session_id)
                    .map(|r| (r.device_id.clone(), r.client_key.clone()));
                let recorded: Option<(String, i64)> = inner
                    .p2p
                    .get(&session_id)
                    .and_then(|s| s.pending_revokes.get(&sender_id))
                    .map(|p| (p.target_key.clone(), p.target_epoch));
                let Some((recorded_key, recorded_epoch)) = recorded else {
                    // Confirmed while we were sending — do NOT resurrect the
                    // entry (r3 #10).
                    continue;
                };
                let alive =
                    Self::client_epoch_alive(&inner, &session_id, &recorded_key, recorded_epoch);
                // Decide the delivery target: the recorded epoch while it
                // lives, else the current route's key+epoch (the successor
                // omtc must still learn the teardown). No route at all:
                // leave pending untouched — a reconnect re-arms the route
                // and the next tick delivers.
                let target: Option<(String, String, i64)> = match (&route, alive) {
                    (None, _) => None,
                    (Some((device, _)), true) => {
                        Some((device.clone(), recorded_key, recorded_epoch))
                    }
                    (Some((device, key)), false) => {
                        let epoch = inner
                            .clients
                            .get(device)
                            .and_then(|m| m.get(key))
                            .map(|e| e.conn_epoch)
                            .unwrap_or(0);
                        Some((device.clone(), key.clone(), epoch))
                    }
                };
                let Some((device, key, epoch)) = target else {
                    continue;
                };
                let tx = inner
                    .clients
                    .get(&device)
                    .and_then(|m| m.get(&key))
                    .map(|e| e.tx.clone());
                let Some(state) = inner.p2p.get_mut(&session_id) else {
                    continue;
                };
                let Some(pending) = state.pending_revokes.get_mut(&sender_id) else {
                    continue;
                };
                pending.target_key = key;
                pending.target_epoch = epoch;
                pending.last_sent = Instant::now();
                pending.attempts = pending.attempts.saturating_add(1);
                tx
            };
            let Some(tx) = send_via else {
                continue;
            };
            let header = omt_common::proto::Header {
                sid: session_id.clone(),
                r#type: MsgType::TypeP2pState as i32,
                status: "revoke".to_string(),
                sender_id,
                ..Default::default()
            };
            if let Ok(frame) = omt_common::proto::encode_frame(&header, &[]) {
                let _ = tx.try_send(OutFrame::Binary(frame));
            }
        }
        if changed {
            let inner = self.inner.read().unwrap();
            Self::refresh_p2p_metrics_locked(&inner);
        }
    }

    fn refresh_p2p_metrics_locked(inner: &HubInner) {
        let active = inner
            .p2p
            .values()
            .filter(|s| s.viewers.values().any(|v| v.active))
            .count();
        metrics::set_p2p_active_sessions(active);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_relay::test_support::*;
    use omt_common::proto::v3::MsgType;

    #[tokio::test]
    async fn broadcast_filter_skips_only_active_p2p_conn() {
        let hub = test_hub();
        let (conn_a, mut rx_a) = hub.register_browser("sess1");
        let (_conn_b, mut rx_b) = hub.register_browser("sess1");

        hub.note_browser_sender_id("sess1", &conn_a, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        assert!(hub.p2p_conn_active("sess1", &conn_a));

        let data = forge_seq_frame(MsgType::TypeOutput, "sess1", 3, b"data");
        hub.send_to_browser("sess1", data.clone()).unwrap();
        assert!(
            rx_a.try_recv().is_err(),
            "active P2P conn must not get the relay copy"
        );
        assert_eq!(rx_b.try_recv().unwrap(), data, "relay viewer still served");

        let control = forge_relay_frame(MsgType::TypeStatus, "sess1", b"");
        hub.send_to_browser("sess1", control.clone()).unwrap();
        assert_eq!(
            rx_a.try_recv().unwrap(),
            control,
            "kv=0 control frames always pass"
        );
        assert_eq!(rx_b.try_recv().unwrap(), control);
    }

    /// §5.6 revocation: closing a P2P-active conn demotes the viewer (relay
    /// delivery reopens immediately) and fires the omts→omtc revoke frame.
    /// ever_p2p stays sticky (ring stays degraded).
    #[tokio::test]
    async fn unregister_active_conn_revokes_and_demotes() {
        let hub = test_hub();
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess1", "dev1", "key1");
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);

        hub.unregister_browser("sess1", &conn);

        let frame = client_rx
            .try_recv()
            .expect("omtc must receive revoke frame");
        let out = match frame {
            OutFrame::Binary(b) => b,
            other => panic!("unexpected frame: {other:?}"),
        };
        let (header, body) = omt_common::proto::decode_frame(&out).unwrap();
        assert_eq!(header.r#type, MsgType::TypeP2pState as i32);
        assert_eq!(header.status, "revoke");
        assert_eq!(header.sender_id, 7);
        assert!(body.is_empty(), "revocation is Class B header-only");
        assert!(
            client_rx.try_recv().is_err(),
            "exactly one revocation frame, no broadcast"
        );

        {
            let inner = hub.inner.read().unwrap();
            let state = inner.p2p.get("sess1").unwrap();
            assert!(!state.viewers[&7].active, "viewer demoted synchronously");
            assert!(state.ever_p2p, "ring degradation is sticky");
        }
    }

    /// Closing a non-P2P conn must not produce a revoke frame — EXCEPT a
    /// conn that had learned a sender_id: those may be mid-negotiation
    /// (SIGNAL answered, STATE not yet), and the review B4 hardening
    /// revokes them too (omtc no-ops the frame if that viewer never
    /// negotiated).
    #[tokio::test]
    async fn unregister_relay_conn_sends_no_revoke() {
        let hub = test_hub();
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess1", "dev1", "key1");
        // Never learned a sender_id (no encrypted stream, no negotiation):
        // close is silent.
        let (conn, _rx) = hub.register_browser("sess1");
        hub.unregister_browser("sess1", &conn);
        assert!(client_rx.try_recv().is_err());

        // Learned a sender_id but viewer inactive (the negotiating window):
        // close fires exactly one revoke.
        let (conn2, _rx2) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn2, 7);
        hub.unregister_browser("sess1", &conn2);
        let out = match client_rx
            .try_recv()
            .expect("negotiating-window close revokes")
        {
            OutFrame::Binary(b) => b,
            other => panic!("unexpected frame: {other:?}"),
        };
        let (header, body) = omt_common::proto::decode_frame(&out).unwrap();
        assert_eq!(header.r#type, MsgType::TypeP2pState as i32);
        assert_eq!(header.status, "revoke");
        assert_eq!(header.sender_id, 7);
        assert!(body.is_empty());
        assert!(client_rx.try_recv().is_err());
    }

    /// §4: omtc SIGNAL replies route point-to-point to the attempt owner;
    /// unknown/expired attempts are dropped.
    #[tokio::test]
    async fn signal_reply_routes_to_attempt_owner_only() {
        let hub = test_hub();
        let (conn_a, mut rx_a) = hub.register_browser("sess1");
        let (_conn_b, mut rx_b) = hub.register_browser("sess1");

        hub.record_p2p_attempt("sess1", "att-1", &conn_a);
        let frame: Vec<u8> = vec![9, 9, 9];
        assert!(hub.route_p2p_signal_reply("sess1", "att-1", &frame));
        assert_eq!(rx_a.try_recv().unwrap(), frame);
        assert!(rx_b.try_recv().is_err(), "reply must never broadcast");

        assert!(
            !hub.route_p2p_signal_reply("sess1", "att-unknown", &frame),
            "unknown attempt dropped"
        );
    }

    /// SIGNAL forward gate: a current grant lease for THIS conn, the conn
    /// existing and bound to the claimed sender, no pending revoke for that
    /// viewer, and the viewer still on relay.
    #[tokio::test]
    async fn signal_eligibility_requires_grant_and_relay_state() {
        let hub = test_hub();
        let (conn_a, _rx_a) = hub.register_browser("sess1");
        let (conn_b, _rx_b) = hub.register_browser("sess1");

        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_a, 7),
            "not granted yet"
        );

        hub.set_p2p_grant("sess1", &conn_a);
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_a, 7),
            "granted but the conn has not bound this sender id yet"
        );
        hub.note_browser_sender_id("sess1", &conn_a, 7);
        assert!(hub.p2p_signal_eligible("sess1", &conn_a, 7));
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_a, 8),
            "a conn cannot negotiate for a sender it does not own"
        );
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_a, 7),
            "active conn must not re-negotiate over SIGNAL"
        );
        // The lease is per-conn: conn_b never got a grant of its own.
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_b, 8),
            "another conn's grant must not open conn_b's gate"
        );
        hub.set_p2p_grant("sess1", &conn_b);
        hub.note_browser_sender_id("sess1", &conn_b, 8);
        assert!(hub.p2p_signal_eligible("sess1", &conn_b, 8));

        // r3 #8: revocation closes the gate even while the lease lingers.
        hub.note_p2p_state("sess1", 8, true, "", "", 0);
        hub.fire_p2p_revoke("sess1", &conn_b, 8);
        // Simulate a stale lease re-armed by an out-of-band path: the
        // pending revoke alone must keep the gate shut.
        hub.set_p2p_grant("sess1", &conn_b);
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn_b, 8),
            "a pending revoke must close the negotiation gate"
        );
    }

    /// Reconciliation sweep: stale active STATE demotes to relay delivery.
    #[tokio::test]
    async fn stale_state_sweep_demotes_silent_viewer() {
        let hub = test_hub();
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        {
            let mut inner = hub.inner.write().unwrap();
            inner
                .p2p
                .get_mut("sess1")
                .unwrap()
                .viewers
                .get_mut(&7)
                .unwrap()
                .last_update = Instant::now() - P2P_STATE_STALE_AFTER - Duration::from_secs(1);
        }
        hub.sweep_stale_p2p_states();
        let inner = hub.inner.read().unwrap();
        assert!(!inner.p2p.get("sess1").unwrap().viewers[&7].active);
    }

    /// Session end clears P2P state entirely.
    #[tokio::test]
    async fn status_exited_clears_p2p_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-end", "running").await;
        hub.register_client("dev1", "key1", "127.0.0.1", "test", "linux");
        claim_through_epoch(&store, "dev1", 1).await;
        hub.set_client_conn_epoch("dev1", "key1", 1);
        hub.set_session_route("sess-end", "dev1", "key1");
        hub.note_p2p_state("sess-end", 7, true, "", "", 0);

        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-end".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert!(
            !hub.inner.read().unwrap().p2p.contains_key("sess-end"),
            "session end must drop all P2P state"
        );
    }

    /// Grant query decision matrix against a real store: relay policy ×
    /// omtc protocol × STUN presence. The direct channel is granted to every
    /// capable viewer; the master switch + per-user deny only shape the
    /// policy flags.
    #[tokio::test]
    async fn grant_query_decision_matrix() {
        use chrono::Utc;
        use omt_common::proto::{P2P_POLICY_FLAG_PRESENT, P2P_POLICY_FLAG_RELAY_ALLOWED};

        async fn setup() -> (
            RelayHub,
            omts_storage::Store,
            omts_storage::test_support::TestDb,
        ) {
            let hub = test_hub();
            let (store, dir) = mk_store().await;
            for (id, name) in [("u1", "alice"), ("u2", "bob")] {
                store
                    .create_user(&omts_storage::test_support::user(id, name, Utc::now()))
                    .await
                    .unwrap();
            }
            seed_device_and_session_for_user(&store, "u1", "dev1", "sess-g", "running").await;
            hub.set_session_route("sess-g", "dev1", "key1");
            (hub, store, dir)
        }

        // defer: no policy set (defaults allow relay) but the device has no
        // live transport yet (registration raced the browser attach).
        {
            let (hub, store, _db) = setup().await;
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(h.status, "defer");
        }

        // deny: capable route missing (old omtc) → deny:omtc-protocol.
        {
            let (hub, store, _db) = setup().await;
            let _old = hub
                .register_client_with_protocol(
                    "dev1",
                    "key1",
                    "127.0.0.1",
                    "3.13.1",
                    "linux",
                    "3.28.0",
                )
                .0;
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(h.status, "deny:omtc-protocol");
        }
        // Multi-node tolerance: capable omtc + stun unset on THIS node →
        // still a grant, with an empty hint (host-candidates only) and the
        // default policy word (relay allowed).
        {
            let (hub, store, _db) = setup().await;
            let _new = hub
                .register_client_with_protocol(
                    "dev1",
                    "key1",
                    "127.0.0.1",
                    "3.13.1",
                    "linux",
                    "3.29.0",
                )
                .0;
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(h.status, "grant");
            assert_eq!(h.name, "");
            assert_eq!(
                h.policy_flags,
                P2P_POLICY_FLAG_PRESENT | P2P_POLICY_FLAG_RELAY_ALLOWED
            );
        }

        // grant: capable omtc + STUN advertised → hint rides header.name and
        // the grant stays Class B header-only.
        {
            let (hub, store, _db) = setup().await;
            let _new = hub
                .register_client_with_protocol(
                    "dev1",
                    "key1",
                    "127.0.0.1",
                    "3.13.1",
                    "linux",
                    "3.29.0",
                )
                .0;
            hub.stun_public_addr
                .set("stun.example.invalid:3478".to_string())
                .unwrap();
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.note_browser_sender_id("sess-g", &conn, 7);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let grant_frame = rx.try_recv().unwrap();
            let (h, body) = omt_common::proto::decode_frame(&grant_frame).unwrap();
            assert_eq!(h.status, "grant");
            assert_eq!(h.name, "stun.example.invalid:3478");
            assert!(body.is_empty(), "grant is Class B header-only");
            assert!(
                hub.p2p_signal_eligible("sess-g", &conn, 7),
                "grant arms the lease"
            );
        }

        // Per-user deny: BOTH viewers get the grant (the direct channel is
        // not user-gated); only the policy word differs — alice is allowed,
        // bob's users row carries the deny flag.
        {
            let (hub, store, _db) = setup().await;
            store.update_user_p2p_relay("u2", true).await.unwrap();
            let _new = hub
                .register_client_with_protocol(
                    "dev1",
                    "key1",
                    "127.0.0.1",
                    "3.13.1",
                    "linux",
                    "3.29.0",
                )
                .0;
            hub.stun_public_addr
                .set("stun.example.invalid:3478".to_string())
                .unwrap();
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(h.status, "grant");
            assert_eq!(
                h.policy_flags,
                P2P_POLICY_FLAG_PRESENT | P2P_POLICY_FLAG_RELAY_ALLOWED,
                "undennied user keeps the relay fallback"
            );

            // bob (u2) is denied: still granted, no relay bit.
            let (conn2, mut rx2) = hub.register_browser_verified("sess-g", "u2", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn2, "dev1", &store)
                .await;
            let (h2, _) = omt_common::proto::decode_frame(&rx2.try_recv().unwrap()).unwrap();
            assert_eq!(h2.status, "grant");
            assert_eq!(h2.policy_flags, P2P_POLICY_FLAG_PRESENT);
        }

        // Relay disabled: everyone may negotiate the direct channel, nobody
        // may fall back (policy word = PRESENT without the relay bit) — even
        // a user whose deny flag is unset.
        {
            let (hub, store, _db) = setup().await;
            store.set_config("p2p_relay_enabled", "0").await.unwrap();
            let _new = hub
                .register_client_with_protocol(
                    "dev1",
                    "key1",
                    "127.0.0.1",
                    "3.13.1",
                    "linux",
                    "3.29.0",
                )
                .0;
            let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
            hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
                .await;
            let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(h.status, "grant");
            assert_eq!(h.policy_flags, P2P_POLICY_FLAG_PRESENT);
        }
    }

    /// §5.6: a grant lease that stops being renewed lapses at the sweep and
    /// closes the SIGNAL gate.
    #[tokio::test]
    async fn grant_lease_lapse_closes_signal_gate() {
        let hub = test_hub();
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.set_p2p_grant("sess1", &conn);
        assert!(hub.p2p_signal_eligible("sess1", &conn, 7));
        {
            let mut inner = hub.inner.write().unwrap();
            let state = inner.p2p.get_mut("sess1").unwrap();
            state.grants.get_mut(&conn).unwrap().expires_at =
                Instant::now() - Duration::from_secs(1);
        }
        hub.sweep_stale_p2p_states();
        assert!(
            !hub.p2p_signal_eligible("sess1", &conn, 7),
            "lapsed lease must close the negotiation gate"
        );
    }

    #[test]
    fn sweep_revokes_expired_suspension_once() {
        let hub = test_hub();
        let mut device = hub.register_client("dev1", "key1", "127.0.0.1", "", "");
        hub.set_session_route("sess1", "dev1", "key1");
        let (old, _) = hub.register_browser_verified("sess1", "user", "user", 1);
        hub.set_p2p_grant("sess1", &old);
        assert!(hub.note_browser_sender_id("sess1", &old, 7));
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        {
            let mut inner = hub.inner.write().unwrap();
            let transport = RelayHub::p2p_transport(&inner, "sess1").unwrap();
            inner.p2p.get_mut("sess1").unwrap().suspended.insert(old.clone(), SuspendedViewer {
                channel_id: "observer".into(),
                sender_id: 7,
                user_id: "user".into(),
                auth: BrowserAuthExpectation { role: "user".into(), auth_version: 1 },
                transport,
                expires_at: Instant::now(),
            });
        }
        hub.sweep_stale_p2p_states();
        let OutFrame::Binary(frame) = device.try_recv().unwrap() else {
            panic!("expected a binary P2P revoke");
        };
        let (header, _) = omt_common::proto::decode_frame(&frame).unwrap();
        assert_eq!(header.r#type, MsgType::TypeP2pState as i32);
        assert_eq!(header.status, "revoke");
        assert_eq!(header.sender_id, 7);
        hub.expire_p2p_resume("sess1", &old);
        assert!(device.try_recv().is_err());
        assert!(hub.inner.read().unwrap().p2p["sess1"].suspended.is_empty());
    }

    /// §5.6: node_tick credential renews extend the lease; the sweep only
    /// drops leases that actually expired.
    #[tokio::test]
    async fn grant_lease_renewal_extends_the_lease() {
        let hub = test_hub();
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.set_p2p_grant("sess1", &conn);
        // Backdate hard, then renew: the lease must come back to a full TTL.
        {
            let mut inner = hub.inner.write().unwrap();
            let state = inner.p2p.get_mut("sess1").unwrap();
            state.grants.get_mut(&conn).unwrap().expires_at =
                Instant::now() - Duration::from_secs(1);
        }
        hub.renew_p2p_grants(&[("sess1".to_string(), conn.clone())]);
        assert!(hub.p2p_signal_eligible("sess1", &conn, 7));
        // Renewed leases survive the sweep.
        hub.sweep_stale_p2p_states();
        assert!(hub.p2p_signal_eligible("sess1", &conn, 7));
    }

    /// §5.6 (#210): revocation is tracked until omtc confirms with
    /// STATE(fallback) — the sweep re-fires it, and a late
    /// "active" re-assert cannot resurrect the filter or cancel the revoke.
    #[tokio::test]
    async fn revocation_retries_until_omtc_confirms() {
        let hub = test_hub();
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess1", "dev1", "key1");
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);

        hub.unregister_browser("sess1", &conn);
        // First revoke at close time.
        let first = client_rx.try_recv().expect("revoke at close");
        let (h, _) = omt_common::proto::decode_frame(&match first {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        })
        .unwrap();
        assert_eq!(h.status, "revoke");
        assert_eq!(h.sender_id, 7);

        // Backdate the pending revoke and sweep: a second revoke fires.
        {
            let mut inner = hub.inner.write().unwrap();
            inner.p2p.get_mut("sess1").unwrap().pending_revokes.insert(
                7,
                P2pPendingRevoke {
                    first_sent: Instant::now() - Duration::from_secs(6),
                    last_sent: Instant::now() - Duration::from_secs(6),
                    attempts: 1,
                    target_key: "key1".to_string(),
                    target_epoch: 0,
                },
            );
        }
        hub.sweep_stale_p2p_states();
        let second = client_rx.try_recv().expect("revoke re-fired");
        let (h2, _) = omt_common::proto::decode_frame(&match second {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        })
        .unwrap();
        assert_eq!(h2.status, "revoke");

        // omtc confirms the teardown: pending clears, no further retries.
        hub.note_p2p_state("sess1", 7, false, "", "key1", 0);
        hub.sweep_stale_p2p_states();
        assert!(
            client_rx.try_recv().is_err(),
            "confirmed revoke stops retrying"
        );
    }

    #[tokio::test]
    async fn revocation_gives_up_when_route_never_returns() {
        let hub = test_hub();
        // No client ever registers: the revoke is recorded (viewer demoted,
        // relay delivery active) but has nowhere to go.
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        hub.unregister_browser("sess1", &conn);
        assert!(
            hub.inner
                .read()
                .unwrap()
                .p2p
                .get("sess1")
                .map(|s| s.pending_revokes.contains_key(&7))
                .unwrap_or(false),
            "pending revoke recorded at close even without a route"
        );

        // Past the give-up budget: the sweep drops the entry.
        {
            let mut inner = hub.inner.write().unwrap();
            let pending = inner
                .p2p
                .get_mut("sess1")
                .unwrap()
                .pending_revokes
                .get_mut(&7)
                .expect("pending revoke still pending before the sweep");
            let past_due = Instant::now() - P2P_REVOKE_GIVE_UP - Duration::from_secs(1);
            pending.first_sent = past_due;
            pending.last_sent = past_due;
        }
        hub.sweep_stale_p2p_states();
        assert!(
            hub.inner
                .read()
                .unwrap()
                .p2p
                .get("sess1")
                .map(|s| s.pending_revokes.is_empty())
                .unwrap_or(true),
            "exhausted pending revoke must be dropped"
        );
        // A follow-up sweep is a no-op (nothing resurrects the entry).
        hub.sweep_stale_p2p_states();
        assert!(
            hub.inner
                .read()
                .unwrap()
                .p2p
                .get("sess1")
                .map(|s| s.pending_revokes.is_empty())
                .unwrap_or(true)
        );
    }

    #[tokio::test]
    async fn revocation_retries_back_off_exponentially() {
        let hub = test_hub();
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess1", "dev1", "key1");
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);
        hub.unregister_browser("sess1", &conn);
        let _ = client_rx.try_recv().expect("revoke at close"); // attempts = 1

        // attempts=1 → 5s delay: 6s elapsed, the re-fire is due.
        {
            let mut inner = hub.inner.write().unwrap();
            let pending = inner
                .p2p
                .get_mut("sess1")
                .unwrap()
                .pending_revokes
                .get_mut(&7)
                .unwrap();
            pending.first_sent = Instant::now() - Duration::from_secs(6);
            pending.last_sent = Instant::now() - Duration::from_secs(6);
        }
        hub.sweep_stale_p2p_states();
        assert!(client_rx.try_recv().is_ok(), "5s backoff due → re-fire");

        // attempts=2 → 10s delay: 6s elapsed, NOT due yet.
        {
            let mut inner = hub.inner.write().unwrap();
            let pending = inner
                .p2p
                .get_mut("sess1")
                .unwrap()
                .pending_revokes
                .get_mut(&7)
                .unwrap();
            pending.first_sent = Instant::now() - Duration::from_secs(6);
            pending.last_sent = Instant::now() - Duration::from_secs(6);
        }
        hub.sweep_stale_p2p_states();
        assert!(
            client_rx.try_recv().is_err(),
            "10s backoff must not fire after 6s"
        );
    }

    #[tokio::test]
    async fn pending_revoke_blocks_active_revival_and_foreign_epoch_confirmation() {
        let hub = test_hub();
        let _client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess1", "dev1", "key1");
        let (conn, _rx) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn, 7);
        hub.note_p2p_state("sess1", 7, true, "", "", 0);

        hub.unregister_browser("sess1", &conn);

        // Late "active" re-assert from omtc: refused — the filter must not
        // come back while the revoke is unconfirmed.
        hub.note_p2p_state("sess1", 7, true, "", "key1", 0);
        assert!(
            !hub.inner.read().unwrap().p2p.get("sess1").unwrap().viewers[&7].active,
            "active must not revive while revoke is pending"
        );

        // A fallback from a foreign epoch (still alive) does not settle it.
        let (_other_client, _ok) = hub.register_client_with_protocol(
            "dev1",
            "key2",
            "127.0.0.1",
            "3.13.1",
            "linux",
            "3.29.0",
        );
        hub.note_p2p_state("sess1", 7, false, "", "key2", 0);
        assert!(
            hub.inner
                .read()
                .unwrap()
                .p2p
                .get("sess1")
                .unwrap()
                .pending_revokes
                .contains_key(&7),
            "foreign-epoch fallback must not settle the pending revoke"
        );

        // The addressed epoch confirms: settled.
        hub.note_p2p_state("sess1", 7, false, "", "key1", 0);
        assert!(
            !hub.inner
                .read()
                .unwrap()
                .p2p
                .get("sess1")
                .unwrap()
                .pending_revokes
                .contains_key(&7),
            "owning-epoch fallback settles the revoke"
        );

        // Now active can come back (fresh grant cycle): the viewer
        // reconnects with a new conn that re-claims the sender id.
        let (conn2, _rx2) = hub.register_browser("sess1");
        hub.note_browser_sender_id("sess1", &conn2, 7);
        hub.note_p2p_state("sess1", 7, true, "", "key1", 0);
        assert!(hub.inner.read().unwrap().p2p.get("sess1").unwrap().viewers[&7].active);
    }

    #[tokio::test]
    async fn lease_check_renews_or_revokes() {
        use chrono::Utc;
        use omt_common::proto::{P2P_POLICY_FLAG_PRESENT, P2P_POLICY_FLAG_RELAY_ALLOWED};
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        store
            .create_user(&omts_storage::test_support::user("u1", "alice", Utc::now()))
            .await
            .unwrap();
        seed_device_and_session_for_user(&store, "u1", "dev1", "sess-lc", "running").await;
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-lc", "dev1", "key1");
        let (conn, mut browser_rx) = hub.register_browser_verified("sess-lc", "u1", "user", 0);
        hub.note_browser_sender_id("sess-lc", &conn, 7);
        hub.handle_p2p_grant_query("sess-lc", &conn, "dev1", &store)
            .await;
        let _grant = browser_rx.try_recv().expect("grant frame for the browser");
        assert!(hub.p2p_signal_eligible("sess-lc", &conn, 7));

        // Backdate hard; the lease_check must renew it and answer lease_ok.
        {
            let mut inner = hub.inner.write().unwrap();
            let state = inner.p2p.get_mut("sess-lc").unwrap();
            state.grants.get_mut(&conn).unwrap().expires_at =
                Instant::now() - Duration::from_secs(1);
        }
        let reply_tx = hub.client_tx_for("dev1", "key1");
        hub.handle_p2p_lease_check("sess-lc", 7, "dev1", "key1", 0, reply_tx.clone(), &store)
            .await;
        let ok_frame = client_rx.try_recv().expect("lease_ok for omtc");
        let ok_bytes = match ok_frame {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        };
        let (h, body) = omt_common::proto::decode_frame(&ok_bytes).unwrap();
        assert_eq!(h.r#type, MsgType::TypeP2pState as i32);
        assert_eq!(h.status, "lease_ok");
        assert_eq!(h.sender_id, 7);
        assert_eq!(
            h.policy_flags,
            P2P_POLICY_FLAG_PRESENT | P2P_POLICY_FLAG_RELAY_ALLOWED
        );
        assert!(body.is_empty(), "lease frames are Class B header-only");
        assert!(
            hub.p2p_signal_eligible("sess-lc", &conn, 7),
            "lease renewed"
        );

        // Deny the user mid-lease: the NEXT lease_check re-derives the
        // policy from the users row and answers without the relay bit.
        store.update_user_p2p_relay("u1", true).await.unwrap();
        {
            let mut inner = hub.inner.write().unwrap();
            let state = inner.p2p.get_mut("sess-lc").unwrap();
            state.grants.get_mut(&conn).unwrap().expires_at =
                Instant::now() - Duration::from_secs(1);
        }
        hub.handle_p2p_lease_check("sess-lc", 7, "dev1", "key1", 0, reply_tx, &store)
            .await;
        let ok_frame2 = client_rx.try_recv().expect("lease_ok after deny");
        let ok_bytes2 = match ok_frame2 {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        };
        let (h3, _) = omt_common::proto::decode_frame(&ok_bytes2).unwrap();
        assert_eq!(h3.status, "lease_ok");
        assert_eq!(
            h3.policy_flags, P2P_POLICY_FLAG_PRESENT,
            "a denied user renews the lease without the relay bit"
        );
        assert!(
            hub.p2p_signal_eligible("sess-lc", &conn, 7),
            "the direct channel stays negotiated — only the relay bit moved"
        );

        // An unknown viewer asking for the same session: revoked.
        hub.handle_p2p_lease_check("sess-lc", 99, "dev1", "key1", 0, None, &store)
            .await;
        let revoke = client_rx.try_recv().expect("revoke for unknown viewer");
        let revoke_bytes = match revoke {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        };
        let (h2, _) = omt_common::proto::decode_frame(&revoke_bytes).unwrap();
        assert_eq!(h2.status, "revoke");
        assert_eq!(h2.sender_id, 99);

        let (unavailable_store, _unavailable_db) = mk_store().await;
        unavailable_store.pool().close().await;
        let grace_deadline = Instant::now() + P2P_RESUME_GRACE;
        {
            let mut inner = hub.inner.write().unwrap();
            let transport = RelayHub::p2p_transport(&inner, "sess-lc").unwrap();
            let browser = inner
                .browsers
                .get_mut("sess-lc")
                .unwrap()
                .remove(&conn)
                .unwrap();
            inner.p2p.get_mut("sess-lc").unwrap().suspended.insert(
                conn.clone(),
                SuspendedViewer {
                    channel_id: "observer".into(),
                    sender_id: 7,
                    user_id: browser.user_id,
                    auth: browser.expected_auth.unwrap(),
                    transport,
                    expires_at: grace_deadline,
                },
            );
        }
        hub.handle_p2p_lease_check("sess-lc", 7, "dev1", "key1", 0, None, &unavailable_store)
            .await;
        assert!(client_rx.try_recv().is_err());
        assert_eq!(
            hub.inner.read().unwrap().p2p["sess-lc"].suspended[&conn].expires_at,
            grace_deadline,
        );

        store.update_user_role("u1", "admin").await.unwrap();
        hub.handle_p2p_lease_check("sess-lc", 7, "dev1", "key1", 0, None, &store)
            .await;
        let OutFrame::Binary(revoked) = client_rx.try_recv().expect("revoke during live grace") else {
            panic!("expected binary revoke");
        };
        let (header, _) = omt_common::proto::decode_frame(&revoked).unwrap();
        assert_eq!(header.status, "revoke");
        assert_eq!(header.sender_id, 7);
        assert!(hub.inner.read().unwrap().p2p["sess-lc"].suspended.is_empty());
    }

    #[test]
    fn active_state_from_superseded_transport_is_refused() {
        let hub = test_hub();
        hub.set_session_route("sess-sup", "dev1", "key1");
        let (_rx, _tx, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.43.0", "linux", "3.29.0");
        hub.set_client_conn_epoch("dev1", "key1", 555);
        let (conn, _brx) = hub.register_browser_verified("sess-sup", "u1", "user", 0);
        hub.note_browser_sender_id("sess-sup", &conn, 7);

        // The stale transport's (epoch 0) active assertion is refused.
        hub.note_p2p_state("sess-sup", 7, true, "dev1", "key1", 0);
        assert!(
            !hub.p2p_conn_active("sess-sup", &conn),
            "stale active must not mark the viewer active"
        );
        assert!(
            !hub.p2p_ring_degraded("sess-sup"),
            "stale active must not mark the session ever-P2P"
        );

        // The current transport's assertion is accepted.
        hub.note_p2p_state("sess-sup", 7, true, "dev1", "key1", 555);
        assert!(
            hub.p2p_conn_active("sess-sup", &conn),
            "current-transport active accepted"
        );
        assert!(hub.p2p_ring_degraded("sess-sup"));

        // The stale transport's fallback still lands — the viewer's path
        // state is transport-independent truth.
        hub.note_p2p_state("sess-sup", 7, false, "dev1", "key1", 0);
        assert!(
            !hub.p2p_conn_active("sess-sup", &conn),
            "stale fallback demotes the viewer"
        );
    }

    #[test]
    fn late_active_after_transport_removal_is_refused() {
        let hub = test_hub();
        let (_rx, tx, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.43.0", "linux", "3.29.0");
        hub.set_client_conn_epoch("dev1", "key1", 777);
        hub.set_session_route("sess-gone", "dev1", "key1");
        let (conn, _brx) = hub.register_browser_verified("sess-gone", "u1", "user", 0);
        hub.note_browser_sender_id("sess-gone", &conn, 7);

        hub.note_p2p_state("sess-gone", 7, true, "dev1", "key1", 777);
        assert!(hub.p2p_conn_active("sess-gone", &conn));

        assert!(hub.unregister_client_if_sender_current("dev1", "key1", Some(&tx)));
        assert!(
            !hub.p2p_conn_active("sess-gone", &conn),
            "the removal path demotes the viewer"
        );

        // The late assertion and the (now route-less) session must stay
        // demoted — "entry missing" counts as superseded.
        hub.note_p2p_state("sess-gone", 7, true, "dev1", "key1", 777);
        assert!(
            !hub.p2p_conn_active("sess-gone", &conn),
            "a removed transport cannot re-assert active"
        );
    }

    #[test]
    fn late_active_from_replaced_transport_is_refused_while_still_registered() {
        let hub = test_hub();
        let _ = hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.43.0", "linux", "3.29.0");
        let _ = hub.register_client_owned("dev1", "key2", "127.0.0.1", "3.43.0", "linux", "3.29.0");
        hub.set_client_conn_epoch("dev1", "key1", 11);
        hub.set_client_conn_epoch("dev1", "key2", 22);
        hub.set_session_route("sess-move", "dev1", "key1");
        let (conn, _brx) = hub.register_browser_verified("sess-move", "u1", "user", 0);
        hub.note_browser_sender_id("sess-move", &conn, 7);

        hub.note_p2p_state("sess-move", 7, true, "dev1", "key1", 11);
        assert!(hub.p2p_conn_active("sess-move", &conn));

        // The route re-binds to the sibling transport; key1 stays registered.
        hub.set_session_route("sess-move", "dev1", "key2");
        assert!(
            !hub.p2p_conn_active("sess-move", &conn),
            "route rebind demotes the viewer"
        );
        hub.note_p2p_state("sess-move", 7, true, "dev1", "key1", 11);
        assert!(
            !hub.p2p_conn_active("sess-move", &conn),
            "the replaced transport's late active must not revive the filter"
        );
    }

    #[tokio::test]
    async fn lease_ok_follows_the_asking_connection_not_the_map() {
        use chrono::Utc;
        use omt_common::proto::{Header, encode_frame};
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        store
            .create_user(&omts_storage::test_support::user("u1", "alice", Utc::now()))
            .await
            .unwrap();
        seed_device_and_session_for_user(&store, "u1", "dev1", "sess-lc", "running").await;
        hub.set_session_route("sess-lc", "dev1", "key1");

        // The OLD connection registers and captures its own sender...
        let (mut rx_old, conn_tx_old, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0");
        // ...then a same-key reconnect REPLACES the map entry (registration
        // claims a fresh epoch — batch 3b §5.6 closure 4).
        let (mut rx_new, _conn_tx_new, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.2", "3.13.1", "linux", "3.29.0");
        hub.set_client_conn_epoch("dev1", "key1", 777);

        let (conn, _browser_rx) = hub.register_browser_verified("sess-lc", "u1", "user", 0);
        hub.note_browser_sender_id("sess-lc", &conn, 7);
        hub.set_p2p_grant("sess-lc", &conn);

        // The OLD connection's lease_check arrives through its own pump.
        let header = Header {
            sid: "sess-lc".into(),
            r#type: MsgType::TypeP2pState as i32,
            status: "lease_check".into(),
            sender_id: 7,
            ..Default::default()
        };
        let frame = encode_frame(&header, &[]).unwrap();
        // Arrival epoch 777 == the map's current binding: the lease_check
        // is admitted even though it rides the old conn's own sender, and
        // the pinned reply proves the answer reaches the ASKING transport.
        hub.handle_client_message_for_conn(
            "dev1",
            "key1",
            777,
            Some(conn_tx_old.clone()),
            &frame,
            &store,
        )
        .await;

        // The lease_ok lands on the OLD channel — the map's CURRENT entry
        // (the new connection) receives nothing.
        let ok = rx_old
            .try_recv()
            .expect("lease_ok on the asking connection");
        let ok_bytes = match ok {
            OutFrame::Binary(b) => b,
            other => panic!("{other:?}"),
        };
        let (h, _) = omt_common::proto::decode_frame(&ok_bytes).unwrap();
        assert_eq!(h.status, "lease_ok");
        // The replacement entry (the new connection) must NOT also get the
        // ack — one question, one answer, on the asking transport only.
        assert!(
            matches!(
                rx_new.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "lease_ok must not leak onto the reconnected map entry"
        );

        // Batch 3b (§5.6 closure 4): the same check from the SUPERSEDED
        // epoch (the old transport's real registration epoch, 0) is ignored
        // outright — no lease_ok on either channel, and no revoke either
        // (the viewer conn is gone from credentialed expectations only in
        // failure scenarios; here the point is the stale ingress drawing
        // no answer at all). The current transport owns the lease cycle.
        hub.handle_client_message_for_conn(
            "dev1",
            "key1",
            0,
            Some(conn_tx_old.clone()),
            &frame,
            &store,
        )
        .await;
        assert!(
            matches!(
                rx_old.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "superseded ingress must not draw a lease_ok"
        );
        assert!(matches!(
            rx_new.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn lease_check_does_not_renew_while_revoke_is_pending() {
        use chrono::Utc;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        store
            .create_user(&omts_storage::test_support::user("u1", "alice", Utc::now()))
            .await
            .unwrap();
        seed_device_and_session_for_user(&store, "u1", "dev1", "sess-lc", "running").await;
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-lc", "dev1", "key1");
        let (conn, _rx) = hub.register_browser_verified("sess-lc", "u1", "user", 0);
        hub.note_browser_sender_id("sess-lc", &conn, 7);
        hub.set_p2p_grant("sess-lc", &conn);

        // A revoke is pending for this viewer (retry loop armed).
        hub.inner
            .write()
            .unwrap()
            .p2p
            .entry("sess-lc".to_string())
            .or_default()
            .pending_revokes
            .insert(
                7,
                P2pPendingRevoke {
                    first_sent: Instant::now(),
                    last_sent: Instant::now(),
                    attempts: 1,
                    target_key: "key1".to_string(),
                    target_epoch: 0,
                },
            );

        hub.handle_p2p_lease_check("sess-lc", 7, "dev1", "key1", 0, None, &store)
            .await;

        // No lease_ok reaches omtc, and the grant did not come back.
        assert!(
            client_rx.try_recv().is_err(),
            "lease_check must stay silent under a pending revoke"
        );
        assert!(
            !hub.p2p_signal_eligible("sess-lc", &conn, 7),
            "the pending revoke keeps the gate closed"
        );
    }

    #[tokio::test]
    async fn grant_query_defers_without_transport_and_denies_inactive_user() {
        use chrono::Utc;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        store
            .create_user(&omts_storage::test_support::user("u1", "alice", Utc::now()))
            .await
            .unwrap();
        store
            .create_user(&omt_common::models::User {
                status: "disabled".into(),
                ..omts_storage::test_support::user("u2", "bob", Utc::now())
            })
            .await
            .unwrap();
        seed_device_and_session_for_user(&store, "u1", "dev1", "sess-g", "running").await;
        seed_device_and_session_for_user(&store, "u2", "dev2", "sess-g2", "running").await;
        let _new = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;

        // Route key that no connected transport answers (the empty-key
        // class): the exact-epoch notice could never be delivered — defer.
        hub.set_session_route("sess-g", "dev1", "key-gone");
        let (conn, mut rx) = hub.register_browser_verified("sess-g", "u1", "user", 0);
        hub.handle_p2p_grant_query("sess-g", &conn, "dev1", &store)
            .await;
        let (h, _) = omt_common::proto::decode_frame(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            h.status, "defer",
            "no resolvable transport → defer, never grant"
        );
        assert!(!hub.p2p_signal_eligible("sess-g", &conn, 7));

        // Disabled user: deny:auth even with a perfectly capable device.
        let _dev2 = hub
            .register_client_with_protocol("dev2", "key2", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-g2", "dev2", "key2");
        let (conn2, mut rx2) = hub.register_browser_verified("sess-g2", "u2", "user", 0);
        hub.handle_p2p_grant_query("sess-g2", &conn2, "dev2", &store)
            .await;
        let (h2, _) = omt_common::proto::decode_frame(&rx2.try_recv().unwrap()).unwrap();
        assert_eq!(h2.status, "deny:auth", "inactive user must not be granted");
    }
}
