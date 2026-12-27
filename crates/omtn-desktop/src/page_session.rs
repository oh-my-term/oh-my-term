use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::omtn_agent;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::oneshot;
use url::Url;

const MAX_PAGES_PER_WINDOW: usize = 12;
const MAX_REPORT_PAYLOAD_BYTES: usize = 512 * 1024;
const MAX_INJECT_SCRIPT_BYTES: usize = 64 * 1024;
const MAX_INJECTED_SCRIPTS_PER_PAGE: usize = 24;
const MAX_DOWNLOAD_READ_BYTES: usize = 8 * 1024 * 1024;
const MAX_UPLOAD_FILE_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_ACTION_TIMEOUT_MS: u64 = 15_000;
const MAX_ACTION_TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub standalone: bool,
    #[serde(default)]
    pub focus: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageSessionSummary {
    pub page_id: String,
    pub webview_label: String,
    pub parent_window: String,
    pub url: String,
    pub title: String,
    pub yolo: bool,
    pub partition: String,
    pub state: String,
    pub auto_approved_count: u64,
    pub downloads_count: usize,
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageDownloadRecord {
    pub id: String,
    pub filename: String,
    pub path: String,
    pub url: String,
    pub size_bytes: u64,
    pub success: bool,
    pub completed_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InjectedScriptInfo {
    pub injection_id: String,
    pub name: String,
    pub world: String,
    pub persist: bool,
    pub origin: String,
    pub sha256: String,
    pub length: usize,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptAuditEntry {
    pub timestamp_ms: u64,
    pub action: String, // "inject" | "eject" | "reinject_on_load" | "blocked_cross_origin"
    pub page_id: String,
    pub injection_id: String,
    pub name: String,
    pub origin: String,
    pub world: String,
    pub persist: bool,
    pub sha256: String,
}

struct StoredScript {
    info: InjectedScriptInfo,
    code: String,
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
    ephemeral_dir: Option<std::path::PathBuf>,
    rules: serde_json::Value,
    state: String,
    auto_approved_count: u64,
    visible: bool,
    standalone: bool,
    last_bounds: PageBounds,
    scripts: HashMap<String, StoredScript>,
    script_audit: Vec<ScriptAuditEntry>,
    downloads: Vec<PageDownloadRecord>,
    pending_download_dest: HashMap<String, std::path::PathBuf>,
}

#[derive(Default)]
pub struct PageSessionState {
    entries: Mutex<HashMap<String, PageEntry>>, // keyed by webview_label
    by_owner_and_page: Mutex<HashMap<(String, String), String>>, // (parent_window, page_id) -> webview_label
    pending: Mutex<HashMap<(String, String), oneshot::Sender<serde_json::Value>>>, // (webview_label, request_id)
    /// Per-label async mutex so concurrent `page_session_open` calls for the
    /// same `(parent_window, page_id)` serialize instead of racing into
    /// `WebviewWindowBuilder::build()` with a duplicate label.
    open_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Labels currently being destroyed programmatically via
    /// `remove_child_webview` so the window's `CloseRequested` handler lets the
    /// teardown proceed instead of calling `api.prevent_close()`.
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
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn url_origin(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    let host = u.host_str()?;
    match u.port() {
        Some(p) => Some(format!("{}://{}:{p}", u.scheme(), host.to_ascii_lowercase())),
        None => Some(format!("{}://{}", u.scheme(), host.to_ascii_lowercase())),
    }
}

pub fn sanitize_page_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("page_id must be 1..=64 characters".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("page_id may contain only ASCII letters, digits, '_' and '-'".to_string());
    }
    Ok(trimmed.to_string())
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

/// Strict navigation guard for embedded third-party `page-*` webviews:
/// ONLY remote http(s) origins (excluding `tauri.localhost` / `*.tauri.localhost`)
/// and `about:blank` are permitted. Local app origins (`tauri://`, `http://tauri.localhost`)
/// are ALWAYS denied so a third-party page can never satisfy `default.json` or `agent.json` ACLs.
pub fn allows_page_session_url(url: &Url) -> bool {
    match url.scheme() {
        "https" => !is_reserved_local_tauri_host(url.host_str()),
        "http" => !is_reserved_local_tauri_host(url.host_str()),
        "about" => url.as_str() == "about:blank",
        _ => false,
    }
}

fn is_reserved_local_tauri_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return true;
    };
    let lower = host.to_ascii_lowercase();
    lower == "tauri.localhost" || lower.ends_with(".tauri.localhost")
}

pub fn validate_page_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is required".to_string());
    }
    let candidate = if trimmed.contains("://") || trimmed == "about:blank" {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|e| format!("invalid URL: {e}"))?;
    if !allows_page_session_url(&parsed) {
        return Err(format!(
            "URL scheme or host is not permitted for page sessions: {}",
            parsed.scheme()
        ));
    }
    Ok(parsed)
}

