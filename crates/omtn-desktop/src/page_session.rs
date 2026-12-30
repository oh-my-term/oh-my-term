use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::omtn_agent;
pub use crate::omtn_page_session_core::{
    allows_page_session_navigation_url, build_bridge_init_script, constant_time_eq, generate_nonce, guess_mime_from_filename, now_ms,
    sanitize_download_filename, sanitize_page_id, sanitize_partition, sha256_hex, url_origin,
    validate_page_url, InjectedScriptInfo, PageBounds, PageDownloadRecord, PageSessionSummary,
    ScriptAuditEntry, DEFAULT_ACTION_TIMEOUT_MS, MAX_ACTION_TIMEOUT_MS, MAX_DOWNLOAD_READ_BYTES,
    MAX_INJECTED_SCRIPTS_PER_PAGE, MAX_INJECT_SCRIPT_BYTES, MAX_PAGES_PER_WINDOW,
    MAX_REPORT_PAYLOAD_BYTES, MAX_UPLOAD_FILE_BYTES,
};

static PAGE_POPUP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Number of consecutive `page_session_action` timeouts before a page
/// session's JS<->Rust IPC bridge is marked unhealthy.
const BRIDGE_UNHEALTHY_TIMEOUT_THRESHOLD: u32 = 2;
/// Timeout for a single lightweight bridge liveness probe.
const BRIDGE_PROBE_TIMEOUT_MS: u64 = 1_200;
/// Total verification window after a soft `location.reload()` before escalating
/// to an in-place webview rebuild.
const RELOAD_PROBE_WINDOW_MS: u64 = 3_000;
/// Maximum time `page_session_rebuild` waits for the recreated webview's bridge
/// to answer before restoring bounds visibly anyway.
const REBUILD_READY_WAIT_MS: u64 = 2_500;
/// Maximum time a hidden popup that never started a download may linger.
const POPUP_IDLE_TTL_SECS: u64 = 45;
/// Maximum time a hidden download popup may linger if `DownloadEvent::Finished`
/// never fires (e.g. cancelled or stalled transfer).
const POPUP_DOWNLOAD_MAX_TTL_SECS: u64 = 600;

use sha2::{Digest, Sha256};
use tauri::{LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::oneshot;
use url::Url;

struct StoredScript {
    info: InjectedScriptInfo,
    code: String,
}

#[derive(Debug, Clone, Default)]
struct BridgeHealth {
    consecutive_timeouts: u32,
    unhealthy: bool,
    last_reply_ms: u64,
    last_timeout_ms: u64,
    in_flight_approval_actions: u32,
}

impl BridgeHealth {
    fn record_reply(&mut self, ts_ms: u64) {
        self.consecutive_timeouts = 0;
        self.unhealthy = false;
        self.last_reply_ms = ts_ms;
    }

    fn record_timeout(&mut self, ts_ms: u64) -> (u32, bool) {
        self.consecutive_timeouts = self.consecutive_timeouts.saturating_add(1);
        self.last_timeout_ms = ts_ms;
        if self.consecutive_timeouts >= BRIDGE_UNHEALTHY_TIMEOUT_THRESHOLD {
            self.unhealthy = true;
        }
        (self.consecutive_timeouts, self.unhealthy)
    }

    fn reset_for_rebuild(&mut self) {
        self.consecutive_timeouts = 0;
        self.unhealthy = false;
        self.in_flight_approval_actions = 0;
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn should_escalate_auto_recovery(
        &self,
        page_state: &str,
        action: &str,
        probe_responded: bool,
    ) -> bool {
        if probe_responded || !self.unhealthy {
            return false;
        }
        // Do not pull the webview out from under an actively running approval/YOLO
        // action unless no approval action is mid-flight.
        if self.in_flight_approval_actions > 0 {
            return false;
        }
        let _ = (page_state, action);
        true
    }
}

struct RebuildSnapshot {
    page_id: String,
    url: String,
    yolo: bool,
    partition: String,
    ephemeral_salt: String,
    rules: serde_json::Value,
    zoom: f64,
    last_bounds: PageBounds,
    download_dir: std::path::PathBuf,
    popup_labels: Vec<String>,
}

struct PageEntry {
    page_id: String,
    webview_label: String,
    parent_window: String,
    nonce: String,
    url: String,
    title: String,
    yolo: bool,
    partition: String,
    ephemeral_salt: String,
    ephemeral_dir: Option<std::path::PathBuf>,
    rules: serde_json::Value,
    state: String,
    auto_approved_count: u64,
    visible: bool,
    standalone: bool,
    zoom: f64,
    last_bounds: PageBounds,
    scripts: HashMap<String, StoredScript>,
    script_audit: Vec<ScriptAuditEntry>,
    downloads: Vec<PageDownloadRecord>,
    pending_download_dest: HashMap<String, std::path::PathBuf>,
    download_dir: std::path::PathBuf,
    popup_labels: Vec<String>,
    health: BridgeHealth,
}

#[derive(Default)]
pub struct PageSessionState {
    entries: Mutex<HashMap<String, PageEntry>>, // keyed by webview_label
    by_owner_and_page: Mutex<HashMap<(String, String), String>>, // (parent_window, page_id) -> webview_label
    pending: Mutex<HashMap<(String, String), oneshot::Sender<serde_json::Value>>>, // (webview_label, request_id)
    /// Per-label async mutex so concurrent `page_session_open` / `rebuild` /
    /// `close` calls for the same `(parent_window, page_id)` serialize instead
    /// of racing into `WebviewWindowBuilder::build()` with a duplicate label.
    open_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Labels currently being destroyed programmatically via
    /// `remove_child_webview` or `rebuild_page_session_inner` so the window's
    /// `CloseRequested` handler lets the teardown proceed instead of calling
    /// `api.prevent_close()`.
    allowing_close: Mutex<HashSet<String>>,
}

impl PageSessionState {
    pub fn new() -> Self {
        Self::default()
    }

    fn open_lock_for(&self, label: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.open_locks.lock().unwrap();
        locks
            .entry(label.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn allow_close(&self, label: &str) {
        self.allowing_close.lock().unwrap().insert(label.to_string());
    }

    fn clear_allow_close(&self, label: &str) {
        self.allowing_close.lock().unwrap().remove(label);
    }

    fn is_close_allowed(&self, label: &str) -> bool {
        self.allowing_close.lock().unwrap().contains(label)
    }

    fn record_bridge_reply(&self, label: &str, ts_ms: u64) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.health.record_reply(ts_ms);
        }
    }

    fn record_bridge_timeout(&self, label: &str, ts_ms: u64) -> (u32, bool) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.health.record_timeout(ts_ms)
        } else {
            (0, false)
        }
    }

    fn is_bridge_unhealthy(&self, label: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .get(label)
            .map(|e| e.health.unhealthy)
            .unwrap_or(false)
    }

    fn last_bridge_reply_ms(&self, label: &str) -> u64 {
        self.entries
            .lock()
            .unwrap()
            .get(label)
            .map(|e| e.health.last_reply_ms)
            .unwrap_or(0)
    }

    fn begin_approval_action(&self, label: &str) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.health.in_flight_approval_actions =
                entry.health.in_flight_approval_actions.saturating_add(1);
        }
    }

    fn end_approval_action(&self, label: &str) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.health.in_flight_approval_actions =
                entry.health.in_flight_approval_actions.saturating_sub(1);
        }
    }

    fn drop_pending_for_label(&self, label: &str) -> usize {
        let mut pending = self.pending.lock().unwrap();
        let before = pending.len();
        pending.retain(|(l, _), _| l != label);
        before.saturating_sub(pending.len())
    }

    fn take_popup_labels(&self, label: &str) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .get_mut(label)
            .map(|e| std::mem::take(&mut e.popup_labels))
            .unwrap_or_default()
    }

    fn remove_popup_label(&self, label: &str, popup_label: &str) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.popup_labels.retain(|l| l != popup_label);
        }
    }

    fn prepare_entry_for_rebuild(
        &self,
        label: &str,
        override_url: Option<&str>,
    ) -> Result<RebuildSnapshot, String> {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return Err("page session entry missing".to_string());
        };
        let target_url = match override_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(u) => validate_page_url(u)?.to_string(),
            None => entry.url.clone(),
        };
        let popup_labels = std::mem::take(&mut entry.popup_labels);
        entry.pending_download_dest.clear();
        // Keep persistent scripts for automatic re-injection on `on_child_page_loaded`,
        // dropping one-shot scripts from the dead document.
        entry.scripts.retain(|_, s| s.info.persist);
        Ok(RebuildSnapshot {
            page_id: entry.page_id.clone(),
            url: target_url,
            yolo: entry.yolo,
            partition: entry.partition.clone(),
            ephemeral_salt: entry.ephemeral_salt.clone(),
            rules: entry.rules.clone(),
            zoom: entry.zoom,
            last_bounds: entry.last_bounds.clone(),
            download_dir: entry.download_dir.clone(),
            popup_labels,
        })
    }

    fn swap_nonce_for_rebuild(
        &self,
        label: &str,
        new_nonce: &str,
        target_url: &str,
    ) -> Result<String, String> {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return Err("page session entry missing".to_string());
        };
        let old_nonce = std::mem::replace(&mut entry.nonce, new_nonce.to_string());
        entry.url = target_url.to_string();
        entry.state = "loading".to_string();
        entry.health.reset_for_rebuild();
        Ok(old_nonce)
    }

    fn restore_nonce_after_rebuild_failure(&self, label: &str, old_nonce: &str) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(label) {
            entry.nonce = old_nonce.to_string();
        }
    }
}

pub fn make_child_webview_label(parent_window: &str, page_id: &str) -> String {
    let clean_parent: String = parent_window
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("page-{clean_parent}-{page_id}")
}

#[cfg(any(test, target_os = "macos"))]
pub fn page_data_store_identifier(profile_id: &str) -> [u8; 16] {
    page_data_store_identifier_for_partition(profile_id, "default", "")
}

