//! Tauri host commands for the viewer (omtn) side of the P2P data plane
//! (repo split v2: moved out of the public omt-p2p crate — omtn-only glue)
//! (#208 design record §5.1). Mechanism only — omtn = mechanism, omta =
//! policy: this module knows nothing about sessions, grants, or when to
//! start an attempt; omta drives everything through these four commands.
//!
//! - `p2p_start` creates a controlling endpoint (viewer = ICE controlling,
//!   DTLS/SCTP client) and returns the local `SignalBlob` (base64) plus a
//!   channel for Open/Frame/Failed events.
//! - `p2p_signal_in` applies the omtc reply blob.
//! - `p2p_send` submits one ciphertext omt frame. omt-p2p's internal FIFO
//!   command channel + resolve-after-SCTP-acceptance is exactly the §5.1
//!   "per-channel FIFO submit queue" the switch barrier relies on.
//! - `p2p_close` tears the attempt down.
//!
//! Frame payloads cross the Tauri IPC base64-encoded inside the event JSON
//! — the Channel+raw vs base64 benchmark (design §10 open item) decides
//! whether to move to raw later; correctness first.

use omt_p2p::endpoint::{Endpoint, EndpointConfig, PathEvent, PathHandle, ProbeSample, Role};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Event shape on the per-attempt channel (`kind`-tagged JSON).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEvent {
    /// Data channel open — data path usable. `transport` names the winning
    /// carrier (`"tcp"` or `"udp"`); legacy omta ignores unknown keys.
    Open {
        #[serde(skip_serializing_if = "Option::is_none")]
        transport: Option<String>,
    },
    /// Numeric samples from the existing authenticated health probe.
    Probe { transport: &'static str, sample: ProbeSample },
    /// A reassembled ciphertext omt frame (base64).
    Frame { data: String },
    /// Terminal path failure (reason). No further events after this.
    Failed { reason: String },
}

struct HostSession {
    /// Monotonic registration token: a same-id `p2p_start` replacement must
    /// not be torn down by the PREVIOUS attempt's event pump exiting, nor
    /// receive its stale events (issue #15 F16).
    id: u64,
    endpoint: Endpoint,
    events: tauri::ipc::Channel<HostEvent>,
}

/// Source of `HostSession::id` tokens.
static NEXT_SESSION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Sessions are scoped by the calling WINDOW (issue #18): attempt ids come
/// from the page/peer, so the id alone must never address another window's
/// endpoint. Window labels are process-unique for terminal windows and
/// per-profile for admin, so this also keeps profiles apart.
fn attempt_key(window_label: &str, attempt: &str) -> String {
    format!("{window_label}\u{0}{attempt}")
}

/// Managed Tauri state: attempt id → session. Cheap to clone (the event
/// pump holds a copy beyond the command's `State` borrow).
#[derive(Clone, Default)]
pub struct HostState {
    sessions: Arc<Mutex<HashMap<String, HostSession>>>,
}

impl HostState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Start a negotiation attempt. Returns the local SignalBlob (base64) for
/// omta to send as TYPE_P2P_SIGNAL. A duplicate `attempt` id replaces the
/// previous one (close + fresh endpoint).
#[tauri::command]
pub async fn p2p_start(
    state: tauri::State<'_, HostState>,
    window: tauri::WebviewWindow,
    attempt: String,
    stun: Option<String>,
    on_event: tauri::ipc::Channel<HostEvent>,
) -> Result<String, String> {
    if attempt.is_empty() {
        return Err("attempt id required".into());
    }
    let key = attempt_key(window.label(), &attempt);
    let stun_server = match stun.as_deref() {
        None | Some("") => None,
        // Review: `stun_public_addr` may legitimately be a hostname (the
        // documented example uses one) — resolve it instead of failing the
        // attempt; bare IPs parse directly. The resolve itself is bounded
        // (2026-11-22): a slow DNS used to stall the whole negotiation
        // BEFORE omta's deadline armed, and a relay-denied viewer could sit
        // on a dead session for 20–60 s. Degrade to host-only candidates on
        // timeout — same-LAN paths still work, cross-NAT falls back to relay.
        Some(raw) => match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            parse_stun_addr(raw),
        )
        .await
        {
            Ok(Ok(addr)) => Some(addr),
            Ok(Err(e)) => {
                // Issue #15 F10: an unresolvable STUN hostname must NOT kill
                // the attempt — same-LAN / global IPv6 / Direct-TCP host
                // candidates still work without STUN.
                tracing::warn!(
                    "p2p_start: STUN address resolve failed ({e}) — host candidates only"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    "p2p_start: STUN address resolve timed out — host candidates only"
                );
                None
            }
        },
    };
    let probe_channel = on_event.clone();
    let (endpoint, handle) = Endpoint::new_with_probe_observer(
        Role::Controlling,
        EndpointConfig {
            stun_server,
            ..Default::default()
        },
        Some(Arc::new(move |transport, sample| {
            let _ = probe_channel.send(HostEvent::Probe { transport: transport.as_str(), sample });
        })),
    )
        .await
        .map_err(|e| {
            tracing::warn!("p2p_start: endpoint spawn failed for {attempt}: {e}");
            format!("p2p endpoint: {e}")
        })?;
    let local_b64 = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .encode(omt_p2p::signal::encode(&endpoint.local_blob))
    };
    tracing::info!(
        "p2p_start: attempt {attempt} local blob ready ({} b64 chars)",
        local_b64.len()
    );

    let st = state.inner().clone();
    let id = NEXT_SESSION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let old = {
        let mut sessions = st.sessions.lock().await;
        sessions.insert(
            key.clone(),
            HostSession {
                id,
                endpoint: endpoint.clone(),
                events: on_event,
            },
        )
    };
    if let Some(old) = old {
        // Outside the lock: close round-trips the driver command channel.
        old.endpoint.close().await;
    }

    spawn_event_pump(st, key, endpoint, handle, id);
    Ok(local_b64)
}

