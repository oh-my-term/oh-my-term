//! The admission lock spans credential checks and publication. Revocation takes
//! the same lock so a pending open cannot outlive removal of its profile.
use crate::ws_proxy_pending::Control;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

// Serialize local credential reads and connection admission with removal.
pub(crate) static LOCAL_CONNECTION_ADMISSION: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

pub(crate) struct Connection {
    pub(crate) tx: Control,
    pub(crate) pending: bool,
    pub(crate) device: Option<DeviceStream>,
}

pub(crate) struct DeviceStream {
    pub(crate) scope: String,
    pub(crate) sessions: Arc<Mutex<std::collections::HashSet<String>>>,
}

pub(crate) fn conns() -> &'static Mutex<HashMap<String, Connection>> {
    static CONNS: OnceLock<Mutex<HashMap<String, Connection>>> = OnceLock::new();
    CONNS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Default)]
struct DocGenState {
    generation: u64,
    queued_opens: HashMap<String, VecDeque<u64>>,
}

fn doc_state() -> &'static Mutex<DocGenState> {
    static DOC_STATE: OnceLock<Mutex<DocGenState>> = OnceLock::new();
    DOC_STATE.get_or_init(|| Mutex::new(DocGenState::default()))
}

pub(crate) fn record_open_generation(id: &str) -> u64 {
    let mut state = doc_state().lock().unwrap();
    let gen = state.generation;
    if !state.queued_opens.contains_key(id) && state.queued_opens.len() >= 256 {
        if let Some(evict) = state.queued_opens.keys().next().cloned() {
            state.queued_opens.remove(&evict);
        }
    }
    let queue = state.queued_opens.entry(id.to_owned()).or_default();
    if queue.len() >= 64 {
        queue.pop_front();
    }
    let stamped = if queue.iter().any(|&g| g < gen) {
        gen.saturating_sub(1)
    } else {
        gen
    };
    queue.push_back(stamped);
    stamped
}

pub(crate) fn wrap_invoke_handler<R, F>(
    handler: F,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static
where
    R: tauri::Runtime,
    F: Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if invoke.message.command() == "ws_proxy_open" {
            if let tauri::ipc::InvokeBody::Json(body) = invoke.message.payload() {
                if let Some(id) = body
                    .get("req")
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                {
                    record_open_generation(id);
                }
            }
        }
        handler(invoke)
    }
}

pub(crate) fn take_open_generation(id: &str) -> Option<u64> {
    let mut state = doc_state().lock().unwrap();
    let popped = state.queued_opens.get_mut(id).and_then(VecDeque::pop_front);
    if state.queued_opens.get(id).is_some_and(VecDeque::is_empty) {
        state.queued_opens.remove(id);
    }
    popped
}

pub(crate) fn verify_doc_generation(expected_gen: Option<u64>) -> Result<(), String> {
    let Some(expected) = expected_gen else {
        return Err("websocket open cancelled by page navigation".into());
    };
    let state = doc_state().lock().unwrap();
    if state.generation != expected {
        return Err("websocket open cancelled by page navigation".into());
    }
    Ok(())
}

pub(crate) fn close_all_connections() {
    // Lock order: `conns()` before `doc_state()`, matching `reserve_if` and `admit`.
    let mut map = conns().lock().unwrap();
    {
        let mut state = doc_state().lock().unwrap();
        state.generation = state.generation.saturating_add(1);
    }
    for conn in map.values_mut() {
        conn.tx.revoke("page navigated");
    }
}

pub(crate) fn close_connections_for_scope(scope_prefix: &str) {
    let prefix_with_sep = format!("{scope_prefix}~");
    for conn in conns().lock().unwrap().values_mut() {
        if conn.device.as_ref().is_some_and(|d| {
            d.scope == scope_prefix || d.scope.starts_with(&prefix_with_sep)
        }) {
            conn.tx.revoke("device removed");
        }
    }
}
