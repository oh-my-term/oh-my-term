#![cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]

//! Embedded Page Session commands and state management for mobile (`omtn-android`
//! covering both Android WebView via JNI and iOS WKWebView via `page_session_ios`).
//!
//! Mirrors `omtn-desktop/src/page_session.rs` wire signatures 1:1 so `omta`
//! (`web/src/js/page_sessions.js`) works seamlessly across desktop and mobile
//! without platform-specific command branching.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tauri::{Emitter, Manager};
use tokio::sync::oneshot;

use crate::omtn_page_session_core::{
    build_bridge_init_script, build_eval_action_script, build_native_eval_script,
    build_native_inject_script, constant_time_eq, generate_nonce, guess_mime_from_filename,
    now_ms, sanitize_page_id, sanitize_partition, sha256_hex, url_origin, validate_page_url,
    InjectedScriptInfo, PageBounds, PageDownloadRecord, PageSessionSummary, ScriptAuditEntry,
    DEFAULT_ACTION_TIMEOUT_MS, MAX_ACTION_TIMEOUT_MS, MAX_DOWNLOAD_READ_BYTES,
    MAX_INJECTED_SCRIPTS_PER_PAGE, MAX_INJECT_SCRIPT_BYTES, MAX_PAGES_PER_WINDOW,
    MAX_REPORT_PAYLOAD_BYTES, MAX_UPLOAD_FILE_BYTES,
};

#[derive(Debug, Clone)]
struct StoredInjectedScript {
    info: InjectedScriptInfo,
    code: String,
}

#[derive(Debug)]
struct MobilePageEntry {
    page_id: String,
    webview_label: String,
    parent_window: String,
    nonce: String,
    url: String,
    title: String,
    yolo: bool,
    partition: String,
    rules: serde_json::Value,
    state: String,
    auto_approved_count: u64,
    visible: bool,
    last_bounds: PageBounds,
    injected_scripts: Vec<StoredInjectedScript>,
    script_audit: Vec<ScriptAuditEntry>,
    downloads: Vec<PageDownloadRecord>,
}