fn spawn_event_pump(
    state: HostState,
    attempt: String,
    endpoint: Endpoint,
    mut handle: PathHandle,
    id: u64,
) {
    tokio::spawn(async move {
        loop {
            let ev = match handle.next().await {
                Some(PathEvent::Open) => {
                    let transport = endpoint
                        .active_transport()
                        .map(|t| t.as_str().to_string());
                    tracing::info!(
                        transport = transport.as_deref().unwrap_or("unknown"),
                        "p2p: channel OPEN for attempt {attempt}"
                    );
                    Some(HostEvent::Open { transport })
                }
                Some(PathEvent::Frame(frame)) => {
                    use base64::Engine;
                    Some(HostEvent::Frame {
                        data: base64::engine::general_purpose::STANDARD.encode(frame),
                    })
                }
                Some(PathEvent::Failed(reason)) => {
                    tracing::warn!("p2p: channel FAILED for attempt {attempt}: {reason}");
                    let _ = send_event(&state, &attempt, id, HostEvent::Failed { reason }).await;
                    break;
                }
                None => break,
            };
            if let Some(ev) = ev {
                // Channel closed (page gone) — stop pumping.
                if !send_event(&state, &attempt, id, ev).await {
                    break;
                }
            }
        }
        // Driver gone or page gone — drop the registration so p2p_send
        // fails fast instead of queueing into a dead channel. Guarded on
        // the token: a replacement `p2p_start` under the SAME attempt id
        // owns the registration now, and the old pump must leave it alone
        // (issue #15 F16).
        let mut sessions = state.sessions.lock().await;
        if sessions
            .get(&attempt)
            .is_some_and(|s| s.id == id)
        {
            sessions.remove(&attempt);
        }
    });
}

async fn send_event(state: &HostState, attempt: &str, id: u64, ev: HostEvent) -> bool {
    let sessions = state.sessions.lock().await;
    match sessions.get(attempt) {
        Some(s) if s.id == id => s.events.send(ev).is_ok(),
        _ => false,
    }
}