#[cfg(any(test, target_os = "macos"))]
pub fn page_data_store_identifier_for_partition(
    profile_id: &str,
    partition: &str,
    ephemeral_salt: &str,
) -> [u8; 16] {
    let key = match partition {
        "default" | "" => format!("omtn-desktop-page-webview:{profile_id}"),
        "ephemeral" => format!("omtn-desktop-page-webview:{profile_id}:ephemeral:{ephemeral_salt}"),
        other => format!("omtn-desktop-page-webview:{profile_id}:part:{other}"),
    };
    let digest = Sha256::digest(key.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

#[cfg(not(target_os = "macos"))]
fn page_webview_data_dir(
    app: &tauri::AppHandle,
    profile_id: &str,
    partition: &str,
    ephemeral_salt: &str,
) -> Result<(std::path::PathBuf, Option<std::path::PathBuf>), String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("profiles")
        .join(profile_id);
    let (dir, cleanup) = match partition {
        "default" | "" => (base.join("page-webview"), None),
        "ephemeral" => {
            let d = base.join("page-webview-ephemeral").join(ephemeral_salt);
            (d.clone(), Some(d))
        }
        other => (base.join(format!("page-webview-{other}")), None),
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok((dir, cleanup))
}

fn page_download_dir(
    app: &tauri::AppHandle,
    profile_id: &str,
    page_id: &str,
) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("profiles")
        .join(profile_id)
        .join("page-downloads")
        .join(page_id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

fn is_temp_download_filename(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with(".crdownload")
        || name.ends_with(".download")
        || name.ends_with(".part")
        || name.ends_with(".tmp")
}

fn resolve_finished_download_path(
    explicit_path: Option<std::path::PathBuf>,
    url: &str,
    pending: &mut HashMap<String, std::path::PathBuf>,
    download_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    // Always remove any exact-URL entry first so completed downloads never leak.
    let pending_exact = pending.remove(url);
    if let Some(p) = explicit_path.filter(|p| !p.as_os_str().is_empty()) {
        return Some(p);
    }
    if let Some(p) = pending_exact {
        return Some(p);
    }
    // HTTP 302 redirects can cause `Requested` and `Finished` URLs to differ;
    // when exactly one download is in-flight for this page session, match it.
    if pending.len() == 1 {
        if let Some(only_key) = pending.keys().next().cloned() {
            if let Some(p) = pending.remove(&only_key) {
                return Some(p);
            }
        }
    }
    // Last-resort fallback: newest completed non-temp file in `download_dir`.
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(download_dir) {
        for item in entries.flatten() {
            let path = item.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_temp_download_filename(name) {
                continue;
            }
            if let Ok(meta) = item.metadata() {
                let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
                    best = Some((mtime, path));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn list_downloads_merging_disk(
    in_memory: &[PageDownloadRecord],
    download_dir: &std::path::Path,
) -> Vec<PageDownloadRecord> {
    let mut out = in_memory.to_vec();
    let mut seen: HashSet<String> = out.iter().map(|r| r.path.clone()).collect();
    let mut disk_extras: Vec<(u64, PageDownloadRecord)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(download_dir) {
        for item in entries.flatten() {
            let path = item.path();
            if !path.is_file() {
                continue;
            }
            let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_temp_download_filename(filename) {
                continue;
            }
            let path_str = path.to_string_lossy().to_string();
            if seen.contains(&path_str) {
                continue;
            }
            seen.insert(path_str.clone());
            let meta = item.metadata().ok();
            let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime_ms = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or_else(now_ms);
            disk_extras.push((
                mtime_ms,
                PageDownloadRecord {
                    id: format!("disk_{}", sanitize_download_filename(filename)),
                    filename: filename.to_string(),
                    path: path_str,
                    url: String::new(),
                    size_bytes,
                    success: true,
                    completed_at_ms: mtime_ms,
                },
            ));
        }
    }
    disk_extras.sort_by_key(|(ts, _)| *ts);
    for (_, rec) in disk_extras {
        out.push(rec);
    }
    if out.len() > 50 {
        let excess = out.len() - 50;
        out.drain(0..excess);
    }
    out
}

/// Schedule asynchronous destruction of a helper popup window so teardown never
/// runs re-entrantly inside a WebKit `WKDownloadDelegate` callback.
fn schedule_popup_destroy(app: tauri::AppHandle, popup_label: String) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(popup_win) = app.get_webview_window(&popup_label) {
            let _ = popup_win.destroy();
        }
    });
}

/// On macOS, `webView:createWebViewWithConfiguration:` shallow-copies the opener's
/// `WKWebViewConfiguration`, so `target_configuration.userContentController` points
/// to the **same** `WKUserContentController` instance as the opener Page Session.
/// When wry later drops the popup `InnerWebView` (e.g. after a download finishes),
/// `InnerWebView::drop` calls `removeScriptMessageHandlerForName:@"ipc"` on that
/// shared controller — permanently killing the opener's `page_session_report` IPC
/// bridge! Replacing `userContentController` with a fresh instance keeps the exact
/// `WKWebViewConfiguration` pointer (and its cookies / `WKWebsiteDataStore` /
/// `WKProcessPool`) required by WebKit while isolating popup teardown from the
/// opener's IPC channel.
#[cfg(target_os = "macos")]
fn isolate_macos_popup_user_content_controller(features: &tauri::webview::NewWindowFeatures) {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send, sel};

    let cfg_ptr = Retained::as_ptr(&features.opener().target_configuration) as *const AnyObject;
    if cfg_ptr.is_null() {
        return;
    }
    unsafe {
        let cfg: &AnyObject = &*cfg_ptr;
        let sel_set_ucc = sel!(setUserContentController:);
        let has_setter: Bool = msg_send![cfg, respondsToSelector: sel_set_ucc];
        if !has_setter.as_bool() {
            return;
        }
        let fresh_ucc: Option<Retained<AnyObject>> =
            msg_send![class!(WKUserContentController), new];
        if let Some(ucc) = fresh_ucc {
            let ucc_ptr: *const AnyObject = Retained::as_ptr(&ucc);
            let _: () = msg_send![cfg, setUserContentController: ucc_ptr];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn isolate_macos_popup_user_content_controller(_features: &tauri::webview::NewWindowFeatures) {}

#[allow(clippy::too_many_arguments)]
fn handle_page_download_event(
    app: &tauri::AppHandle,
    state: &Arc<PageSessionState>,
    download_dir: &std::path::Path,
    child_label: &str,
    parent_label: &str,
    page_id: &str,
    popup_ctx: Option<(&str, &Arc<AtomicBool>, &Arc<AtomicBool>)>,
    event: tauri::webview::DownloadEvent<'_>,
) -> bool {
    match event {
        tauri::webview::DownloadEvent::Requested { url, destination } => {
            if let Some((_, started_flag, _)) = popup_ctx {
                started_flag.store(true, Ordering::Relaxed);
            }
            let raw_name = destination
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_else(|| {
                    url.path_segments()
                        .and_then(|mut s| s.next_back())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("download.bin")
                });
            let safe_name = sanitize_download_filename(raw_name);
            let mut target = download_dir.join(&safe_name);
            if target.exists() {
                target = download_dir.join(format!("{}-{}", now_ms(), safe_name));
            }
            *destination = target.clone();
            if let Some(entry) = state.entries.lock().unwrap().get_mut(child_label) {
                entry.pending_download_dest.insert(url.to_string(), target.clone());
            }
            crate::emit_to_window(
                app,
                parent_label,
                "omt-page-event",
                serde_json::json!({
                    "page_id": page_id,
                    "kind": "download_started",
                    "payload": {
                        "filename": safe_name,
                        "path": target.to_string_lossy().to_string(),
                        "url": url.to_string(),
                        "started_at_ms": now_ms(),
                    },
                }),
            );
            true
        }
        tauri::webview::DownloadEvent::Finished { url, path, success } => {
            let resolved = {
                let mut entries = state.entries.lock().unwrap();
                entries.get_mut(child_label).and_then(|e| {
                    resolve_finished_download_path(
                        path,
                        url.as_str(),
                        &mut e.pending_download_dest,
                        download_dir,
                    )
                })
            };
            if let Some(final_path) = resolved {
                let filename = final_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("download.bin")
                    .to_string();
                let size_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
                let rec = PageDownloadRecord {
                    id: format!("dl_{}_{}", now_ms(), &generate_nonce()[..8]),
                    filename,
                    path: final_path.to_string_lossy().to_string(),
                    url: url.to_string(),
                    size_bytes,
                    success,
                    completed_at_ms: now_ms(),
                };
                if let Some(entry) = state.entries.lock().unwrap().get_mut(child_label) {
                    entry.downloads.retain(|existing| existing.path != rec.path);
                    entry.downloads.push(rec.clone());
                    if entry.downloads.len() > 50 {
                        entry.downloads.remove(0);
                    }
                }
                crate::emit_to_window(
                    app,
                    parent_label,
                    "omt-page-event",
                    serde_json::json!({
                        "page_id": page_id,
                        "kind": "download_finished",
                        "payload": rec,
                    }),
                );
            }
            // Auto-destroy hidden helper popup windows once their download finishes,
            // deferred off the delegate callback stack so WebKit finishes cleanup first.
            if let Some((popup_label, _, finished_flag)) = popup_ctx {
                finished_flag.store(true, Ordering::Relaxed);
                state.remove_popup_label(child_label, popup_label);
                schedule_popup_destroy(app.clone(), popup_label.to_string());
            }
            true
        }
        _ => true,
    }
}

pub fn page_session_user_agent() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3 Safari/605.1.15"
    }
    #[cfg(target_os = "windows")]
    {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3 Safari/605.1.15"
    }
}

fn require_business_window(window: &tauri::Webview) -> Result<(), String> {
    let label = window.label();
    if label == "main" || label.starts_with("terminal-") {
        Ok(())
    } else {
        Err(format!(
            "page sessions are not permitted in window `{label}`"
        ))
    }
}

/// Build the per-webview initialization script installed BEFORE page scripts run.
/// - Secret `NONCE` lives strictly inside the IIFE closure and is NEVER exposed on `window`.
/// - Exposes a safe, rate-limited `window.__omt = Object.freeze({ emit(name, payload), pageId, version: 1 })`
///   bridge for injected probes to push `page_script_event` onto Osan's event bus.
/// - Includes the built-in Human Intervention Probe (state machine: idle -> pending_intervention -> resolved),
///   DOM idle detector (`page_dom_idle`), error capture (`page_error`), structured DOM tree snapshotter
///   (with Shadow DOM piercing + `intervention_score` + `since` diff), and hard-coded YOLO safety boundaries.
/// Compute the macOS AppKit `NSRect` (global Cocoa points, origin bottom-left,
/// +Y upward) for a docked Page Session child window inside its parent window's
/// `contentView` screen rect.
///
/// Computing directly from the parent `NSWindow`'s `contentView` screen rect
/// avoids `tao`'s `LogicalPosition` scale-factor round-trip, which drifts when
/// a child window was parked off-screen or when the parent sits on a secondary
/// display (including displays below the primary monitor with negative Cocoa Y)
/// or across mixed-DPI monitors.
#[allow(dead_code)]
fn compute_macos_docked_ns_rect(
    content_origin_x: f64,
    content_origin_y: f64,
    content_height: f64,
    bounds: &PageBounds,
) -> (f64, f64, f64, f64) {
    let x = content_origin_x + bounds.x.max(0.0);
    let w = bounds.width.max(1.0);
    let h = bounds.height.max(1.0);
    let y = content_origin_y + content_height - bounds.y.max(0.0) - h;
    (x, y, w, h)
}

fn compute_overlay_screen_pos(
    app: &tauri::AppHandle,
    parent_label: &str,
    bounds: &PageBounds,
) -> (f64, f64) {
    if let Some(parent) = app.get_window(parent_label) {
        if let (Ok(pos), Ok(scale)) = (parent.inner_position(), parent.scale_factor()) {
            if scale.is_finite() && scale > 0.0 {
                return (
                    f64::from(pos.x) / scale + bounds.x.max(0.0),
                    f64::from(pos.y) / scale + bounds.y.max(0.0),
                );
            }
        }
    }
    (bounds.x.max(0.0), bounds.y.max(0.0))
}

/// On macOS, `NSWindowOcclusionState` reports occluded (`document.hidden === true`)
/// whenever a page window is hidden (`orderOut:`), parked off-screen, covered by
/// another window, or while the Mac screen is locked (`CGSSessionScreenIsLocked`).
/// WebKit then suppresses `requestAnimationFrame` and throttles timers, stalling
/// heavy SPAs like Gemini during bootstrap (`readyState: "loading"`, `bodyLen: 0`).
///
/// Empirical mbp (macOS 27 arm64) verification across modes:
/// 1. `orderOut:` (`visible: false`) -> `nsVis=false, occVis=false, hidden=true` (stalls SPA)
/// 2. Off-screen `orderBack:` alone (`x = maxX + 10000`) -> `nsVis=true, occVis=false, hidden=true`
/// 3. On-screen `alphaValue = 0.01` + `orderBack:` alone -> `nsVis=true, occVis=false, hidden=true`
/// 4. Off-screen `orderBack:` + `ignoresMouseEvents = true` + disabling WebKit's
///    window occlusion detection (`_setWindowOcclusionDetectionEnabled:NO`) and
///    hidden-page timer/process suppression -> `nsVis=true, hidden=false, visibilityState="visible"`
///    with full `rAF` execution even off-screen and even while the Mac screen is locked.
///
/// Every private WebKit selector is guarded by `respondsToSelector:` so a future
/// macOS WebKit change degrades cleanly instead of crashing.
/// Excluded from `app-store` builds so App Store static analysis never flags
/// private WebKit selector literals.
#[cfg(all(target_os = "macos", not(feature = "app-store")))]
fn configure_macos_page_webview_unthrottled(child_win: &tauri::WebviewWindow) {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{msg_send, sel};

    let _ = child_win.with_webview(|platform_wv| unsafe {
        let wv_ptr = platform_wv.inner().cast::<AnyObject>();
        if wv_ptr.is_null() {
            return;
        }
        let wv: &AnyObject = &*wv_ptr;
        let sel_occ = sel!(_setWindowOcclusionDetectionEnabled:);
        let has_occ: Bool = msg_send![wv, respondsToSelector: sel_occ];
        if has_occ.as_bool() {
            let _: () = msg_send![wv, _setWindowOcclusionDetectionEnabled: Bool::NO];
        }
        let cfg: *mut AnyObject = msg_send![wv, configuration];
        if cfg.is_null() {
            return;
        }
        let prefs: *mut AnyObject = msg_send![&*cfg, preferences];
        if prefs.is_null() {
            return;
        }
        let prefs_ref: &AnyObject = &*prefs;
        let sel_suppress = sel!(_setPageVisibilityBasedProcessSuppressionEnabled:);
        let has_suppress: Bool = msg_send![prefs_ref, respondsToSelector: sel_suppress];
        if has_suppress.as_bool() {
            let _: () = msg_send![prefs_ref, _setPageVisibilityBasedProcessSuppressionEnabled: Bool::NO];
        }
        let sel_throttle = sel!(_setHiddenPageDOMTimerThrottlingEnabled:);
        let has_throttle: Bool = msg_send![prefs_ref, respondsToSelector: sel_throttle];
        if has_throttle.as_bool() {
            let _: () = msg_send![prefs_ref, _setHiddenPageDOMTimerThrottlingEnabled: Bool::NO];
        }
        let sel_auto_inc = sel!(_setHiddenPageDOMTimerThrottlingAutoIncreases:);
        let has_auto_inc: Bool = msg_send![prefs_ref, respondsToSelector: sel_auto_inc];
        if has_auto_inc.as_bool() {
            let _: () = msg_send![prefs_ref, _setHiddenPageDOMTimerThrottlingAutoIncreases: Bool::NO];
        }
    });
}

#[cfg(not(all(target_os = "macos", not(feature = "app-store"))))]
fn configure_macos_page_webview_unthrottled(_child_win: &tauri::WebviewWindow) {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageWindowAction {
    ParkBackground,
    ShowStandalone { focus: bool },
    AttachDocked { focus: bool },
}

fn plan_page_window_action(
    bounds: &PageBounds,
    parent_visible: bool,
    parent_minimized: bool,
    parent_focused: bool,
) -> PageWindowAction {
    if !bounds.visible || bounds.width < 4.0 || bounds.height < 4.0 {
        return PageWindowAction::ParkBackground;
    }
    if bounds.standalone {
        return PageWindowAction::ShowStandalone { focus: true };
    }
    if !parent_visible || parent_minimized {
        return PageWindowAction::ParkBackground;
    }
    PageWindowAction::AttachDocked {
        focus: bounds.focus && parent_focused,
    }
}

#[cfg(target_os = "macos")]
fn configure_macos_window_role_ns(ns_win: &objc2_app_kit::NSWindow, standalone: bool) {
    use objc2_app_kit::{NSWindowCollectionBehavior, NSWindowTabbingMode};

    if standalone {
        ns_win.setExcludedFromWindowsMenu(false);
        ns_win.setCollectionBehavior(NSWindowCollectionBehavior::Default);
        ns_win.setHasShadow(true);
    } else {
        // Keep docked and background-parked Page Session windows invisible to
        // Mission Control, App Exposé, Stage Manager, Cmd+`, and the Window menu,
        // while allowing them to accompany a macOS Fullscreen parent Space.
        ns_win.setExcludedFromWindowsMenu(true);
        ns_win.setTabbingMode(NSWindowTabbingMode::Disallowed);
        ns_win.setHasShadow(false);
        ns_win.setCollectionBehavior(
            NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
    }
}

#[cfg(target_os = "macos")]
fn configure_macos_page_window_role(child_win: &tauri::WebviewWindow, standalone: bool) {
    use objc2_app_kit::NSWindow;

    let win_clone = child_win.clone();
    let _ = child_win.with_webview(move |_| {
        let Ok(raw_win) = win_clone.ns_window() else {
            return;
        };
        let ns_win_ptr = raw_win.cast::<NSWindow>();
        if ns_win_ptr.is_null() {
            return;
        }
        // SAFETY: executing on the AppKit main thread via `with_webview`, and
        // `win_clone` keeps the `NSWindow` alive for the duration of this closure.
        let ns_win: &NSWindow = unsafe { &*ns_win_ptr };
        configure_macos_window_role_ns(ns_win, standalone);
    });
}

#[cfg(not(target_os = "macos"))]
fn configure_macos_page_window_role(_child_win: &tauri::WebviewWindow, _standalone: bool) {}

#[cfg(target_os = "macos")]
fn park_ns_window_offscreen(ns_win: &objc2_app_kit::NSWindow, mtm: objc2::MainThreadMarker) {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::{NSPoint, NSRect};

    if let Some(parent_ns) = ns_win.parentWindow() {
        parent_ns.removeChildWindow(ns_win);
    }
    configure_macos_window_role_ns(ns_win, false);
    let screens = NSScreen::screens(mtm);
    let mut max_x: f64 = 1440.0;
    for screen in screens.iter() {
        let vf = screen.visibleFrame();
        let right = vf.origin.x + vf.size.width;
        if right.is_finite() && right > max_x {
            max_x = right;
        }
    }
    let mut frame: NSRect = ns_win.frame();
    if frame.size.width < 320.0 {
        frame.size.width = 1280.0;
    }
    if frame.size.height < 200.0 {
        frame.size.height = 800.0;
    }
    frame.origin = NSPoint::new(max_x + 10_000.0, 0.0);
    ns_win.setIgnoresMouseEvents(true);
    ns_win.setAlphaValue(1.0);
    ns_win.setFrame_display(frame, false);
    ns_win.orderBack(None);
}

/// Park a background (`visible: false`) Page Session window without killing WebKit's
/// active rendering pipeline on macOS: place it 10,000pt past the rightmost screen,
/// mark it transient/excluded from window lists & Exposé, disable shadows and mouse
/// hit-testing (`ignoresMouseEvents = true`), and order it to the back (`orderBack:`)
/// without stealing focus.
#[cfg(target_os = "macos")]
fn park_page_window_background(child_win: &tauri::WebviewWindow) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSWindow;

    let win_clone = child_win.clone();
    child_win
        .with_webview(move |_| {
            let Some(mtm) = MainThreadMarker::new() else {
                let _ = win_clone.hide();
                return;
            };
            let Ok(raw_win) = win_clone.ns_window() else {
                let _ = win_clone.hide();
                return;
            };
            let ns_win_ptr = raw_win.cast::<NSWindow>();
            if ns_win_ptr.is_null() {
                let _ = win_clone.hide();
                return;
            }
            // SAFETY: executing on the AppKit main thread via `with_webview`, and
            // `win_clone` keeps the `NSWindow` alive for the duration of this closure.
            let ns_win: &NSWindow = unsafe { &*ns_win_ptr };
            park_ns_window_offscreen(ns_win, mtm);
        })
        .map_err(|e| format!("background park failed: {e}"))?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn park_page_window_background(child_win: &tauri::WebviewWindow) -> Result<(), String> {
    child_win.hide().map_err(|e| format!("hide failed: {e}"))
}

#[cfg(target_os = "macos")]
fn restore_page_window_foreground(child_win: &tauri::WebviewWindow) {
    use objc2_app_kit::NSWindow;

    let win_clone = child_win.clone();
    let _ = child_win.with_webview(move |_| {
        let Ok(raw_win) = win_clone.ns_window() else {
            return;
        };
        let ns_win_ptr = raw_win.cast::<NSWindow>();
        if ns_win_ptr.is_null() {
            return;
        }
        // SAFETY: executing on the AppKit main thread via `with_webview`, and
        // `win_clone` keeps the `NSWindow` alive for the duration of this closure.
        let ns_win: &NSWindow = unsafe { &*ns_win_ptr };
        ns_win.setIgnoresMouseEvents(false);
        ns_win.setAlphaValue(1.0);
    });
}

#[cfg(not(target_os = "macos"))]
fn restore_page_window_foreground(_child_win: &tauri::WebviewWindow) {}

#[cfg(target_os = "macos")]
fn detach_page_window_from_parent(child_win: &tauri::WebviewWindow) {
    use objc2_app_kit::NSWindow;

    let win_clone = child_win.clone();
    let _ = child_win.with_webview(move |_| {
        let Ok(raw_child) = win_clone.ns_window() else {
            return;
        };
        let child_ptr = raw_child.cast::<NSWindow>();
        if child_ptr.is_null() {
            return;
        }
        // SAFETY: executing on the AppKit main thread via `with_webview`, and
        // `win_clone` keeps the `NSWindow` alive for the duration of this closure.
        let child_ns: &NSWindow = unsafe { &*child_ptr };
        if let Some(parent_ns) = child_ns.parentWindow() {
            parent_ns.removeChildWindow(child_ns);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn detach_page_window_from_parent(_child_win: &tauri::WebviewWindow) {}

#[cfg(target_os = "macos")]
fn apply_macos_docked_frame_and_attach(
    app: &tauri::AppHandle,
    parent_label: &str,
    child_win: &tauri::WebviewWindow,
    bounds: &PageBounds,
) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSWindow, NSWindowOrderingMode};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let Some(parent_win) = app.get_webview_window(parent_label) else {
        let _ = park_page_window_background(child_win);
        return;
    };
    let child_clone = child_win.clone();
    let bounds_owned = bounds.clone();
    let _ = child_win.with_webview(move |_| {
        let (Ok(raw_parent), Ok(raw_child)) = (parent_win.ns_window(), child_clone.ns_window())
        else {
            return;
        };
        let parent_ptr = raw_parent.cast::<NSWindow>();
        let child_ptr = raw_child.cast::<NSWindow>();
        if parent_ptr.is_null() || child_ptr.is_null() || std::ptr::eq(parent_ptr, child_ptr) {
            return;
        }
        // SAFETY: executing on the AppKit main thread via `with_webview`, and both
        // `parent_win` and `child_clone` keep their `NSWindow` alive for this closure.
        let (parent_ns, child_ns) = unsafe { (&*parent_ptr, &*child_ptr) };
        if !parent_ns.isVisible() || parent_ns.isMiniaturized() {
            if let Some(mtm) = MainThreadMarker::new() {
                park_ns_window_offscreen(child_ns, mtm);
            } else {
                let _ = child_clone.hide();
            }
            return;
        }
        let content_rect = if let Some(cv) = parent_ns.contentView() {
            let win_rect = cv.convertRect_toView(cv.bounds(), None);
            parent_ns.convertRectToScreen(win_rect)
        } else {
            parent_ns.frame()
        };
        let (x, y, w, h) = compute_macos_docked_ns_rect(
            content_rect.origin.x,
            content_rect.origin.y,
            content_rect.size.height,
            &bounds_owned,
        );
        let target_rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        configure_macos_window_role_ns(child_ns, false);
        child_ns.setIgnoresMouseEvents(false);
        child_ns.setAlphaValue(1.0);
        child_ns.setFrame_display(target_rect, true);
        let already_attached = child_ns
            .parentWindow()
            .map(|cur| std::ptr::eq(&*cur as *const NSWindow, parent_ptr))
            .unwrap_or(false);
        if !already_attached {
            if let Some(old_parent) = child_ns.parentWindow() {
                old_parent.removeChildWindow(child_ns);
            }
            // Remove any prior off-screen Space ordering (e.g. from `park_ns_window_offscreen`)
            // synchronously before attaching so WindowServer always moves the child into
            // `parent_ns`'s current Space (including macOS Fullscreen Spaces).
            child_ns.orderOut(None);
            unsafe {
                parent_ns.addChildWindow_ordered(child_ns, NSWindowOrderingMode::Above);
            }
        } else {
            // Already attached to `parent_ns`: ensure it stays ordered strictly above
            // `parent_ns` (never `orderFront:`, which would float it over other apps).
            child_ns.orderWindow_relativeTo(NSWindowOrderingMode::Above, parent_ns.windowNumber());
        }
    });
}

fn apply_bounds(
    app: &tauri::AppHandle,
    parent_label: &str,
    child_win: &tauri::WebviewWindow,
    bounds: &PageBounds,
    prev_standalone: Option<bool>,
) -> Result<(), String> {
    let (parent_visible, parent_minimized, parent_focused) = app
        .get_window(parent_label)
        .map(|p| {
            (
                p.is_visible().unwrap_or(true),
                p.is_minimized().unwrap_or(false),
                p.is_focused().unwrap_or(false),
            )
        })
        .unwrap_or((false, false, false));

    match plan_page_window_action(bounds, parent_visible, parent_minimized, parent_focused) {
        PageWindowAction::ParkBackground => {
            detach_page_window_from_parent(child_win);
            park_page_window_background(child_win)?;
            Ok(())
        }
        PageWindowAction::ShowStandalone { focus } => {
            detach_page_window_from_parent(child_win);
            restore_page_window_foreground(child_win);
            configure_macos_page_window_role(child_win, true);
            if prev_standalone != Some(true) {
                let _ = child_win.set_decorations(true);
                let _ = child_win.set_shadow(true);
                let _ = child_win.set_resizable(true);
                let _ = child_win.set_skip_taskbar(false);
            }
            let (abs_x, abs_y) = compute_overlay_screen_pos(app, parent_label, bounds);
            child_win
                .set_position(LogicalPosition::new(abs_x, abs_y))
                .map_err(|e| format!("set_position failed: {e}"))?;
            child_win
                .set_size(LogicalSize::new(
                    bounds.width.max(1.0),
                    bounds.height.max(1.0),
                ))
                .map_err(|e| format!("set_size failed: {e}"))?;
            let _ = child_win.unminimize();
            child_win.show().map_err(|e| format!("show failed: {e}"))?;
            if focus {
                let _ = child_win.set_focus();
            }
            Ok(())
        }
        PageWindowAction::AttachDocked { focus } => {
            if prev_standalone != Some(false) {
                let _ = child_win.set_decorations(false);
                let _ = child_win.set_shadow(false);
                let _ = child_win.set_resizable(false);
                let _ = child_win.set_skip_taskbar(true);
            }
            #[cfg(target_os = "macos")]
            {
                // On macOS, compute the exact AppKit NSRect from `parent_ns`'s
                // `contentView` screen rect and apply frame + mouse hit-testing +
                // alpha + `addChildWindow_ordered(Above)` atomically on the main
                // thread. Never call `child_win.show()` (`orderFront:`) or split
                // `set_position`/`set_size` via `tao`'s `LogicalPosition`, which
                // can drift across displays or leave a parked window onscreen
                // with `ignoresMouseEvents = true`.
                apply_macos_docked_frame_and_attach(app, parent_label, child_win, bounds);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let (abs_x, abs_y) = compute_overlay_screen_pos(app, parent_label, bounds);
                child_win
                    .set_position(LogicalPosition::new(abs_x, abs_y))
                    .map_err(|e| format!("set_position failed: {e}"))?;
                child_win
                    .set_size(LogicalSize::new(
                        bounds.width.max(1.0),
                        bounds.height.max(1.0),
                    ))
                    .map_err(|e| format!("set_size failed: {e}"))?;
                restore_page_window_foreground(child_win);
                let _ = child_win.unminimize();
                child_win.show().map_err(|e| format!("show failed: {e}"))?;
            }
            if focus {
                let _ = child_win.set_focus();
            }
            Ok(())
        }
    }
}

/// Evaluate user JS directly through native `webview.eval(...)` (WKWebView
/// `evaluateJavaScript` / WebView2 `ExecuteScript`), avoiding `eval()` and
/// `new Function()` so sites enforcing CSP `require-trusted-types-for 'script'`
/// (such as Gemini / Google) never block execution.
fn dispatch_native_eval(
    webview: &tauri::Webview,
    nonce: &str,
    request_id: &str,
    code: &str,
) -> Result<(), String> {
    let nonce_json = serde_json::to_string(nonce).map_err(|e| e.to_string())?;
    let req_json = serde_json::to_string(request_id).map_err(|e| e.to_string())?;
    let script = format!(
        "(async function(){{\
            const __n = {nonce_json}; const __r = {req_json};\
            const __rep = function(res){{ try {{ if (window.__omtPageReportEval) window.__omtPageReportEval(__n, __r, res); }} catch(_) {{}} }};\
            try {{\
                const __fn = async function(omt){{\n{code}\n}};\
                const __val = await __fn(window.__omt);\
                let __ser = null;\
                try {{ __ser = __val === undefined ? null : JSON.parse(JSON.stringify(__val)); }}\
                catch(_) {{ __ser = String(__val); }}\
                __rep({{ ok: true, result: __ser }});\
            }} catch(e) {{\
                __rep({{ ok: false, error: String((e && e.message) || e) }});\
            }}\
        }})();"
    );
    webview.eval(&script).map_err(|e| format!("eval failed: {e}"))
}

/// Inject a probe/script directly through native `webview.eval(...)` to bypass
/// page Trusted Types and CSP `unsafe-eval` while preserving origin binding and
/// isolated-world lexical shadowing.
fn dispatch_native_inject(
    webview: &tauri::Webview,
    nonce: &str,
    request_id: &str,
    injection_id: &str,
    world: &str,
    origin_expected: &str,
    code: &str,
) -> Result<(), String> {
    let nonce_json = serde_json::to_string(nonce).map_err(|e| e.to_string())?;
    let req_json = serde_json::to_string(request_id).map_err(|e| e.to_string())?;
    let inj_json = serde_json::to_string(injection_id).map_err(|e| e.to_string())?;
    let world_json = serde_json::to_string(world).map_err(|e| e.to_string())?;
    let origin_json = serde_json::to_string(origin_expected).map_err(|e| e.to_string())?;
    let runner = if world == "main" {
        format!("(function(omt, injectionId){{\n{code}\n}})(window.__omt, __id)")
    } else {
        format!(
            "(function(omt, injectionId, __TAURI_INTERNALS__, __omtPageDispatch, __omtPageReportEval, __omtPageRegisterCleanup){{\n\"use strict\";\n{code}\n}})(window.__omt, __id, undefined, undefined, undefined, undefined)"
        )
    };
    let script = format!(
        "(function(){{\
            const __n = {nonce_json}; const __r = {req_json}; const __id = {inj_json}; const __w = {world_json}; const __exp = {origin_json};\
            const __rep = function(res){{ try {{ if (__r && window.__omtPageReportEval) window.__omtPageReportEval(__n, __r, res); }} catch(_) {{}} }};\
            if (__exp && location.origin !== __exp) {{\
                __rep({{ ok: false, injection_id: __id, error: 'origin_mismatch: expected ' + __exp + ', got ' + location.origin }});\
                return;\
            }}\
            try {{\
                const __cleanup = {runner};\
                if (window.__omtPageRegisterCleanup) window.__omtPageRegisterCleanup(__n, __id, __cleanup);\
                __rep({{ ok: true, injection_id: __id, world: __w, origin: location.origin, has_cleanup: typeof __cleanup === 'function' }});\
            }} catch(e) {{\
                __rep({{ ok: false, injection_id: __id, error: String((e && e.message) || e) }});\
            }}\
        }})();"
    );
    webview.eval(&script).map_err(|e| format!("inject eval failed: {e}"))
}

fn dispatch_eval_action(
    webview: &tauri::Webview,
    nonce: &str,
    request_id: &str,
    action: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let nonce_json = serde_json::to_string(nonce).map_err(|e| e.to_string())?;
    let req_json = serde_json::to_string(request_id).map_err(|e| e.to_string())?;
    let action_json = serde_json::to_string(action).map_err(|e| e.to_string())?;
    let payload_json = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let script = format!(
        "(function(){{try{{if(window.__omtPageDispatch)window.__omtPageDispatch({nonce_json},{req_json},{action_json},{payload_json});}}catch(e){{}}}})()"
    );
    webview.eval(&script).map_err(|e| format!("eval failed: {e}"))
}

struct PageWebviewBuildSpec<'a> {
    child_label: &'a str,
    parent_label: &'a str,
    page_id: &'a str,
    profile_id: &'a str,
    parsed_url: &'a Url,
    bounds: &'a PageBounds,
    initial_visible: bool,
    initial_focused: bool,
    init_script: &'a str,
    partition_norm: &'a str,
    ephemeral_salt: &'a str,
    download_dir: &'a std::path::Path,
}

fn build_page_webview_window(
    app: &tauri::AppHandle,
    state: &Arc<PageSessionState>,
    spec: &PageWebviewBuildSpec<'_>,
) -> Result<(tauri::WebviewWindow, Option<std::path::PathBuf>), String> {
    let dl_state = Arc::clone(state);
    let dl_child_label = spec.child_label.to_string();
    let dl_parent_label = spec.parent_label.to_string();
    let dl_page_id = spec.page_id.to_string();
    let dl_dir_main = spec.download_dir.to_path_buf();

    let nw_app = app.clone();
    let nw_state = Arc::clone(state);
    let nw_child_label = spec.child_label.to_string();
    let nw_parent_label = spec.parent_label.to_string();
    let nw_page_id = spec.page_id.to_string();
    let nw_download_dir = spec.download_dir.to_path_buf();

    // Keep a full desktop viewport even when opened hidden (`visible: false`)
    // so responsive layouts, bounding rects, and <canvas> work accurately in background mode.
    let init_w = if spec.bounds.width >= 16.0 {
        spec.bounds.width
    } else {
        1280.0
    };
    let init_h = if spec.bounds.height >= 16.0 {
        spec.bounds.height
    } else {
        800.0
    };
    let (init_x, init_y) = compute_overlay_screen_pos(app, spec.parent_label, spec.bounds);

    // IMPORTANT (Tauri v2 multi-webview trap): calling `parent_win.add_child(...)`
    // makes `parent_win.is_webview_window()` return `false`, causing EVERY command
    // in omtn-desktop taking `tauri::WebviewWindow` (agent_http_fetch, ws_proxy,
    // bash, etc.) to fail with `"current webview is not a WebviewWindow"`.
    // Hosting each Page Session in its own dedicated `WebviewWindow` keeps the
    // parent window a clean single-webview `WebviewWindow` forever.
    // On macOS, never show/focus a docked child window detached during `build()`;
    // `apply_bounds` attaches it via `addChildWindow_ordered(Above)` after setting
    // docked NSWindow collection behavior so it never flashes over other apps.
    let builder_visible = if cfg!(target_os = "macos") && !spec.bounds.standalone {
        false
    } else {
        spec.initial_visible
    };
    let builder_focused = if cfg!(target_os = "macos") && !spec.bounds.standalone {
        false
    } else {
        spec.initial_focused
    };

    let mut builder = WebviewWindowBuilder::new(
        app,
        spec.child_label,
        WebviewUrl::External(spec.parsed_url.clone()),
    )
    .title(spec.parsed_url.host_str().unwrap_or("Page Session"))
    .decorations(spec.bounds.standalone)
    .shadow(spec.bounds.standalone)
    .skip_taskbar(!spec.bounds.standalone)
    .resizable(spec.bounds.standalone)
    .visible(builder_visible)
    .focused(builder_focused)
    .inner_size(init_w, init_h)
    .position(init_x, init_y)
    .user_agent(page_session_user_agent())
    .initialization_script(spec.init_script)
    .on_navigation(|target_url| allows_page_session_navigation_url(target_url))
    .on_new_window(move |target_url, features| {
        // Sites like Google Gemini trigger `<generated-file>` ZIP / Export
        // downloads via `window.open(...)` or `<a target="_blank">`. Without
        // `on_new_window`, wry's macOS WKUIDelegate returns nil and silently
        // drops the download before any network request is made.
        if !allows_page_session_navigation_url(&target_url) {
            return tauri::webview::NewWindowResponse::Deny;
        }
        // Isolate the popup's WKUserContentController on macOS BEFORE building
        // so popup teardown never removes `"ipc"` from the opener's controller.
        isolate_macos_popup_user_content_controller(&features);

        let seq = PAGE_POPUP_SEQ.fetch_add(1, Ordering::Relaxed);
        let popup_label = format!("{nw_child_label}-pop-{seq}");
        let popup_started_download = Arc::new(AtomicBool::new(false));
        let popup_finished_download = Arc::new(AtomicBool::new(false));
        let Ok(blank_url) = "about:blank".parse::<Url>() else {
            return tauri::webview::NewWindowResponse::Deny;
        };

        let pop_dl_state = Arc::clone(&nw_state);
        let pop_dl_dir = nw_download_dir.clone();
        let pop_dl_child = nw_child_label.clone();
        let pop_dl_parent = nw_parent_label.clone();
        let pop_dl_page = nw_page_id.clone();
        let pop_dl_label = popup_label.clone();
        let pop_dl_started = Arc::clone(&popup_started_download);
        let pop_dl_finished = Arc::clone(&popup_finished_download);

        let pop_load_state = Arc::clone(&nw_state);
        let pop_load_child = nw_child_label.clone();
        let pop_load_started = Arc::clone(&popup_started_download);

        let pop_win_builder = WebviewWindowBuilder::new(
            &nw_app,
            &popup_label,
            WebviewUrl::External(blank_url),
        )
        .window_features(features)
        .title(target_url.host_str().unwrap_or("Page Popup"))
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .user_agent(page_session_user_agent())
        .on_navigation(|u| allows_page_session_navigation_url(u))
        .on_download(move |wv, event| {
            handle_page_download_event(
                wv.app_handle(),
                &pop_dl_state,
                &pop_dl_dir,
                &pop_dl_child,
                &pop_dl_parent,
                &pop_dl_page,
                Some((&pop_dl_label, &pop_dl_started, &pop_dl_finished)),
                event,
            )
        })
        .on_page_load(move |win, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && !pop_load_started.load(Ordering::Relaxed)
                && payload.url().as_str() != "about:blank"
            {
                // Legitimate interactive popup (e.g. OAuth sign-in) finished
                // loading an HTML page instead of starting a download: reveal
                // it when the parent Page Session is visible.
                let parent_visible = pop_load_state
                    .entries
                    .lock()
                    .unwrap()
                    .get(&pop_load_child)
                    .map(|e| e.visible)
                    .unwrap_or(false);
                if parent_visible {
                    let _ = win.set_skip_taskbar(false);
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        });

        match pop_win_builder.build() {
            Ok(popup_win) => {
                if let Some(entry) = nw_state.entries.lock().unwrap().get_mut(&nw_child_label) {
                    entry.popup_labels.push(popup_label.clone());
                }
                let cleanup_state = Arc::clone(&nw_state);
                let cleanup_child = nw_child_label.clone();
                let cleanup_label = popup_label.clone();
                popup_win.on_window_event(move |event| {
                    if matches!(event, tauri::WindowEvent::Destroyed) {
                        cleanup_state.remove_popup_label(&cleanup_child, &cleanup_label);
                    }
                });
                // Reap stray hidden popups that either never started a download
                // (`POPUP_IDLE_TTL_SECS`) or started a download whose `Finished`
                // callback never fired (`POPUP_DOWNLOAD_MAX_TTL_SECS`).
                let ttl_app = nw_app.clone();
                let ttl_state = Arc::clone(&nw_state);
                let ttl_child = nw_child_label.clone();
                let ttl_label = popup_label.clone();
                let ttl_started = Arc::clone(&popup_started_download);
                let ttl_finished = Arc::clone(&popup_finished_download);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(POPUP_IDLE_TTL_SECS)).await;
                    if ttl_finished.load(Ordering::Relaxed) {
                        return;
                    }
                    if !ttl_started.load(Ordering::Relaxed) {
                        if let Some(win) = ttl_app.get_webview_window(&ttl_label) {
                            if !win.is_visible().unwrap_or(false) {
                                ttl_state.remove_popup_label(&ttl_child, &ttl_label);
                                let _ = win.destroy();
                            }
                        }
                        return;
                    }
                    let extra_secs = POPUP_DOWNLOAD_MAX_TTL_SECS.saturating_sub(POPUP_IDLE_TTL_SECS);
                    tokio::time::sleep(Duration::from_secs(extra_secs)).await;
                    if ttl_finished.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(win) = ttl_app.get_webview_window(&ttl_label) {
                        if !win.is_visible().unwrap_or(false) {
                            ttl_state.remove_popup_label(&ttl_child, &ttl_label);
                            let _ = win.destroy();
                        }
                    }
                });
                tauri::webview::NewWindowResponse::Create { window: popup_win }
            }
            Err(_) => tauri::webview::NewWindowResponse::Deny,
        }
    })
    .on_download(move |wv, event| {
        handle_page_download_event(
            wv.app_handle(),
            &dl_state,
            &dl_dir_main,
            &dl_child_label,
            &dl_parent_label,
            &dl_page_id,
            None,
            event,
        )
    });

    #[cfg(target_os = "macos")]
    let ephemeral_dir_to_cleanup: Option<std::path::PathBuf> = {
        builder = builder.data_store_identifier(page_data_store_identifier_for_partition(
            spec.profile_id,
            spec.partition_norm,
            spec.ephemeral_salt,
        ));
        None
    };
    #[cfg(not(target_os = "macos"))]
    let ephemeral_dir_to_cleanup: Option<std::path::PathBuf> = {
        let (data_dir, cleanup) = page_webview_data_dir(
            app,
            spec.profile_id,
            spec.partition_norm,
            spec.ephemeral_salt,
        )?;
        builder = builder.data_directory(data_dir);
        cleanup
    };

    let child = builder
        .build()
        .map_err(|e| format!("failed to create page session webview window: {e}"))?;

    // Disable macOS WKWebView window occlusion throttling so background or
    // screen-locked Page Sessions keep `document.hidden === false` and finish
    // heavy SPA hydration instead of stalling at `readyState: "loading"`.
    configure_macos_page_webview_unthrottled(&child);
    // Configure macOS NSWindow collection behavior & Window menu exclusion right
    // after creation so docked / background-parked windows never appear as
    // standalone small windows in Mission Control, App Exposé, Cmd+`, or over
    // another Space.
    configure_macos_page_window_role(&child, spec.bounds.standalone);

    // If a user clicks the window close button on a standalone decorated Page Session
    // window, demote it cleanly to background mode instead of killing the live session.
    // Programmatic teardown (`remove_child_webview` / `rebuild_page_session_inner`) sets
    // `allowing_close` and calls `destroy()`, bypassing this interception so closed
    // windows never leak as zombies.
    {
        let close_win = child.clone();
        let close_state = Arc::clone(state);
        let close_child_label = spec.child_label.to_string();
        let close_parent_label = spec.parent_label.to_string();
        let close_page_id = spec.page_id.to_string();
        child.on_window_event(move |event| {
            if let tauri::WindowEvent::Destroyed = event {
                close_state.clear_allow_close(&close_child_label);
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if close_state.is_close_allowed(&close_child_label) {
                    return;
                }
                api.prevent_close();
                detach_page_window_from_parent(&close_win);
                let _ = park_page_window_background(&close_win);
                if let Some(entry) = close_state
                    .entries
                    .lock()
                    .unwrap()
                    .get_mut(&close_child_label)
                {
                    entry.visible = false;
                    entry.standalone = false;
                    entry.last_bounds.visible = false;
                    entry.last_bounds.standalone = false;
                }
                crate::emit_to_window(
                    close_win.app_handle(),
                    &close_parent_label,
                    "omt-page-event",
                    serde_json::json!({
                        "page_id": close_page_id,
                        "kind": "page_hidden",
                        "payload": { "reason": "window_closed_to_background" },
                    }),
                );
            }
        });
    }

    Ok((child, ephemeral_dir_to_cleanup))
}

async fn destroy_child_window_and_wait(
    app: &tauri::AppHandle,
    state: &PageSessionState,
    child_label: &str,
) {
    state.allow_close(child_label);
    if let Some(existing_win) = app.get_webview_window(child_label) {
        detach_page_window_from_parent(&existing_win);
        let _ = existing_win.destroy();
    } else if let Some(existing_wv) = app.get_webview(child_label) {
        let _ = existing_wv.close();
    }
    for _ in 0..40 {
        if app.get_webview_window(child_label).is_none()
            && app.get_webview(child_label).is_none()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    state.clear_allow_close(child_label);
}

async fn probe_bridge_alive(
    app: &tauri::AppHandle,
    state: &PageSessionState,
    child_label: &str,
    timeout_ms: u64,
) -> bool {
    let nonce = {
        let entries = state.entries.lock().unwrap();
        match entries.get(child_label) {
            Some(e) => e.nonce.clone(),
            None => return false,
        }
    };
    let Some(child) = app.get_webview(child_label) else {
        return false;
    };
    let req_id = format!(
        "probe-{}-{}",
        Instant::now().elapsed().as_nanos(),
        &generate_nonce()[..8]
    );
    let (tx, rx) = oneshot::channel();
    state
        .pending
        .lock()
        .unwrap()
        .insert((child_label.to_string(), req_id.clone()), tx);

    if dispatch_native_eval(
        &child,
        &nonce,
        &req_id,
        "return { alive: true, ready_state: document.readyState };",
    )
    .is_err()
    {
        state
            .pending
            .lock()
            .unwrap()
            .remove(&(child_label.to_string(), req_id));
        return false;
    }

    match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
        Ok(Ok(val)) => {
            let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if ok {
                state.record_bridge_reply(child_label, now_ms());
            }
            ok
        }
        Ok(Err(_)) => false,
        Err(_) => {
            state
                .pending
                .lock()
                .unwrap()
                .remove(&(child_label.to_string(), req_id));
            false
        }
    }
}

async fn rebuild_page_session_inner(
    app: &tauri::AppHandle,
    state: &Arc<PageSessionState>,
    parent_label: &str,
    page_id: &str,
    override_url: Option<&str>,
) -> Result<PageSessionSummary, String> {
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(parent_label.to_string(), page_id.to_string()))
            .cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let profile = crate::require_profile_for_label(app, parent_label)?;

    // Serialize with open/close/other rebuilds for this exact label.
    let open_lock = state.open_lock_for(&child_label);
    let _open_guard = open_lock.lock().await;

    let snap = state.prepare_entry_for_rebuild(&child_label, override_url)?;
    let parsed_url = validate_page_url(&snap.url)?;

    // 1. Drop pending requests waiting on the wedged webview.
    state.drop_pending_for_label(&child_label);

    // 2. Destroy any lingering hidden popup windows from the old webview.
    for popup_label in &snap.popup_labels {
        if let Some(popup_win) = app.get_webview_window(popup_label) {
            let _ = popup_win.destroy();
        }
    }

    // 3. Destroy the old child webview window and wait for Tauri label release.
    destroy_child_window_and_wait(app, state, &child_label).await;

    // 4. Regenerate nonce + init script; install new nonce before build so early
    //    `page_session_report` calls from the recreated webview are accepted.
    let new_nonce = generate_nonce();
    let init_script = build_bridge_init_script(&snap.page_id, &new_nonce, snap.yolo, &snap.rules);
    let old_nonce = state.swap_nonce_for_rebuild(&child_label, &new_nonce, parsed_url.as_str())?;

    // For docked views, keep the rebuilt window parked off-screen during initial
    // bootstrap so the parent's backdrop image covers the white startup frame.
    let want_visible =
        snap.last_bounds.visible && snap.last_bounds.width >= 4.0 && snap.last_bounds.height >= 4.0;
    let start_visible = want_visible && snap.last_bounds.standalone;

    let build_res = build_page_webview_window(
        app,
        state,
        &PageWebviewBuildSpec {
            child_label: &child_label,
            parent_label,
            page_id: &snap.page_id,
            profile_id: &profile.id,
            parsed_url: &parsed_url,
            bounds: &snap.last_bounds,
            initial_visible: start_visible,
            initial_focused: false,
            init_script: &init_script,
            partition_norm: &snap.partition,
            ephemeral_salt: &snap.ephemeral_salt,
            download_dir: &snap.download_dir,
        },
    );
    let (child, _ephemeral_dir) = match build_res {
        Ok(pair) => pair,
        Err(err) => {
            state.restore_nonce_after_rebuild_failure(&child_label, &old_nonce);
            return Err(err);
        }
    };

    if !start_visible {
        detach_page_window_from_parent(&child);
        let _ = park_page_window_background(&child);
    }

    // Wait briefly for the recreated bridge to respond before bringing the
    // webview on-screen over the backdrop.
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_millis(REBUILD_READY_WAIT_MS) {
        let remaining =
            REBUILD_READY_WAIT_MS.saturating_sub(wait_start.elapsed().as_millis() as u64);
        if remaining == 0 {
            break;
        }
        if probe_bridge_alive(app, state, &child_label, remaining.min(600)).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    // Re-read the latest bounds & zoom in case a resize arrived mid-rebuild.
    let (final_bounds, final_zoom) = {
        let entries = state.entries.lock().unwrap();
        entries
            .get(&child_label)
            .map(|e| (e.last_bounds.clone(), e.zoom))
            .unwrap_or_else(|| (snap.last_bounds.clone(), snap.zoom))
    };

    let mut restore_bounds = final_bounds.clone();
    restore_bounds.focus = false;
    apply_bounds(app, parent_label, &child, &restore_bounds, None)?;
    if (final_zoom - 1.0).abs() > f64::EPSILON {
        let _ = child.set_zoom(final_zoom);
    }

    let summary = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&child_label) else {
            return Err("page session entry missing after rebuild".to_string());
        };
        entry.visible =
            final_bounds.visible && final_bounds.width >= 4.0 && final_bounds.height >= 4.0;
        entry.standalone = final_bounds.standalone;
        PageSessionSummary {
            page_id: entry.page_id.clone(),
            webview_label: entry.webview_label.clone(),
            parent_window: entry.parent_window.clone(),
            url: entry.url.clone(),
            title: entry.title.clone(),
            yolo: entry.yolo,
            partition: entry.partition.clone(),
            state: entry.state.clone(),
            auto_approved_count: entry.auto_approved_count,
            downloads_count: entry.downloads.len(),
            visible: entry.visible,
        }
    };

    crate::emit_to_window(
        app,
        parent_label,
        "omt-page-event",
        serde_json::json!({
            "page_id": summary.page_id,
            "kind": "rebuilt",
            "payload": {
                "url": summary.url,
                "timestamp": now_ms(),
            },
        }),
    );

    Ok(summary)
}

#[tauri::command]
pub async fn page_session_open(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    url: String,
    bounds: PageBounds,
    yolo: Option<bool>,
    rules: Option<serde_json::Value>,
    partition: Option<String>,
) -> Result<PageSessionSummary, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parsed_url = validate_page_url(&url)?;
    let partition_norm = sanitize_partition(partition.as_deref())?;
    let parent_label = window.label().to_string();
    let profile = crate::require_profile_for_label(window.app_handle(), &parent_label)?;
    let child_label = make_child_webview_label(&parent_label, &page_id);
    let yolo_flag = yolo.unwrap_or(false);
    let rules_val = rules.unwrap_or_else(|| serde_json::json!({}));

    // Serialize concurrent opens for the same `(parent_window, page_id)` so a
    // second caller waits and reuses the live window rather than racing into
    // `WebviewWindowBuilder::build()` with a duplicate label.
    let open_lock = state.open_lock_for(&child_label);
    let _open_guard = open_lock.lock().await;

    // Enforce single-window ownership when a window opens or displays a page
    // visibly: if another business window previously owned a native child
    // WebView for the same `page_id`, tear down the stale foreign child so
    // two windows never hold competing native windows for the same Page Session.
    if bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0 {
        let stale_foreign = take_foreign_owner_labels_for_page(&state, &parent_label, &page_id);
        for foreign_label in stale_foreign {
            remove_child_webview(window.app_handle(), &state, &foreign_label);
        }
    }

    if let Some(existing_win) = window.app_handle().get_webview_window(&child_label) {
        let prev_standalone = state.entries.lock().unwrap().get(&child_label).map(|e| e.standalone);
        if prev_standalone.is_some() {
            apply_bounds(window.app_handle(), &parent_label, &existing_win, &bounds, prev_standalone)?;
            let (nonce, needs_nav) = {
                let mut entries = state.entries.lock().unwrap();
                if let Some(entry) = entries.get_mut(&child_label) {
                    let needs_nav = entry.url != parsed_url.as_str();
                    entry.yolo = yolo_flag;
                    entry.rules = rules_val.clone();
                    entry.visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
                    entry.standalone = bounds.standalone;
                    entry.last_bounds = bounds.clone();
                    if needs_nav {
                        entry.url = parsed_url.to_string();
                    }
                    (entry.nonce.clone(), needs_nav)
                } else {
                    (String::new(), false)
                }
            };
            if needs_nav {
                let _ = existing_win.navigate(parsed_url.clone());
            }
            if !nonce.is_empty() {
                if let Some(existing_wv) = window.app_handle().get_webview(&child_label) {
                    let _ = dispatch_eval_action(
                        &existing_wv,
                        &nonce,
                        "",
                        "set_yolo",
                        &serde_json::json!({ "enabled": yolo_flag }),
                    );
                    let _ = dispatch_eval_action(
                        &existing_wv,
                        &nonce,
                        "",
                        "set_rules",
                        &serde_json::json!({ "rules": rules_val }),
                    );
                }
            }
            let entries = state.entries.lock().unwrap();
            if let Some(e) = entries.get(&child_label) {
                return Ok(PageSessionSummary {
                    page_id: e.page_id.clone(),
                    webview_label: e.webview_label.clone(),
                    parent_window: e.parent_window.clone(),
                    url: e.url.clone(),
                    title: e.title.clone(),
                    yolo: e.yolo,
                    partition: e.partition.clone(),
                    state: e.state.clone(),
                    auto_approved_count: e.auto_approved_count,
                    downloads_count: e.downloads.len(),
                    visible: e.visible,
                });
            }
        } else {
            // Orphaned zombie window (still in Tauri's manager without a matching
            // `state.entries` record, e.g. after a previous teardown or recovery).
            // Destroy it programmatically before recreating so `builder.build()`
            // never collides with `a webview with label '...' already exists`.
            destroy_child_window_and_wait(window.app_handle(), &state, &child_label).await;
        }
    }
    state.clear_allow_close(&child_label);

    struct PageSlotGuard {
        state: Arc<PageSessionState>,
        key: Option<(String, String)>,
    }
    impl Drop for PageSlotGuard {
        fn drop(&mut self) {
            if let Some(key) = self.key.take() {
                self.state.by_owner_and_page.lock().unwrap().remove(&key);
            }
        }
    }

    // Atomically reserve the per-window slot BEFORE `builder.build()` so
    // concurrent `page_session_open` calls for different page IDs cannot bypass
    // `MAX_PAGES_PER_WINDOW`. Dropped automatically if anything fails below.
    let mut slot_guard = {
        let mut map = state.by_owner_and_page.lock().unwrap();
        let count = map.keys().filter(|(owner, _)| owner == &parent_label).count();
        if count >= MAX_PAGES_PER_WINDOW {
            return Err(format!(
                "maximum of {MAX_PAGES_PER_WINDOW} concurrent page sessions per window reached"
            ));
        }
        let key = (parent_label.clone(), page_id.clone());
        map.insert(key.clone(), child_label.clone());
        PageSlotGuard {
            state: Arc::clone(&state),
            key: Some(key),
        }
    };

    let nonce = generate_nonce();
    let ephemeral_salt = format!("{page_id}-{}", &nonce[..12]);
    let init_script = build_bridge_init_script(&page_id, &nonce, yolo_flag, &rules_val);
    let download_dir = page_download_dir(window.app_handle(), &profile.id, &page_id)?;
    let is_visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;

    let (child, ephemeral_dir_to_cleanup) = build_page_webview_window(
        window.app_handle(),
        &state,
        &PageWebviewBuildSpec {
            child_label: &child_label,
            parent_label: &parent_label,
            page_id: &page_id,
            profile_id: &profile.id,
            parsed_url: &parsed_url,
            bounds: &bounds,
            initial_visible: is_visible,
            initial_focused: is_visible && (bounds.standalone || bounds.focus),
            init_script: &init_script,
            partition_norm: &partition_norm,
            ephemeral_salt: &ephemeral_salt,
            download_dir: &download_dir,
        },
    )?;

    apply_bounds(
        window.app_handle(),
        &parent_label,
        &child,
        &bounds,
        Some(bounds.standalone),
    )?;

    let summary = PageSessionSummary {
        page_id: page_id.clone(),
        webview_label: child_label.clone(),
        parent_window: parent_label.clone(),
        url: parsed_url.to_string(),
        title: parsed_url.host_str().unwrap_or("Page").to_string(),
        yolo: yolo_flag,
        partition: partition_norm.clone(),
        state: "loading".to_string(),
        auto_approved_count: 0,
        downloads_count: 0,
        visible: is_visible,
    };

    {
        let mut entries = state.entries.lock().unwrap();
        entries.insert(
            child_label.clone(),
            PageEntry {
                page_id: page_id.clone(),
                webview_label: child_label.clone(),
                parent_window: parent_label.clone(),
                nonce,
                url: summary.url.clone(),
                title: summary.title.clone(),
                yolo: yolo_flag,
                partition: partition_norm,
                ephemeral_salt,
                ephemeral_dir: ephemeral_dir_to_cleanup,
                rules: rules_val,
                state: "loading".to_string(),
                auto_approved_count: 0,
                visible: is_visible,
                standalone: bounds.standalone,
                zoom: 1.0,
                last_bounds: bounds,
                scripts: HashMap::new(),
                script_audit: Vec::new(),
                downloads: Vec::new(),
                pending_download_dest: HashMap::new(),
                download_dir,
                popup_labels: Vec::new(),
                health: BridgeHealth::default(),
            },
        );
    }
    // Slot was already reserved in `by_owner_and_page` before `builder.build()`; disarm guard.
    slot_guard.key = None;

    Ok(summary)
}

#[tauri::command]
pub async fn page_session_set_bounds(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    bounds: PageBounds,
) -> Result<(), String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parent_label = window.label().to_string();
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(parent_label.clone(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let child_win = window
        .app_handle()
        .get_webview_window(&child_label)
        .ok_or_else(|| "page session webview window not found".to_string())?;

    let prev_standalone = state.entries.lock().unwrap().get(&child_label).map(|e| e.standalone);
    apply_bounds(window.app_handle(), &parent_label, &child_win, &bounds, prev_standalone)?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&child_label) {
        entry.visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
        entry.standalone = bounds.standalone;
        entry.last_bounds = bounds;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn capture_macos_webview_snapshot(child_win: &tauri::WebviewWindow) -> Result<String, String> {
    use base64::Engine;
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    let (tx, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
    let tx_cell = Arc::new(Mutex::new(Some(tx)));
    let tx_for_block = Arc::clone(&tx_cell);

    child_win
        .with_webview(move |platform_wv| unsafe {
            let wv_ptr = platform_wv.inner().cast::<AnyObject>();
            if wv_ptr.is_null() {
                if let Some(tx) = tx_for_block.lock().unwrap().take() {
                    let _ = tx.send(Err("webview pointer is null".to_string()));
                }
                return;
            }
            let wv: &AnyObject = &*wv_ptr;
            let block_tx = Arc::clone(&tx_for_block);
            let completion = RcBlock::new(move |image: *mut AnyObject, err: *mut AnyObject| {
                let result = if !err.is_null() || image.is_null() {
                    Err("takeSnapshot returned no image".to_string())
                } else {
                    let tiff: *mut AnyObject = msg_send![&*image, TIFFRepresentation];
                    if tiff.is_null() {
                        Err("TIFFRepresentation failed".to_string())
                    } else {
                        let rep: *mut AnyObject =
                            msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff];
                        if rep.is_null() {
                            Err("NSBitmapImageRep init failed".to_string())
                        } else {
                            let props: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
                            // NSBitmapImageFileTypeJPEG = 3
                            let jpeg: *mut AnyObject = msg_send![
                                &*rep,
                                representationUsingType: 3usize,
                                properties: props
                            ];
                            if jpeg.is_null() {
                                Err("JPEG encode failed".to_string())
                            } else {
                                let len: usize = msg_send![&*jpeg, length];
                                let bytes_ptr: *const u8 = msg_send![&*jpeg, bytes];
                                if len == 0 || bytes_ptr.is_null() {
                                    Err("empty JPEG buffer".to_string())
                                } else {
                                    Ok(std::slice::from_raw_parts(bytes_ptr, len).to_vec())
                                }
                            }
                        }
                    }
                };
                if let Some(tx) = block_tx.lock().unwrap().take() {
                    let _ = tx.send(result);
                }
            });
            let _: () = msg_send![
                wv,
                takeSnapshotWithConfiguration: std::ptr::null::<AnyObject>(),
                completionHandler: &*completion
            ];
        })
        .map_err(|e| format!("with_webview failed: {e}"))?;

    let bytes = tokio::time::timeout(Duration::from_millis(600), rx)
        .await
        .map_err(|_| "snapshot timeout".to_string())?
        .map_err(|_| "snapshot cancelled".to_string())??;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    ))
}

#[cfg(not(target_os = "macos"))]
async fn capture_macos_webview_snapshot(_child_win: &tauri::WebviewWindow) -> Result<String, String> {
    Err("backdrop snapshot is only implemented on macOS".to_string())
}

#[tauri::command]
pub async fn page_session_capture_backdrop(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<String, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let child_win = window
        .app_handle()
        .get_webview_window(&child_label)
        .ok_or_else(|| "page session webview window not found".to_string())?;

    capture_macos_webview_snapshot(&child_win).await
}

#[tauri::command]
pub async fn page_session_set_zoom(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    zoom: f64,
) -> Result<f64, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    if !zoom.is_finite() {
        return Err("zoom must be a finite number".to_string());
    }
    let clamped = zoom.clamp(0.5, 2.5);
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    child
        .set_zoom(clamped)
        .map_err(|e| format!("set_zoom failed: {e}"))?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&child_label) {
        entry.zoom = clamped;
    }
    Ok(clamped)
}