pub struct PageSessionState {
    entries: Mutex<HashMap<String, MobilePageEntry>>,
    pending: Mutex<HashMap<(String, String), oneshot::Sender<serde_json::Value>>>,
    open_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for PageSessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl PageSessionState {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            open_locks: Mutex::new(HashMap::new()),
        }
    }

    fn open_lock_for(&self, page_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.open_locks.lock().unwrap();
        locks
            .entry(page_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

struct GlobalPageContext {
    app: tauri::AppHandle,
    state: Arc<PageSessionState>,
}

static GLOBAL_CTX: OnceLock<GlobalPageContext> = OnceLock::new();

pub fn init_global(app: tauri::AppHandle, state: Arc<PageSessionState>) {
    let _ = GLOBAL_CTX.set(GlobalPageContext { app, state });
}

fn make_mobile_webview_label(parent_label: &str, page_id: &str) -> String {
    format!("page-{parent_label}-{page_id}")
}

fn main_window_for(window: &tauri::Webview) -> Result<tauri::WebviewWindow, String> {
    window
        .app_handle()
        .get_webview_window(window.label())
        .or_else(|| window.app_handle().get_webview_window("main"))
        .ok_or_else(|| "main webview window not found".to_string())
}

// ---------------------------------------------------------------------------
// Platform dispatch (Android JNI / iOS WKWebView / Host stub)
// ---------------------------------------------------------------------------

#[cfg(target_os = "android")]
mod android_jni {
    use jni::objects::{JObject, JString, JValue};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    use crate::omtn_page_session_core::PageBounds;

    type AttachError = Box<dyn std::error::Error + Send + Sync>;

    fn with_activity<F>(f: F) -> Result<(), String>
    where
        F: for<'local> FnOnce(&mut jni::Env<'local>, &JObject<'local>) -> Result<(), AttachError>
            + Send
            + 'static,
    {
        let context = tauri::tao::platform::android::prelude::main_android_context()
            .ok_or_else(|| "android context not available".to_string())?;
        let vm_ptr = context.java_vm as *mut jni::sys::JavaVM;
        if vm_ptr.is_null() {
            return Err("android JavaVM not available".to_string());
        }
        let activity_ptr = context.context_jobject as jni::sys::jobject;
        if activity_ptr.is_null() {
            return Err("android activity context not available".to_string());
        }
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        vm.attach_current_thread(move |env| -> Result<(), AttachError> {
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            let res = f(env, &activity);
            if res.is_err() {
                let _ = env.exception_clear();
            }
            res
        })
        .map_err(|e| e.to_string())
    }

    pub async fn open(
        page_id: String,
        url: String,
        init_script: String,
        bounds: PageBounds,
        ephemeral: bool,
    ) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                let j_url: JString = env.new_string(&url)?;
                let j_init: JString = env.new_string(&init_script)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionOpen"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;DDDDZZZ)V"),
                    &[
                        JValue::Object(&j_pid),
                        JValue::Object(&j_url),
                        JValue::Object(&j_init),
                        JValue::Double(bounds.x),
                        JValue::Double(bounds.y),
                        JValue::Double(bounds.width),
                        JValue::Double(bounds.height),
                        JValue::Bool(bounds.visible),
                        JValue::Bool(bounds.focus),
                        JValue::Bool(ephemeral),
                    ],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn set_bounds(page_id: String, bounds: PageBounds) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionSetBounds"),
                    jni_sig!("(Ljava/lang/String;DDDDZZ)V"),
                    &[
                        JValue::Object(&j_pid),
                        JValue::Double(bounds.x),
                        JValue::Double(bounds.y),
                        JValue::Double(bounds.width),
                        JValue::Double(bounds.height),
                        JValue::Bool(bounds.visible),
                        JValue::Bool(bounds.focus),
                    ],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn navigate(page_id: String, url: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                let j_url: JString = env.new_string(&url)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionNavigate"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid), JValue::Object(&j_url)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn reload(page_id: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionReload"),
                    jni_sig!("(Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn history(page_id: String, direction: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                let j_dir: JString = env.new_string(&direction)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionHistory"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid), JValue::Object(&j_dir)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn eval_js(page_id: String, script: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                let j_script: JString = env.new_string(&script)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionEval"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid), JValue::Object(&j_script)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn set_persist_scripts(page_id: String, scripts_json: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                let j_json: JString = env.new_string(&scripts_json)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionSetPersistScripts"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid), JValue::Object(&j_json)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn close(page_id: String) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            with_activity(move |env, activity| {
                let j_pid: JString = env.new_string(&page_id)?;
                env.call_method(
                    activity,
                    jni_str!("pageSessionClose"),
                    jni_sig!("(Ljava/lang/String;)V"),
                    &[JValue::Object(&j_pid)],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

async fn platform_open(
    window: &tauri::Webview,
    page_id: String,
    url: String,
    init_script: String,
    bounds: PageBounds,
    ephemeral: bool,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::open(page_id, url, init_script, bounds, ephemeral).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::open(&win, page_id, url, init_script, bounds, ephemeral)
            .await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id, url, init_script, bounds, ephemeral);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_set_bounds(
    window: &tauri::Webview,
    page_id: String,
    bounds: PageBounds,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::set_bounds(page_id, bounds).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::set_bounds(&win, page_id, bounds).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id, bounds);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_navigate(
    window: &tauri::Webview,
    page_id: String,
    url: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::navigate(page_id, url).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::navigate(&win, page_id, url).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id, url);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_reload(window: &tauri::Webview, page_id: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::reload(page_id).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::reload(&win, page_id).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_history(
    window: &tauri::Webview,
    page_id: String,
    direction: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::history(page_id, direction).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::history(&win, page_id, direction).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id, direction);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_eval_js(
    window: &tauri::Webview,
    page_id: String,
    script: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::eval_js(page_id, script).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::eval_js(&win, page_id, script).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id, script);
        Err("embedded page sessions require Android or iOS native runtime".to_string())
    }
}

async fn platform_close(window: &tauri::Webview, page_id: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        return android_jni::close(page_id).await;
    }
    #[cfg(target_os = "ios")]
    {
        let win = main_window_for(window)?;
        return crate::page_session_ios::close(&win, page_id).await;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (window, page_id);
        Ok(())
    }
}

#[cfg(target_os = "android")]
async fn sync_android_persist_scripts(state: &PageSessionState, page_id: &str) {
    let items: Vec<serde_json::Value> = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(page_id) else {
            return;
        };
        entry
            .injected_scripts
            .iter()
            .filter(|s| s.info.persist)
            .filter_map(|s| {
                let req_id = format!("reinject_{}_{}", s.info.injection_id, now_ms());
                let origin_exp = if s.info.origin == "*" { "" } else { s.info.origin.as_str() };
                let wrapped = build_native_inject_script(
                    &entry.nonce,
                    &req_id,
                    &s.info.injection_id,
                    &s.info.world,
                    origin_exp,
                    &s.code,
                )
                .ok()?;
                Some(serde_json::json!({
                    "origin": s.info.origin,
                    "code": wrapped,
                }))
            })
            .collect()
    };
    if let Ok(json) = serde_json::to_string(&items) {
        let _ = android_jni::set_persist_scripts(page_id.to_string(), json).await;
    }
}

#[cfg(not(target_os = "android"))]
async fn sync_android_persist_scripts(_state: &PageSessionState, _page_id: &str) {}

/// Used by iOS `WKNavigationDelegate.didFinishNavigation` to fetch wrapped
/// persistent scripts whose bound origin matches `current_url`.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn persist_scripts_for_url(page_id: &str, current_url: &str) -> Vec<String> {
    let Some(ctx) = GLOBAL_CTX.get() else {
        return Vec::new();
    };
    let Some(cur_origin) = url_origin(current_url) else {
        return Vec::new();
    };
    let entries = ctx.state.entries.lock().unwrap();
    let Some(entry) = entries.get(page_id) else {
        return Vec::new();
    };
    entry
        .injected_scripts
        .iter()
        .filter(|s| {
            s.info.persist
                && (s.info.origin == "*" || s.info.origin.eq_ignore_ascii_case(&cur_origin))
        })
        .filter_map(|s| {
            let req_id = format!("reinject_{}_{}", s.info.injection_id, now_ms());
            let origin_exp = if s.info.origin == "*" { "" } else { s.info.origin.as_str() };
            build_native_inject_script(
                &entry.nonce,
                &req_id,
                &s.info.injection_id,
                &s.info.world,
                origin_exp,
                &s.code,
            )
            .ok()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Native -> Rust bridge event ingestion (shared by Android JNI & iOS WKWebView)
// ---------------------------------------------------------------------------

fn process_bridge_report(
    state: &PageSessionState,
    page_id: &str,
    raw_json: &str,
) -> Result<Option<(String, serde_json::Value)>, String> {
    if raw_json.len() > MAX_REPORT_PAYLOAD_BYTES + 4096 {
        return Err("page bridge report exceeds size limit".to_string());
    }
    let msg: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid bridge JSON: {e}"))?;
    let nonce = msg
        .get("nonce")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing nonce".to_string())?;
    let kind = msg
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing kind".to_string())?;
    let request_id = msg
        .get("requestId")
        .or_else(|| msg.get("request_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let payload = msg
        .get("payload")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    let serialized_len = serde_json::to_vec(&payload)
        .map(|v| v.len())
        .unwrap_or(MAX_REPORT_PAYLOAD_BYTES + 1);
    if serialized_len > MAX_REPORT_PAYLOAD_BYTES {
        return Err("page bridge report payload exceeds size limit".to_string());
    }

    let parent_window = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(page_id) else {
            return Err(format!("unknown page session `{page_id}`"));
        };
        if !constant_time_eq(&entry.nonce, nonce) {
            return Err("invalid page bridge nonce".to_string());
        }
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
        entry.parent_window.clone()
    };

    if kind == "action_result" {
        if let Some(req_id) = request_id.filter(|s| !s.is_empty()) {
            if let Some(tx) = state
                .pending
                .lock()
                .unwrap()
                .remove(&(page_id.to_string(), req_id))
            {
                let _ = tx.send(payload);
            }
        }
        return Ok(None);
    }

    Ok(Some((
        parent_window,
        serde_json::json!({
            "page_id": page_id,
            "kind": kind,
            "payload": payload,
        }),
    )))
}

pub(crate) fn handle_mobile_bridge_report(page_id: &str, raw_json: &str) {
    let Some(ctx) = GLOBAL_CTX.get() else {
        tracing::warn!("page_session: bridge report arrived before global context init");
        return;
    };
    match process_bridge_report(&ctx.state, page_id, raw_json) {
        Ok(Some((parent_window, event_payload))) => {
            if let Err(e) = ctx.app.emit_to(&parent_window, "omt-page-event", event_payload) {
                tracing::debug!("page_session: emit_to({parent_window}) failed: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!("page_session: rejected bridge report for {page_id}: {e}");
        }
    }
}

pub(crate) fn handle_mobile_download_finished(page_id: &str, rec: PageDownloadRecord) {
    let Some(ctx) = GLOBAL_CTX.get() else {
        return;
    };
    let parent_window = {
        let mut entries = ctx.state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(page_id) else {
            return;
        };
        entry.downloads.push(rec.clone());
        if entry.downloads.len() > 64 {
            let excess = entry.downloads.len() - 64;
            entry.downloads.drain(0..excess);
        }
        entry.parent_window.clone()
    };
    let _ = ctx.app.emit_to(
        &parent_window,
        "omt-page-event",
        serde_json::json!({
            "page_id": page_id,
            "kind": "download",
            "payload": rec,
        }),
    );
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_ohmyterm_mobile_PageSessionHost_nativePageBridgeReport<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    page_id: jni::objects::JString<'caller>,
    payload_json: jni::objects::JString<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let pid = page_id.try_to_string(env)?;
        let raw = payload_json.try_to_string(env)?;
        handle_mobile_bridge_report(&pid, &raw);
        Ok(())
    });
    outcome.resolve::<jni::errors::LogErrorAndDefault>();
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_ohmyterm_mobile_PageSessionHost_nativePageDownloadFinished<
    'caller,
>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    page_id: jni::objects::JString<'caller>,
    id: jni::objects::JString<'caller>,
    filename: jni::objects::JString<'caller>,
    path: jni::objects::JString<'caller>,
    url: jni::objects::JString<'caller>,
    size_bytes: jni::sys::jlong,
    success: jni::sys::jboolean,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let pid = page_id.try_to_string(env)?;
        let rec = PageDownloadRecord {
            id: id.try_to_string(env)?,
            filename: filename.try_to_string(env)?,
            path: path.try_to_string(env)?,
            url: url.try_to_string(env)?,
            size_bytes: size_bytes.max(0) as u64,
            success,
            completed_at_ms: now_ms(),
        };
        handle_mobile_download_finished(&pid, rec);
        Ok(())
    });
    outcome.resolve::<jni::errors::LogErrorAndDefault>();
}

// ---------------------------------------------------------------------------
// Helper: dispatch action through page bridge
// ---------------------------------------------------------------------------

async fn dispatch_action_to_page(
    window: &tauri::Webview,
    page_id: &str,
    nonce: &str,
    request_id: &str,
    action: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    let req_json = serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".to_string());
    let action_json = serde_json::to_string(action).unwrap_or_else(|_| "\"\"".to_string());
    let payload_json = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let script = format!(
        "(function(){{try{{if(window.__omtPageDispatch)window.__omtPageDispatch({nonce_json},{req_json},{action_json},{payload_json});}}catch(e){{}}}})()"
    );
    platform_eval_js(window, page_id.to_string(), script).await
}

// ---------------------------------------------------------------------------
// Tauri Commands (16 commands — exact parity with omtn-desktop)
// ---------------------------------------------------------------------------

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
    let page_id = sanitize_page_id(&page_id)?;
    let parsed_url = validate_page_url(&url)?;
    let partition_norm = sanitize_partition(partition.as_deref())?;
    let parent_label = window.label().to_string();
    let webview_label = make_mobile_webview_label(&parent_label, &page_id);
    let yolo_flag = yolo.unwrap_or(false);
    let rules_val = rules.unwrap_or_else(|| serde_json::json!({}));

    let open_lock = state.open_lock_for(&page_id);
    let _open_guard = open_lock.lock().await;

    let existing_nonce = {
        let mut entries = state.entries.lock().unwrap();
        if let Some(entry) = entries.get_mut(&page_id) {
            let needs_nav = entry.url != parsed_url.as_str();
            entry.yolo = yolo_flag;
            entry.rules = rules_val.clone();
            entry.visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
            entry.last_bounds = bounds.clone();
            if needs_nav {
                entry.url = parsed_url.to_string();
            }
            Some((entry.nonce.clone(), needs_nav))
        } else {
            if entries.len() >= MAX_PAGES_PER_WINDOW {
                return Err(format!(
                    "maximum embedded page sessions reached ({MAX_PAGES_PER_WINDOW})"
                ));
            }
            None
        }
    };

    if let Some((nonce, needs_nav)) = existing_nonce {
        platform_set_bounds(&window, page_id.clone(), bounds).await?;
        if needs_nav {
            let _ = platform_navigate(&window, page_id.clone(), parsed_url.to_string()).await;
        }
        let _ = dispatch_action_to_page(
            &window,
            &page_id,
            &nonce,
            "",
            "set_yolo",
            &serde_json::json!({ "enabled": yolo_flag }),
        )
        .await;
        let _ = dispatch_action_to_page(&window, &page_id, &nonce, "", "set_rules", &rules_val)
            .await;
        let entries = state.entries.lock().unwrap();
        let e = entries
            .get(&page_id)
            .ok_or_else(|| "page session entry missing".to_string())?;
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

    let nonce = generate_nonce();
    let init_script = build_bridge_init_script(&page_id, &nonce, yolo_flag, &rules_val);
    let ephemeral = partition_norm == "ephemeral";
    let is_vis = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;

    // Insert entry BEFORE platform_open so early bridge reports arriving on
    // initial page load already find the nonce.
    let summary = PageSessionSummary {
        page_id: page_id.clone(),
        webview_label: webview_label.clone(),
        parent_window: parent_label.clone(),
        url: parsed_url.to_string(),
        title: String::new(),
        yolo: yolo_flag,
        partition: partition_norm.clone(),
        state: "idle".to_string(),
        auto_approved_count: 0,
        downloads_count: 0,
        visible: is_vis,
    };
    state.entries.lock().unwrap().insert(
        page_id.clone(),
        MobilePageEntry {
            page_id: page_id.clone(),
            webview_label,
            parent_window: parent_label,
            nonce,
            url: parsed_url.to_string(),
            title: String::new(),
            yolo: yolo_flag,
            partition: partition_norm,
            rules: rules_val,
            state: "idle".to_string(),
            auto_approved_count: 0,
            visible: is_vis,
            last_bounds: bounds.clone(),
            injected_scripts: Vec::new(),
            script_audit: Vec::new(),
            downloads: Vec::new(),
        },
    );

    if let Err(err) = platform_open(
        &window,
        page_id.clone(),
        parsed_url.to_string(),
        init_script,
        bounds,
        ephemeral,
    )
    .await
    {
        state.entries.lock().unwrap().remove(&page_id);
        return Err(err);
    }

    Ok(summary)
}

#[tauri::command]
pub async fn page_session_set_bounds(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    bounds: PageBounds,
) -> Result<(), String> {
    let page_id = sanitize_page_id(&page_id)?;
    if !state.entries.lock().unwrap().contains_key(&page_id) {
        return Err("page session not open in this window".to_string());
    }
    platform_set_bounds(&window, page_id.clone(), bounds.clone()).await?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&page_id) {
        entry.visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
        entry.last_bounds = bounds;
    }
    Ok(())
}

#[tauri::command]
pub async fn page_session_navigate(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    url: String,
) -> Result<String, String> {
    let page_id = sanitize_page_id(&page_id)?;
    let parsed = validate_page_url(&url)?;
    if !state.entries.lock().unwrap().contains_key(&page_id) {
        return Err("page session not open in this window".to_string());
    }
    platform_navigate(&window, page_id.clone(), parsed.to_string()).await?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&page_id) {
        entry.url = parsed.to_string();
    }
    Ok(parsed.to_string())
}

#[tauri::command]
pub async fn page_session_reload(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<(), String> {
    let page_id = sanitize_page_id(&page_id)?;
    if !state.entries.lock().unwrap().contains_key(&page_id) {
        return Err("page session not open in this window".to_string());
    }
    platform_reload(&window, page_id).await
}

#[tauri::command]
pub async fn page_session_history(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    direction: String,
) -> Result<(), String> {
    let page_id = sanitize_page_id(&page_id)?;
    if direction != "back" && direction != "forward" {
        return Err("direction must be 'back' or 'forward'".to_string());
    }
    if !state.entries.lock().unwrap().contains_key(&page_id) {
        return Err("page session not open in this window".to_string());
    }
    platform_history(&window, page_id, direction).await
}

#[tauri::command]
pub async fn page_session_set_yolo(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    enabled: bool,
) -> Result<bool, String> {
    let page_id = sanitize_page_id(&page_id)?;
    let nonce = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        entry.yolo = enabled;
        entry.nonce.clone()
    };
    let _ = dispatch_action_to_page(
        &window,
        &page_id,
        &nonce,
        "",
        "set_yolo",
        &serde_json::json!({ "enabled": enabled }),
    )
    .await;
    Ok(enabled)
}

#[tauri::command]
pub async fn page_session_set_rules(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    rules: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let page_id = sanitize_page_id(&page_id)?;
    if !rules.is_object() {
        return Err("rules must be a JSON object".to_string());
    }
    let nonce = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        entry.rules = rules.clone();
        entry.nonce.clone()
    };
    let _ = dispatch_action_to_page(&window, &page_id, &nonce, "", "set_rules", &rules).await;
    Ok(rules)
}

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
        .unwrap_or("injected_script")
        .chars()
        .take(64)
        .collect::<String>();

    let (nonce, current_url) = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        if entry.injected_scripts.len() >= MAX_INJECTED_SCRIPTS_PER_PAGE {
            return Err(format!(
                "maximum injected scripts per page reached ({MAX_INJECTED_SCRIPTS_PER_PAGE})"
            ));
        }
        (entry.nonce.clone(), entry.url.clone())
    };

    let bound_origin = match origin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("*") => "*".to_string(),
        Some(raw) => {
            url_origin(raw).ok_or_else(|| format!("invalid origin `{raw}` for script binding"))?
        }
        None => url_origin(&current_url).unwrap_or_else(|| "*".to_string()),
    };

    let injection_id = format!("inj_{}", &generate_nonce()[..16]);
    let sha256 = sha256_hex(code.as_bytes());
    let created_at_ms = now_ms();
    let info = InjectedScriptInfo {
        injection_id: injection_id.clone(),
        name: script_name.clone(),
        world: world_norm.clone(),
        persist: persist_flag,
        origin: bound_origin.clone(),
        sha256: sha256.clone(),
        length: code.len(),
        created_at_ms,
    };

    let req_id = generate_nonce();
    let (tx, rx) = oneshot::channel();
    state
        .pending
        .lock()
        .unwrap()
        .insert((page_id.clone(), req_id.clone()), tx);

    let origin_exp = if bound_origin == "*" { "" } else { bound_origin.as_str() };
    let wrapped = match build_native_inject_script(
        &nonce,
        &req_id,
        &injection_id,
        &world_norm,
        origin_exp,
        &code,
    ) {
        Ok(s) => s,
        Err(err) => {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            return Err(err);
        }
    };
    if let Err(err) = platform_eval_js(&window, page_id.clone(), wrapped).await {
        state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
        return Err(err);
    }

    let exec_res = match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(val)) => val,
        Ok(Err(_)) => serde_json::json!({ "ok": false, "error": "page session closed" }),
        Err(_) => {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            serde_json::json!({ "ok": false, "error": "injected script timed out (10s)" })
        }
    };

    let ok = exec_res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    {
        let mut entries = state.entries.lock().unwrap();
        if let Some(entry) = entries.get_mut(&page_id) {
            if ok {
                entry.injected_scripts.push(StoredInjectedScript {
                    info: info.clone(),
                    code: code.clone(),
                });
            }
            entry.script_audit.push(ScriptAuditEntry {
                timestamp_ms: now_ms(),
                action: if ok {
                    "inject".to_string()
                } else {
                    "inject_error".to_string()
                },
                page_id: page_id.clone(),
                injection_id: injection_id.clone(),
                name: script_name,
                origin: bound_origin,
                world: world_norm,
                persist: persist_flag,
                sha256,
            });
            if entry.script_audit.len() > 200 {
                let excess = entry.script_audit.len() - 200;
                entry.script_audit.drain(0..excess);
            }
        }
    }
    if ok && persist_flag {
        sync_android_persist_scripts(&state, &page_id).await;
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
    let page_id = sanitize_page_id(&page_id)?;
    let (removed_info, had_persist) = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        let pos = entry
            .injected_scripts
            .iter()
            .position(|s| s.info.injection_id == injection_id)
            .ok_or_else(|| format!("injected script `{injection_id}` not found"))?;
        let removed = entry.injected_scripts.remove(pos);
        entry.script_audit.push(ScriptAuditEntry {
            timestamp_ms: now_ms(),
            action: "eject".to_string(),
            page_id: page_id.clone(),
            injection_id: removed.info.injection_id.clone(),
            name: removed.info.name.clone(),
            origin: removed.info.origin.clone(),
            world: removed.info.world.clone(),
            persist: removed.info.persist,
            sha256: removed.info.sha256.clone(),
        });
        let was_persist = removed.info.persist;
        (removed.info, was_persist)
    };

    if had_persist {
        sync_android_persist_scripts(&state, &page_id).await;
    }
    let id_json = serde_json::to_string(&injection_id).unwrap_or_else(|_| "\"\"".to_string());
    let eject_js = format!(
        "(function(){{try{{if(window.__omtPageEjectScript)window.__omtPageEjectScript({id_json});}}catch(e){{}}}})()"
    );
    let _ = platform_eval_js(&window, page_id, eject_js).await;

    Ok(serde_json::json!({
        "ok": true,
        "ejected": removed_info,
    }))
}