/// Apply the omtc answer blob (base64 SignalBlob). Once per attempt.
#[tauri::command]
pub async fn p2p_signal_in(
    state: tauri::State<'_, HostState>,
    window: tauri::WebviewWindow,
    attempt: String,
    blob: String,
) -> Result<(), String> {
    let key = attempt_key(window.label(), &attempt);
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&blob)
        .map_err(|e| format!("blob base64: {e}"))?;
    let parsed = omt_p2p::signal::decode(&bytes).map_err(|e| format!("blob: {e}"))?;
    // Clone out and drop the lock BEFORE awaiting: apply_remote round-trips
    // the driver task, and the map must never be blocked on channel work.
    let endpoint = {
        let sessions = state.inner().sessions.lock().await;
        sessions
            .get(&key)
            .ok_or_else(|| format!("unknown attempt {attempt:?}"))?
            .endpoint
            .clone()
    };
    // Bounded (2026-11-22): apply_remote can await internal channel work;
    // one stuck attempt must not pin a Tauri command forever (omta's own
    // deadline then abandons the round and closes the attempt).
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        endpoint.apply_remote(parsed),
    )
    .await
    {
        Ok(res) => res.map_err(|e| {
            tracing::warn!("p2p_signal_in: apply_remote failed for {attempt}: {e}");
            e.to_string()
        }),
        Err(_) => {
            tracing::warn!("p2p_signal_in: apply_remote timed out for {attempt}");
            Err("p2p signal apply timeout".into())
        }
    }
}

/// Send one ciphertext omt frame. Resolves only after the SCTP layer
/// accepted every fragment (FIFO per attempt).
#[tauri::command]
pub async fn p2p_send(
    state: tauri::State<'_, HostState>,
    window: tauri::WebviewWindow,
    attempt: String,
    frame: String,
) -> Result<(), String> {
    let key = attempt_key(window.label(), &attempt);
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&frame)
        .map_err(|e| format!("frame base64: {e}"))?;
    // Clone out and drop the lock BEFORE awaiting: send_frame resolves only
    // after SCTP acceptance and may legitimately park under backpressure —
    // it must never block the session map (other attempts, p2p_close).
    let endpoint = {
        let sessions = state.inner().sessions.lock().await;
        sessions
            .get(&key)
            .ok_or_else(|| format!("unknown attempt {attempt:?}"))?
            .endpoint
            .clone()
    };
    // Bounded (2026-11-22): send_frame parks in the driver's SCTP retry
    // queue when the path silently stops accepting writes; without this
    // deadline a single wedged channel held omta's per-session _sendQueue
    // forever (the terminal looked frozen to input). The caller falls back
    // to relay and replays the unacked frames, so a timeout loses nothing.
    match tokio::time::timeout(
        std::time::Duration::from_secs(4),
        endpoint.send_frame(bytes),
    )
    .await
    {
        Ok(res) => res.map_err(|e| e.to_string()),
        Err(_) => Err("p2p send timeout".into()),
    }
}

/// Ask this window's current direct channel to check its original path.
#[tauri::command]
pub async fn p2p_check_path(
    state: tauri::State<'_, HostState>,
    window: tauri::WebviewWindow,
    attempt: String,
) -> Result<(), String> {
    let sessions = state.inner().sessions.lock().await;
    if let Some(session) = sessions.get(&attempt_key(window.label(), &attempt)) {
        session.endpoint.check_path_after_handover();
    }
    Ok(())
}

/// Close an attempt (omta teardown invariant: any WS close code, session
/// detach, identity invalidation, window close → p2p_close).
#[tauri::command]
pub async fn p2p_close(
    state: tauri::State<'_, HostState>,
    window: tauri::WebviewWindow,
    attempt: String,
) -> Result<(), String> {
    let key = attempt_key(window.label(), &attempt);
    let session = state.inner().sessions.lock().await.remove(&key);
    if let Some(s) = session {
        s.endpoint.close().await;
    }
    Ok(())
}

/// Kept as a name-local alias: the implementation moved to
/// `endpoint::resolve_stun_addr` so the answering side (omtc-lib) honors
/// hostname `stun_public_addr`s identically.
use omt_p2p::endpoint::resolve_stun_addr as parse_stun_addr;