#[tauri::command]
pub async fn page_session_navigate(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    url: String,
) -> Result<String, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parsed = validate_page_url(&url)?;
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    child
        .navigate(parsed.clone())
        .map_err(|e| format!("navigate failed: {e}"))?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&child_label) {
        entry.url = parsed.to_string();
    }
    Ok(parsed.to_string())
}

#[tauri::command]
pub async fn page_session_rebuild(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    url: Option<String>,
) -> Result<PageSessionSummary, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parent_label = window.label().to_string();
    rebuild_page_session_inner(
        window.app_handle(),
        &state,
        &parent_label,
        &page_id,
        url.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn page_session_reload(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    force_rebuild: Option<bool>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parent_label = window.label().to_string();
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(parent_label.clone(), page_id.clone())).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    if force_rebuild.unwrap_or(false) || state.is_bridge_unhealthy(&child_label) {
        let summary = rebuild_page_session_inner(
            window.app_handle(),
            &state,
            &parent_label,
            &page_id,
            None,
        )
        .await?;
        return Ok(serde_json::json!({
            "ok": true,
            "rebuilt": true,
            "reason": if force_rebuild.unwrap_or(false) { "forced" } else { "bridge_unhealthy" },
            "summary": summary,
        }));
    }

    let reload_started_ms = now_ms();
    let eval_ok = window
        .app_handle()
        .get_webview(&child_label)
        .map(|child| child.eval("location.reload()").is_ok())
        .unwrap_or(false);

    if !eval_ok {
        let summary = rebuild_page_session_inner(
            window.app_handle(),
            &state,
            &parent_label,
            &page_id,
            None,
        )
        .await?;
        return Ok(serde_json::json!({
            "ok": true,
            "rebuilt": true,
            "reason": "soft_reload_eval_failed",
            "summary": summary,
        }));
    }

    // Verify the JS<->Rust bridge responds after soft reload; escalate to an
    // in-place rebuild if the bridge remains unresponsive.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let deadline = Instant::now() + Duration::from_millis(RELOAD_PROBE_WINDOW_MS);
    let mut bridge_alive = false;
    while Instant::now() < deadline {
        if state.last_bridge_reply_ms(&child_label) > reload_started_ms {
            bridge_alive = true;
            break;
        }
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if rem == 0 {
            break;
        }
        if probe_bridge_alive(
            window.app_handle(),
            &state,
            &child_label,
            rem.min(BRIDGE_PROBE_TIMEOUT_MS),
        )
        .await
        {
            bridge_alive = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    if bridge_alive {
        return Ok(serde_json::json!({
            "ok": true,
            "rebuilt": false,
        }));
    }

    let summary = rebuild_page_session_inner(
        window.app_handle(),
        &state,
        &parent_label,
        &page_id,
        None,
    )
    .await?;
    Ok(serde_json::json!({
        "ok": true,
        "rebuilt": true,
        "reason": "bridge_unresponsive_after_reload",
        "summary": summary,
    }))
}

#[tauri::command]
pub async fn page_session_history(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    direction: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let script = match direction.as_str() {
        "back" => "history.back()",
        "forward" => "history.forward()",
        _ => return Err("direction must be 'back' or 'forward'".to_string()),
    };
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;

    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    child
        .eval(script)
        .map_err(|e| format!("history navigation failed: {e}"))
}

#[tauri::command]
pub async fn page_session_set_yolo(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    enabled: bool,
) -> Result<bool, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let (child_label, nonce) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(window.label().to_string(), page_id)).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&label) else {
            return Err("page session entry missing".to_string());
        };
        entry.yolo = enabled;
        (label, entry.nonce.clone())
    };
    if let Some(child) = window.app_handle().get_webview(&child_label) {
        let _ = dispatch_eval_action(
            &child,
            &nonce,
            "",
            "set_yolo",
            &serde_json::json!({ "enabled": enabled }),
        );
    }
    Ok(enabled)
}