#[tauri::command]
pub async fn page_session_list_scripts(
    _window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<serde_json::Value, String> {
    let page_id = sanitize_page_id(&page_id)?;
    let entries = state.entries.lock().unwrap();
    let Some(entry) = entries.get(&page_id) else {
        return Err("page session not open in this window".to_string());
    };
    let scripts: Vec<InjectedScriptInfo> = entry
        .injected_scripts
        .iter()
        .map(|s| s.info.clone())
        .collect();
    Ok(serde_json::json!({
        "ok": true,
        "scripts": scripts,
        "audit": entry.script_audit.clone(),
    }))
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
    let nonce = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        entry.nonce.clone()
    };

    let req_id = generate_nonce();
    let (tx, rx) = oneshot::channel();
    state
        .pending
        .lock()
        .unwrap()
        .insert((page_id.clone(), req_id.clone()), tx);

    let payload_val = payload.unwrap_or_else(|| serde_json::json!({}));
    let dispatch_res = if action == "eval" {
        let code = payload_val
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if code.trim().is_empty() {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            return Err("eval requires non-empty `code`".to_string());
        }
        if code.len() > MAX_INJECT_SCRIPT_BYTES {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            return Err(format!(
                "eval code exceeds maximum length ({} > {MAX_INJECT_SCRIPT_BYTES} bytes)",
                code.len()
            ));
        }
        let script = match build_native_eval_script(&nonce, &req_id, &code) {
            Ok(s) => s,
            Err(err) => {
                state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
                return Err(err);
            }
        };
        platform_eval_js(&window, page_id.clone(), script).await
    } else {
        dispatch_action_to_page(&window, &page_id, &nonce, &req_id, &action, &payload_val).await
    };

    if let Err(err) = dispatch_res {
        state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
        return Err(err);
    }

    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
        .clamp(500, MAX_ACTION_TIMEOUT_MS);
    match tokio::time::timeout(Duration::from_millis(wait_ms), rx).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err("page session action cancelled (webview closed)".to_string()),
        Err(_) => {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            Err(format!("page session action `{action}` timed out after {wait_ms}ms"))
        }
    }
}