fn generate_nonce() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn sanitize_partition(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw.unwrap_or("default").trim();
    if trimmed.is_empty() || trimmed == "default" {
        return Ok("default".to_string());
    }
    if trimmed == "ephemeral" || trimmed == "incognito" {
        return Ok("ephemeral".to_string());
    }
    if trimmed.len() > 48
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("partition must be 1..=48 ASCII letters, digits, '_' or '-'".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn sanitize_download_filename(raw: &str) -> String {
    let base = std::path::Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "download.bin".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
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
pub fn build_bridge_init_script(
    page_id: &str,
    nonce: &str,
    initial_yolo: bool,
    initial_rules: &serde_json::Value,
) -> String {
    let page_id_json = serde_json::to_string(page_id).unwrap_or_else(|_| "\"\"".into());
    let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".into());
    let rules_json = serde_json::to_string(initial_rules).unwrap_or_else(|_| "{}".into());
    let yolo_lit = if initial_yolo { "true" } else { "false" };

    format!(
        r#"(function() {{
  if (window !== window.top) return;
  if (window.__omtPageBridgeInstalled) return;
  try {{ Object.defineProperty(window, '__omtPageBridgeInstalled', {{ value: true, configurable: false }}); }} catch (_) {{}}

  const PAGE_ID = {page_id_json};
  const NONCE = {nonce_json};
  let yoloEnabled = {yolo_lit};
  let customRules = {rules_json} || {{}};
  let autoApprovedCount = 0;
  let lastState = 'idle';
  let interventionPhase = 'idle'; // 'idle' | 'pending_intervention' | 'resolved'
  let lastUrl = location.href;
  let lastTitle = document.title || '';
  let lastApprovalSig = '';
  let lastApprovalAt = 0;
  let lastYoloSig = '';
  let lastYoloAt = 0;
  let lastDomMutationAt = Date.now();
  let hadActivitySinceIdle = false;
  let domIdleEmittedForBurst = false;
  let activeNetworkRequests = 0;
  let lastNetworkActivityAt = Date.now();
  let snapshotSeq = 0;
  const snapshotCache = new Map();
  const auditLog = [];
  const injectedCleanups = new Map();
  const clickedButtons = typeof WeakSet !== 'undefined' ? new WeakSet() : null;

  // Passive network activity tracker for `page_wait_for(condition: "network_idle")`.
  // Wraps fetch/XHR without mutating payloads or leaking page data.
  try {{
    if (typeof window.fetch === 'function') {{
      const origFetch = window.fetch.bind(window);
      window.fetch = function() {{
        activeNetworkRequests += 1;
        lastNetworkActivityAt = Date.now();
        let finished = false;
        const done = () => {{
          if (finished) return;
          finished = true;
          activeNetworkRequests = Math.max(0, activeNetworkRequests - 1);
          lastNetworkActivityAt = Date.now();
        }};
        try {{
          const p = origFetch.apply(this, arguments);
          if (p && typeof p.finally === 'function') return p.finally(done);
          done();
          return p;
        }} catch (e) {{
          done();
          throw e;
        }}
      }};
    }}
    if (typeof XMLHttpRequest !== 'undefined' && XMLHttpRequest.prototype && XMLHttpRequest.prototype.send) {{
      const origSend = XMLHttpRequest.prototype.send;
      XMLHttpRequest.prototype.send = function() {{
        activeNetworkRequests += 1;
        lastNetworkActivityAt = Date.now();
        let finished = false;
        const done = () => {{
          if (finished) return;
          finished = true;
          activeNetworkRequests = Math.max(0, activeNetworkRequests - 1);
          lastNetworkActivityAt = Date.now();
        }};
        this.addEventListener('loadend', done, {{ once: true }});
        this.addEventListener('error', done, {{ once: true }});
        this.addEventListener('abort', done, {{ once: true }});
        try {{
          return origSend.apply(this, arguments);
        }} catch (e) {{
          done();
          throw e;
        }}
      }};
    }}
  }} catch (_) {{}}

  // Rate limiter for window.__omt.emit(name, payload)
  const emitTimestamps = [];
  function allowScriptEmit() {{
    const now = Date.now();
    while (emitTimestamps.length && now - emitTimestamps[0] > 5000) emitTimestamps.shift();
    if (emitTimestamps.length >= 20) return false;
    emitTimestamps.push(now);
    return true;
  }}

  function nativeInvoke(cmd, args) {{
    try {{
      const ti = window.__TAURI_INTERNALS__;
      if (ti && typeof ti.invoke === 'function') {{
        return ti.invoke(cmd, args);
      }}
    }} catch (_) {{}}
    return Promise.resolve();
  }}

  function report(kind, requestId, payload) {{
    try {{
      void nativeInvoke('page_session_report', {{
        nonce: NONCE,
        kind: String(kind || 'state'),
        requestId: requestId || null,
        payload: payload || {{}},
      }});
    }} catch (_) {{}}
  }}

  // Public minimal event emitter bridge for injected probes (`window.__omt.emit`).
  // Deliberately exposes ZERO host capabilities and NEVER reveals NONCE.
  try {{
    const omtApi = Object.freeze({{
      pageId: PAGE_ID,
      version: 1,
      emit: function(eventName, data) {{
        const name = String(eventName || '').trim().slice(0, 80);
        if (!name) return false;
        if (!allowScriptEmit()) return false;
        let safeData = null;
        try {{
          const s = JSON.stringify(data === undefined ? null : data);
          if (s && s.length > 32768) {{
            safeData = {{ truncated: true, preview: s.slice(0, 4096) }};
          }} else {{
            safeData = s ? JSON.parse(s) : null;
          }}
        }} catch (_) {{
          safeData = String(data).slice(0, 4096);
        }}
        report('script_event', null, {{
          event_name: name,
          data: safeData,
          url: location.href,
          title: document.title || '',
          timestamp: new Date().toISOString(),
        }});
        return true;
      }},
    }});
    Object.defineProperty(window, '__omt', {{
      value: omtApi,
      configurable: false,
      enumerable: false,
      writable: false,
    }});
  }} catch (_) {{}}

  // Capture uncaught page errors -> `page_error` event on bus
  try {{
    let lastErrAt = 0;
    window.addEventListener('error', (ev) => {{
      const now = Date.now();
      if (now - lastErrAt < 2000) return;
      lastErrAt = now;
      report('page_error', null, {{
        message: String((ev && ev.message) || 'Script error').slice(0, 500),
        source: String((ev && ev.filename) || '').slice(0, 200),
        line: ev && ev.lineno ? Number(ev.lineno) : 0,
        url: location.href,
        timestamp: new Date().toISOString(),
      }});
    }});
    window.addEventListener('unhandledrejection', (ev) => {{
      const now = Date.now();
      if (now - lastErrAt < 2000) return;
      lastErrAt = now;
      const reason = ev && ev.reason;
      report('page_error', null, {{
        message: String((reason && reason.message) || reason || 'Unhandled promise rejection').slice(0, 500),
        source: 'unhandledrejection',
        url: location.href,
        timestamp: new Date().toISOString(),
      }});
    }});
  }} catch (_) {{}}

  // ---- Hard-coded Safety Boundaries for YOLO auto-approve ----
  const BLOCKED_YOLO_HOSTS = [
    'accounts.google.com',
    'myaccount.google.com',
    'payments.google.com',
    'pay.google.com',
    'billing.google.com',
    'console.cloud.google.com',
    'auth.openai.com',
    'auth0.openai.com',
    'platform.openai.com',
    'checkout.stripe.com',
    'billing.stripe.com',
  ];

  const HARD_DENY_PATTERNS = [
    {{ reason: 'negative_action', re: /^(不允许|拒绝|取消|停止|关闭)$/ }},
    {{ reason: 'negative_action', re: /\b(don'?t\s+allow|do\s+not\s+allow|deny|reject|cancel|decline|stop|dismiss)\b/i }},
    {{ reason: 'destructive', re: /(删除|移除|清空|重置|销毁|永久删除)/ }},
    {{ reason: 'destructive', re: /\b(delete|remove|erase|purge|reset|destroy|drop\s+table)\b/i }},
    {{ reason: 'auth_signout', re: /(退出登录|退出账号|注销|切换账号|授权应用|授予权限)/ }},
    {{ reason: 'auth_signout', re: /\b(sign\s*out|log\s*out|logout|authorize\s+app|grant\s+access|oauth)\b/i }},
    {{ reason: 'payment_billing', re: /(支付|付款|购买|立即购买|订阅|开通会员|升级套餐|结账|充值)/ }},
    {{ reason: 'payment_billing', re: /\b(pay|payment|purchase|buy\s+now|subscribe|checkout|upgrade\s+plan|place\s+order)\b/i }},
    {{ reason: 'credential_input', re: /(输入密码|验证码|双重验证|安全码)/ }},
    {{ reason: 'credential_input', re: /\b(password|passcode|verification\s+code|otp|2fa|credit\s+card|cvv)\b/i }},
    {{ reason: 'public_share', re: /(公开分享|发布到公开|所有人可见)/ }},
    {{ reason: 'public_share', re: /\b(share\s+publicly|make\s+public|publish\s+publicly)\b/i }},
  ];

  const LEGAL_DENY_PATTERNS = [
    /(同意条款|接受条款|服务条款|隐私政策|用户协议)/,
    /\b(agree\s+to\s+terms|accept\s+terms|terms\s+of\s+service|privacy\s+policy|legal\s+terms)\b/i,
  ];

  const SEND_DENY_PATTERNS = [
    /^(发送|提交|发布|回复)$/,
    /^(send|send\s+message|submit|post|publish|reply)$/i,
  ];

  const DEFAULT_APPROVE_TEXTS = [
    '允许', '允许一次', '批准', '继续', '确认执行',
    'allow', 'allow once', 'approve', 'continue', 'run', 'run command', 'confirm',
  ];

  const DEFAULT_DENY_TEXTS = [
    '不允许', '拒绝', '取消',
    "don't allow", 'do not allow', 'deny', 'reject', 'cancel', 'decline',
  ];

  const APPROVAL_CONTEXT_CUES = [
    'flagged as potentially unsafe',
    'potentially unsafe',
    'review this action',
    'approve this action',
    'allow this action',
    'permission',
    '请审核',
    '可能敏感的操作',
    '敏感的操作和信息',
    '是否允许',
    '需要你的确认',
    '等待确认',
    '选择账号',
    'choose an account',
  ];

  const QUOTA_CUES = [
    'rate limit', 'quota exceeded', 'too many requests', 'usage limit', 'reached your limit',
    '配额已用完', '达到上限', '请求过于频繁', '请稍后再试',
  ];

  const CAPTCHA_CUES = [
    'verify you are human', 'captcha', '人机验证',
  ];

  const QUOTA_OR_CAPTCHA_CUES = QUOTA_CUES.concat(CAPTCHA_CUES);

  const FAILURE_PATTERNS = [
    {{ code: 'quota_or_rate_limit', re: /(rate\s*limit|quota\s*exceeded|too\s*many\s*requests|usage\s*limit|reached\s+your\s+limit|limit\s+reached|配额已用完|达到上限|请求过于频繁|超出限额|额度不足)/i }},
    {{ code: 'safety_blocked', re: /(violates?\s+our\s+polic|safety\s+polic|content\s+polic|blocked\s+by\s+safety|unsafe\s+content|i\s+(?:can'?t|cannot)\s+(?:help|assist)\s+with\s+that|违反.*政策|安全策略|内容受限|无法协助)/i }},
    {{ code: 'network_error', re: /(network\s+error|failed\s+to\s+fetch|connection\s+(?:lost|reset|refused|failed)|offline|err_network|request\s+timed\s*out|网络连接|网络错误|连接中断|请求超时)/i }},
    {{ code: 'generation_error', re: /(something\s+went\s+wrong|unable\s+to\s+generate|error\s+generating|couldn'?t\s+generate|failed\s+to\s+generate|an\s+error\s+occurred|response\s+was\s+interrupted|出了点问题|生成失败|发生错误|回答中断)/i }},
  ];

  const COOKIE_CONSENT_CUES = [
    'use cookies', 'uses cookies', 'cookie preferences', 'cookie settings', 'accept cookies',
    'privacy preferences', '使用 cookie', '使用cookies', '隐私偏好', 'cookie 设置',
  ];

  const COOKIE_ACCEPT_TEXTS = [
    'accept all', 'accept all cookies', 'accept cookies', 'allow all cookies', 'agree',
    '接受全部', '全部接受', '同意', '同意并继续',
  ];

  function isBlockedYoloOrigin() {{
    const host = (location.hostname || '').toLowerCase();
    if (!host) return true;
    for (const b of BLOCKED_YOLO_HOSTS) {{
      if (host === b || host.endsWith('.' + b)) return true;
    }}
    const p = (location.pathname || '').toLowerCase();
    if (p.includes('/signin') || p.includes('/login') || p.includes('/oauth') || p.includes('/billing') || p.includes('/checkout')) {{
      return true;
    }}
    return false;
  }}

  function normText(s) {{
    return String(s || '').replace(/\s+/g, ' ').trim();
  }}

  function sanitizeUrlForSnapshot(raw) {{
    if (!raw || typeof raw !== 'string') return undefined;
    try {{
      const u = new URL(raw, location.href);
      if (u.protocol === 'javascript:' || u.protocol === 'data:') return u.protocol + '[redacted]';
      return u.origin + u.pathname + (u.search ? '?[redacted]' : '');
    }} catch (_) {{
      return raw.slice(0, 120);
    }}
  }}

  // Hidden native windows (visible: false on macOS WKWebView) truly defer layout so
  // document.body.getBoundingClientRect() returns 0x0 even though children exist.
  // Do NOT key off document.hidden alone: visible-but-unfocused WKWebView child
  // windows report document.hidden === true even when layout rects are valid (so
  // trusting document.hidden would falsely treat 708x0 decorative elements as visible).
  function isLayoutDeferred() {{
    try {{
      const b = document.body || document.documentElement;
      if (!b) return false;
      const r = b.getBoundingClientRect();
      return r.width < 1 && r.height < 1 && b.children && b.children.length > 0;
    }} catch (_) {{
      return false;
    }}
  }}

  function isSubtreeSkipped(el) {{
    try {{
      if (el.hidden === true) return true;
      const style = window.getComputedStyle(el);
      if (!style || style.display === 'none' || parseFloat(style.opacity) === 0) {{
        return true;
      }}
      return false;
    }} catch (_) {{
      return false;
    }}
  }}

  function isCssHidden(el) {{
    try {{
      if (el.hidden === true) return true;
      if (el.getAttribute && el.getAttribute('aria-hidden') === 'true') return true;
      const style = window.getComputedStyle(el);
      if (!style || style.display === 'none' || style.visibility === 'hidden' || parseFloat(style.opacity) === 0) {{
        return true;
      }}
      if (style.height === '0px' || style.maxHeight === '0px' || style.width === '0px') {{
        return true;
      }}
      return false;
    }} catch (_) {{
      return true;
    }}
  }}

  function isVisible(el) {{
    if (!el || el.nodeType !== 1) return false;
    if (isCssHidden(el)) return false;
    try {{
      const rect = el.getBoundingClientRect();
      if (rect.width >= 2 && rect.height >= 2) return true;
      if (isLayoutDeferred()) {{
        let cur = el.parentElement;
        while (cur && cur.nodeType === 1) {{
          if (isCssHidden(cur)) return false;
          cur = cur.parentElement;
        }}
        return true;
      }}
      return false;
    }} catch (_) {{
      return false;
    }}
  }}

  function isDisabled(el) {{
    if (!el) return true;
    if (el.disabled) return true;
    const aria = el.getAttribute && el.getAttribute('aria-disabled');
    return aria === 'true';
  }}

  function localCssPath(el) {{
    if (!el || el.nodeType !== 1) return '';
    const testId = el.getAttribute('data-testid') || el.getAttribute('data-test-id');
    if (testId && testId.length <= 64 && !testId.includes('"')) {{
      const attr = el.hasAttribute('data-testid') ? 'data-testid' : 'data-test-id';
      return el.tagName.toLowerCase() + '[' + attr + '="' + testId + '"]';
    }}
    if (el.id && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(el.id)) {{
      return '#' + el.id;
    }}
    const aria = el.getAttribute('aria-label');
    if (aria && aria.length <= 48 && !aria.includes('"')) {{
      return el.tagName.toLowerCase() + '[aria-label="' + aria + '"]';
    }}
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 5) {{
      let seg = cur.tagName.toLowerCase();
      if (cur.id && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(cur.id)) {{
        parts.unshift('#' + cur.id);
        break;
      }}
      const tid = cur.getAttribute('data-testid') || cur.getAttribute('data-test-id');
      if (tid && tid.length <= 64 && !tid.includes('"')) {{
        const a = cur.hasAttribute('data-testid') ? 'data-testid' : 'data-test-id';
        parts.unshift(seg + '[' + a + '="' + tid + '"]');
        break;
      }}
      if (cur.parentElement) {{
        const siblings = Array.from(cur.parentElement.children).filter(c => c.tagName === cur.tagName);
        if (siblings.length > 1) {{
          seg += ':nth-of-type(' + (siblings.indexOf(cur) + 1) + ')';
        }}
      }}
      parts.unshift(seg);
      cur = cur.parentElement;
      depth++;
    }}
    return parts.join(' > ');
  }}

  function cssPath(el) {{
    if (!el || el.nodeType !== 1) return '';
    const chain = [];
    let cur = el;
    let guard = 0;
    while (cur && guard < 6) {{
      chain.unshift(localCssPath(cur));
      const root = cur.getRootNode && cur.getRootNode();
      if (root && root instanceof ShadowRoot && root.host) {{
        cur = root.host;
        guard++;
      }} else {{
        break;
      }}
    }}
    return chain.join(' >>> ');
  }}

  function querySelectorDeep(selector, root) {{
    const base = root || document;
    if (!selector || typeof selector !== 'string') return null;
    if (selector.includes(' >>> ')) {{
      const parts = selector.split(' >>> ').map(s => s.trim()).filter(Boolean);
      let curRoot = base;
      let found = null;
      for (let i = 0; i < parts.length; i++) {{
        try {{ found = curRoot.querySelector(parts[i]); }} catch (_) {{ return null; }}
        if (!found) return null;
        if (i < parts.length - 1) {{
          if (!found.shadowRoot) return null;
          curRoot = found.shadowRoot;
        }}
      }}
      return found;
    }}
    try {{
      const direct = base.querySelector(selector);
      if (direct) return direct;
    }} catch (_) {{ return null; }}
    const queue = [base];
    let visited = 0;
    while (queue.length && visited < 400) {{
      const node = queue.shift();
      visited++;
      const els = node.querySelectorAll ? node.querySelectorAll('*') : [];
      for (const el of els) {{
        if (el.shadowRoot) {{
          try {{
            const hit = el.shadowRoot.querySelector(selector);
            if (hit) return hit;
          }} catch (_) {{}}
          queue.push(el.shadowRoot);
        }}
      }}
    }}
    return null;
  }}

  function queryAllDeep(selectors, root) {{
    const out = [];
    const seen = new Set();
    const base = root || document;
    const roots = [base];
    const seenRoots = new Set([base]);
    for (let i = 0; i < roots.length && roots.length < 200; i++) {{
      const r = roots[i];
      for (const sel of selectors || []) {{
        if (!sel || typeof sel !== 'string') continue;
        if (sel.includes(' >>> ')) {{
          const hit = querySelectorDeep(sel, r);
          if (hit && !seen.has(hit)) {{ seen.add(hit); out.push(hit); }}
          continue;
        }}
        try {{
          for (const el of r.querySelectorAll(sel)) {{
            if (!seen.has(el)) {{ seen.add(el); out.push(el); }}
          }}
        }} catch (_) {{}}
      }}
      try {{
        for (const el of r.querySelectorAll('*')) {{
          if (el.shadowRoot && !seenRoots.has(el.shadowRoot)) {{
            seenRoots.add(el.shadowRoot);
            roots.push(el.shadowRoot);
          }}
        }}
      }} catch (_) {{}}
    }}
    return out;
  }}

  function detectAdapter() {{
    if (customRules && typeof customRules.adapter === 'string' && customRules.adapter) {{
      return customRules.adapter;
    }}
    const host = (location.hostname || '').toLowerCase();
    if (host === 'gemini.google.com' || host.endsWith('.gemini.google.com')) return 'gemini';
    if (host === 'chatgpt.com' || host === 'chat.openai.com') return 'chatgpt';
    if (host === 'claude.ai') return 'claude';
    return 'generic';
  }}

  function isLoginRequiredPage() {{
    const host = (location.hostname || '').toLowerCase();
    if (host === 'accounts.google.com' || host.includes('auth.openai.com') || host.includes('login')) {{
      return true;
    }}
    try {{
      const pw = querySelectorDeep('input[type="password"]');
      if (pw && isVisible(pw)) return true;
    }} catch (_) {{}}
    return false;
  }}

  function isSensitiveInputEl(el) {{
    if (!el || el.nodeType !== 1) return false;
    const tag = el.tagName.toLowerCase();
    if (tag !== 'input') return false;
    const t = String(el.getAttribute('type') || 'text').toLowerCase();
    const ac = String(el.getAttribute('autocomplete') || '').toLowerCase();
    const name = String(el.getAttribute('name') || '').toLowerCase();
    const id = String(el.id || '').toLowerCase();
    const aria = String(el.getAttribute('aria-label') || '').toLowerCase();
    if (t === 'password') return true;
    if (ac.includes('cc-') || ac === 'one-time-code' || ac === 'current-password' || ac === 'new-password') return true;
    if (/(password|passwd|otp|totp|2fa|mfa|captcha|verification.?code|验证码|密码)/i.test(name + ' ' + id + ' ' + aria)) return true;
    return false;
  }}

  function checkHardDeny(el, container) {{
    if (isSensitiveInputEl(el)) return 'sensitive_form_input';
    if (isBlockedYoloOrigin()) return 'blocked_origin';
    const texts = [
      normText(el && (el.innerText || el.textContent)),
      normText(el && el.getAttribute && el.getAttribute('aria-label')),
    ].filter(Boolean);
    const customDeny = Array.isArray(customRules.extra_deny_patterns) ? customRules.extra_deny_patterns : [];

    for (const s of texts) {{
      for (const rule of HARD_DENY_PATTERNS) {{
        if (rule.re.test(s)) return rule.reason;
      }}
      if (!customRules.allow_legal_accept) {{
        for (const re of LEGAL_DENY_PATTERNS) {{
          if (re.test(s)) return 'legal_terms';
        }}
      }}
      if (!customRules.allow_send_click) {{
        for (const re of SEND_DENY_PATTERNS) {{
          if (re.test(s)) return 'send_message';
        }}
      }}
      for (const pat of customDeny) {{
        try {{
          if (pat && new RegExp(pat, 'i').test(s)) return 'custom_deny:' + pat;
        }} catch (_) {{}}
      }}
    }}
    const scope = container || (el && el.closest && el.closest('form, [role="dialog"], [role="alertdialog"], [aria-modal="true"]'));
    if (scope) {{
      try {{
        const sensitiveInput = scope.querySelector(
          'input[type="password"], input[autocomplete*="cc-"], input[autocomplete="one-time-code"], input[name*="password" i], input[name*="otp" i], input[name*="captcha" i]'
        );
        if (sensitiveInput && isVisible(sensitiveInput)) return 'sensitive_form_input';
      }} catch (_) {{}}
      // Also inspect the enclosing dialog/form body text so generic buttons
      // ("Confirm" / "Continue") inside destructive, payment, auth, or legal
      // modals cannot be auto-clicked by YOLO. Skip `negative_action` here
      // because safe approval dialogs legitimately contain a sibling "Cancel" button.
      const scopeText = normText(scope.innerText || scope.textContent).slice(0, 1500);
      if (scopeText) {{
        for (const rule of HARD_DENY_PATTERNS) {{
          if (rule.reason === 'negative_action') continue;
          if (rule.re.test(scopeText)) return rule.reason;
        }}
        if (!customRules.allow_legal_accept) {{
          for (const re of LEGAL_DENY_PATTERNS) {{
            if (re.test(scopeText)) return 'legal_terms';
          }}
        }}
        for (const pat of customDeny) {{
          try {{
            if (pat && new RegExp(pat, 'i').test(scopeText)) return 'custom_deny:' + pat;
          }} catch (_) {{}}
        }}
      }}
    }}
    return null;
  }}

  function matchesButtonLabels(el, list) {{
    const txt = normText(el.innerText || el.textContent).toLowerCase();
    const aria = normText(el.getAttribute('aria-label')).toLowerCase();
    for (const raw of list) {{
      const pat = normText(raw).toLowerCase();
      if (!pat) continue;
      if (txt === pat || aria === pat) return raw;
    }}
    return null;
  }}

  function getApproveTexts() {{
    const extra = Array.isArray(customRules.approve_button_texts) ? customRules.approve_button_texts : [];
    return extra.length ? extra : DEFAULT_APPROVE_TEXTS;
  }}

  function getDenyTexts() {{
    const extra = Array.isArray(customRules.deny_button_texts) ? customRules.deny_button_texts : [];
    return extra.length ? extra : DEFAULT_DENY_TEXTS;
  }}

  function getApprovalCues() {{
    const extra = Array.isArray(customRules.keyword_patterns) ? customRules.keyword_patterns : [];
    return APPROVAL_CONTEXT_CUES.concat(extra.map(s => String(s || '').toLowerCase()).filter(Boolean));
  }}

  function classifyInteractive(el) {{
    if (!el || el.nodeType !== 1) return null;
    const tag = el.tagName.toLowerCase();
    const role = (el.getAttribute('role') || '').toLowerCase();
    if (tag === 'button' || role === 'button') return 'button';
    if (tag === 'a' && el.hasAttribute('href')) return 'link';
    if (role === 'link') return 'link';
    if (tag === 'textarea' || el.isContentEditable || role === 'textbox') return 'textbox';
    if (tag === 'select' || role === 'combobox' || role === 'listbox') return 'select';
    if (tag === 'input') {{
      const t = (el.getAttribute('type') || 'text').toLowerCase();
      if (t === 'checkbox' || t === 'radio') return t;
      if (t === 'submit' || t === 'button') return 'button';
      return 'input';
    }}
    if (role === 'checkbox' || role === 'radio' || role === 'switch') return role;
    if (role === 'menuitem' || role === 'option' || role === 'tab') return role;
    return null;
  }}

  function scoreInterventionNode(el, interactiveType) {{
    if (!interactiveType || !isVisible(el) || isDisabled(el)) {{
      return {{ score: 0, reasons: [], hard_denied: false, deny_reason: null, needs_user: false }};
    }}
    const txt = normText(el.innerText || el.textContent);
    const aria = normText(el.getAttribute('aria-label'));
    const combined = (txt + ' ' + aria + ' ' + String(el.getAttribute('placeholder') || '') + ' ' + String(el.getAttribute('name') || '')).trim();
    let denyReason = checkHardDeny(el, null);
    let score = 0;
    const reasons = [];
    let needsUser = false;

    if (isLoginRequiredPage()) {{
      const tag = el.tagName.toLowerCase();
      const inputType = tag === 'input' ? String(el.getAttribute('type') || 'text').toLowerCase() : '';
      const isLoginInput = interactiveType === 'input' || interactiveType === 'textbox'
        || ['email', 'tel', 'text', 'password', 'number'].includes(inputType);
      const isLoginButton = (interactiveType === 'button' || interactiveType === 'link') && (
        inputType === 'submit'
        || el.id === 'identifierNext'
        || el.id === 'passwordNext'
        || !!el.closest('#identifierNext, #passwordNext, form')
        || /(next|suivant|weiter|siguiente|次へ|다음|continue|continuer|sign\s*in|log\s*in|connexion|se\s*connecter|create\s*account|cr[eé]er\s*un\s*compte|use\s*another\s*account|try\s*another\s*way|verify|v[eé]rifier|继续|下一步|登录|使用其他账号|创建账号|验证)/i.test(combined)
      );
      if (isLoginInput) {{
        score = Math.max(score, isSensitiveInputEl(el) ? 95 : 88);
        reasons.push(isSensitiveInputEl(el) ? 'login_sensitive_input' : 'login_form_input');
        needsUser = true;
        denyReason = denyReason || 'login_page_requires_user';
      }} else if (isLoginButton) {{
        score = Math.max(score, 85);
        reasons.push('login_flow_action');
        needsUser = true;
        denyReason = denyReason || 'login_page_requires_user';
      }}
    }}

    const approveMatch = matchesButtonLabels(el, getApproveTexts());
    if (approveMatch) {{
      score += 45;
      reasons.push('allowlist_label:' + approveMatch);
    }}
    const inDialog = !!el.closest('[role="dialog"], [role="alertdialog"], mat-dialog-container, dialog[open]');
    if (inDialog) {{
      score += 25;
      reasons.push('inside_dialog');
    }}
    const cues = getApprovalCues();
    let parent = el.parentElement;
    let hasCue = false;
    let hasDenySibling = false;
    for (let d = 0; d < 6 && parent && parent !== document.body; d++, parent = parent.parentElement) {{
      const pt = normText(parent.innerText || parent.textContent);
      if (pt && pt.length <= 4000) {{
        const low = pt.toLowerCase();
        if (!hasCue && cues.some(c => low.includes(c))) {{
          hasCue = true;
          score += 25;
          reasons.push('approval_context_cue');
        }}
        if (!hasDenySibling) {{
          const sibs = Array.from(parent.querySelectorAll('button, [role="button"]')).filter(b => b !== el && isVisible(b));
          if (sibs.some(b => !!matchesButtonLabels(b, getDenyTexts()))) {{
            hasDenySibling = true;
            score += 20;
            reasons.push('paired_with_deny_button');
          }}
        }}
      }}
    }}
    if (/(choose|select|continue|verify|confirm|allow|sign\s*in|suivant|connexion|继续|确认|允许|选择|验证|登录)/i.test(txt + ' ' + aria) && !approveMatch) {{
      score += 15;
      reasons.push('intervention_keyword');
    }}
    return {{
      score: Math.min(100, score),
      reasons,
      hard_denied: !!denyReason,
      deny_reason: denyReason,
      needs_user: needsUser || !!denyReason,
      matched_allow_rule: approveMatch || null,
    }};
  }}

  function detectCaptchaOrQuota() {{
    const iframes = queryAllDeep(['iframe']).filter(isVisible);
    for (const f of iframes) {{
      const src = String(f.getAttribute('src') || '').toLowerCase();
      const title = String(f.getAttribute('title') || '').toLowerCase();
      if (src.includes('recaptcha') || src.includes('hcaptcha') || src.includes('turnstile') || title.includes('captcha') || title.includes('challenge')) {{
        return {{ kind: 'captcha_iframe', summary: 'CAPTCHA iframe detected: ' + sanitizeUrlForSnapshot(src), selector: cssPath(f) }};
      }}
    }}
    const dialogs = queryAllDeep(['[role="dialog"]', '[role="alertdialog"]', '[role="alert"]', 'dialog[open]', 'mat-dialog-container']).filter(isVisible);
    for (const d of dialogs) {{
      const txt = normText(d.innerText || d.textContent);
      const low = txt.toLowerCase();
      if (CAPTCHA_CUES.some(c => low.includes(c))) {{
        return {{ kind: 'captcha_challenge', summary: txt.slice(0, 500), selector: cssPath(d) }};
      }}
      if (COOKIE_CONSENT_CUES.some(c => low.includes(c))) {{
        const btns = Array.from(d.querySelectorAll('button, [role="button"]')).filter(b => isVisible(b) && !isDisabled(b));
        const acceptBtn = btns.find(b => !!matchesButtonLabels(b, COOKIE_ACCEPT_TEXTS));
        return {{
          kind: 'cookie_consent',
          summary: txt.slice(0, 500),
          selector: acceptBtn ? cssPath(acceptBtn) : cssPath(d),
          acceptBtn: acceptBtn || null,
          buttons: btns.map(b => ({{
            text: normText(b.innerText || b.textContent),
            aria_label: normText(b.getAttribute('aria-label')),
            selector: cssPath(b),
          }})),
        }};
      }}
    }}
    return null;
  }}

  function classifyFailureText(text) {{
    const clean = normText(text);
    if (!clean) return null;
    for (const rule of FAILURE_PATTERNS) {{
      if (rule.re.test(clean)) {{
        return {{ failure_code: rule.code, failure_reason: clean.slice(0, 500) }};
      }}
    }}
    return null;
  }}

  function getWaitingUserSelectors() {{
    const custom = Array.isArray(customRules.waiting_user_selectors) ? customRules.waiting_user_selectors : [];
    if (custom.length) return custom;
    const adapter = detectAdapter();
    if (adapter === 'gemini') return ['spark-waiting-for-user-banner'];
    return [];
  }}

  function detectWaitingForUser() {{
    const selectors = getWaitingUserSelectors();
    if (!selectors.length) return null;
    for (const el of queryAllDeep(selectors)) {{
      if (!isVisible(el)) continue;
      // Ignore inert placeholder shells (e.g. Angular `<!---->` comment-only nodes).
      const txt = normText(el.innerText || el.textContent);
      const hasVisibleInteractive = Array.from(el.querySelectorAll('button, [role="button"], input, textarea, a[href]'))
        .some(c => isVisible(c) && !isDisabled(c));
      if (!txt && !hasVisibleInteractive) continue;
      return {{
        selector: cssPath(el),
        summary: (txt || 'Page is waiting for user input').slice(0, 500),
      }};
    }}
    return null;
  }}

  function getErrorSelectors() {{
    const custom = Array.isArray(customRules.error_selectors) ? customRules.error_selectors : [];
    const defaults = [
      '[data-test-id*="error" i]',
      '[data-testid*="error" i]',
      '.error-message',
      'error-banner',
      'mat-snack-bar-container',
      '[role="dialog"]',
      '[role="alertdialog"]',
      '[role="alert"]',
    ];
    return custom.concat(defaults);
  }}

  function detectFailure() {{
    const customOnly = new Set(Array.isArray(customRules.error_selectors) ? customRules.error_selectors : []);
    for (const sel of getErrorSelectors()) {{
      const els = queryAllDeep([sel]).filter(isVisible);
      for (const el of els) {{
        const txt = normText(el.innerText || el.textContent);
        if (!txt) continue;
        const matched = classifyFailureText(txt);
        if (matched) {{
          return {{ ...matched, selector: cssPath(el) }};
        }}
        if (customOnly.has(sel)) {{
          return {{
            failure_code: 'generation_error',
            failure_reason: txt.slice(0, 500),
            selector: cssPath(el),
          }};
        }}
      }}
    }}
    // Also check if the latest assistant turn itself is a short standalone error/safety notice.
    const items = readTranscriptItems(2);
    if (items.length) {{
      const last = items[items.length - 1];
      if (last && last.role === 'assistant' && last.text && last.text.length <= 400) {{
        const matched = classifyFailureText(last.text);
        if (matched) {{
          return {{ ...matched, selector: null }};
        }}
      }}
    }}
    return null;
  }}

  function findApprovalPrompt() {{
    const approveTexts = getApproveTexts();
    const denyTexts = getDenyTexts();
    const cues = getApprovalCues();
    const customContainers = Array.isArray(customRules.approval_container_selectors)
      ? customRules.approval_container_selectors : [];

    const candidateSelectors = customContainers.concat([
      '[role="alertdialog"]',
      '[role="dialog"]',
      'dialog[open]',
      'mat-dialog-container',
      'confirmation-dialog',
      '[data-test-id*="confirm" i]',
      '[data-test-id*="approv" i]',
      '[data-testid*="confirm" i]',
      '[data-testid*="approv" i]',
    ]);

    const containers = queryAllDeep(candidateSelectors).filter(isVisible);
    const allButtons = queryAllDeep(['button', '[role="button"]'])
      .filter(el => isVisible(el) && !isDisabled(el));

    for (const btn of allButtons) {{
      if (!matchesButtonLabels(btn, approveTexts)) continue;
      let ancestor = btn.parentElement;
      for (let depth = 0; depth < 7 && ancestor && ancestor !== document.body; depth++, ancestor = ancestor.parentElement) {{
        const areaText = normText(ancestor.innerText || ancestor.textContent);
        if (!areaText || areaText.length > 4000) continue;
        const lower = areaText.toLowerCase();
        const hasCue = cues.some(c => lower.includes(c));
        const siblingBtns = Array.from(ancestor.querySelectorAll('button, [role="button"]'))
          .filter(b => isVisible(b) && !isDisabled(b));
        const denyBtn = siblingBtns.find(b => b !== btn && !!matchesButtonLabels(b, denyTexts));
        if (hasCue || denyBtn) {{
          if (!containers.includes(ancestor)) containers.push(ancestor);
          break;
        }}
      }}
    }}

    for (const box of containers) {{
      const boxText = normText(box.innerText || box.textContent);
      if (!boxText) continue;
      const lower = boxText.toLowerCase();
      const btns = Array.from(box.querySelectorAll('button, [role="button"]'))
        .filter(b => isVisible(b) && !isDisabled(b));
      let approveBtn = null;
      let matchedRule = null;
      let blockedReason = null;
      for (const b of btns) {{
        const matched = matchesButtonLabels(b, approveTexts);
        if (!matched) continue;
        const denyReason = checkHardDeny(b, box);
        if (denyReason) {{
          blockedReason = denyReason;
          continue;
        }}
        approveBtn = b;
        matchedRule = matched;
        break;
      }}
      const denyBtn = btns.find(b => !!matchesButtonLabels(b, denyTexts));
      const hasCue = cues.some(c => lower.includes(c));
      if ((approveBtn || blockedReason) && (hasCue || denyBtn || customContainers.length > 0)) {{
        return {{
          container: box,
          summary: boxText.slice(0, 1200),
          approveBtn,
          matchedRule,
          blockedReason,
          denyBtn: denyBtn || null,
          buttons: btns.map(b => ({{
            text: normText(b.innerText || b.textContent),
            aria_label: normText(b.getAttribute('aria-label')),
            selector: cssPath(b),
            deny_reason: checkHardDeny(b, box),
          }})),
        }};
      }}
    }}
    return null;
  }}

  function findStopButton() {{
    const adapter = detectAdapter();
    const custom = Array.isArray(customRules.stop_button_selectors) ? customRules.stop_button_selectors : [];
    const selectors = custom.concat(
      adapter === 'chatgpt'
        ? ['button[data-testid="stop-button"]', 'button[aria-label*="Stop" i]']
        : adapter === 'gemini'
          ? [
              'button[aria-label="Stop response"]',
              'button[aria-label*="Stop response" i]',
              'button[aria-label*="停止回答"]',
              'button[aria-label*="Stop" i]',
              'button[aria-label*="停止"]',
              'button[mattooltip*="Stop" i]',
              'button[mattooltip*="停止"]',
              'button[data-test-id*="stop" i]',
              'button[data-testid*="stop" i]',
              '.stop-button',
            ]
          : [
              'button[aria-label*="Stop" i]',
              'button[aria-label*="停止"]',
              'button[mattooltip*="Stop" i]',
              'button[mattooltip*="停止"]',
              'button[data-test-id*="stop" i]',
              'button[data-testid*="stop" i]',
              '.stop-button',
            ]
    );
    for (const el of queryAllDeep(selectors)) {{
      if (isVisible(el) && !isDisabled(el)) return el;
    }}
    return null;
  }}

  function findBusyIndicator() {{
    const custom = Array.isArray(customRules.busy_selectors) ? customRules.busy_selectors : [];
    const selectors = custom.length
      ? custom
      : [
          'mat-progress-bar:not([mode="determinate"])',
          'mat-spinner',
          'mat-progress-spinner',
          '[role="progressbar"]:not([aria-valuenow="100"])',
        ];
    const deferred = isLayoutDeferred();
    for (const el of queryAllDeep(selectors)) {{
      if (!isVisible(el)) continue;
      // Never treat live-region containers or determinate bars as active generation spinners.
      const cls = typeof el.className === 'string' ? el.className : '';
      if (cls.includes('hotline-card-live-region')) continue;
      if (el.tagName.toLowerCase() === 'mat-progress-bar' && String(el.getAttribute('mode') || '').toLowerCase() === 'determinate') {{
        continue;
      }}
      if (!deferred) {{
        try {{
          const r = el.getBoundingClientRect();
          if (r.width < 2 || r.height < 2) continue;
        }} catch (_) {{ continue; }}
      }}
      return el;
    }}
    return null;
  }}

  function findComposer(overrideSelector) {{
    if (!overrideSelector && isLoginRequiredPage()) {{
      return null;
    }}
    const adapter = detectAdapter();
    const custom = Array.isArray(customRules.composer_selectors) ? customRules.composer_selectors : [];
    const selectors = []
      .concat(overrideSelector ? [overrideSelector] : [])
      .concat(custom)
      .concat(
        adapter === 'chatgpt'
          ? ['#prompt-textarea', 'div[contenteditable="true"]#prompt-textarea', 'textarea[name="prompt-textarea"]']
          : adapter === 'gemini'
            ? [
                'rich-textarea .ql-editor[contenteditable="true"]',
                'rich-textarea [contenteditable="true"]',
                'div[contenteditable="true"][role="textbox"]',
                'textarea[placeholder*="Try @"]',
                'div[contenteditable="true"][aria-label*="prompt" i]',
                'div[contenteditable="true"][aria-label*="Gemini" i]',
              ]
            : [
                'div[contenteditable="true"][role="textbox"]',
                'textarea',
                'div[contenteditable="true"]',
              ]
      );
    for (const el of queryAllDeep(selectors)) {{
      if (isVisible(el) && !isDisabled(el) && !isSensitiveInputEl(el)) return el;
    }}
    return null;
  }}

  function findSendButton() {{
    const adapter = detectAdapter();
    const custom = Array.isArray(customRules.send_button_selectors) ? customRules.send_button_selectors : [];
    const selectors = custom.concat(
      adapter === 'chatgpt'
        ? ['button[data-testid="send-button"]', 'button[aria-label*="Send" i]']
        : [
            'button[aria-label*="Send" i]',
            'button[aria-label*="发送"]',
            'button[aria-label*="Submit" i]',
            'button[aria-label*="提交"]',
            'button[data-test-id*="send" i]',
            'button[data-testid*="send" i]',
            'button.send-button',
          ]
    );
    for (const el of queryAllDeep(selectors)) {{
      if (isVisible(el) && !isDisabled(el)) return el;
    }}
    return null;
  }}

  function getModeToggles() {{
    if (customRules && customRules.mode_toggles && typeof customRules.mode_toggles === 'object' && !Array.isArray(customRules.mode_toggles)) {{
      const keys = Object.keys(customRules.mode_toggles);
      if (keys.length) return customRules.mode_toggles;
    }}
    const adapter = detectAdapter();
    if (adapter === 'gemini') {{
      return {{
        chat: 'chat-spark-toggle gem-segmented-button:nth-of-type(1) button',
        task: 'chat-spark-toggle gem-segmented-button:nth-of-type(2) button',
      }};
    }}
    return {{}};
  }}

  function getModePickerSelectors() {{
    const custom = Array.isArray(customRules.mode_picker_selectors) ? customRules.mode_picker_selectors : [];
    if (custom.length) return custom;
    const adapter = detectAdapter();
    if (adapter === 'gemini') {{
      return ['button[data-test-id="bard-mode-menu-button"]'];
    }}
    return [];
  }}

  function detectPageMode() {{
    const toggles = getModeToggles();
    const available = [];
    let activeMode = null;
    for (const [id, sel] of Object.entries(toggles)) {{
      if (!sel || typeof sel !== 'string') continue;
      const el = querySelectorDeep(sel);
      if (!el) continue;
      const ariaPressed = el.getAttribute('aria-pressed');
      const pressed = ariaPressed === 'true'
        ? true
        : (ariaPressed === 'false' ? false : (el.getAttribute('aria-selected') === 'true'));
      if (pressed && !activeMode) activeMode = id;
      available.push({{
        id,
        pressed: !!pressed,
        visible: isVisible(el),
        selector: cssPath(el),
        text: normText(el.innerText || el.textContent).slice(0, 60),
      }});
    }}
    return {{ page_mode: activeMode, available_modes: available }};
  }}

  function detectModelAndSteps() {{
    let modelLabel = null;
    let steps = null;
    for (const sel of getModePickerSelectors()) {{
      const el = querySelectorDeep(sel);
      if (!el || !isVisible(el)) continue;
      const aria = normText(el.getAttribute('aria-label'));
      const mCur = aria.match(/currently\s+([^,.)]+)/i) || aria.match(/当前[为：:\s]*([^,，.)]+)/);
      if (mCur && mCur[1]) {{
        modelLabel = mCur[1].trim();
        break;
      }}
      const txt = normText(el.innerText || el.textContent);
      if (txt) {{
        modelLabel = txt.slice(0, 80);
        break;
      }}
    }}
    if (!modelLabel) {{
      const headerScope = document.querySelector('header, nav, [role="banner"]') || document.body;
      const headerText = normText(headerScope ? headerScope.innerText : '').slice(0, 600);
      const mModel = headerText.match(/Gemini\s+[A-Za-z0-9.+-]+(?:\s+[A-Za-z0-9.+-]+)?/i)
        || headerText.match(/ChatGPT\s+[A-Za-z0-9.+-]+/i)
        || headerText.match(/Claude\s+[A-Za-z0-9.+-]+/i);
      if (mModel) modelLabel = mModel[0].trim();
    }}
    const bodyHead = normText(document.body ? document.body.innerText : '').slice(0, 2000);
    const mSteps = bodyHead.match(/\b(\d+\s*\/\s*\d+\s*steps?)\b/i);
    if (mSteps) steps = mSteps[1].replace(/\s+/g, ' ');
    return {{ modelLabel, steps }};
  }}

  function sortDomOrder(nodes) {{
    if (!Array.isArray(nodes) || nodes.length < 2) return nodes;
    return nodes.slice().sort((a, b) => {{
      if (a === b) return 0;
      if (a && typeof a.compareDocumentPosition === 'function') {{
        const pos = a.compareDocumentPosition(b);
        if (pos & 4) return -1; // DOCUMENT_POSITION_FOLLOWING: b comes after a
        if (pos & 2) return 1;  // DOCUMENT_POSITION_PRECEDING: b comes before a
      }}
      return 0;
    }});
  }}

  function readTranscriptItems(limit) {{
    const cap = Math.max(1, Math.min(Number(limit) || 20, 60));
    const adapter = detectAdapter();
    const custom = Array.isArray(customRules.message_selectors) ? customRules.message_selectors : [];
    const items = [];
    const pushItem = (role, text) => {{
      const clean = String(text || '').trim();
      if (!clean) return;
      items.push({{ role, text: clean.slice(0, 4000) }});
    }};

    if (custom.length) {{
      const nodes = sortDomOrder(queryAllDeep(custom).filter(isVisible));
      for (const n of nodes.slice(-cap)) {{
        const r = n.getAttribute('data-message-author-role') || n.getAttribute('data-role') || 'message';
        pushItem(r, n.innerText || n.textContent);
      }}
      if (items.length) return items;
    }}
    if (adapter === 'chatgpt') {{
      const nodes = sortDomOrder(queryAllDeep(['[data-message-author-role]']).filter(isVisible));
      for (const n of nodes.slice(-cap)) {{
        pushItem(n.getAttribute('data-message-author-role') || 'assistant', n.innerText || n.textContent);
      }}
      if (items.length) return items;
    }}
    if (adapter === 'gemini') {{
      const nodes = queryAllDeep([
        'user-query', 'model-response', '.user-query-container', '.response-container', 'message-content', '[data-message-author-role]'
      ]).filter(isVisible);
      const deduped = sortDomOrder(nodes.filter(n => !nodes.some(other => other !== n && other.contains(n))));
      for (const n of deduped.slice(-cap)) {{
        const tag = n.tagName.toLowerCase();
        const cls = (n.className && typeof n.className === 'string') ? n.className : '';
        const role = (tag === 'user-query' || cls.includes('user-query') || n.getAttribute('data-message-author-role') === 'user')
          ? 'user' : 'assistant';
        pushItem(role, n.innerText || n.textContent);
      }}
      if (items.length) return items;
    }}
    const articles = sortDomOrder(queryAllDeep(['article', '[role="article"]', '[data-message-author-role]']).filter(isVisible));
    for (const a of articles.slice(-cap)) {{
      pushItem(a.getAttribute('data-message-author-role') || 'message', a.innerText || a.textContent);
    }}
    if (items.length) return items;
    const mainEl = document.querySelector('main') || document.body;
    const raw = normText(mainEl ? mainEl.innerText : '').slice(-8000);
    if (raw) items.push({{ role: 'page', text: raw }});
    return items;
  }}

  function computeState() {{
    if (isLoginRequiredPage()) {{
      return {{ state: 'login_required', approval: null, blocker: null, waitingUser: null, failure: null, stopBtn: null }};
    }}
    const blocker = detectCaptchaOrQuota();
    if (blocker) {{
      return {{ state: 'awaiting_approval', approval: null, blocker, waitingUser: null, failure: null, stopBtn: findStopButton() }};
    }}
    const waitingUser = detectWaitingForUser();
    if (waitingUser) {{
      return {{ state: 'awaiting_user_input', approval: null, blocker: null, waitingUser, failure: null, stopBtn: findStopButton() }};
    }}
    const approval = findApprovalPrompt();
    if (approval) {{
      return {{ state: 'awaiting_approval', approval, blocker: null, waitingUser: null, failure: null, stopBtn: findStopButton() }};
    }}
    const stopBtn = findStopButton();
    if (stopBtn) {{
      return {{ state: 'thinking', approval: null, blocker: null, waitingUser: null, failure: null, stopBtn }};
    }}
    const busy = findBusyIndicator();
    if (busy) {{
      return {{ state: 'thinking', approval: null, blocker: null, waitingUser: null, failure: null, stopBtn: null }};
    }}
    const failure = detectFailure();
    if (failure) {{
      return {{ state: 'failed', approval: null, blocker: null, waitingUser: null, failure, stopBtn: null }};
    }}
    return {{ state: 'idle', approval: null, blocker: null, waitingUser: null, failure: null, stopBtn: null }};
  }}

  function deriveTurnOutcome(stObj) {{
    if (!stObj) return {{ outcome: 'success', failure_code: null, failure_reason: null, waiting_summary: null }};
    if (stObj.state === 'failed') {{
      return {{
        outcome: 'failed',
        failure_code: (stObj.failure && stObj.failure.failure_code) || 'generation_error',
        failure_reason: (stObj.failure && stObj.failure.failure_reason) || 'Page reported an error',
        waiting_summary: null,
      }};
    }}
    if (stObj.state === 'awaiting_user_input') {{
      return {{
        outcome: 'awaiting_user_input',
        failure_code: null,
        failure_reason: null,
        waiting_summary: (stObj.waitingUser && stObj.waitingUser.summary) || 'Waiting for user input',
      }};
    }}
    if (stObj.state === 'awaiting_approval') {{
      return {{
        outcome: 'awaiting_approval',
        failure_code: null,
        failure_reason: null,
        waiting_summary: (stObj.approval && stObj.approval.summary) || (stObj.blocker && stObj.blocker.summary) || null,
      }};
    }}
    if (stObj.state === 'login_required') {{
      return {{
        outcome: 'failed',
        failure_code: 'login_required',
        failure_reason: 'Login required on ' + (location.hostname || 'page'),
        waiting_summary: null,
      }};
    }}
    return {{
      outcome: 'success',
      failure_code: null,
      failure_reason: null,
      waiting_summary: null,
    }};
  }}

  function buildReadState(limit) {{
    const stObj = computeState();
    const {{ state, approval, blocker, waitingUser, failure }} = stObj;
    const {{ modelLabel, steps }} = detectModelAndSteps();
    const {{ page_mode, available_modes }} = detectPageMode();
    const composer = findComposer();
    const outcomeInfo = deriveTurnOutcome(stObj);
    return {{
      page_id: PAGE_ID,
      url: location.href,
      title: document.title || '',
      host: location.hostname || '',
      adapter: detectAdapter(),
      state,
      outcome: state === 'thinking' ? null : outcomeInfo.outcome,
      failure_code: failure ? failure.failure_code : null,
      failure_reason: failure ? failure.failure_reason : null,
      waiting_summary: waitingUser ? waitingUser.summary : null,
      page_mode,
      available_modes,
      intervention_phase: interventionPhase,
      model_label: modelLabel,
      steps,
      yolo: yoloEnabled,
      yolo_origin_blocked: isBlockedYoloOrigin(),
      auto_approved_count: autoApprovedCount,
      recent_audit_log: auditLog.slice(-10),
      composer_found: !!composer,
      composer_selector: composer ? cssPath(composer) : null,
      pending_approval: approval ? {{
        summary: approval.summary,
        buttons: approval.buttons,
        approve_selector: approval.approveBtn ? cssPath(approval.approveBtn) : null,
        deny_selector: approval.denyBtn ? cssPath(approval.denyBtn) : null,
        blocked_reason: approval.blockedReason || null,
      }} : (blocker ? {{
        summary: blocker.summary,
        kind: blocker.kind,
        selector: blocker.selector,
        buttons: [],
        blocked_reason: blocker.kind,
      }} : (waitingUser ? {{
        summary: waitingUser.summary,
        kind: 'awaiting_user_input',
        selector: waitingUser.selector,
        buttons: [],
        blocked_reason: 'awaiting_user_input_never_yolo',
      }} : null)),
      active_rules: customRules,
      items: readTranscriptItems(limit),
    }};
  }}

  function collectIframes(root) {{
    const frames = [];
    const els = queryAllDeep(['iframe'], root || document);
    for (const f of els.slice(0, 20)) {{
      const rect = f.getBoundingClientRect();
      let sameOrigin = false;
      try {{ void f.contentDocument; sameOrigin = true; }} catch (_) {{ sameOrigin = false; }}
      frames.push({{
        selector: cssPath(f),
        src: sanitizeUrlForSnapshot(f.getAttribute('src') || ''),
        visible: isVisible(f),
        rect: {{ x: Math.round(rect.left), y: Math.round(rect.top), w: Math.round(rect.width), h: Math.round(rect.height) }},
        same_origin: sameOrigin,
        dom_accessible: sameOrigin,
      }});
    }}
    return frames;
  }}

  function buildDomSnapshot(payload) {{
    payload = payload || {{}};
    const selector = payload.selector ? String(payload.selector) : '';
    const full = payload.full === true;
    const maxNodes = Math.max(20, Math.min(Number(payload.max_nodes) || 1200, 2500));
    const maxChars = Math.max(2000, Math.min(Number(payload.max_chars) || 48000, 96000));
    const sinceId = payload.since ? String(payload.since).trim() : '';

    let root = document.body || document.documentElement;
    if (selector) {{
      const found = querySelectorDeep(selector);
      if (!found) return {{ ok: false, error: 'selector not found: ' + selector }};
      root = found;
    }}

    const SKIP_TAGS = new Set(['script', 'style', 'noscript', 'link', 'meta', 'template', 'head', 'path', 'defs', 'clippath']);
    let nodesVisited = 0;
    let truncated = false;
    const omittedSubtrees = [];
    const flatIndex = new Map();
    const interventionCandidates = [];
    let interactiveCount = 0;

    function buildNode(el, depth) {{
      if (!el || el.nodeType !== 1) return null;
      const tag = el.tagName.toLowerCase();
      if (SKIP_TAGS.has(tag)) return null;
      const isRoot = depth === 0;
      if (!full && !isRoot && isSubtreeSkipped(el)) return null;
      const visible = isRoot ? !isCssHidden(el) : isVisible(el);
      if (nodesVisited >= maxNodes || depth > 32) {{
        truncated = true;
        if (omittedSubtrees.length < 25) {{
          omittedSubtrees.push({{ selector: cssPath(el), tag, reason: depth > 32 ? 'max_depth' : 'max_nodes' }});
        }}
        return null;
      }}

      const iType = classifyInteractive(el);
      const role = el.getAttribute('role') || undefined;
      const isDialog = role === 'dialog' || role === 'alertdialog' || tag === 'dialog' || tag === 'mat-dialog-container';
      const isHeading = /^h[1-6]$/.test(tag) || role === 'heading';
      const sel = cssPath(el);
      const rect = el.getBoundingClientRect();
      const ownText = Array.from(el.childNodes)
        .filter(n => n.nodeType === 3)
        .map(n => normText(n.textContent))
        .filter(Boolean)
        .join(' ')
        .slice(0, 200);
      const interactiveText = iType ? normText(el.innerText || el.textContent).slice(0, 160) : ownText;
      const interv = iType ? scoreInterventionNode(el, iType) : null;

      const childEls = [];
      if (el.shadowRoot) {{
        for (const c of el.shadowRoot.children) childEls.push({{ el: c, shadow: true }});
      }}
      for (const c of el.children) childEls.push({{ el: c, shadow: false }});

      const keptChildren = [];
      for (const item of childEls) {{
        const cn = buildNode(item.el, depth + 1);
        if (cn) {{
          if (item.shadow) cn.in_shadow = true;
          keptChildren.push(cn);
        }}
      }}

      const keepSelf = full
        || (visible && (!!iType || isDialog || isHeading || ownText.length > 0))
        || keptChildren.length > 0;
      if (!keepSelf) return null;

      const isWrapperTag = tag === 'div' || tag === 'span' || tag === 'section' || tag === 'main' || tag.includes('-');
      if (!full && !iType && !isDialog && !isHeading && !ownText && keptChildren.length === 1
        && isWrapperTag && !el.id && !role) {{
        return keptChildren[0];
      }}

      nodesVisited++;
      const aria = {{}};
      for (const attr of Array.from(el.attributes || [])) {{
        if (attr.name.startsWith('aria-') && attr.value) {{
          aria[attr.name] = String(attr.value).slice(0, 120);
        }}
      }}
      const clsStr = typeof el.className === 'string'
        ? el.className.trim().split(/\s+/).filter(Boolean).slice(0, 4).join(' ')
        : '';

      const node = {{
        tag,
        selector: sel,
        visible,
        rect: {{ x: Math.round(rect.left), y: Math.round(rect.top), w: Math.round(rect.width), h: Math.round(rect.height) }},
      }};
      if (el.id) node.id = el.id;
      if (clsStr) node.class = clsStr;
      if (role) node.role = role;
      if (Object.keys(aria).length) node.aria = aria;
      const tid = el.getAttribute('data-testid') || el.getAttribute('data-test-id');
      if (tid) node.test_id = tid.slice(0, 64);
      const ph = el.getAttribute('placeholder');
      if (ph) node.placeholder = ph.slice(0, 100);
      if (interactiveText) node.text = interactiveText;
      if (tag === 'a' && el.hasAttribute('href')) node.href = sanitizeUrlForSnapshot(el.getAttribute('href'));
      if ((tag === 'img' || tag === 'iframe') && el.hasAttribute('src')) node.src = sanitizeUrlForSnapshot(el.getAttribute('src'));
      if (el.shadowRoot) node.has_shadow_root = true;

      if (iType) {{
        interactiveCount++;
        node.interactive = true;
        node.interactive_type = iType;
        if (isDisabled(el)) node.disabled = true;
        if (interv && interv.score > 0) {{
          node.intervention_score = interv.score;
          node.intervention_reasons = interv.reasons;
        }}
        if (interv && interv.hard_denied) {{
          node.yolo_hard_denied = true;
          node.yolo_deny_reason = interv.deny_reason;
        }}
        if (interv && (interv.score >= 25 || !!el.closest('[role="dialog"], [role="alertdialog"], dialog[open], mat-dialog-container'))) {{
          interventionCandidates.push({{
            selector: sel,
            tag,
            interactive_type: iType,
            text: interactiveText,
            aria_label: aria['aria-label'] || undefined,
            intervention_score: interv.score,
            reasons: interv.reasons,
            needs_user: !!interv.needs_user,
            yolo_hard_denied: interv.hard_denied,
            yolo_deny_reason: interv.deny_reason,
            rect: node.rect,
          }});
        }}
      }}
      if (keptChildren.length) node.children = keptChildren;

      if (sel) {{
        flatIndex.set(sel, {{
          tag,
          text: interactiveText || '',
          visible,
          disabled: !!node.disabled,
          interactive: !!iType,
          intervention_score: node.intervention_score || 0,
        }});
      }}
      return node;
    }}

    const tree = buildNode(root, 0);
    interventionCandidates.sort((a, b) => b.intervention_score - a.intervention_score);

    snapshotSeq += 1;
    const snapshotId = 'snap_' + snapshotSeq + '_' + Date.now().toString(36);
    snapshotCache.set(snapshotId, flatIndex);
    if (snapshotCache.size > 6) {{
      const oldest = snapshotCache.keys().next().value;
      snapshotCache.delete(oldest);
    }}

    const {{ state, approval }} = computeState();
    const {{ modelLabel, steps }} = detectModelAndSteps();
    const iframes = collectIframes(root);

    if (sinceId) {{
      const prev = snapshotCache.get(sinceId);
      if (prev) {{
        const added = [];
        const removed = [];
        const changed = [];
        for (const [sel, cur] of flatIndex.entries()) {{
          const old = prev.get(sel);
          if (!old) {{
            if (added.length < 150) added.push({{ selector: sel, ...cur }});
          }} else if (old.text !== cur.text || old.visible !== cur.visible || old.disabled !== cur.disabled || old.intervention_score !== cur.intervention_score) {{
            if (changed.length < 150) changed.push({{ selector: sel, before: old, after: cur }});
          }}
        }}
        for (const [sel, old] of prev.entries()) {{
          if (!flatIndex.has(sel) && removed.length < 150) {{
            removed.push({{ selector: sel, tag: old.tag, text: old.text }});
          }}
        }}
        return {{
          ok: true,
          mode: 'diff',
          snapshot_id: snapshotId,
          since: sinceId,
          base_found: true,
          unchanged: added.length === 0 && removed.length === 0 && changed.length === 0,
          url: location.href,
          title: document.title || '',
          adapter: detectAdapter(),
          state,
          model_label: modelLabel,
          steps,
          added,
          removed,
          changed,
          intervention_candidates: interventionCandidates.slice(0, 15),
          iframes,
        }};
      }}
    }}

    const result = {{
      ok: true,
      mode: full ? 'full' : 'pruned',
      snapshot_id: snapshotId,
      since_not_found: sinceId ? true : undefined,
      url: location.href,
      title: document.title || '',
      adapter: detectAdapter(),
      state,
      model_label: modelLabel,
      steps,
      viewport: {{ width: window.innerWidth, height: window.innerHeight }},
      hidden_window_layout_fallback: isLayoutDeferred(),
      nodes_count: nodesVisited,
      interactive_count: interactiveCount,
      truncated,
      omitted_subtrees: omittedSubtrees.length ? omittedSubtrees : undefined,
      intervention_candidates: interventionCandidates.slice(0, 15),
      pending_approval: approval ? {{
        summary: approval.summary,
        buttons: approval.buttons,
        approve_selector: approval.approveBtn ? cssPath(approval.approveBtn) : null,
        deny_selector: approval.denyBtn ? cssPath(approval.denyBtn) : null,
        blocked_reason: approval.blockedReason || null,
      }} : null,
      iframes: iframes.length ? iframes : undefined,
      tree,
    }};

    const rawStr = JSON.stringify(result);
    if (rawStr.length > maxChars) {{
      result.truncated = true;
      result.tree_truncated_for_budget = true;
      result.tree = {{
        tag: root.tagName.toLowerCase(),
        selector: cssPath(root),
        note: 'Full tree exceeded max_chars (' + rawStr.length + ' > ' + maxChars + '); narrow with selector or reduce max_nodes.',
        interactive_nodes: Array.from(flatIndex.entries())
          .filter(([, v]) => v.interactive)
          .slice(0, 80)
          .map(([sel, v]) => ({{ selector: sel, ...v }})),
      }};
    }}
    return result;
  }}

  function domFingerprint() {{
    const body = document.body;
    const textLen = body ? (body.innerText || '').length : 0;
    const btnCount = document.querySelectorAll('button, [role="button"], [role="dialog"]').length;
    const sample = body ? normText(body.innerText || '').slice(-400) : '';
    return location.href + '|' + document.title + '|' + textLen + '|' + btnCount + '|' + sample;
  }}

  function waitForCondition(payload) {{
    payload = payload || {{}};
    const condition = String(payload.condition || 'idle').toLowerCase();
    const selector = payload.selector ? String(payload.selector) : '';
    const text = payload.text ? String(payload.text) : '';
    const idleMs = Math.max(300, Math.min(Number(payload.idle_ms) || 1500, 30000));
    const minScore = Math.max(10, Math.min(Number(payload.min_score) || 45, 100));
    const timeoutMs = Math.max(500, Math.min(Number(payload.timeout_ms) || 30000, 110000));
    const startedAt = Date.now();

    return new Promise((resolve) => {{
      let done = false;
      let lastMutationAt = Date.now();
      let obs = null;
      let poll = null;
      let timer = null;

      const finish = (res) => {{
        if (done) return;
        done = true;
        try {{ obs && obs.disconnect(); }} catch (_) {{}}
        if (poll) clearInterval(poll);
        if (timer) clearTimeout(timer);
        resolve({{ ok: true, condition, elapsed_ms: Date.now() - startedAt, ...res }});
      }};

      const checkNow = () => {{
        if (condition === 'selector_appear' || condition === 'selector') {{
          if (!selector) return finish({{ matched: false, timed_out: false, error: 'selector is required' }});
          const el = querySelectorDeep(selector);
          if (el && isVisible(el)) {{
            const rect = el.getBoundingClientRect();
            return finish({{
              matched: true, timed_out: false,
              node: {{ tag: el.tagName.toLowerCase(), selector: cssPath(el), text: normText(el.innerText || el.textContent).slice(0, 200), rect: {{ x: Math.round(rect.left), y: Math.round(rect.top), w: Math.round(rect.width), h: Math.round(rect.height) }} }},
            }});
          }}
        }} else if (condition === 'selector_disappear') {{
          if (!selector) return finish({{ matched: false, timed_out: false, error: 'selector is required' }});
          const el = querySelectorDeep(selector);
          if (!el || !isVisible(el)) {{
            return finish({{ matched: true, timed_out: false, selector }});
          }}
        }} else if (condition === 'text_appear' || condition === 'text') {{
          if (!text) return finish({{ matched: false, timed_out: false, error: 'text is required' }});
          const bodyTxt = document.body ? (document.body.innerText || '') : '';
          if (bodyTxt.toLowerCase().includes(text.toLowerCase())) {{
            return finish({{ matched: true, timed_out: false, text_matched: text }});
          }}
        }} else if (condition === 'intervention') {{
          const approval = findApprovalPrompt();
          if (approval) {{
            const btn = approval.approveBtn || approval.denyBtn;
            return finish({{
              matched: true, timed_out: false,
              node: {{
                selector: btn ? cssPath(btn) : cssPath(approval.container),
                summary: approval.summary.slice(0, 500),
                buttons: approval.buttons,
                blocked_reason: approval.blockedReason || null,
              }},
            }});
          }}
          const blocker = detectCaptchaOrQuota();
          if (blocker) {{
            return finish({{ matched: true, timed_out: false, node: blocker }});
          }}
          const btns = queryAllDeep(['button', '[role="button"]']).filter(b => isVisible(b) && !isDisabled(b));
          for (const b of btns) {{
            const sc = scoreInterventionNode(b, 'button');
            if (sc.score >= minScore) {{
              return finish({{
                matched: true, timed_out: false,
                node: {{
                  tag: b.tagName.toLowerCase(),
                  selector: cssPath(b),
                  text: normText(b.innerText || b.textContent).slice(0, 160),
                  intervention_score: sc.score,
                  reasons: sc.reasons,
                  yolo_hard_denied: sc.hard_denied,
                }},
              }});
            }}
          }}
        }} else if (condition === 'network_idle') {{
          if (activeNetworkRequests === 0 && (Date.now() - lastNetworkActivityAt) >= idleMs) {{
            return finish({{
              matched: true,
              timed_out: false,
              active_requests: activeNetworkRequests,
              quiet_ms: Date.now() - lastNetworkActivityAt,
            }});
          }}
        }} else if (condition === 'idle') {{
          const st = computeState().state;
          if (st !== 'thinking' && (Date.now() - lastMutationAt) >= idleMs) {{
            return finish({{ matched: true, timed_out: false, state: st, quiet_ms: Date.now() - lastMutationAt }});
          }}
        }}
      }};

      try {{
        obs = new MutationObserver(() => {{
          lastMutationAt = Date.now();
          if (condition !== 'idle') checkNow();
        }});
        if (document.documentElement) {{
          obs.observe(document.documentElement, {{ childList: true, subtree: true, characterData: true, attributes: true }});
        }}
      }} catch (_) {{}}

      poll = setInterval(checkNow, 180);
      timer = setTimeout(() => {{
        finish({{ matched: false, timed_out: true, state: computeState().state }});
      }}, timeoutMs);
      checkNow();
    }});
  }}

  function insertTextInto(el, text, clearFirst) {{
    el.focus();
    const tag = el.tagName.toLowerCase();
    if (tag === 'textarea' || tag === 'input') {{
      const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      const next = clearFirst ? text : ((el.value || '') + text);
      if (setter) setter.call(el, next);
      else el.value = next;
      el.dispatchEvent(new Event('input', {{ bubbles: true }}));
      el.dispatchEvent(new Event('change', {{ bubbles: true }}));
      return true;
    }}
    if (el.isContentEditable) {{
      if (clearFirst) {{
        try {{
          const range = document.createRange();
          range.selectNodeContents(el);
          const sel = window.getSelection();
          sel.removeAllRanges();
          sel.addRange(range);
          document.execCommand('delete', false);
        }} catch (_) {{
          el.textContent = '';
        }}
      }}
      let ok = false;
      try {{ ok = document.execCommand('insertText', false, text); }} catch (_) {{}}
      if (!ok) {{
        el.textContent = clearFirst ? text : ((el.textContent || '') + text);
        el.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: text }}));
      }}
      return true;
    }}
    return false;
  }}

  function dispatchKey(el, key, mods) {{
    mods = mods || {{}};
    const keyMap = {{
      Enter: {{ code: 'Enter', keyCode: 13 }},
      Escape: {{ code: 'Escape', keyCode: 27 }},
      Tab: {{ code: 'Tab', keyCode: 9 }},
      Backspace: {{ code: 'Backspace', keyCode: 8 }},
      Space: {{ key: ' ', code: 'Space', keyCode: 32 }},
      ArrowDown: {{ code: 'ArrowDown', keyCode: 40 }},
      ArrowUp: {{ code: 'ArrowUp', keyCode: 38 }},
    }};
    const spec = keyMap[key] || {{ code: key, keyCode: key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0 }};
    const opts = {{
      key: spec.key || key,
      code: spec.code,
      keyCode: spec.keyCode,
      which: spec.keyCode,
      ctrlKey: !!mods.ctrl,
      metaKey: !!mods.meta,
      shiftKey: !!mods.shift,
      altKey: !!mods.alt,
      bubbles: true,
      cancelable: true,
    }};
    el.dispatchEvent(new KeyboardEvent('keydown', opts));
    el.dispatchEvent(new KeyboardEvent('keypress', opts));
    el.dispatchEvent(new KeyboardEvent('keyup', opts));
  }}

  function clickElement(el) {{
    if (!el) return false;
    try {{ el.scrollIntoView({{ block: 'center', inline: 'nearest' }}); }} catch (_) {{}}
    try {{ el.focus(); }} catch (_) {{}}
    try {{
      el.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true, cancelable: true }}));
      el.dispatchEvent(new MouseEvent('mousedown', {{ bubbles: true, cancelable: true }}));
      el.dispatchEvent(new PointerEvent('pointerup', {{ bubbles: true, cancelable: true }}));
      el.dispatchEvent(new MouseEvent('mouseup', {{ bubbles: true, cancelable: true }}));
    }} catch (_) {{}}
    el.click();
    return true;
  }}

  function runInjectedScript(payload) {{
    const injectionId = String(payload.injection_id || '');
    const code = String(payload.code || '');
    const world = String(payload.world || 'isolated');
    const originExpected = String(payload.origin || '');
    if (originExpected && location.origin !== originExpected) {{
      return {{ ok: false, error: 'origin_mismatch: expected ' + originExpected + ', got ' + location.origin }};
    }}
    // Tear down any previous instance with same injection_id
    if (injectedCleanups.has(injectionId)) {{
      try {{ injectedCleanups.get(injectionId)(); }} catch (_) {{}}
      injectedCleanups.delete(injectionId);
    }}
    try {{
      let cleanup = null;
      const omt = window.__omt;
      if (world === 'main') {{
        const fn = new Function('omt', 'injectionId', code);
        cleanup = fn(omt, injectionId);
      }} else {{
        // Lexical strict-mode scope; shadows __TAURI_INTERNALS__ & __omtPageDispatch
        const fn = new Function(
          'omt', 'injectionId', '__TAURI_INTERNALS__', '__omtPageDispatch',
          '"use strict";\n' + code
        );
        cleanup = fn(omt, injectionId, undefined, undefined);
      }}
      if (typeof cleanup === 'function') {{
        injectedCleanups.set(injectionId, cleanup);
      }}
      return {{ ok: true, injection_id: injectionId, world, origin: location.origin, has_cleanup: typeof cleanup === 'function' }};
    }} catch (e) {{
      return {{ ok: false, injection_id: injectionId, error: String((e && e.message) || e) }};
    }}
  }}

  function ejectInjectedScript(payload) {{
    const injectionId = String(payload.injection_id || '');
    const fn = injectedCleanups.get(injectionId);
    if (typeof fn === 'function') {{
      try {{ fn(); }} catch (_) {{}}
      injectedCleanups.delete(injectionId);
      return {{ ok: true, injection_id: injectionId, cleanup_invoked: true }};
    }}
    return {{ ok: true, injection_id: injectionId, cleanup_invoked: false }};
  }}

  function scoreFileInputForUpload(inputEl, filename, mimeType) {{
    if (!inputEl || inputEl.disabled) return -1000;
    const accept = String(inputEl.getAttribute('accept') || '').trim().toLowerCase();
    if (!accept || accept === '*/*') return 30;
    const extMatch = /\.([a-z0-9]+)$/i.exec(String(filename || ''));
    const ext = extMatch ? ('.' + extMatch[1].toLowerCase()) : '';
    const mime = String(mimeType || '').toLowerCase();
    const mimePrefix = mime.includes('/') ? (mime.split('/')[0] + '/*') : '';
    const tokens = accept.split(',').map(s => s.trim()).filter(Boolean);
    let best = -50;
    for (const tok of tokens) {{
      if (ext && tok === ext) best = Math.max(best, 100);
      else if (mime && tok === mime) best = Math.max(best, 95);
      else if (mimePrefix && tok === mimePrefix) best = Math.max(best, 80);
      else if (tok === '*/*') best = Math.max(best, 30);
    }}
    return best;
  }}

  function readAttachmentChips() {{
    const sels = [
      'button[aria-label^="close " i]',
      'uploader-file-preview',
      '[data-test-id*="file-preview" i]',
      '[data-test-id*="attachment" i]',
      '[data-testid*="attachment" i]',
      '[class*="file-preview" i]',
      '[class*="attachment-chip" i]',
      '[class*="file-chip" i]',
    ];
    const out = [];
    const seen = new Set();
    for (const el of queryAllDeep(sels)) {{
      if (!isVisible(el)) continue;
      const sel = cssPath(el);
      if (seen.has(sel)) continue;
      seen.add(sel);
      out.push({{
        text: normText(el.innerText || el.textContent).slice(0, 120),
        aria_label: normText(el.getAttribute('aria-label')).slice(0, 120),
        selector: sel,
      }});
    }}
    return out;
  }}

  async function handleAction(action, payload) {{
    payload = payload || {{}};
    if (action === 'set_yolo') {{
      yoloEnabled = !!payload.enabled;
      tickObserver();
      return {{ ok: true, yolo: yoloEnabled }};
    }}
    if (action === 'set_rules') {{
      customRules = (payload.rules && typeof payload.rules === 'object') ? payload.rules : {{}};
      tickObserver();
      return {{ ok: true, active_rules: customRules }};
    }}
    if (action === 'set_mode') {{
      const requested = String(payload.mode || '').trim();
      if (!requested) return {{ ok: false, error: 'mode is required' }};
      const toggles = getModeToggles();
      const matchedKey = Object.keys(toggles).find(k => k.toLowerCase() === requested.toLowerCase());
      const selector = payload.selector ? String(payload.selector) : (matchedKey ? toggles[matchedKey] : '');
      const modeName = matchedKey || requested;
      if (!selector) {{
        return {{
          ok: false,
          error: 'unknown mode `' + requested + '` (no matching selector in customRules.mode_toggles)',
          mode: requested,
          available_modes: detectPageMode().available_modes,
        }};
      }}
      const el = querySelectorDeep(selector);
      if (!el) {{
        return {{
          ok: false,
          error: 'mode toggle element not found for selector: ' + selector,
          mode: modeName,
          selector,
          available_modes: detectPageMode().available_modes,
        }};
      }}
      if (isDisabled(el)) {{
        return {{ ok: false, error: 'mode toggle button is disabled', mode: modeName, selector }};
      }}
      const readPressed = (node) => {{
        if (!node) return false;
        const ap = node.getAttribute('aria-pressed');
        if (ap === 'true') return true;
        if (ap === 'false') return false;
        return node.getAttribute('aria-selected') === 'true';
      }};
      const beforePressed = readPressed(el);
      if (beforePressed) {{
        return {{
          ok: true,
          mode: modeName,
          changed: false,
          verified: true,
          before_pressed: true,
          after_pressed: true,
          selector: cssPath(el),
          page_mode: detectPageMode().page_mode || modeName,
          model_label: detectModelAndSteps().modelLabel,
        }};
      }}
      clickElement(el);
      let afterPressed = false;
      for (let attempt = 0; attempt < 10; attempt++) {{
        await new Promise(r => setTimeout(r, 100));
        const fresh = querySelectorDeep(selector) || el;
        afterPressed = readPressed(fresh);
        if (afterPressed) break;
      }}
      const modeState = detectPageMode();
      return {{
        ok: true,
        mode: modeName,
        changed: true,
        verified: afterPressed,
        before_pressed: beforePressed,
        after_pressed: afterPressed,
        selector: cssPath(querySelectorDeep(selector) || el),
        page_mode: modeState.page_mode,
        available_modes: modeState.available_modes,
        model_label: detectModelAndSteps().modelLabel,
      }};
    }}
    if (action === 'upload_file') {{
      const filename = String(payload.filename || 'upload.bin');
      const mimeType = String(payload.mime_type || 'application/octet-stream');
      const dataB64 = String(payload.data_b64 || '');
      let inputEl = null;
      if (payload.selector) {{
        inputEl = querySelectorDeep(String(payload.selector));
      }} else {{
        const candidates = queryAllDeep(['input[type="file"]']);
        let bestScore = -9999;
        for (const cand of candidates) {{
          const sc = scoreFileInputForUpload(cand, filename, mimeType);
          if (sc > bestScore) {{
            bestScore = sc;
            inputEl = cand;
          }}
        }}
      }}
      if (!inputEl || inputEl.tagName.toLowerCase() !== 'input' || String(inputEl.getAttribute('type') || '').toLowerCase() !== 'file') {{
        return {{
          ok: false,
          error: payload.selector
            ? ('file input not found for selector: ' + payload.selector)
            : 'no <input type="file"> found on page',
        }};
      }}
      const binStr = atob(dataB64);
      const bytes = new Uint8Array(binStr.length);
      for (let i = 0; i < binStr.length; i++) bytes[i] = binStr.charCodeAt(i);
      const file = new File([bytes], filename, {{ type: mimeType, lastModified: Date.now() }});
      const dt = new DataTransfer();
      dt.items.add(file);
      const beforeChips = readAttachmentChips();
      const beforeChipKeys = new Set(beforeChips.map(c => c.selector + '|' + c.text + '|' + c.aria_label));
      const beforeFp = domFingerprint();
      const filesSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'files')?.set;
      if (filesSetter) {{
        filesSetter.call(inputEl, dt.files);
      }} else {{
        inputEl.files = dt.files;
      }}
      const assignedCount = inputEl.files ? inputEl.files.length : 0;
      inputEl.dispatchEvent(new Event('input', {{ bubbles: true, composed: true }}));
      inputEl.dispatchEvent(new Event('change', {{ bubbles: true, composed: true }}));
      let afterChips = beforeChips;
      let newChips = [];
      for (let attempt = 0; attempt < 8; attempt++) {{
        await new Promise(r => setTimeout(r, 150));
        afterChips = readAttachmentChips();
        newChips = afterChips.filter(c => !beforeChipKeys.has(c.selector + '|' + c.text + '|' + c.aria_label));
        if (newChips.length > 0) break;
      }}
      const stem = filename.replace(/\.[^.]+$/, '').toLowerCase();
      const chipMatchedName = afterChips.some(c =>
        (c.text + ' ' + c.aria_label).toLowerCase().includes(filename.toLowerCase())
        || (stem.length >= 3 && (c.text + ' ' + c.aria_label).toLowerCase().includes(stem))
      );
      return {{
        ok: true,
        uploaded: assignedCount > 0,
        filename,
        mime_type: mimeType,
        size_bytes: bytes.length,
        matched_input_selector: cssPath(inputEl),
        matched_accept: inputEl.getAttribute('accept') || '',
        files_assigned: assignedCount,
        change_dispatched: true,
        dom_changed: domFingerprint() !== beforeFp,
        chip_detected: newChips.length > 0 || chipMatchedName,
        attachment_chips: afterChips,
        new_attachment_chips: newChips,
        upload_in_progress: !!findBusyIndicator(),
      }};
    }}
    if (action === 'audit_log') {{
      return {{ ok: true, count: auditLog.length, entries: auditLog.slice(-50) }};
    }}
    if (action === 'inject_script') {{
      return runInjectedScript(payload);
    }}
    if (action === 'eject_script') {{
      return ejectInjectedScript(payload);
    }}
    if (action === 'read_state') {{
      return {{ ok: true, ...buildReadState(payload.limit) }};
    }}
    if (action === 'dom_snapshot' || action === 'inspect') {{
      return buildDomSnapshot(payload);
    }}
    if (action === 'wait_for') {{
      return await waitForCondition(payload);
    }}
    if (action === 'send_prompt') {{
      const text = String(payload.text || '');
      if (!text.trim()) return {{ ok: false, error: 'text is required' }};
      const composer = findComposer(payload.selector);
      if (!composer) {{
        return {{ ok: false, error: 'composer not found on page; call page_dom_snapshot to find the input selector' }};
      }}
      const beforeFp = domFingerprint();
      insertTextInto(composer, text, payload.clear !== false);
      await new Promise(r => setTimeout(r, 120));
      const sendBtn = findSendButton();
      let method = 'enter_key';
      let usedSel = cssPath(composer);
      if (sendBtn && !isDisabled(sendBtn)) {{
        clickElement(sendBtn);
        method = 'send_button';
        usedSel = cssPath(sendBtn);
      }} else {{
        dispatchKey(composer, 'Enter');
      }}
      await new Promise(r => setTimeout(r, 200));
      return {{
        ok: true,
        sent: true,
        method,
        selector: usedSel,
        dom_changed: domFingerprint() !== beforeFp,
        state_after: computeState().state,
      }};
    }}
    if (action === 'approve') {{
      const approval = findApprovalPrompt();
      if (!approval || !approval.approveBtn) {{
        return {{
          ok: false,
          error: approval && approval.blockedReason
            ? ('approval button blocked by safety rule: ' + approval.blockedReason)
            : 'no pending approval prompt detected',
        }};
      }}
      const beforeFp = domFingerprint();
      clickElement(approval.approveBtn);
      await new Promise(r => setTimeout(r, 200));
      return {{
        ok: true,
        clicked: normText(approval.approveBtn.innerText || approval.approveBtn.textContent),
        selector: cssPath(approval.approveBtn),
        dom_changed: domFingerprint() !== beforeFp,
        summary: approval.summary.slice(0, 300),
      }};
    }}
    if (action === 'deny') {{
      const approval = findApprovalPrompt();
      if (!approval || !approval.denyBtn) {{
        return {{ ok: false, error: 'no deny button detected on current approval prompt' }};
      }}
      const beforeFp = domFingerprint();
      clickElement(approval.denyBtn);
      await new Promise(r => setTimeout(r, 200));
      return {{
        ok: true,
        clicked: normText(approval.denyBtn.innerText || approval.denyBtn.textContent),
        selector: cssPath(approval.denyBtn),
        dom_changed: domFingerprint() !== beforeFp,
      }};
    }}
    if (action === 'stop') {{
      const btn = findStopButton();
      if (!btn) return {{ ok: false, error: 'no active stop button detected' }};
      const beforeFp = domFingerprint();
      clickElement(btn);
      await new Promise(r => setTimeout(r, 180));
      return {{ ok: true, stopped: true, selector: cssPath(btn), dom_changed: domFingerprint() !== beforeFp }};
    }}
    if (action === 'click') {{
      let target = null;
      let matchedBy = 'selector';
      if (payload.selector) {{
        target = querySelectorDeep(String(payload.selector));
      }} else if (payload.text) {{
        matchedBy = 'text';
        const needle = normText(payload.text).toLowerCase();
        const els = queryAllDeep(['button', 'a', '[role="button"]', '[role="menuitem"]', '[role="option"]'])
          .filter(el => isVisible(el) && !isDisabled(el));
        target = els.find(el => normText(el.innerText || el.textContent).toLowerCase() === needle
          || normText(el.getAttribute('aria-label')).toLowerCase() === needle)
          || els.find(el => normText(el.innerText || el.textContent).toLowerCase().includes(needle));
      }} else if (typeof payload.x === 'number' && typeof payload.y === 'number') {{
        matchedBy = 'coordinates';
        target = document.elementFromPoint(payload.x, payload.y);
      }}
      if (!target) return {{ ok: false, error: 'target element not found', matched_by: matchedBy }};
      const beforeFp = domFingerprint();
      const beforeUrl = location.href;
      clickElement(target);
      await new Promise(r => setTimeout(r, 200));
      return {{
        ok: true,
        clicked: true,
        matched_by: matchedBy,
        tag: target.tagName.toLowerCase(),
        text: normText(target.innerText || target.textContent).slice(0, 120),
        selector: cssPath(target),
        dom_changed: domFingerprint() !== beforeFp,
        url_changed: location.href !== beforeUrl,
        new_url: location.href,
        state_after: computeState().state,
      }};
    }}
    if (action === 'type') {{
      const target = payload.selector ? querySelectorDeep(String(payload.selector)) : (document.activeElement || findComposer());
      if (!target) return {{ ok: false, error: 'target input not found' }};
      const beforeFp = domFingerprint();
      const text = String(payload.text || '');
      insertTextInto(target, text, !!payload.clear);
      if (payload.submit) {{
        await new Promise(r => setTimeout(r, 80));
        dispatchKey(target, 'Enter');
      }}
      await new Promise(r => setTimeout(r, 150));
      return {{
        ok: true,
        typed: true,
        selector: cssPath(target),
        dom_changed: domFingerprint() !== beforeFp,
        state_after: computeState().state,
      }};
    }}
    if (action === 'press') {{
      const key = String(payload.key || 'Enter');
      const target = payload.selector ? querySelectorDeep(String(payload.selector)) : (document.activeElement || document.body);
      if (!target) return {{ ok: false, error: 'target element not found for press' }};
      const beforeFp = domFingerprint();
      const beforeUrl = location.href;
      try {{ target.focus(); }} catch (_) {{}}
      dispatchKey(target, key, payload.modifiers || {{}});
      await new Promise(r => setTimeout(r, 180));
      return {{
        ok: true,
        pressed: key,
        selector: cssPath(target),
        dom_changed: domFingerprint() !== beforeFp,
        url_changed: location.href !== beforeUrl,
        state_after: computeState().state,
      }};
    }}
    if (action === 'eval') {{
      const code = String(payload.code || '');
      if (!code.trim()) return {{ ok: false, error: 'code is required' }};
      try {{
        const AsyncFn = Object.getPrototypeOf(async function(){{}}).constructor;
        const fn = new AsyncFn('omt', code);
        const val = await fn(window.__omt);
        let serialized = null;
        try {{
          serialized = val === undefined ? null : JSON.parse(JSON.stringify(val));
        }} catch (_) {{
          serialized = String(val);
        }}
        return {{ ok: true, result: serialized }};
      }} catch (e) {{
        return {{ ok: false, error: String((e && e.message) || e) }};
      }}
    }}
    return {{ ok: false, error: 'unknown action: ' + action }};
  }}

  Object.defineProperty(window, '__omtPageDispatch', {{
    value: function(secret, requestId, action, payload) {{
      if (secret !== NONCE) return;
      Promise.resolve()
        .then(() => handleAction(action, payload))
        .then(res => report('action_result', requestId, res))
        .catch(err => report('action_result', requestId, {{ ok: false, error: String((err && err.message) || err) }}));
    }},
    configurable: false,
    enumerable: false,
    writable: false,
  }});

  Object.defineProperty(window, '__omtPageReportEval', {{
    value: function(secret, requestId, result) {{
      if (secret !== NONCE) return;
      report('action_result', requestId, result);
    }},
    configurable: false,
    enumerable: false,
    writable: false,
  }});

  Object.defineProperty(window, '__omtPageRegisterCleanup', {{
    value: function(secret, injectionId, fn) {{
      if (secret !== NONCE) return;
      if (injectedCleanups.has(injectionId)) {{
        try {{ injectedCleanups.get(injectionId)(); }} catch (_) {{}}
        injectedCleanups.delete(injectionId);
      }}
      if (typeof fn === 'function') {{
        injectedCleanups.set(injectionId, fn);
      }}
    }},
    configurable: false,
    enumerable: false,
    writable: false,
  }});

  function tickObserver() {{
    try {{
      const curUrl = location.href;
      const curTitle = document.title || '';
      if (curUrl !== lastUrl || curTitle !== lastTitle) {{
        lastUrl = curUrl;
        lastTitle = curTitle;
        report('navigated', null, {{
          url: curUrl,
          title: curTitle,
          host: location.hostname || '',
          timestamp: new Date().toISOString(),
        }});
      }}

      const stObj = computeState();
      const {{ state, approval, blocker, waitingUser, failure }} = stObj;
      const now = Date.now();

      // Built-in Human Intervention Probe state machine:
      // idle -> pending_intervention -> resolved
      // Hard invariant: `awaiting_user_input` (e.g. Gemini Task asking the user
      // a domain question) is NEVER auto-clicked by YOLO.
      if (approval || blocker || waitingUser || state === 'login_required') {{
        const summary = approval
          ? approval.summary
          : (blocker
            ? blocker.summary
            : (waitingUser ? waitingUser.summary : 'Login required on ' + location.hostname));
        const sig = summary.slice(0, 200);
        const cookieYoloBtn = (blocker && blocker.kind === 'cookie_consent' && customRules.allow_cookie_accept === true)
          ? blocker.acceptBtn : null;
        const canYoloClick = state !== 'awaiting_user_input'
          && yoloEnabled
          && !isBlockedYoloOrigin()
          && ((!!approval && !!approval.approveBtn && !approval.blockedReason) || !!cookieYoloBtn);
        const yoloTargetBtn = (approval && approval.approveBtn) || cookieYoloBtn;
        const yoloMatchedRule = (approval && approval.matchedRule) || (cookieYoloBtn ? 'cookie_consent_allow' : 'default_allowlist');
        if (canYoloClick && yoloTargetBtn) {{
          const alreadyClicked = clickedButtons && clickedButtons.has(yoloTargetBtn);
          if (!alreadyClicked && (sig !== lastYoloSig || now - lastYoloAt > 2500)) {{
            if (clickedButtons) clickedButtons.add(yoloTargetBtn);
            lastYoloSig = sig;
            lastYoloAt = now;
            const btnText = normText(yoloTargetBtn.innerText || yoloTargetBtn.textContent) || 'Allow';
            const btnSel = cssPath(yoloTargetBtn);
            clickElement(yoloTargetBtn);
            autoApprovedCount += 1;
            interventionPhase = 'resolved';
            const auditEntry = {{
              timestamp: new Date().toISOString(),
              page_id: PAGE_ID,
              url: curUrl,
              selector: btnSel,
              button_text: btnText,
              matched_rule: yoloMatchedRule,
              summary: summary.slice(0, 400),
            }};
            auditLog.push(auditEntry);
            if (auditLog.length > 100) auditLog.shift();
            report('yolo_approved', null, {{
              ...auditEntry,
              auto_approved_count: autoApprovedCount,
              title: curTitle,
            }});
          }}
        }} else if (interventionPhase !== 'pending_intervention' || sig !== lastApprovalSig || now - lastApprovalAt > 15000) {{
          interventionPhase = 'pending_intervention';
          lastApprovalSig = sig;
          lastApprovalAt = now;
          const kindLabel = state === 'login_required'
            ? 'login_wall'
            : (state === 'awaiting_user_input'
              ? 'awaiting_user_input'
              : (blocker ? blocker.kind : 'approval_prompt'));
          report('approval_needed', null, {{
            needs_user: true,
            intervention_kind: kindLabel,
            yolo_blocked: state === 'awaiting_user_input' ? true : undefined,
            summary: summary.slice(0, 500),
            selector: approval && approval.approveBtn
              ? cssPath(approval.approveBtn)
              : (blocker ? blocker.selector : (waitingUser ? waitingUser.selector : null)),
            buttons: approval ? approval.buttons : ((blocker && blocker.buttons) || []),
            blocked_reason: state === 'awaiting_user_input'
              ? 'awaiting_user_input_never_yolo'
              : (approval
                ? (approval.blockedReason || (isBlockedYoloOrigin() ? 'blocked_origin' : (!yoloEnabled ? 'yolo_off' : 'no_allowlisted_button')))
                : kindLabel),
            yolo_origin_blocked: isBlockedYoloOrigin(),
            url: curUrl,
            title: curTitle,
            timestamp: new Date().toISOString(),
          }});
        }}
      }} else if (interventionPhase === 'pending_intervention') {{
        interventionPhase = 'resolved';
      }}

      // Distinguish streaming generation (thinking) vs real turn completion / DOM idle.
      if (state === 'thinking') {{
        hadActivitySinceIdle = true;
        domIdleEmittedForBurst = false;
      }}
      const idleThresholdMs = Math.max(1000, Math.min(Number(customRules.idle_ms) || 3000, 30000));
      if (lastState === 'thinking' && state !== 'thinking') {{
        const items = readTranscriptItems(4);
        const lastReply = items.length ? items[items.length - 1].text.slice(0, 1200) : '';
        const outcomeInfo = deriveTurnOutcome(stObj);
        const {{ modelLabel }} = detectModelAndSteps();
        const {{ page_mode }} = detectPageMode();
        domIdleEmittedForBurst = true;
        hadActivitySinceIdle = false;
        report('turn_done', null, {{
          state,
          outcome: outcomeInfo.outcome,
          failure_code: outcomeInfo.failure_code,
          failure_reason: outcomeInfo.failure_reason,
          waiting_summary: outcomeInfo.waiting_summary,
          page_mode,
          model_label: modelLabel,
          url: curUrl,
          title: curTitle,
          last_reply: lastReply,
          quiet_ms: now - lastDomMutationAt,
          timestamp: new Date().toISOString(),
        }});
      }} else if ((state === 'idle' || state === 'failed') && hadActivitySinceIdle && !domIdleEmittedForBurst && (now - lastDomMutationAt) >= idleThresholdMs) {{
        domIdleEmittedForBurst = true;
        hadActivitySinceIdle = false;
        const items = readTranscriptItems(3);
        const outcomeInfo = deriveTurnOutcome(stObj);
        report('dom_idle', null, {{
          state,
          outcome: outcomeInfo.outcome,
          failure_code: outcomeInfo.failure_code,
          failure_reason: outcomeInfo.failure_reason,
          url: curUrl,
          title: curTitle,
          quiet_ms: now - lastDomMutationAt,
          last_reply: items.length ? items[items.length - 1].text.slice(0, 1200) : '',
          timestamp: new Date().toISOString(),
        }});
      }}

      if (state !== lastState) {{
        lastState = state;
        const {{ modelLabel, steps }} = detectModelAndSteps();
        const {{ page_mode }} = detectPageMode();
        const outcomeInfo = deriveTurnOutcome(stObj);
        report('state', null, {{
          state,
          outcome: state === 'thinking' ? null : outcomeInfo.outcome,
          failure_code: failure ? failure.failure_code : null,
          failure_reason: failure ? failure.failure_reason : null,
          waiting_summary: waitingUser ? waitingUser.summary : null,
          page_mode,
          intervention_phase: interventionPhase,
          url: curUrl,
          title: curTitle,
          adapter: detectAdapter(),
          model_label: modelLabel,
          steps,
          auto_approved_count: autoApprovedCount,
        }});
      }}
    }} catch (_) {{}}
  }}

  let observerTimer = null;
  let domIdleTimer = null;
  function scheduleTick() {{
    lastDomMutationAt = Date.now();
    hadActivitySinceIdle = true;
    domIdleEmittedForBurst = false;
    if (domIdleTimer) clearTimeout(domIdleTimer);
    const idleMs = Math.max(1000, Math.min(Number(customRules.idle_ms) || 3000, 30000));
    domIdleTimer = setTimeout(() => {{
      domIdleTimer = null;
      tickObserver();
    }}, idleMs + 60);
    if (observerTimer) return;
    observerTimer = setTimeout(() => {{
      observerTimer = null;
      tickObserver();
    }}, 250);
  }}

  function startObserver() {{
    if (!document.documentElement) return;
    try {{
      const obs = new MutationObserver(scheduleTick);
      obs.observe(document.documentElement, {{ childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['aria-busy', 'disabled', 'aria-disabled', 'class', 'hidden', 'open'] }});
    }} catch (_) {{}}
    setInterval(tickObserver, 1500);
    setTimeout(tickObserver, 400);
  }}

  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', startObserver, {{ once: true }});
  }} else {{
    startObserver();
  }}
}})();"#
    )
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