#[tauri::command]
pub async fn page_session_set_rules(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    rules: serde_json::Value,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let (child_label, nonce) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(window.label().to_string(), page_id)).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&label) else {
            return Err("page session entry missing".to_string());
        };
        entry.rules = rules.clone();
        (label, entry.nonce.clone())
    };
    if let Some(child) = window.app_handle().get_webview(&child_label) {
        let _ = dispatch_eval_action(
            &child,
            &nonce,
            "",
            "set_rules",
            &serde_json::json!({ "rules": rules }),
        );
    }
    Ok(rules)
}

/// Inject a JS probe / monkeypatch script into an open Page Session.
/// - Validates script size (<= 64 KiB), world ("isolated" | "main"), and origin binding.
/// - When `persist == true`, automatically re-installs on future `PageLoadEvent::Finished`
///   loads matching the bound origin.
#[tauri::command]
pub async fn page_session_inject_script(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    code: String,
    name: Option<String>,
    world: Option<String>,
    persist: Option<bool>,
    origin: Option<String>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    if code.trim().is_empty() {
        return Err("script code is required".to_string());
    }
    if code.len() > MAX_INJECT_SCRIPT_BYTES {
        return Err(format!(
            "script exceeds maximum length ({} > {MAX_INJECT_SCRIPT_BYTES} bytes)",
            code.len()
        ));
    }
    let world_norm = match world.as_deref().unwrap_or("isolated") {
        "isolated" => "isolated".to_string(),
        "main" => "main".to_string(),
        other => return Err(format!("world must be 'isolated' or 'main', got `{other}`")),
    };
    let persist_flag = persist.unwrap_or(false);
    let script_name = name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("custom-probe")
        .chars()
        .take(80)
        .collect::<String>();

    let (child_label, nonce, bound_origin, info) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(window.label().to_string(), page_id.clone())).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&label) else {
            return Err("page session entry missing".to_string());
        };
        if entry.scripts.len() >= MAX_INJECTED_SCRIPTS_PER_PAGE {
            return Err(format!(
                "maximum of {MAX_INJECTED_SCRIPTS_PER_PAGE} injected scripts per page reached"
            ));
        }
        let current_origin = url_origin(&entry.url).unwrap_or_default();
        let bound_origin = if let Some(req_origin) = origin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let parsed_origin = url_origin(req_origin)
                .ok_or_else(|| format!("invalid origin: {req_origin}"))?;
            if !current_origin.is_empty() && parsed_origin != current_origin {
                return Err(format!(
                    "cross-origin injection blocked: page is on {current_origin}, requested {parsed_origin}"
                ));
            }
            parsed_origin
        } else {
            current_origin
        };
        if persist_flag && bound_origin.is_empty() {
            return Err(
                "cannot register persistent script on a page without an http(s) origin; wait for navigation or pass an explicit origin".to_string()
            );
        }
        let injection_id = format!("inj_{}", &generate_nonce()[..12]);
        let sha256 = sha256_hex(code.as_bytes());
        let ts = now_ms();
        let info = InjectedScriptInfo {
            injection_id: injection_id.clone(),
            name: script_name.clone(),
            world: world_norm.clone(),
            persist: persist_flag,
            origin: bound_origin.clone(),
            sha256: sha256.clone(),
            length: code.len(),
            created_at_ms: ts,
        };
        entry.scripts.insert(
            injection_id.clone(),
            StoredScript {
                info: info.clone(),
                code: code.clone(),
            },
        );
        entry.script_audit.push(ScriptAuditEntry {
            timestamp_ms: ts,
            action: "inject".to_string(),
            page_id: page_id.clone(),
            injection_id,
            name: script_name,
            origin: bound_origin.clone(),
            world: world_norm,
            persist: persist_flag,
            sha256,
        });
        if entry.script_audit.len() > 100 {
            entry.script_audit.remove(0);
        }
        (label, entry.nonce.clone(), bound_origin, info)
    };

    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    let req_id = format!("inj-req-{}", &generate_nonce()[..12]);
    let (tx, rx) = oneshot::channel();
    state
        .pending
        .lock()
        .unwrap()
        .insert((child_label.clone(), req_id.clone()), tx);

    let rollback_script = |st: &PageSessionState, lbl: &str, inj_id: &str| {
        if let Some(entry) = st.entries.lock().unwrap().get_mut(lbl) {
            entry.scripts.remove(inj_id);
        }
    };

    if let Err(err) = dispatch_native_inject(
        &child,
        &nonce,
        &req_id,
        &info.injection_id,
        &info.world,
        &bound_origin,
        &code,
    ) {
        state.pending.lock().unwrap().remove(&(child_label.clone(), req_id));
        rollback_script(&state, &child_label, &info.injection_id);
        return Err(err);
    }

    let exec_res = match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => {
            rollback_script(&state, &child_label, &info.injection_id);
            return Err("injection cancelled (webview closed)".to_string());
        }
        Err(_) => {
            state.pending.lock().unwrap().remove(&(child_label.clone(), req_id));
            rollback_script(&state, &child_label, &info.injection_id);
            return Err("injection timed out waiting for page bridge".to_string());
        }
    };

    let ok = exec_res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        rollback_script(&state, &child_label, &info.injection_id);
    }

    Ok(serde_json::json!({
        "ok": ok,
        "injection": info,
        "execution": exec_res,
    }))
}