#[tauri::command]
pub async fn page_session_close(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<(), String> {
    let page_id = sanitize_page_id(&page_id)?;
    state.entries.lock().unwrap().remove(&page_id);
    state
        .pending
        .lock()
        .unwrap()
        .retain(|(pid, _), _| pid != &page_id);
    platform_close(&window, page_id).await
}

#[tauri::command]
pub async fn page_session_list(
    _window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
) -> Result<Vec<PageSessionSummary>, String> {
    let entries = state.entries.lock().unwrap();
    Ok(entries
        .values()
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
    _window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<Vec<PageDownloadRecord>, String> {
    let page_id = sanitize_page_id(&page_id)?;
    let entries = state.entries.lock().unwrap();
    let Some(entry) = entries.get(&page_id) else {
        return Err("page session not open in this window".to_string());
    };
    Ok(entry.downloads.clone())
}

#[tauri::command]
pub async fn page_session_read_download(
    _window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
    download_id: String,
    max_bytes: Option<usize>,
) -> Result<serde_json::Value, String> {
    let page_id = sanitize_page_id(&page_id)?;
    let rec = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        entry
            .downloads
            .iter()
            .find(|d| d.id == download_id || d.filename == download_id)
            .cloned()
            .ok_or_else(|| format!("download `{download_id}` not found on this page session"))?
    };
    let cap = max_bytes
        .unwrap_or(2 * 1024 * 1024)
        .clamp(1024, MAX_DOWNLOAD_READ_BYTES);
    let path_str = rec.path.clone();
    let (raw, truncated) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, bool), String> {
        use std::io::Read as _;
        let file =
            std::fs::File::open(&path_str).map_err(|e| format!("failed to read download: {e}"))?;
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
    if !mime.starts_with("image/") {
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
    let page_id = sanitize_page_id(&page_id)?;
    let (nonce, download_rec) = {
        let entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get(&page_id) else {
            return Err("page session not open in this window".to_string());
        };
        let dl = download_id.as_deref().and_then(|did| {
            entry
                .downloads
                .iter()
                .find(|d| d.id == did || d.filename == did)
                .cloned()
        });
        (entry.nonce.clone(), dl)
    };

    let (resolved_name, raw_bytes): (String, Vec<u8>) = if let Some(did) = download_id {
        let rec = download_rec
            .ok_or_else(|| format!("download `{did}` not found on this page session"))?;
        let path_str = rec.path.clone();
        let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
            let meta = std::fs::metadata(&path_str)
                .map_err(|e| format!("failed to stat download: {e}"))?;
            if meta.len() > MAX_UPLOAD_FILE_BYTES {
                return Err(format!(
                    "file exceeds upload limit ({} > {MAX_UPLOAD_FILE_BYTES} bytes)",
                    meta.len()
                ));
            }
            std::fs::read(&path_str).map_err(|e| format!("failed to read download: {e}"))
        })
        .await
        .map_err(|e| e.to_string())??;
        (rec.filename, bytes)
    } else {
        #[cfg(feature = "agent")]
        {
            let rid = root_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "page_session_upload_file requires either download_id or (root_id + rel_path)"
                        .to_string()
                })?;
            let rp = rel_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "page_session_upload_file requires rel_path when using root_id".to_string()
                })?;
            let grant = crate::agent::grant_for_root(window.app_handle(), rid).await?;
            let rp_owned = rp.to_string();
            let out = tokio::task::spawn_blocking(move || {
                crate::omtn_agent::fs_read(&grant, &rp_owned, Some(MAX_UPLOAD_FILE_BYTES))
            })
            .await
            .map_err(|e| e.to_string())??;
            if out.size > MAX_UPLOAD_FILE_BYTES {
                return Err(format!(
                    "file exceeds upload limit ({} > {MAX_UPLOAD_FILE_BYTES} bytes)",
                    out.size
                ));
            }
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&out.data_b64)
                .map_err(|e| format!("invalid base64 from fs_read: {e}"))?;
            let derived = std::path::Path::new(rp)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.bin")
                .to_string();
            (derived, bytes)
        }
        #[cfg(not(feature = "agent"))]
        {
            let _ = (root_id, rel_path);
            return Err("workspace file upload requires the `agent` feature on mobile".to_string());
        }
    };

    let final_name = filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(resolved_name);
    let final_mime = mime_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| guess_mime_from_filename(&final_name).to_string());

    use base64::Engine as _;
    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
    let req_id = generate_nonce();
    let (tx, rx) = oneshot::channel();
    state
        .pending
        .lock()
        .unwrap()
        .insert((page_id.clone(), req_id.clone()), tx);

    let action_payload = serde_json::json!({
        "filename": final_name,
        "mime_type": final_mime,
        "data_b64": data_b64,
        "size_bytes": raw_bytes.len(),
        "selector": selector,
    });
    let script = match build_eval_action_script(&nonce, &req_id, "upload_file", &action_payload) {
        Ok(s) => s,
        Err(err) => {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            return Err(err);
        }
    };
    if let Err(err) = platform_eval_js(&window, page_id.clone(), script).await {
        state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
        return Err(err);
    }

    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
        .clamp(500, MAX_ACTION_TIMEOUT_MS);
    match tokio::time::timeout(Duration::from_millis(wait_ms), rx).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err("page session upload cancelled (webview closed)".to_string()),
        Err(_) => {
            state.pending.lock().unwrap().remove(&(page_id.clone(), req_id));
            Err(format!("page session upload timed out after {wait_ms}ms"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_entry(state: &PageSessionState, page_id: &str, nonce: &str) {
        state.entries.lock().unwrap().insert(
            page_id.to_string(),
            MobilePageEntry {
                page_id: page_id.to_string(),
                webview_label: make_mobile_webview_label("main", page_id),
                parent_window: "main".to_string(),
                nonce: nonce.to_string(),
                url: "https://gemini.google.com/app".to_string(),
                title: String::new(),
                yolo: false,
                partition: "default".to_string(),
                rules: serde_json::json!({}),
                state: "idle".to_string(),
                auto_approved_count: 0,
                visible: true,
                last_bounds: PageBounds {
                    x: 0.0,
                    y: 44.0,
                    width: 390.0,
                    height: 700.0,
                    visible: true,
                    standalone: false,
                    focus: false,
                },
                injected_scripts: Vec::new(),
                script_audit: Vec::new(),
                downloads: Vec::new(),
            },
        );
    }

    #[test]
    fn process_bridge_report_rejects_bad_nonce_and_updates_state() {
        let state = PageSessionState::new();
        seed_entry(&state, "page_1", "secret_nonce_123");

        let bad = serde_json::json!({
            "nonce": "wrong",
            "kind": "state",
            "payload": { "state": "thinking" }
        })
        .to_string();
        assert!(process_bridge_report(&state, "page_1", &bad).is_err());

        let good = serde_json::json!({
            "nonce": "secret_nonce_123",
            "kind": "state",
            "payload": {
                "url": "https://gemini.google.com/app/abc",
                "title": "Gemini",
                "state": "thinking",
                "auto_approved_count": 2
            }
        })
        .to_string();
        let (target, ev) = process_bridge_report(&state, "page_1", &good)
            .expect("valid report")
            .expect("should emit event");
        assert_eq!(target, "main");
        assert_eq!(ev["page_id"], "page_1");
        assert_eq!(ev["kind"], "state");

        let entries = state.entries.lock().unwrap();
        let e = entries.get("page_1").unwrap();
        assert_eq!(e.url, "https://gemini.google.com/app/abc");
        assert_eq!(e.title, "Gemini");
        assert_eq!(e.state, "thinking");
        assert_eq!(e.auto_approved_count, 2);
    }

    #[test]
    fn process_bridge_report_resolves_pending_action_result() {
        let state = PageSessionState::new();
        seed_entry(&state, "page_2", "nonce_ok");

        let (tx, mut rx) = oneshot::channel();
        state
            .pending
            .lock()
            .unwrap()
            .insert(("page_2".to_string(), "req_42".to_string()), tx);

        let report = serde_json::json!({
            "nonce": "nonce_ok",
            "kind": "action_result",
            "requestId": "req_42",
            "payload": { "ok": true, "value": 123 }
        })
        .to_string();
        let emitted = process_bridge_report(&state, "page_2", &report).expect("ok");
        assert!(emitted.is_none());
        let resolved = rx.try_recv().expect("oneshot resolved");
        assert_eq!(resolved["value"], 123);
    }

    #[test]
    fn bridge_init_script_includes_android_and_ios_native_transports() {
        let script = build_bridge_init_script("page_1", "n123", false, &serde_json::json!({}));
        assert!(script.contains("__omtAndroidPageBridge"));
        assert!(script.contains("webkit.messageHandlers.omtPageBridge"));
    }

    #[test]
    fn proguard_keeps_page_session_host_and_all_jni_methods() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let rules = std::fs::read_to_string(
            manifest_dir.join("gen/android/app/proguard-rules.pro"),
        )
        .expect("read proguard-rules.pro");
        assert!(
            rules.contains("-keep class com.ohmyterm.mobile.PageSessionHost"),
            "proguard-rules.pro must keep PageSessionHost for release APK JNI"
        );
        for method in [
            "pageSessionOpen(",
            "pageSessionSetBounds(",
            "pageSessionNavigate(",
            "pageSessionReload(",
            "pageSessionHistory(",
            "pageSessionEval(",
            "pageSessionSetPersistScripts(",
            "pageSessionClose(",
            "pageSessionCloseAll(",
        ] {
            assert!(
                rules.contains(method),
                "proguard-rules.pro must keep MainActivity.{method} so R8 cannot strip JNI target"
            );
        }
    }
}