/// Park a background (`visible: false`) Page Session window without killing WebKit's
/// active rendering pipeline on macOS: place it 10,000pt past the rightmost screen,
/// disable shadows and mouse hit-testing (`ignoresMouseEvents = true`), and order it
/// to the back (`orderBack:`) without stealing focus.
#[cfg(target_os = "macos")]
fn park_page_window_background(child_win: &tauri::WebviewWindow) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSScreen, NSWindow};
    use objc2_foundation::{NSPoint, NSRect};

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
            let screens = NSScreen::screens(mtm);
            let mut max_x: f64 = 1440.0;
            for screen in screens.iter() {
                let vf = screen.visibleFrame();
                let right = vf.origin.x + vf.size.width;
                if right.is_finite() && right > max_x {
                    max_x = right;
                }
            }
            // SAFETY: executing on the AppKit main thread via `with_webview`, and
            // `win_clone` keeps the `NSWindow` alive for the duration of this closure.
            unsafe {
                let ns_win: &NSWindow = &*ns_win_ptr;
                let mut frame: NSRect = ns_win.frame();
                if frame.size.width < 320.0 {
                    frame.size.width = 1280.0;
                }
                if frame.size.height < 200.0 {
                    frame.size.height = 800.0;
                }
                frame.origin = NSPoint::new(max_x + 10_000.0, 0.0);
                ns_win.setIgnoresMouseEvents(true);
                ns_win.setHasShadow(false);
                ns_win.setAlphaValue(1.0);
                ns_win.setFrame_display(frame, false);
                ns_win.orderBack(None);
            }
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
        unsafe {
            let ns_win: &NSWindow = &*ns_win_ptr;
            ns_win.setIgnoresMouseEvents(false);
            ns_win.setAlphaValue(1.0);
        }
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
        unsafe {
            let child_ns: &NSWindow = &*child_ptr;
            if let Some(parent_ns) = child_ns.parentWindow() {
                parent_ns.removeChildWindow(child_ns);
            }
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn detach_page_window_from_parent(_child_win: &tauri::WebviewWindow) {}

#[cfg(target_os = "macos")]
fn attach_page_window_to_parent(
    app: &tauri::AppHandle,
    parent_label: &str,
    child_win: &tauri::WebviewWindow,
) {
    use objc2_app_kit::{NSWindow, NSWindowOrderingMode};

    let Some(parent_win) = app.get_webview_window(parent_label) else {
        return;
    };
    let child_clone = child_win.clone();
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
        unsafe {
            let parent_ns: &NSWindow = &*parent_ptr;
            let child_ns: &NSWindow = &*child_ptr;
            let already_attached = child_ns
                .parentWindow()
                .map(|cur| std::ptr::eq(&*cur as *const NSWindow, parent_ptr))
                .unwrap_or(false);
            if !already_attached {
                if let Some(old_parent) = child_ns.parentWindow() {
                    old_parent.removeChildWindow(child_ns);
                }
                parent_ns.addChildWindow_ordered(child_ns, NSWindowOrderingMode::Above);
            }
            child_ns.setHasShadow(false);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn attach_page_window_to_parent(
    _app: &tauri::AppHandle,
    _parent_label: &str,
    _child_win: &tauri::WebviewWindow,
) {
}

fn apply_bounds(
    app: &tauri::AppHandle,
    parent_label: &str,
    child_win: &tauri::WebviewWindow,
    bounds: &PageBounds,
) -> Result<(), String> {
    if !bounds.visible || bounds.width < 4.0 || bounds.height < 4.0 {
        detach_page_window_from_parent(child_win);
        park_page_window_background(child_win)?;
        return Ok(());
    }
    if bounds.standalone {
        detach_page_window_from_parent(child_win);
    }
    restore_page_window_foreground(child_win);
    let _ = child_win.set_decorations(bounds.standalone);
    let _ = child_win.set_shadow(bounds.standalone);
    let _ = child_win.set_resizable(bounds.standalone);
    let _ = child_win.set_skip_taskbar(!bounds.standalone);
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
    if !bounds.standalone {
        attach_page_window_to_parent(app, parent_label, child_win);
    }
    if bounds.standalone || bounds.focus {
        let _ = child_win.set_focus();
    }
    Ok(())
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

    if let Some(existing_win) = window.app_handle().get_webview_window(&child_label) {
        let has_entry = state.entries.lock().unwrap().contains_key(&child_label);
        if has_entry {
            apply_bounds(window.app_handle(), &parent_label, &existing_win, &bounds)?;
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
            state.allow_close(&child_label);
            let _ = existing_win.destroy();
            for _ in 0..25 {
                if window.app_handle().get_webview_window(&child_label).is_none()
                    && window.app_handle().get_webview(&child_label).is_none()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            state.clear_allow_close(&child_label);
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
    let dl_state = Arc::clone(&state);
    let dl_child_label = child_label.clone();
    let dl_parent_label = parent_label.clone();
    let dl_page_id = page_id.clone();

    let is_visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
    // Keep a full desktop viewport even when opened hidden (`visible: false`)
    // so responsive layouts, bounding rects, and <canvas> work accurately in background mode.
    let init_w = if bounds.width >= 16.0 { bounds.width } else { 1280.0 };
    let init_h = if bounds.height >= 16.0 { bounds.height } else { 800.0 };
    let (init_x, init_y) = compute_overlay_screen_pos(window.app_handle(), &parent_label, &bounds);

    // IMPORTANT (Tauri v2 multi-webview trap): calling `parent_win.add_child(...)`
    // makes `parent_win.is_webview_window()` return `false`, causing EVERY command
    // in omtn-desktop taking `tauri::WebviewWindow` (agent_http_fetch, ws_proxy,
    // bash, etc.) to fail with `"current webview is not a WebviewWindow"`.
    // Hosting each Page Session in its own dedicated `WebviewWindow` keeps the
    // parent window a clean single-webview `WebviewWindow` forever.
    let mut builder = WebviewWindowBuilder::new(
        window.app_handle(),
        &child_label,
        WebviewUrl::External(parsed_url.clone()),
    )
    .title(parsed_url.host_str().unwrap_or("Page Session"))
    .decorations(bounds.standalone)
    .shadow(bounds.standalone)
    .skip_taskbar(!bounds.standalone)
    .resizable(bounds.standalone)
    .visible(is_visible)
    .focused(is_visible && (bounds.standalone || bounds.focus))
    .inner_size(init_w, init_h)
    .position(init_x, init_y)
    .user_agent(page_session_user_agent())
    .initialization_script(&init_script)
    .on_navigation(|target_url| allows_page_session_url(target_url))
    .on_download(move |wv, event| {
            match event {
                tauri::webview::DownloadEvent::Requested { url, destination } => {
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
                    if let Some(entry) = dl_state.entries.lock().unwrap().get_mut(&dl_child_label) {
                        entry.pending_download_dest.insert(url.to_string(), target);
                    }
                    true
                }
                tauri::webview::DownloadEvent::Finished { url, path, success } => {
                    // Always remove the pending destination entry even when Tauri supplies `path`,
                    // otherwise completed downloads leak in `pending_download_dest` forever.
                    let pending_dest = dl_state
                        .entries
                        .lock()
                        .unwrap()
                        .get_mut(&dl_child_label)
                        .and_then(|e| e.pending_download_dest.remove(url.as_str()));
                    let resolved = path
                        .filter(|p| !p.as_os_str().is_empty())
                        .or(pending_dest);
                    let Some(final_path) = resolved else {
                        return true;
                    };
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
                    if let Some(entry) = dl_state.entries.lock().unwrap().get_mut(&dl_child_label) {
                        entry.downloads.push(rec.clone());
                        if entry.downloads.len() > 50 {
                            entry.downloads.remove(0);
                        }
                    }
                    crate::emit_to_window(
                        wv.app_handle(),
                        &dl_parent_label,
                        "omt-page-event",
                        serde_json::json!({
                            "page_id": dl_page_id,
                            "kind": "download_finished",
                            "payload": rec,
                        }),
                    );
                    true
                }
                _ => true,
            }
        });

    #[cfg(target_os = "macos")]
    let ephemeral_dir_to_cleanup: Option<std::path::PathBuf> = {
        builder = builder.data_store_identifier(page_data_store_identifier_for_partition(
            &profile.id,
            &partition_norm,
            &ephemeral_salt,
        ));
        None
    };
    #[cfg(not(target_os = "macos"))]
    let ephemeral_dir_to_cleanup: Option<std::path::PathBuf> = {
        let (data_dir, cleanup) =
            page_webview_data_dir(window.app_handle(), &profile.id, &partition_norm, &ephemeral_salt)?;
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

    // If a user clicks the window close button on a standalone decorated Page Session
    // window, demote it cleanly to background mode instead of killing the live session.
    // Programmatic teardown (`remove_child_webview`) sets `allowing_close` and calls
    // `destroy()`, bypassing this interception so closed windows never leak as zombies.
    {
        let close_win = child.clone();
        let close_state = Arc::clone(&state);
        let close_child_label = child_label.clone();
        let close_parent_label = parent_label.clone();
        let close_page_id = page_id.clone();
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
                if let Some(entry) = close_state.entries.lock().unwrap().get_mut(&close_child_label) {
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

    if !is_visible {
        detach_page_window_from_parent(&child);
        let _ = park_page_window_background(&child);
    } else {
        if !bounds.standalone {
            attach_page_window_to_parent(window.app_handle(), &parent_label, &child);
        }
        if bounds.standalone || bounds.focus {
            let _ = child.set_focus();
        }
    }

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
                ephemeral_dir: ephemeral_dir_to_cleanup,
                rules: rules_val,
                state: "loading".to_string(),
                auto_approved_count: 0,
                visible: is_visible,
                standalone: bounds.standalone,
                last_bounds: bounds,
                scripts: HashMap::new(),
                script_audit: Vec::new(),
                downloads: Vec::new(),
                pending_download_dest: HashMap::new(),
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

    apply_bounds(window.app_handle(), &parent_label, &child_win, &bounds)?;
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&child_label) {
        entry.visible = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
        entry.standalone = bounds.standalone;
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
pub async fn page_session_reload(
    window: tauri::Webview,
    state: tauri::State<'_, Arc<PageSessionState>>,
    page_id: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let page_id = sanitize_page_id(&page_id)?;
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
        .eval("location.reload()")
        .map_err(|e| format!("reload failed: {e}"))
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
    let (live_sync, to_run): ((String, bool, serde_json::Value), Vec<(String, InjectedScriptInfo, String)>) = {
        let mut entries = state.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return;
        };
        entry.url = loaded_url.to_string();
        // Prune one-shot (non-persistent) scripts from the previous document so
        // they cannot linger in `entry.scripts` and exhaust MAX_INJECTED_SCRIPTS_PER_PAGE.
        entry.scripts.retain(|_, s| s.info.persist);
        let nonce = entry.nonce.clone();
        let live_yolo = entry.yolo;
        let live_rules = entry.rules.clone();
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
        ((nonce, live_yolo, live_rules), list)
    };
    // Re-sync live YOLO flag and custom rules on every document load so changes
    // made after `page_session_open` are never reverted to the baked init script values.
    let (sync_nonce, live_yolo, live_rules) = live_sync;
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
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err("page session action cancelled (webview closed)".to_string()),
        Err(_) => {
            state
                .pending
                .lock()
                .unwrap()
                .remove(&(child_label, req_id));
            Err(format!(
                "page session action `{action}` timed out after {wait_ms}ms (page may still be loading or blocked)"
            ))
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
    Ok(entry.downloads.clone())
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

fn guess_mime_from_filename(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".csv") {
        "text/csv"
    } else if lower.ends_with(".tsv") {
        "text/tab-separated-values"
    } else if lower.ends_with(".md") {
        "text/markdown"
    } else if lower.ends_with(".txt")
        || lower.ends_with(".log")
        || lower.ends_with(".rs")
        || lower.ends_with(".py")
        || lower.ends_with(".js")
        || lower.ends_with(".ts")
        || lower.ends_with(".toml")
        || lower.ends_with(".yaml")
        || lower.ends_with(".yml")
        || lower.ends_with(".sh")
    {
        "text/plain"
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html"
    } else if lower.ends_with(".xml") {
        "application/xml"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".webm") {
        "video/webm"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else {
        "application/octet-stream"
    }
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
    {
        let mut pending = state.pending.lock().unwrap();
        pending.retain(|(l, _), _| l != label);
    }
    if let Some(win) = app.get_webview_window(label) {
        detach_page_window_from_parent(&win);
        let _ = win.destroy();
    } else if let Some(wv) = app.get_webview(label) {
        let _ = wv.close();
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

pub fn sync_docked_children_for_parent(app: &tauri::AppHandle, parent_window: &str) {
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
            .map(|e| (e.webview_label.clone(), e.last_bounds.clone()))
            .collect()
    };
    for (child_label, bounds) in docked {
        if let Some(child_win) = app.get_webview_window(&child_label) {
            let (abs_x, abs_y) = compute_overlay_screen_pos(app, parent_window, &bounds);
            let _ = child_win.set_position(LogicalPosition::new(abs_x, abs_y));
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
        assert!(script.contains("function deriveTurnOutcome(stObj)"));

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
}