#[tauri::command]
pub async fn page_session_eject_script(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    injection_id: String,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let inj_id = injection_id.trim().to_string();
    if inj_id.is_empty() {
        return Err("injection_id is required".to_string());
    }

    let (child_label, nonce, removed_info) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(window.label().to_string(), page_id.clone())).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&label) else {
            return Err("page session entry missing".to_string());
        };
        let Some(stored) = entry.scripts.remove(&inj_id) else {
            return Err(format!("injection_id `{inj_id}` not found on page `{page_id}`"));
        };
        entry.script_audit.push(ScriptAuditEntry {
            timestamp_ms: now_ms(),
            action: "eject".to_string(),
            page_id: page_id.clone(),
            injection_id: stored.info.injection_id.clone(),
            name: stored.info.name.clone(),
            origin: stored.info.origin.clone(),
            world: stored.info.world.clone(),
            persist: stored.info.persist,
            sha256: stored.info.sha256.clone(),
        });
        if entry.script_audit.len() > 100 {
            entry.script_audit.remove(0);
        }
        (label, entry.nonce.clone(), stored.info)
    };

    if let Some(child) = window.app_handle().get_webview(&child_label) {
        let _ = dispatch_eval_action(
            &child,
            &nonce,
            "",
            "eject_script",
            &serde_json::json!({ "injection_id": inj_id }),
        );
    }

    Ok(serde_json::json!({
        "ok": true,
        "ejected": removed_info,
    }))
}

#[tauri::command]
pub async fn page_session_list_scripts(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let idx = state.by_owner_and_page.lock().unwrap();
    let Some(label) = idx.get(&(window.label().to_string(), page_id)).cloned() else {
        return Err("page session not open in this window".to_string());
    };
    let entries = state.entries.lock().unwrap();
    let Some(entry) = entries.get(&label) else {
        return Err("page session entry missing".to_string());
    };
    let scripts: Vec<InjectedScriptInfo> = entry.scripts.values().map(|s| s.info.clone()).collect();
    Ok(serde_json::json!({
        "ok": true,
        "page_id": entry.page_id,
        "current_origin": url_origin(&entry.url).unwrap_or_default(),
        "builtin_probe": {
            "installed": true,
            "name": "builtin-human-intervention-probe",
            "events": ["page_intervention", "page_dom_idle", "page_navigation", "page_error", "page_script_event"],
        },
        "scripts": scripts,
        "audit": entry.script_audit,
    }))
}

/// Re-inject `persist: true` scripts whenever a `page-*` webview finishes loading a document
/// whose origin matches each script's bound origin.
pub fn on_child_page_loaded(app: &tauri::AppHandle, webview: &tauri::Webview, loaded_url: &Url) {
    let label = webview.label();
    if !label.starts_with("page-") {
        return;
    }
    let Some(state) = app.try_state::<Arc<PageSessionState>>() else {
        return;
    };
    let loaded_origin = url_origin(loaded_url.as_str()).unwrap_or_default();
    let (page_id, parent_window, live_sync, to_run): (
        String,
        String,
        (String, bool, serde_json::Value, f64),
        Vec<(String, InjectedScriptInfo, String)>,
    ) = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return;
        };
        entry.url = loaded_url.to_string();
        // Prune one-shot (non-persistent) scripts from the previous document so
        // they cannot linger in `entry.scripts` and exhaust MAX_INJECTED_SCRIPTS_PER_PAGE.
        entry.scripts.retain(|_, s| s.info.persist);
        let page_id = entry.page_id.clone();
        let parent_window = entry.parent_window.clone();
        let nonce = entry.nonce.clone();
        let live_yolo = entry.yolo;
        let live_rules = entry.rules.clone();
        let live_zoom = entry.zoom;
        let mut list = Vec::new();
        let mut audit_adds = Vec::new();
        for s in entry.scripts.values() {
            if !s.info.persist {
                continue;
            }
            // Empty origin is never treated as a wildcard on navigation.
            if s.info.origin.is_empty() || s.info.origin != loaded_origin {
                audit_adds.push(ScriptAuditEntry {
                    timestamp_ms: now_ms(),
                    action: "blocked_cross_origin".to_string(),
                    page_id: entry.page_id.clone(),
                    injection_id: s.info.injection_id.clone(),
                    name: s.info.name.clone(),
                    origin: loaded_origin.clone(),
                    world: s.info.world.clone(),
                    persist: true,
                    sha256: s.info.sha256.clone(),
                });
                continue;
            }
            audit_adds.push(ScriptAuditEntry {
                timestamp_ms: now_ms(),
                action: "reinject_on_load".to_string(),
                page_id: entry.page_id.clone(),
                injection_id: s.info.injection_id.clone(),
                name: s.info.name.clone(),
                origin: loaded_origin.clone(),
                world: s.info.world.clone(),
                persist: true,
                sha256: s.info.sha256.clone(),
            });
            list.push((nonce.clone(), s.info.clone(), s.code.clone()));
        }
        entry.script_audit.extend(audit_adds);
        if entry.script_audit.len() > 100 {
            let drain = entry.script_audit.len() - 100;
            entry.script_audit.drain(0..drain);
        }
        (page_id, parent_window, (nonce, live_yolo, live_rules, live_zoom), list)
    };
    // Emit authoritative top-level URL change to the parent window so address
    // bar & local persistence track redirects and full-page loads immediately.
    crate::emit_to_window(
        app,
        &parent_window,
        "omt-page-event",
        serde_json::json!({
            "page_id": page_id,
            "kind": "navigated",
            "payload": {
                "url": loaded_url.as_str(),
                "host": loaded_url.host_str().unwrap_or(""),
                "timestamp": now_ms(),
            },
        }),
    );
    // Re-sync live YOLO flag, custom rules, and zoom on every document load so changes
    // made after `page_session_open` are never reverted to the baked init script values.
    let (sync_nonce, live_yolo, live_rules, live_zoom) = live_sync;
    if (live_zoom - 1.0).abs() > f64::EPSILON {
        let _ = webview.set_zoom(live_zoom);
    }
    let _ = dispatch_eval_action(
        webview,
        &sync_nonce,
        "",
        "set_yolo",
        &serde_json::json!({ "enabled": live_yolo }),
    );
    let _ = dispatch_eval_action(
        webview,
        &sync_nonce,
        "",
        "set_rules",
        &serde_json::json!({ "rules": live_rules }),
    );
    for (nonce, info, code) in to_run {
        let _ = dispatch_native_inject(
            webview,
            &nonce,
            "",
            &info.injection_id,
            &info.world,
            &info.origin,
            &code,
        );
    }
}

#[tauri::command]
pub async fn page_session_action(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    action: String,
    payload: Option<serde_json::Value>,
    timeout_ms: Option<u64>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    const ALLOWED_ACTIONS: &[&str] = &[
        "read_state",
        "dom_snapshot",
        "inspect",
        "wait_for",
        "send_prompt",
        "approve",
        "deny",
        "stop",
        "click",
        "type",
        "press",
        "eval",
        "audit_log",
        "set_yolo",
        "set_rules",
        "set_mode",
    ];
    if !ALLOWED_ACTIONS.contains(&action.as_str()) {
        return Err(format!("unsupported page action `{action}`"));
    }
    let (child_label, nonce) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(window.label().to_string(), page_id)).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&label) else {
            return Err("page session entry missing".to_string());
        };
        (label, entry.nonce.clone())
    };
    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    struct ApprovalInFlightGuard {
        state: Arc<PageSessionState>,
        label: String,
        active: bool,
    }
    impl Drop for ApprovalInFlightGuard {
        fn drop(&mut self) {
            if self.active {
                self.state.end_approval_action(&self.label);
            }
        }
    }
    let is_approval_action = matches!(action.as_str(), "approve" | "deny");
    if is_approval_action {
        state.begin_approval_action(&child_label);
    }
    let _approval_guard = ApprovalInFlightGuard {
        state: Arc::clone(&state),
        label: child_label.clone(),
        active: is_approval_action,
    };

    let req_id = format!(
        "req-{}-{}",
        Instant::now().elapsed().as_nanos(),
        &generate_nonce()[..12]
    );
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = state.pending.lock().unwrap();
        pending.insert((child_label.clone(), req_id.clone()), tx);
    }

    let payload_val = payload.unwrap_or_else(|| serde_json::json!({}));
    let dispatch_res = if action == "eval" {
        let code = payload_val
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if code.trim().is_empty() {
            state
                .pending
                .lock()
                .unwrap()
                .remove(&(child_label.clone(), req_id));
            return Ok(serde_json::json!({ "ok": false, "error": "code is required" }));
        }
        dispatch_native_eval(&child, &nonce, &req_id, code)
    } else {
        dispatch_eval_action(&child, &nonce, &req_id, &action, &payload_val)
    };
    if let Err(err) = dispatch_res {
        state
            .pending
            .lock()
            .unwrap()
            .remove(&(child_label.clone(), req_id));
        return Err(err);
    }

    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
        .clamp(1000, MAX_ACTION_TIMEOUT_MS);

    match tokio::time::timeout(Duration::from_millis(wait_ms), rx).await {
        Ok(Ok(val)) => {
            state.record_bridge_reply(&child_label, now_ms());
            Ok(val)
        }
        Ok(Err(_)) => Err("page session action cancelled (webview closed)".to_string()),
        Err(_) => {
            state
                .pending
                .lock()
                .unwrap()
                .remove(&(child_label.clone(), req_id));
            let (streak, unhealthy) = state.record_bridge_timeout(&child_label, now_ms());
            if unhealthy {
                Err(format!(
                    "page session action `{action}` timed out after {wait_ms}ms (bridge unresponsive after {streak} consecutive timeouts; rebuild recommended)"
                ))
            } else {
                Err(format!(
                    "page session action `{action}` timed out after {wait_ms}ms (page may still be loading or blocked)"
                ))
            }
        }
    }
}

#[tauri::command]
pub async fn page_session_close(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parent_label = window.label().to_string();
    let expected_label = make_child_webview_label(&parent_label, &page_id);
    // Serialize with any in-flight `page_session_open` for the same label.
    let open_lock = state.open_lock_for(&expected_label);
    let _open_guard = open_lock.lock().await;
    let mapped_label = {
        let mut idx = state.by_owner_and_page.lock().unwrap();
        idx.remove(&(parent_label, page_id))
    };
    let label = mapped_label.unwrap_or(expected_label);
    // Idempotent: still destroy any orphaned window or state record even if
    // `by_owner_and_page` was already cleared.
    remove_child_webview(window.app_handle(), &state, &label);
    Ok(())
}

#[tauri::command]
pub async fn page_session_list(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
) -> Result<Vec<PageSessionSummary>, String> {
    require_business_window(&window)?;
    let owner = window.label();
    let entries = state.entries.lock().unwrap();
    Ok(entries
        .values()
        .filter(|e| e.parent_window == owner)
        .map(|e| PageSessionSummary {
            page_id: e.page_id.clone(),
            webview_label: e.webview_label.clone(),
            parent_window: e.parent_window.clone(),
            url: e.url.clone(),
            title: e.title.clone(),
            yolo: e.yolo,
            partition: e.partition.clone(),
            state: e.state.clone(),
            auto_approved_count: e.auto_approved_count,
            downloads_count: e.downloads.len(),
            visible: e.visible,
        })
        .collect())
}

#[tauri::command]
pub async fn page_session_downloads(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<Vec<PageDownloadRecord>, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;
    let entries = state.entries.lock().unwrap();
    let Some(entry) = entries.get(&child_label) else {
        return Err("page session entry missing".to_string());
    };
    Ok(list_downloads_merging_disk(&entry.downloads, &entry.download_dir))
}

#[tauri::command]
pub async fn page_session_read_download(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    download_id: String,
    max_bytes: Option<usize>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let child_label = {
        let idx = state.by_owner_and_page.lock().unwrap();
        idx.get(&(window.label().to_string(), page_id)).cloned()
    }
    .ok_or_else(|| "page session not open in this window".to_string())?;
    let rec = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&child_label) else {
            return Err("page session entry missing".to_string());
        };
        list_downloads_merging_disk(&entry.downloads, &entry.download_dir)
            .into_iter()
            .find(|d| d.id == download_id || d.filename == download_id)
            .ok_or_else(|| format!("download `{download_id}` not found on this page session"))?
    };
    let cap = max_bytes
        .unwrap_or(2 * 1024 * 1024)
        .clamp(1024, MAX_DOWNLOAD_READ_BYTES);
    let path_str = rec.path.clone();
    let (raw, truncated) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, bool), String> {
        use std::io::Read as _;
        let file = std::fs::File::open(&path_str)
            .map_err(|e| format!("failed to read download: {e}"))?;
        let mut buf = Vec::with_capacity(cap.min(64 * 1024));
        file.take((cap as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed to read download: {e}"))?;
        let truncated = buf.len() > cap;
        if truncated {
            buf.truncate(cap);
        }
        Ok((buf, truncated))
    })
    .await
    .map_err(|e| e.to_string())??;
    let slice = &raw[..];
    let mime = guess_mime_from_filename(&rec.filename);
    let is_image = mime.starts_with("image/");
    if !is_image {
        if let Ok(text) = std::str::from_utf8(slice) {
            return Ok(serde_json::json!({
                "ok": true,
                "download": rec,
                "mime_type": mime,
                "encoding": "utf8",
                "truncated": truncated,
                "content": text,
            }));
        }
    }
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(slice);
    Ok(serde_json::json!({
        "ok": true,
        "download": rec,
        "mime_type": mime,
        "encoding": "base64",
        "truncated": truncated,
        "content": b64,
    }))
}

#[tauri::command]
pub async fn page_session_upload_file(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    root_id: Option<String>,
    rel_path: Option<String>,
    download_id: Option<String>,
    selector: Option<String>,
    filename: Option<String>,
    mime_type: Option<String>,
    timeout_ms: Option<u64>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
    let parent_label = window.label().to_string();
    let profile = crate::require_profile_for_label(window.app_handle(), &parent_label)?;

    let (child_label, nonce, download_rec) = {
        let idx = state.by_owner_and_page.lock().unwrap();
        let Some(label) = idx.get(&(parent_label.clone(), page_id)).cloned() else {
            return Err("page session not open in this window".to_string());
        };
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&label) else {
            return Err("page session entry missing".to_string());
        };
        let dl = download_id.as_deref().and_then(|did| {
            entry
                .downloads
                .iter()
                .find(|d| d.id == did || d.filename == did)
                .cloned()
        });
        (label, entry.nonce.clone(), dl)
    };

    let (data_b64, resolved_name, size_bytes) = if let Some(did) = download_id.as_deref() {
        let rec = download_rec
            .ok_or_else(|| format!("download `{did}` not found on this page session"))?;
        let path_str = rec.path.clone();
        let raw = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
            use std::io::Read as _;
            let file = std::fs::File::open(&path_str)
                .map_err(|e| format!("failed to open download file: {e}"))?;
            let meta = file
                .metadata()
                .map_err(|e| format!("failed to stat download file: {e}"))?;
            if meta.len() > MAX_UPLOAD_FILE_BYTES {
                return Err(format!(
                    "download file is {} bytes, over the {MAX_UPLOAD_FILE_BYTES}-byte upload cap",
                    meta.len()
                ));
            }
            let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_UPLOAD_FILE_BYTES as usize));
            file.take(MAX_UPLOAD_FILE_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("failed to read download file: {e}"))?;
            if (buf.len() as u64) > MAX_UPLOAD_FILE_BYTES {
                return Err(format!(
                    "download file exceeded the {MAX_UPLOAD_FILE_BYTES}-byte upload cap while reading"
                ));
            }
            Ok(buf)
        })
        .await
        .map_err(|e| e.to_string())??;
        use base64::Engine as _;
        let len = raw.len() as u64;
        (
            base64::engine::general_purpose::STANDARD.encode(&raw),
            rec.filename,
            len,
        )
    } else {
        let root_id_str = root_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "page_session_upload_file requires either (root_id + rel_path) from a granted local directory or download_id".to_string()
            })?
            .to_string();
        let rel = rel_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "rel_path is required when uploading from a granted local directory".to_string())?
            .to_string();
        let grant = crate::agent::grant_for_root(&profile.id, &root_id_str).await?;
        let rel_for_read = rel.clone();
        let out = tokio::task::spawn_blocking(move || {
            omtn_agent::fs_read_bounded(&grant, &rel_for_read, MAX_UPLOAD_FILE_BYTES)
        })
        .await
        .map_err(|e| e.to_string())??;
        let inferred_name = std::path::Path::new(&rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("upload.bin")
            .to_string();
        (out.data_b64, inferred_name, out.size)
    };

    let final_name = sanitize_download_filename(
        filename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&resolved_name),
    );
    let final_mime = mime_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| guess_mime_from_filename(&final_name).to_string());

    let child = window
        .app_handle()
        .get_webview(&child_label)
        .ok_or_else(|| "page session webview not found".to_string())?;

    let req_id = format!(
        "req-{}-{}",
        Instant::now().elapsed().as_nanos(),
        &generate_nonce()[..12]
    );
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = state.pending.lock().unwrap();
        pending.insert((child_label.clone(), req_id.clone()), tx);
    }

    let payload_val = serde_json::json!({
        "filename": final_name,
        "mime_type": final_mime,
        "size_bytes": size_bytes,
        "data_b64": data_b64,
        "selector": selector.unwrap_or_default(),
    });
    if let Err(err) = dispatch_eval_action(&child, &nonce, &req_id, "upload_file", &payload_val) {
        state
            .pending
            .lock()
            .unwrap()
            .remove(&(child_label.clone(), req_id));
        return Err(err);
    }

    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
        .clamp(1000, MAX_ACTION_TIMEOUT_MS);

    match tokio::time::timeout(Duration::from_millis(wait_ms), rx).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err("page session upload cancelled (webview closed)".to_string()),
        Err(_) => {
            state
                .pending
                .lock()
                .unwrap()
                .remove(&(child_label, req_id));
            Err(format!("page session upload timed out after {wait_ms}ms"))
        }
    }
}

#[tauri::command]
pub fn page_session_report(
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    nonce: String,
    kind: String,
    request_id: Option<String>,
    payload: serde_json::Value,
) -> Result<(), String> {
    let label = webview.label().to_string();
    if !label.starts_with("page-") {
        return Err("page_session_report is restricted to page-* webviews".to_string());
    }
    let serialized_len = serde_json::to_vec(&payload)
        .map(|v| v.len())
        .unwrap_or(MAX_REPORT_PAYLOAD_BYTES + 1);
    if serialized_len > MAX_REPORT_PAYLOAD_BYTES {
        return Err("page_session_report payload exceeds size limit".to_string());
    }

    let (page_id, parent_window) = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&label) else {
            return Err("unknown page webview".to_string());
        };
        if !constant_time_eq(&entry.nonce, &nonce) {
            return Err("invalid page bridge nonce".to_string());
        }
        entry.health.record_reply(now_ms());
        if let Some(u) = payload.get("url").and_then(|v| v.as_str()) {
            if !u.is_empty() {
                entry.url = u.chars().take(2048).collect();
            }
        }
        if let Some(t) = payload.get("title").and_then(|v| v.as_str()) {
            entry.title = t.chars().take(512).collect();
        }
        if let Some(s) = payload.get("state").and_then(|v| v.as_str()) {
            entry.state = s.chars().take(64).collect();
        }
        if let Some(c) = payload.get("auto_approved_count").and_then(|v| v.as_u64()) {
            entry.auto_approved_count = c;
        }
        (entry.page_id.clone(), entry.parent_window.clone())
    };

    if kind == "action_result" {
        if let Some(req_id) = request_id.filter(|s| !s.is_empty()) {
            if let Some(tx) = state.pending.lock().unwrap().remove(&(label, req_id)) {
                let _ = tx.send(payload);
            }
        }
        return Ok(());
    }

    crate::emit_to_window(
        webview.app_handle(),
        &parent_window,
        "omt-page-event",
        serde_json::json!({
            "page_id": page_id,
            "kind": kind,
            "payload": payload,
        }),
    );
    Ok(())
}

fn remove_child_webview(app: &tauri::AppHandle, state: &PageSessionState, label: &str) {
    // Allow teardown through `CloseRequested` AND call `destroy()` (not `close()`,
    // which in Tauri v2 dispatches `CloseRequested` and gets intercepted by
    // `api.prevent_close()`).
    state.allow_close(label);
    let removed = state.entries.lock().unwrap().remove(label);
    {
        let mut idx = state.by_owner_and_page.lock().unwrap();
        idx.retain(|_, v| v != label);
    }
    state.drop_pending_for_label(label);
    if let Some(win) = app.get_webview_window(label) {
        detach_page_window_from_parent(&win);
        let _ = win.destroy();
    } else if let Some(wv) = app.get_webview(label) {
        let _ = wv.close();
    }
    if let Some(ref entry) = removed {
        for popup_label in &entry.popup_labels {
            if let Some(popup_win) = app.get_webview_window(popup_label) {
                let _ = popup_win.destroy();
            }
        }
    }
    if let Some(dir) = removed.and_then(|e| e.ephemeral_dir) {
        let _ = std::fs::remove_dir_all(dir);
    }
    // Prune unused per-label open_locks so long-running sessions creating/closing
    // many ephemeral page sessions do not leak lock entries indefinitely.
    {
        let mut locks = state.open_locks.lock().unwrap();
        locks.retain(|k, v| k != label || Arc::strong_count(v) > 1);
    }
}

/// Remove and return any native child WebView labels for `page_id` currently
/// registered under a different `parent_window` than `new_owner`.
fn take_foreign_owner_labels_for_page(
    state: &PageSessionState,
    new_owner: &str,
    page_id: &str,
) -> Vec<String> {
    let mut idx = state.by_owner_and_page.lock().unwrap();
    let foreign_keys: Vec<(String, String)> = idx
        .keys()
        .filter(|(owner, pid)| pid == page_id && owner != new_owner)
        .cloned()
        .collect();
    foreign_keys
        .into_iter()
        .filter_map(|k| idx.remove(&k))
        .collect()
}

pub fn sync_docked_children_for_parent(app: &tauri::AppHandle, parent_window: &str) {
    if parent_window.starts_with("page-") {
        return;
    }
    let Some(state) = app.try_state::<Arc<PageSessionState>>() else {
        return;
    };
    let docked: Vec<(String, PageBounds)> = {
        let entries = state.entries.lock().unwrap();
        entries
            .values()
            .filter(|e| {
                e.parent_window == parent_window
                    && e.visible
                    && !e.standalone
                    && e.last_bounds.visible
                    && e.last_bounds.width >= 4.0
                    && e.last_bounds.height >= 4.0
            })
            .map(|e| {
                let mut b = e.last_bounds.clone();
                b.focus = false;
                (e.webview_label.clone(), b)
            })
            .collect()
    };
    for (child_label, bounds) in docked {
        if let Some(child_win) = app.get_webview_window(&child_label) {
            // Always route through `apply_bounds` (never bare `set_position`) so
            // frame size, mouse hit-testing (`ignoresMouseEvents = false`), alpha,
            // and parent attachment are restored atomically — or the child is
            // cleanly parked if the parent is hidden/minimized.
            let _ = apply_bounds(app, parent_window, &child_win, &bounds, Some(false));
        }
    }
}

pub fn close_window_pages(app: &tauri::AppHandle, parent_window: &str) {
    let Some(state) = app.try_state::<Arc<PageSessionState>>() else {
        return;
    };
    let labels: Vec<String> = {
        let mut idx = state.by_owner_and_page.lock().unwrap();
        let keys: Vec<(String, String)> = idx
            .keys()
            .filter(|(owner, _)| owner == parent_window)
            .cloned()
            .collect();
        keys.into_iter().filter_map(|k| idx.remove(&k)).collect()
    };
    for label in labels {
        remove_child_webview(app, &state, &label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_url_guard_allows_remote_http_https_and_blocks_local_tauri() {
        assert!(validate_page_url("https://gemini.google.com/app").is_ok());
        assert!(validate_page_url("https://chatgpt.com").is_ok());
        assert!(validate_page_url("gemini.google.com/app").is_ok());
        assert!(validate_page_url("http://localhost:3000").is_ok());
        assert!(validate_page_url("about:blank").is_ok());

        for bad in [
            "tauri://localhost/terminal.html",
            "http://tauri.localhost/terminal.html",
            "https://sub.tauri.localhost/x",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
        ] {
            assert!(
                validate_page_url(bad).is_err(),
                "must reject dangerous URL: {bad}"
            );
        }
    }

    #[test]
    fn page_bridge_init_script_handles_hidden_window_deferred_layout() {
        let script = build_bridge_init_script("page_test_1", "deadbeef", false, &serde_json::json!({}));
        assert!(script.contains("function isLayoutDeferred()"));
        assert!(script.contains("function isCssHidden(el)"));
        assert!(script.contains("hidden_window_layout_fallback: isLayoutDeferred()"));
        assert!(script.contains("const visible = isRoot ? !isCssHidden(el) : isVisible(el);"));
    }

    #[test]
    fn page_session_state_programmatic_close_flag_and_open_locks() {
        let state = PageSessionState::new();
        let label_a = make_child_webview_label("terminal-split-3-abc", "page_a");
        let label_b = make_child_webview_label("terminal-split-3-abc", "page_b");

        // User close stays intercepted until programmatic teardown marks `allow_close`.
        assert!(!state.is_close_allowed(&label_a));
        state.allow_close(&label_a);
        assert!(state.is_close_allowed(&label_a));
        assert!(!state.is_close_allowed(&label_b));
        state.clear_allow_close(&label_a);
        assert!(!state.is_close_allowed(&label_a));

        // Same label returns the exact same Arc mutex (serializes concurrent opens),
        // while distinct labels get independent mutexes.
        let lock_a1 = state.open_lock_for(&label_a);
        let lock_a2 = state.open_lock_for(&label_a);
        let lock_b = state.open_lock_for(&label_b);
        assert!(Arc::ptr_eq(&lock_a1, &lock_a2));
        assert!(!Arc::ptr_eq(&lock_a1, &lock_b));
    }

    #[tokio::test]
    async fn page_session_open_lock_serializes_concurrent_calls_for_same_label() {
        let state = Arc::new(PageSessionState::new());
        let label = make_child_webview_label("terminal-split-3-abc", "page_race_1");
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let s1 = Arc::clone(&state);
        let l1 = label.clone();
        let e1 = Arc::clone(&events);
        let t1 = tokio::spawn(async move {
            let lock = s1.open_lock_for(&l1);
            let _g = lock.lock().await;
            e1.lock().unwrap().push("t1_enter");
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            e1.lock().unwrap().push("t1_exit");
        });

        // Give t1 a head start to acquire the lock.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        let s2 = Arc::clone(&state);
        let l2 = label.clone();
        let e2 = Arc::clone(&events);
        let t2 = tokio::spawn(async move {
            let lock = s2.open_lock_for(&l2);
            let _g = lock.lock().await;
            e2.lock().unwrap().push("t2_enter");
            e2.lock().unwrap().push("t2_exit");
        });

        t1.await.unwrap();
        t2.await.unwrap();
        let seq = events.lock().unwrap().clone();
        assert_eq!(seq, vec!["t1_enter", "t1_exit", "t2_enter", "t2_exit"]);
    }

    #[test]
    fn page_id_and_label_sanitization() {
        assert_eq!(sanitize_page_id("page_gemini_1").unwrap(), "page_gemini_1");
        assert!(sanitize_page_id("").is_err());
        assert!(sanitize_page_id("../escape").is_err());
        assert!(sanitize_page_id("bad space").is_err());
        let label = make_child_webview_label("terminal-1", "page_abc");
        assert!(label.starts_with("page-"));
        assert_eq!(label, "page-terminal-1-page_abc");
    }

    #[test]
    fn url_origin_normalizes_scheme_host_and_port() {
        assert_eq!(
            url_origin("https://Gemini.Google.COM/app/123?foo=1").as_deref(),
            Some("https://gemini.google.com")
        );
        assert_eq!(
            url_origin("http://localhost:8080/x").as_deref(),
            Some("http://localhost:8080")
        );
    }

    #[test]
    fn page_data_store_identifier_is_isolated_from_main_profile_store() {
        let a = page_data_store_identifier("default");
        let b = page_data_store_identifier("default");
        let c = page_data_store_identifier("p_other");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let main_a = crate::profile_data_store_identifier("default");
        assert_ne!(a, main_a);
    }

    #[test]
    fn bridge_script_embeds_safety_boundaries_dom_snapshot_emit_and_probe() {
        let script = build_bridge_init_script(
            "page_1",
            "deadbeef01234567",
            true,
            &serde_json::json!({ "approve_button_texts": ["允许"] }),
        );
        assert!(script.contains("accounts.google.com"));
        assert!(script.contains("payments.google.com"));
        assert!(script.contains("HARD_DENY_PATTERNS"));
        assert!(script.contains("LEGAL_DENY_PATTERNS"));
        assert!(script.contains("SEND_DENY_PATTERNS"));
        assert!(script.contains("sensitive_form_input"));
        assert!(script.contains("buildDomSnapshot"));
        assert!(script.contains("intervention_score"));
        assert!(script.contains("querySelectorDeep"));
        assert!(script.contains("waitForCondition"));
        assert!(script.contains("auditLog"));
        assert!(script.contains("Object.defineProperty(window, '__omt'"));
        assert!(script.contains("runInjectedScript"));
        assert!(script.contains("ejectInjectedScript"));
        assert!(script.contains("detectCaptchaOrQuota"));
        assert!(script.contains("COOKIE_CONSENT_CUES"));
        assert!(script.contains("network_idle"));
        assert!(script.contains("activeNetworkRequests"));
        assert!(script.contains("dom_idle"));
        assert!(script.contains("__omtPageDispatch"));
        assert!(script.contains("if (secret !== NONCE) return;"));
    }

    #[test]
    fn partition_and_download_filename_sanitization() {
        assert_eq!(sanitize_partition(None).unwrap(), "default");
        assert_eq!(sanitize_partition(Some("ephemeral")).unwrap(), "ephemeral");
        assert_eq!(sanitize_partition(Some("incognito")).unwrap(), "ephemeral");
        assert_eq!(sanitize_partition(Some("acct_2")).unwrap(), "acct_2");
        assert!(sanitize_partition(Some("../escape")).is_err());

        let d = page_data_store_identifier_for_partition("default", "default", "");
        let p2 = page_data_store_identifier_for_partition("default", "acct_2", "");
        let e1 = page_data_store_identifier_for_partition("default", "ephemeral", "s1");
        let e2 = page_data_store_identifier_for_partition("default", "ephemeral", "s2");
        assert_ne!(d, p2);
        assert_ne!(e1, e2);

        assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_download_filename("report 2026.csv"), "report 2026.csv");
        assert_eq!(sanitize_download_filename("..."), "download.bin");
    }

    #[test]
    fn constant_time_eq_checks_exact_match() {
        assert!(constant_time_eq("abc123", "abc123"));
        assert!(!constant_time_eq("abc123", "abc124"));
        assert!(!constant_time_eq("abc123", "abc12"));
    }

    #[test]
    fn page_bounds_supports_optional_standalone_and_focus_fields() {
        let legacy: PageBounds = serde_json::from_str(
            r#"{"x":10,"y":20,"width":800,"height":600,"visible":true}"#,
        )
        .unwrap();
        assert!(!legacy.standalone);
        assert!(!legacy.focus);

        let standalone: PageBounds = serde_json::from_str(
            r#"{"x":48,"y":48,"width":1280,"height":800,"visible":true,"standalone":true,"focus":true}"#,
        )
        .unwrap();
        assert!(standalone.standalone);
        assert!(standalone.focus);
    }

    #[test]
    fn pruned_dom_snapshot_traverses_zero_size_wrappers_and_exposes_native_eval_hooks() {
        let script = build_bridge_init_script(
            "page_gemini",
            "0123456789abcdef",
            false,
            &serde_json::json!({}),
        );
        // Must not short-circuit recursion on 0x0 Angular/custom-element wrappers
        assert!(script.contains("function isSubtreeSkipped(el)"));
        assert!(script.contains("if (!full && !isRoot && isSubtreeSkipped(el)) return null;"));
        assert!(script.contains("depth > 32"));
        assert!(script.contains("tag.includes('-')"));
        // Must expose nonce-verified native eval/inject reporting hooks (Trusted Types safe)
        assert!(script.contains("__omtPageReportEval"));
        assert!(script.contains("__omtPageRegisterCleanup"));
        // Login page intervention consistency + strict composer guard + sensitive input hard-deny
        assert!(script.contains("function isLoginRequiredPage()"));
        assert!(script.contains("function isSensitiveInputEl(el)"));
        assert!(script.contains("if (!overrideSelector && isLoginRequiredPage())"));
        assert!(script.contains("login_page_requires_user"));
        assert!(script.contains("login_form_input"));
        assert!(script.contains("login_flow_action"));
    }

    #[test]
    fn bridge_script_tightens_deferred_layout_mode_api_six_states_and_upload() {
        let script = build_bridge_init_script(
            "page_gemini_v2",
            "0123456789abcdef",
            true,
            &serde_json::json!({}),
        );
        // P0: isLayoutDeferred must NOT trigger on document.hidden alone
        let deferred_fn = script
            .split("function isLayoutDeferred()")
            .nth(1)
            .and_then(|s| s.split("function isSubtreeSkipped").next())
            .expect("isLayoutDeferred body present");
        assert!(
            !deferred_fn.contains("document.hidden"),
            "isLayoutDeferred must not key off document.hidden alone"
        );
        assert!(deferred_fn.contains("r.width < 1 && r.height < 1"));

        // P0: busy fallback excludes decorative aria-busy containers and determinate bars
        assert!(script.contains("function findBusyIndicator()"));
        assert!(script.contains("hotline-card-live-region"));
        assert!(script.contains("mat-progress-bar:not([mode=\"determinate\"])"));
        assert!(script.contains("button[aria-label=\"Stop response\"]"));

        // A: mode toggles + mode picker + idempotent set_mode
        assert!(script.contains("function getModeToggles()"));
        assert!(script.contains("function detectPageMode()"));
        assert!(script.contains("chat-spark-toggle gem-segmented-button:nth-of-type(2) button"));
        assert!(script.contains("button[data-test-id=\"bard-mode-menu-button\"]"));
        assert!(script.contains("if (action === 'set_mode')"));

        // B: 6 states, 4 failure codes, awaiting_user_input never YOLO, rich turn_done
        assert!(script.contains("function detectWaitingForUser()"));
        assert!(script.contains("spark-waiting-for-user-banner"));
        assert!(script.contains("function detectFailure()"));
        assert!(script.contains("quota_or_rate_limit"));
        assert!(script.contains("safety_blocked"));
        assert!(script.contains("network_error"));
        assert!(script.contains("generation_error"));
        assert!(script.contains("awaiting_user_input_never_yolo"));
        assert!(script.contains("state !== 'awaiting_user_input'"));
        assert!(script.contains("function deriveTurnOutcome(stObj, items)"));
        assert!(script.contains("function detectActiveDialogs()"));
        assert!(script.contains("function detectCancelledTurn(items)"));
        assert!(script.contains("stopped_by_user"));

        // C: real input[type="file"] upload with accept scoring + chip check
        assert!(script.contains("function scoreFileInputForUpload(inputEl, filename, mimeType)"));
        assert!(script.contains("if (action === 'upload_file')"));
        assert!(script.contains("HTMLInputElement.prototype, 'files'"));
    }

    #[test]
    fn guess_mime_from_filename_covers_upload_and_download_types() {
        assert_eq!(guess_mime_from_filename("export.csv"), "text/csv");
        assert_eq!(guess_mime_from_filename("notes.md"), "text/markdown");
        assert_eq!(guess_mime_from_filename("main.py"), "text/plain");
        assert_eq!(guess_mime_from_filename("lib.rs"), "text/plain");
        assert_eq!(guess_mime_from_filename("shot.png"), "image/png");
        assert_eq!(guess_mime_from_filename("spec.pdf"), "application/pdf");
        assert_eq!(guess_mime_from_filename("archive.zip"), "application/zip");
        assert_eq!(guess_mime_from_filename("data.json"), "application/json");
        assert_eq!(guess_mime_from_filename("blob.unknown"), "application/octet-stream");
    }

    #[test]
    fn fs_read_bounded_enforces_grant_boundary_and_cap() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("probe.txt");
        std::fs::write(&file_path, b"line1\nline2\nline3\n").unwrap();
        let grant = omtn_agent::FsGrant {
            path: dir.path().to_string_lossy().to_string(),
            mode: omtn_agent::FsGrantMode::Read,
        };
        let ok = omtn_agent::fs_read_bounded(&grant, "probe.txt", 1024).unwrap();
        assert_eq!(ok.size, 18);
        assert!(omtn_agent::fs_read_bounded(&grant, "../escape.txt", 1024).is_err());
        assert!(omtn_agent::fs_read_bounded(&grant, "probe.txt", 5).is_err());
    }

    #[test]
    fn bridge_script_checks_container_body_for_hard_deny_and_sorts_transcript_in_dom_order() {
        let script = build_bridge_init_script(
            "page_hardening",
            "0123456789abcdef",
            true,
            &serde_json::json!({}),
        );
        // Hard-deny inspects enclosing dialog/form text (skipping negative_action).
        assert!(script.contains("const scopeText = normText(scope.innerText || scope.textContent).slice(0, 1500)"));
        assert!(script.contains("if (rule.reason === 'negative_action') continue;"));
        // Transcript nodes are sorted in true DOM order before slicing.
        assert!(script.contains("function sortDomOrder(nodes)"));
        assert!(script.contains("compareDocumentPosition"));
        // computeState checks captcha/quota and waiting-for-user before generic approval modals.
        let compute_fn = script
            .split("function computeState()")
            .nth(1)
            .and_then(|s| s.split("function deriveTurnOutcome").next())
            .expect("computeState present");
        let idx_blocker = compute_fn.find("detectCaptchaOrQuota()").unwrap();
        let idx_waiting = compute_fn.find("detectWaitingForUser()").unwrap();
        let idx_approval = compute_fn.find("findApprovalPrompt()").unwrap();
        assert!(idx_blocker < idx_approval && idx_waiting < idx_approval);
    }

    #[test]
    fn navigation_url_allowlist_permits_safe_blob_and_data_downloads_only() {
        assert!(allows_page_session_navigation_url(&Url::parse("https://gemini.google.com/app").unwrap()));
        assert!(allows_page_session_navigation_url(&Url::parse("https://contribution.usercontent.google.com/download?id=1").unwrap()));
        assert!(allows_page_session_navigation_url(&Url::parse("blob:https://gemini.google.com/550e8400-e29b-41d4-a716-446655440000").unwrap()));
        assert!(allows_page_session_navigation_url(&Url::parse("data:application/zip;base64,UEsFBg==").unwrap()));
        assert!(allows_page_session_navigation_url(&Url::parse("about:blank").unwrap()));
        assert!(!allows_page_session_navigation_url(&Url::parse("file:///etc/passwd").unwrap()));
        assert!(!allows_page_session_navigation_url(&Url::parse("https://tauri.localhost/terminal.html").unwrap()));
        assert!(!allows_page_session_navigation_url(&Url::parse("blob:https://tauri.localhost/550e8400-e29b-41d4-a716-446655440000").unwrap()));
        assert!(!allows_page_session_navigation_url(&Url::parse("javascript:alert(1)").unwrap()));
    }

    #[test]
    fn finished_download_path_handles_redirects_and_disk_merge() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dragon-ball-10x-lossless-perf.zip");
        std::fs::write(&target, b"PK\x03\x04dummy-zip").unwrap();
        std::fs::write(dir.path().join(".in-progress.crdownload"), b"partial").unwrap();

        // Redirected URL (Requested URL != Finished URL) still resolves single in-flight target.
        let mut pending = HashMap::new();
        pending.insert("https://gemini.google.com/download/start".to_string(), target.clone());
        let resolved = resolve_finished_download_path(
            None,
            "https://contribution.usercontent.google.com/signed-file.zip",
            &mut pending,
            dir.path(),
        );
        assert_eq!(resolved, Some(target.clone()));
        assert!(pending.is_empty());

        // Disk merge surfaces existing non-temp files even if in-memory list was cleared.
        let merged = list_downloads_merging_disk(&[], dir.path());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].filename, "dragon-ball-10x-lossless-perf.zip");
        assert_eq!(merged[0].size_bytes, 13);

        // Deduplicates when already present in memory.
        let merged_again = list_downloads_merging_disk(&merged, dir.path());
        assert_eq!(merged_again.len(), 1);
    }

    fn make_test_entry(label: &str, parent: &str, page_id: &str, partition: &str) -> PageEntry {
        let mut scripts = HashMap::new();
        scripts.insert(
            "inj_persist".to_string(),
            StoredScript {
                info: InjectedScriptInfo {
                    injection_id: "inj_persist".to_string(),
                    name: "keep-probe".to_string(),
                    world: "isolated".to_string(),
                    persist: true,
                    origin: "https://gemini.google.com".to_string(),
                    sha256: "abc".to_string(),
                    length: 10,
                    created_at_ms: 100,
                },
                code: "console.log(1)".to_string(),
            },
        );
        scripts.insert(
            "inj_oneshot".to_string(),
            StoredScript {
                info: InjectedScriptInfo {
                    injection_id: "inj_oneshot".to_string(),
                    name: "temp-probe".to_string(),
                    world: "isolated".to_string(),
                    persist: false,
                    origin: "https://gemini.google.com".to_string(),
                    sha256: "def".to_string(),
                    length: 10,
                    created_at_ms: 101,
                },
                code: "console.log(2)".to_string(),
            },
        );
        PageEntry {
            page_id: page_id.to_string(),
            webview_label: label.to_string(),
            parent_window: parent.to_string(),
            nonce: "nonce_initial_1234".to_string(),
            url: "https://gemini.google.com/app/conv-42".to_string(),
            title: "Gemini".to_string(),
            yolo: true,
            partition: partition.to_string(),
            ephemeral_salt: format!("{page_id}-ephem-salt"),
            ephemeral_dir: Some(std::path::PathBuf::from("/tmp/omt-test-ephem")),
            rules: serde_json::json!({ "approve_button_texts": ["Allow"] }),
            state: "idle".to_string(),
            auto_approved_count: 3,
            visible: true,
            standalone: false,
            zoom: 1.25,
            last_bounds: PageBounds {
                x: 40.0,
                y: 80.0,
                width: 900.0,
                height: 640.0,
                visible: true,
                standalone: false,
                focus: false,
            },
            scripts,
            script_audit: Vec::new(),
            downloads: vec![PageDownloadRecord {
                id: "dl_1".to_string(),
                filename: "export.zip".to_string(),
                path: "/tmp/export.zip".to_string(),
                url: "https://gemini.google.com/dl".to_string(),
                size_bytes: 512,
                success: true,
                completed_at_ms: 200,
            }],
            pending_download_dest: HashMap::from([(
                "https://gemini.google.com/in-flight".to_string(),
                std::path::PathBuf::from("/tmp/in-flight.zip"),
            )]),
            download_dir: std::path::PathBuf::from("/tmp/omt-test-downloads"),
            popup_labels: vec![format!("{label}-pop-1"), format!("{label}-pop-2")],
            health: BridgeHealth::default(),
        }
    }

    #[test]
    fn bridge_health_tracks_consecutive_timeouts_resets_on_reply_and_guards_approval_flow() {
        let state = PageSessionState::new();
        let label = make_child_webview_label("main", "page_health_1");
        state
            .entries
            .lock()
            .unwrap()
            .insert(label.clone(), make_test_entry(&label, "main", "page_health_1", "default"));

        // Single timeout does NOT mark bridge unhealthy (avoids surprising rebuilds on slow single actions).
        let (streak1, unhealthy1) = state.record_bridge_timeout(&label, 1000);
        assert_eq!(streak1, 1);
        assert!(!unhealthy1);
        assert!(!state.is_bridge_unhealthy(&label));

        // A valid bridge reply resets the timeout streak completely.
        state.record_bridge_reply(&label, 1500);
        assert_eq!(state.last_bridge_reply_ms(&label), 1500);
        assert!(!state.is_bridge_unhealthy(&label));

        // Two consecutive timeouts mark the bridge unhealthy.
        let (s1, u1) = state.record_bridge_timeout(&label, 2000);
        assert_eq!((s1, u1), (1, false));
        let (s2, u2) = state.record_bridge_timeout(&label, 3000);
        assert_eq!((s2, u2), (2, true));
        assert!(state.is_bridge_unhealthy(&label));

        // Escalation guard: healthy probe suppresses recovery; active in-flight
        // approval action suppresses recovery until it finishes; dead probe with
        // no in-flight approval action permits recovery.
        {
            let entries = state.entries.lock().unwrap();
            let h = &entries.get(&label).unwrap().health;
            assert!(!h.should_escalate_auto_recovery("idle", "read_state", true));
            assert!(h.should_escalate_auto_recovery("idle", "read_state", false));
        }
        state.begin_approval_action(&label);
        {
            let entries = state.entries.lock().unwrap();
            let h = &entries.get(&label).unwrap().health;
            assert!(!h.should_escalate_auto_recovery("awaiting_approval", "approve", false));
        }
        state.end_approval_action(&label);
        {
            let entries = state.entries.lock().unwrap();
            let h = &entries.get(&label).unwrap().health;
            assert!(h.should_escalate_auto_recovery("awaiting_approval", "approve", false));
        }
    }

    #[test]
    fn rebuild_helpers_preserve_entry_state_slot_and_ephemeral_salt_while_dropping_pending_and_popups() {
        let state = PageSessionState::new();
        let label = make_child_webview_label("main", "page_rebuild_1");
        let other_label = make_child_webview_label("main", "page_other_2");
        state
            .by_owner_and_page
            .lock()
            .unwrap()
            .insert(("main".to_string(), "page_rebuild_1".to_string()), label.clone());
        state.entries.lock().unwrap().insert(
            label.clone(),
            make_test_entry(&label, "main", "page_rebuild_1", "ephemeral"),
        );

        // Seed pending channels for both this label and an unrelated sibling label.
        let (tx_a, rx_a) = oneshot::channel::<serde_json::Value>();
        let (tx_b, mut rx_b) = oneshot::channel::<serde_json::Value>();
        {
            let mut pending = state.pending.lock().unwrap();
            pending.insert((label.clone(), "req-dead-1".to_string()), tx_a);
            pending.insert((other_label.clone(), "req-live-2".to_string()), tx_b);
        }

        // Simulate 2 consecutive timeouts before rebuild.
        state.record_bridge_timeout(&label, 100);
        state.record_bridge_timeout(&label, 200);
        assert!(state.is_bridge_unhealthy(&label));

        // Drop pending entries strictly for the rebuilt label; sibling stays untouched.
        let dropped = state.drop_pending_for_label(&label);
        assert_eq!(dropped, 1);
        assert!(rx_a.blocking_recv().is_err());
        assert!(rx_b.try_recv().is_err()); // still open, not closed
        assert_eq!(state.pending.lock().unwrap().len(), 1);

        // Prepare snapshot for rebuild: drains popup_labels, clears in-flight
        // download dests, retains persistent scripts only, keeps all session state.
        let snap = state.prepare_entry_for_rebuild(&label, None).unwrap();
        assert_eq!(snap.page_id, "page_rebuild_1");
        assert_eq!(snap.url, "https://gemini.google.com/app/conv-42");
        assert!(snap.yolo);
        assert_eq!(snap.partition, "ephemeral");
        assert_eq!(snap.ephemeral_salt, "page_rebuild_1-ephem-salt");
        assert_eq!(snap.zoom, 1.25);
        assert_eq!(snap.last_bounds.width, 900.0);
        assert_eq!(
            snap.popup_labels,
            vec![format!("{label}-pop-1"), format!("{label}-pop-2")]
        );

        // Swap nonce for rebuild & verify health reset + rollback path.
        let old_nonce = state
            .swap_nonce_for_rebuild(&label, "nonce_fresh_9999", &snap.url)
            .unwrap();
        assert_eq!(old_nonce, "nonce_initial_1234");
        assert!(!state.is_bridge_unhealthy(&label));

        {
            let entries = state.entries.lock().unwrap();
            let entry = entries.get(&label).unwrap();
            assert_eq!(entry.nonce, "nonce_fresh_9999");
            assert_eq!(entry.state, "loading");
            assert_eq!(entry.title, "Gemini");
            assert_eq!(entry.auto_approved_count, 3);
            assert_eq!(entry.downloads.len(), 1);
            assert!(entry.pending_download_dest.is_empty());
            assert!(entry.popup_labels.is_empty());
            assert!(entry.scripts.contains_key("inj_persist"));
            assert!(!entry.scripts.contains_key("inj_oneshot"));
            assert_eq!(entry.ephemeral_salt, "page_rebuild_1-ephem-salt");
            assert_eq!(
                entry.ephemeral_dir,
                Some(std::path::PathBuf::from("/tmp/omt-test-ephem"))
            );
        }
        // `by_owner_and_page` slot stays intact throughout rebuild.
        assert_eq!(
            state
                .by_owner_and_page
                .lock()
                .unwrap()
                .get(&("main".to_string(), "page_rebuild_1".to_string())),
            Some(&label)
        );

        // Verify failure rollback restores previous nonce cleanly.
        state.restore_nonce_after_rebuild_failure(&label, &old_nonce);
        assert_eq!(
            state.entries.lock().unwrap().get(&label).unwrap().nonce,
            "nonce_initial_1234"
        );
    }

    #[test]
    fn popup_label_cleanup_removes_individual_and_drains_all() {
        let state = PageSessionState::new();
        let label = make_child_webview_label("main", "page_pop_1");
        state
            .entries
            .lock()
            .unwrap()
            .insert(label.clone(), make_test_entry(&label, "main", "page_pop_1", "default"));

        state.remove_popup_label(&label, &format!("{label}-pop-1"));
        let remaining = state.take_popup_labels(&label);
        assert_eq!(remaining, vec![format!("{label}-pop-2")]);
        assert!(state.take_popup_labels(&label).is_empty());
    }

    #[test]
    fn docked_window_presentation_plan_guards_visibility_and_focus() {
        let visible_docked = PageBounds {
            x: 200.0,
            y: 120.0,
            width: 450.0,
            height: 504.0,
            visible: true,
            standalone: false,
            focus: true,
        };
        assert_eq!(
            plan_page_window_action(&visible_docked, true, false, true),
            PageWindowAction::AttachDocked { focus: true }
        );
        // Never steal focus from another app when the parent window is unfocused.
        assert_eq!(
            plan_page_window_action(&visible_docked, true, false, false),
            PageWindowAction::AttachDocked { focus: false }
        );
        // Never pop out a docked child when the parent is hidden or minimized.
        assert_eq!(
            plan_page_window_action(&visible_docked, false, false, false),
            PageWindowAction::ParkBackground
        );
        assert_eq!(
            plan_page_window_action(&visible_docked, true, true, false),
            PageWindowAction::ParkBackground
        );

        let hidden_docked = PageBounds {
            visible: false,
            ..visible_docked.clone()
        };
        assert_eq!(
            plan_page_window_action(&hidden_docked, true, false, true),
            PageWindowAction::ParkBackground
        );

        let standalone = PageBounds {
            standalone: true,
            ..visible_docked
        };
        assert_eq!(
            plan_page_window_action(&standalone, false, true, false),
            PageWindowAction::ShowStandalone { focus: true }
        );
    }

    #[test]
    fn macos_docked_ns_rect_matches_primary_and_secondary_below_display_coords() {
        // Primary display 2560x1440 (CG y=0..1440, Cocoa y=0..1440):
        // Parent "Personal" at CG (50, 192) size 2330x1222 => Cocoa origin (50, 26).
        let pane = PageBounds {
            x: 469.0,
            y: 709.0,
            width: 450.0,
            height: 504.0,
            visible: true,
            standalone: false,
            focus: false,
        };
        let (x, y, w, h) = compute_macos_docked_ns_rect(50.0, 26.0, 1222.0, &pane);
        assert_eq!((x, y, w, h), (519.0, 35.0, 450.0, 504.0));
        // Convert back to CG top-left (1440 - (y + h)):
        assert_eq!(1440.0 - (y + h), 901.0);

        // Secondary display 1440x900 positioned below primary at CG (608, 1440)
        // => Cocoa y spans -900..0 (negative Cocoa origin.y).
        let pane2 = PageBounds {
            x: 10.0,
            y: 50.0,
            width: 450.0,
            height: 504.0,
            visible: true,
            standalone: false,
            focus: false,
        };
        let (x2, y2, w2, h2) = compute_macos_docked_ns_rect(608.0, -900.0, 900.0, &pane2);
        assert_eq!((x2, y2, w2, h2), (618.0, -554.0, 450.0, 504.0));
        // CG top-left = 1440 - (-554 + 504) = 1490 = 1440 + 50.
        assert_eq!(1440.0 - (y2 + h2), 1490.0);
    }

    #[test]
    fn take_foreign_owner_labels_for_page_evicts_other_windows_only() {
        let state = PageSessionState::new();
        let label_a1 = make_child_webview_label("main", "page_shared");
        let label_a2 = make_child_webview_label("main", "page_other");
        let label_b1 = make_child_webview_label("terminal-2", "page_shared");
        {
            let mut idx = state.by_owner_and_page.lock().unwrap();
            idx.insert(("main".to_string(), "page_shared".to_string()), label_a1.clone());
            idx.insert(("main".to_string(), "page_other".to_string()), label_a2.clone());
            idx.insert(("terminal-2".to_string(), "page_shared".to_string()), label_b1.clone());
        }
        let evicted = take_foreign_owner_labels_for_page(&state, "terminal-2", "page_shared");
        assert_eq!(evicted, vec![label_a1]);

        let idx = state.by_owner_and_page.lock().unwrap();
        assert!(!idx.contains_key(&("main".to_string(), "page_shared".to_string())));
        assert_eq!(
            idx.get(&("main".to_string(), "page_other".to_string())),
            Some(&label_a2)
        );
        assert_eq!(
            idx.get(&("terminal-2".to_string(), "page_shared".to_string())),
            Some(&label_b1)
        );
    }

    #[test]
    fn sync_docked_children_routes_through_apply_bounds_not_bare_set_position() {
        let src = include_str!("page_session.rs");
        let body = src
            .split("pub fn sync_docked_children_for_parent(")
            .nth(1)
            .and_then(|tail| tail.split("\npub fn close_window_pages(").next())
            .expect("sync_docked_children_for_parent must exist");
        assert!(
            body.contains("apply_bounds("),
            "sync_docked_children_for_parent must call apply_bounds to restore size, mouse hit-testing, and attachment:\n{body}"
        );
        assert!(
            !body.contains(".set_position("),
            "sync_docked_children_for_parent must not call bare set_position (which pulls parked ignoresMouseEvents windows onscreen):\n{body}"
        );
    }
}
