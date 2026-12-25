//! Ephemeral in-process local shell + pure-Rust SSH client (`russh`) for mobile.
//!
//! Runs strictly inside the mobile app process (no `fork`/`execve`, so it works
//! identically on iOS and Android). Every session, in-memory history, host-key
//! TOFU table, and active SSH connection is discarded the moment the user
//! closes the panel or the app exits — completely distinct from persistent
//! remote `omtc` sessions.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use rand_core::OsRng;
use russh::client::{self, Handle};
use russh::ChannelMsg;
use sha2::{Digest, Sha256};
use tauri::ipc::Channel;
use tauri::Manager;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

const MAX_SESSIONS: usize = 4;
const MAX_HISTORY: usize = 100;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FILE_READ_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EphemeralShellEvent {
    Output { data_b64: String },
    Mode { mode: String, target: Option<String> },
    Exit { reason: String },
}

#[derive(serde::Serialize)]
pub struct OpenResponse {
    pub session_id: String,
}

enum ShellInput {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

struct SessionHandle {
    tx: mpsc::UnboundedSender<ShellInput>,
}

fn sessions() -> &'static Mutex<HashMap<String, SessionHandle>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, SessionHandle>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn new_session_id() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(20);
    out.push_str("eph-");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn sandbox_root(app: &tauri::AppHandle) -> PathBuf {
    let base = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("omt-ephemeral-shell"));
    let root = base.join("ephemeral-shell");
    let _ = std::fs::create_dir_all(&root);
    root
}

#[tauri::command]
pub async fn ephemeral_shell_open(
    app: tauri::AppHandle,
    cols: Option<u16>,
    rows: Option<u16>,
    on_event: Channel<EphemeralShellEvent>,
) -> Result<OpenResponse, String> {
    let cols = cols.unwrap_or(80).clamp(20, 500);
    let rows = rows.unwrap_or(24).clamp(6, 200);
    let session_id = new_session_id();
    let (tx, rx) = mpsc::unbounded_channel();

    {
        let mut map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_SESSIONS {
            return Err(format!("too many temporary shell sessions (max {MAX_SESSIONS})"));
        }
        map.insert(session_id.clone(), SessionHandle { tx });
    }

    let root = sandbox_root(&app);
    let sid = session_id.clone();
    tauri::async_runtime::spawn(async move {
        let mut shell = EphemeralShell::new(sid.clone(), root, cols, rows, on_event, rx);
        shell.run().await;
        if let Ok(mut map) = sessions().lock() {
            map.remove(&sid);
        }
    });

    Ok(OpenResponse { session_id })
}

#[tauri::command]
pub async fn ephemeral_shell_input(session_id: String, data_b64: String) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64.as_bytes())
        .map_err(|e| format!("invalid base64 input: {e}"))?;
    let tx = {
        let map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&session_id).map(|h| h.tx.clone())
    }
    .ok_or_else(|| "temporary shell session not found".to_string())?;
    tx.send(ShellInput::Data(bytes))
        .map_err(|_| "temporary shell session closed".to_string())
}

#[tauri::command]
pub async fn ephemeral_shell_resize(
    session_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let tx = {
        let map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&session_id).map(|h| h.tx.clone())
    }
    .ok_or_else(|| "temporary shell session not found".to_string())?;
    let _ = tx.send(ShellInput::Resize {
        cols: cols.clamp(20, 500),
        rows: rows.clamp(6, 200),
    });
    Ok(())
}

#[tauri::command]
pub async fn ephemeral_shell_close(session_id: String) -> Result<(), String> {
    let handle = {
        let mut map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&session_id)
    };
    if let Some(h) = handle {
        let _ = h.tx.send(ShellInput::Close);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sandbox path helpers (strictly confined to sandbox root)
// ---------------------------------------------------------------------------

/// Normalize a virtual path (always rooted at `/`) against `cwd` (`/`-rooted).
/// `..` never escapes `/`.
pub(crate) fn normalize_virtual_path(cwd: &str, raw: &str) -> String {
    let expanded = if raw == "~" {
        "/".to_string()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        format!("/{rest}")
    } else if raw.starts_with('/') {
        raw.to_string()
    } else if cwd == "/" {
        format!("/{raw}")
    } else {
        format!("{cwd}/{raw}")
    };

    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&expanded).components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if !s.is_empty() {
                    parts.push(s.into_owned());
                }
            }
            Component::Prefix(_) => {}
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

pub(crate) fn virtual_to_host(root: &Path, cwd: &str, raw: &str) -> (String, PathBuf) {
    let vpath = normalize_virtual_path(cwd, raw);
    let rel = vpath.trim_start_matches('/');
    let host = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    (vpath, host)
}

// ---------------------------------------------------------------------------
// Shell tokenizer & command pipeline parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChainOp {
    Seq,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SimpleCmd {
    pub args: Vec<String>,
    pub redirect_out: Option<(String, bool)>, // (path, append)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pipeline {
    pub stages: Vec<SimpleCmd>,
    pub next_op: Option<ChainOp>,
}

pub(crate) fn expand_vars(raw: &str, env: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('{') => {
                chars.next();
                let mut name = String::new();
                while let Some(&nc) = chars.peek() {
                    chars.next();
                    if nc == '}' {
                        break;
                    }
                    name.push(nc);
                }
                if let Some(val) = env.get(&name) {
                    out.push_str(val);
                }
            }
            Some('?') => {
                chars.next();
                if let Some(val) = env.get("?") {
                    out.push_str(val);
                }
            }
            Some(nc) if nc.is_ascii_alphabetic() || nc == '_' => {
                let mut name = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_ascii_alphanumeric() || ch == '_' {
                        name.push(ch);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if let Some(val) = env.get(&name) {
                    out.push_str(val);
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Pipe,
    Semi,
    And,
    Or,
    Gt,
    GtGt,
}

fn tokenize(line: &str, env: &HashMap<String, String>) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut has_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = line.chars().peekable();

    let flush = |toks: &mut Vec<Tok>, cur: &mut String, has_word: &mut bool| {
        if *has_word {
            toks.push(Tok::Word(std::mem::take(cur)));
            *has_word = false;
        }
    };

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(next) = chars.next() {
                    match next {
                        '"' | '\\' | '$' | '`' => cur.push(next),
                        'n' => cur.push('\n'),
                        't' => cur.push('\t'),
                        other => {
                            cur.push('\\');
                            cur.push(other);
                        }
                    }
                }
            } else if c == '$' {
                let mut raw = String::from("$");
                if chars.peek() == Some(&'{') {
                    raw.push(chars.next().unwrap());
                    while let Some(nc) = chars.next() {
                        raw.push(nc);
                        if nc == '}' {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&'?') {
                    raw.push(chars.next().unwrap());
                } else {
                    while let Some(&nc) = chars.peek() {
                        if nc.is_ascii_alphanumeric() || nc == '_' {
                            raw.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                }
                cur.push_str(&expand_vars(&raw, env));
            } else {
                cur.push(c);
            }
            continue;
        }

        match c {
            '#' if !has_word => break, // shell comment
            ' ' | '\t' | '\r' | '\n' => flush(&mut toks, &mut cur, &mut has_word),
            '\'' => {
                in_single = true;
                has_word = true;
            }
            '"' => {
                in_double = true;
                has_word = true;
            }
            '\\' => {
                has_word = true;
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '$' => {
                has_word = true;
                let mut raw = String::from("$");
                if chars.peek() == Some(&'{') {
                    raw.push(chars.next().unwrap());
                    while let Some(nc) = chars.next() {
                        raw.push(nc);
                        if nc == '}' {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&'?') {
                    raw.push(chars.next().unwrap());
                } else {
                    while let Some(&nc) = chars.peek() {
                        if nc.is_ascii_alphanumeric() || nc == '_' {
                            raw.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                }
                cur.push_str(&expand_vars(&raw, env));
            }
            '|' => {
                flush(&mut toks, &mut cur, &mut has_word);
                if chars.peek() == Some(&'|') {
                    chars.next();
                    toks.push(Tok::Or);
                } else {
                    toks.push(Tok::Pipe);
                }
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                flush(&mut toks, &mut cur, &mut has_word);
                toks.push(Tok::And);
            }
            ';' => {
                flush(&mut toks, &mut cur, &mut has_word);
                toks.push(Tok::Semi);
            }
            '>' => {
                flush(&mut toks, &mut cur, &mut has_word);
                if chars.peek() == Some(&'>') {
                    chars.next();
                    toks.push(Tok::GtGt);
                } else {
                    toks.push(Tok::Gt);
                }
            }
            other => {
                has_word = true;
                cur.push(other);
            }
        }
    }

    if in_single || in_double {
        return Err("unterminated quote".to_string());
    }
    flush(&mut toks, &mut cur, &mut has_word);
    Ok(toks)
}

pub(crate) fn parse_line(line: &str, env: &HashMap<String, String>) -> Result<Vec<Pipeline>, String> {
    let toks = tokenize(line, env)?;
    if toks.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipelines = Vec::new();
    let mut stages = Vec::new();
    let mut cur = SimpleCmd {
        args: Vec::new(),
        redirect_out: None,
    };

    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Tok::Word(w) => cur.args.push(w.clone()),
            Tok::Gt | Tok::GtGt => {
                let append = matches!(toks[i], Tok::GtGt);
                i += 1;
                match toks.get(i) {
                    Some(Tok::Word(path)) => cur.redirect_out = Some((path.clone(), append)),
                    _ => return Err("syntax error: expected file path after redirection".into()),
                }
            }
            Tok::Pipe => {
                if cur.args.is_empty() {
                    return Err("syntax error near unexpected token '|'".into());
                }
                stages.push(cur);
                cur = SimpleCmd {
                    args: Vec::new(),
                    redirect_out: None,
                };
            }
            Tok::Semi | Tok::And | Tok::Or => {
                let op = match toks[i] {
                    Tok::Semi => ChainOp::Seq,
                    Tok::And => ChainOp::And,
                    Tok::Or => ChainOp::Or,
                    _ => unreachable!(),
                };
                if !cur.args.is_empty() {
                    stages.push(cur);
                    cur = SimpleCmd {
                        args: Vec::new(),
                        redirect_out: None,
                    };
                }
                if !stages.is_empty() {
                    pipelines.push(Pipeline {
                        stages: std::mem::take(&mut stages),
                        next_op: Some(op),
                    });
                }
            }
        }
        i += 1;
    }

    if !cur.args.is_empty() {
        stages.push(cur);
    }
    if !stages.is_empty() {
        pipelines.push(Pipeline {
            stages,
            next_op: None,
        });
    }
    Ok(pipelines)
}

// ---------------------------------------------------------------------------
// SSH argument parser & host-key formatting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SshArgs {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub identity_file: Option<String>,
    pub force_pty: bool,
    pub no_pty: bool,
    pub proxy_url: Option<String>,
    pub remote_cmd: Option<String>,
}

pub(crate) fn parse_ssh_args(args: &[String], default_user: &str) -> Result<SshArgs, String> {
    let mut port: u16 = 22;
    let mut user_override: Option<String> = None;
    let mut identity_file: Option<String> = None;
    let mut force_pty = false;
    let mut no_pty = false;
    let mut proxy_url: Option<String> = None;
    let mut target: Option<String> = None;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if target.is_some() {
            cmd_parts.push(a.clone());
            i += 1;
            continue;
        }
        match a.as_str() {
            "-p" => {
                i += 1;
                let p = args.get(i).ok_or("ssh: -p requires a port number")?;
                port = p.parse::<u16>().map_err(|_| format!("ssh: invalid port '{p}'"))?;
            }
            "-l" => {
                i += 1;
                let u = args.get(i).ok_or("ssh: -l requires a username")?;
                user_override = Some(u.clone());
            }
            "-i" => {
                i += 1;
                let f = args.get(i).ok_or("ssh: -i requires an identity file path")?;
                identity_file = Some(f.clone());
            }
            "-t" | "-tt" => force_pty = true,
            "-T" => no_pty = true,
            "-o" => {
                i += 1;
                let opt = args.get(i).ok_or("ssh: -o requires an option")?;
                if let Some((k, v)) = opt.split_once('=') {
                    if k.eq_ignore_ascii_case("ProxyUrl") || k.eq_ignore_ascii_case("Proxy") {
                        proxy_url = Some(v.to_string());
                    }
                }
            }
            "--" => {
                i += 1;
                if let Some(t) = args.get(i) {
                    target = Some(t.clone());
                    i += 1;
                    cmd_parts.extend(args[i..].iter().cloned());
                }
                break;
            }
            s if s.starts_with("-p") && s.len() > 2 => {
                port = s[2..]
                    .parse::<u16>()
                    .map_err(|_| format!("ssh: invalid port '{}'", &s[2..]))?;
            }
            s if s.starts_with('-') => {
                return Err(format!("ssh: unsupported option '{s}' (supported: -p, -l, -i, -t, -T, -o ProxyUrl=...)"));
            }
            _ => target = Some(a.clone()),
        }
        i += 1;
    }

    let raw_target = target.ok_or("usage: ssh [-p port] [-l user] [-i key] [user@]host [command...]")?;
    let (parsed_user, host_port) = match raw_target.rsplit_once('@') {
        Some((u, h)) if !u.is_empty() && !h.is_empty() => (Some(u.to_string()), h),
        _ => (None, raw_target.as_str()),
    };

    // Support host:port shorthand only for non-IPv6 or [ipv6]:port
    let (host, parsed_port) = if let Some(rest) = host_port.strip_prefix('[') {
        if let Some((h, tail)) = rest.split_once(']') {
            let p = tail
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok());
            (h.to_string(), p)
        } else {
            (host_port.to_string(), None)
        }
    } else if host_port.matches(':').count() == 1 {
        let (h, p_str) = host_port.split_once(':').unwrap();
        match p_str.parse::<u16>() {
            Ok(p) => (h.to_string(), Some(p)),
            Err(_) => (host_port.to_string(), None),
        }
    } else {
        (host_port.to_string(), None)
    };

    if host.is_empty() {
        return Err("ssh: missing hostname".into());
    }
    if port == 22 {
        if let Some(p) = parsed_port {
            port = p;
        }
    }
    let user = user_override
        .or(parsed_user)
        .unwrap_or_else(|| default_user.to_string());
    let remote_cmd = if cmd_parts.is_empty() {
        None
    } else {
        Some(cmd_parts.join(" "))
    };
    Ok(SshArgs {
        user,
        host,
        port,
        identity_file,
        force_pty,
        no_pty,
        proxy_url,
        remote_cmd,
    })
}

pub(crate) fn ssh_fingerprint_sha256(key: &russh::keys::PublicKey) -> String {
    key.fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

// ---------------------------------------------------------------------------
// Interactive EphemeralShell runtime
// ---------------------------------------------------------------------------

enum LineReadOutcome {
    Line(String),
    Interrupt,
    Eof,
}

struct EphemeralShell {
    _id: String,
    root: PathBuf,
    cwd: String,
    cols: u16,
    rows: u16,
    env: HashMap<String, String>,
    history: Vec<String>,
    known_hosts: HashMap<String, String>, // "host:port" -> "SHA256:..." (persisted at /.ssh/known_hosts)
    on_event: Channel<EphemeralShellEvent>,
    rx: mpsc::UnboundedReceiver<ShellInput>,
    closed: bool,
    last_status: i32,
}

impl EphemeralShell {
    fn new(
        id: String,
        root: PathBuf,
        cols: u16,
        rows: u16,
        on_event: Channel<EphemeralShellEvent>,
        rx: mpsc::UnboundedReceiver<ShellInput>,
    ) -> Self {
        let mut env = HashMap::new();
        env.insert("HOME".into(), "/".into());
        env.insert("USER".into(), "mobile".into());
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("SHELL".into(), "omt-ephemeral".into());
        env.insert("?".into(), "0".into());
        let known_hosts = load_known_hosts(&root);
        Self {
            _id: id,
            root,
            cwd: "/".into(),
            cols,
            rows,
            env,
            history: Vec::new(),
            known_hosts,
            on_event,
            rx,
            closed: false,
            last_status: 0,
        }
    }

    fn emit_bytes(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let _ = self.on_event.send(EphemeralShellEvent::Output { data_b64 });
    }

    fn emit_str(&self, s: &str) {
        self.emit_bytes(s.as_bytes());
    }

    fn emit_line(&self, s: &str) {
        let normalized = s.replace("\r\n", "\n").replace('\n', "\r\n");
        self.emit_str(&normalized);
        self.emit_str("\r\n");
    }

    fn emit_mode(&self, mode: &str, target: Option<String>) {
        let _ = self.on_event.send(EphemeralShellEvent::Mode {
            mode: mode.to_string(),
            target,
        });
    }

    fn emit_exit(&self, reason: &str) {
        let _ = self.on_event.send(EphemeralShellEvent::Exit {
            reason: reason.to_string(),
        });
    }

    fn prompt_str(&self) -> String {
        format!("\x1b[1mtemp\x1b[0m:\x1b[36m{}\x1b[0m $ ", self.cwd)
    }

    async fn run(&mut self) {
        self.emit_mode("local", None);

        while !self.closed {
            let prompt = self.prompt_str();
            self.emit_str(&prompt);
            match self.read_line(false, true).await {
                LineReadOutcome::Line(line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if self.history.last().map(String::as_str) != Some(trimmed) {
                        self.history.push(trimmed.to_string());
                        if self.history.len() > MAX_HISTORY {
                            self.history.remove(0);
                        }
                    }
                    self.execute_line(trimmed).await;
                }
                LineReadOutcome::Interrupt => {
                    self.last_status = 130;
                    self.env.insert("?".into(), "130".into());
                }
                LineReadOutcome::Eof => {
                    self.emit_line("logout");
                    self.closed = true;
                }
            }
        }
        self.emit_exit("closed");
    }

    async fn read_line(&mut self, masked: bool, enable_history: bool) -> LineReadOutcome {
        let mut buf: Vec<char> = Vec::new();
        let mut cursor: usize = 0;
        let mut hist_idx: usize = self.history.len();
        let mut esc_state: u8 = 0; // 0=normal, 1=ESC, 2=CSI
        let mut csi_buf = String::new();
        let mut utf8_pending: Vec<u8> = Vec::new();

        while let Some(ev) = self.rx.recv().await {
            match ev {
                ShellInput::Close => {
                    self.closed = true;
                    return LineReadOutcome::Eof;
                }
                ShellInput::Resize { cols, rows } => {
                    self.cols = cols;
                    self.rows = rows;
                }
                ShellInput::Data(bytes) => {
                    utf8_pending.extend_from_slice(&bytes);
                    let mut idx = 0;
                    while idx < utf8_pending.len() {
                        let b = utf8_pending[idx];
                        if esc_state == 1 {
                            idx += 1;
                            if b == b'[' {
                                esc_state = 2;
                                csi_buf.clear();
                            } else {
                                esc_state = 0;
                            }
                            continue;
                        }
                        if esc_state == 2 {
                            idx += 1;
                            if (0x40..=0x7e).contains(&b) {
                                esc_state = 0;
                                match (csi_buf.as_str(), b as char) {
                                    ("", 'A') if enable_history && !masked => {
                                        if hist_idx > 0 {
                                            hist_idx -= 1;
                                            let next: Vec<char> = self.history[hist_idx].chars().collect();
                                            self.replace_line_display(&mut buf, &mut cursor, next);
                                        }
                                    }
                                    ("", 'B') if enable_history && !masked => {
                                        if hist_idx < self.history.len() {
                                            hist_idx += 1;
                                            let next: Vec<char> = if hist_idx < self.history.len() {
                                                self.history[hist_idx].chars().collect()
                                            } else {
                                                Vec::new()
                                            };
                                            self.replace_line_display(&mut buf, &mut cursor, next);
                                        }
                                    }
                                    ("", 'D') if !masked => {
                                        if cursor > 0 {
                                            cursor -= 1;
                                            self.emit_str("\x1b[D");
                                        }
                                    }
                                    ("", 'C') if !masked => {
                                        if cursor < buf.len() {
                                            cursor += 1;
                                            self.emit_str("\x1b[C");
                                        }
                                    }
                                    ("", 'H') | ("1", '~') if !masked => {
                                        if cursor > 0 {
                                            self.emit_str(&format!("\x1b[{}D", cursor));
                                            cursor = 0;
                                        }
                                    }
                                    ("", 'F') | ("4", '~') if !masked => {
                                        if cursor < buf.len() {
                                            self.emit_str(&format!("\x1b[{}C", buf.len() - cursor));
                                            cursor = buf.len();
                                        }
                                    }
                                    ("3", '~') => {
                                        if cursor < buf.len() {
                                            buf.remove(cursor);
                                            if !masked {
                                                let tail: String = buf[cursor..].iter().collect();
                                                self.emit_str(&format!("{tail} \x1b[{}D", tail.chars().count() + 1));
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                                csi_buf.clear();
                            } else if csi_buf.len() < 16 {
                                csi_buf.push(b as char);
                            }
                            continue;
                        }

                        match b {
                            0x1b => {
                                esc_state = 1;
                                idx += 1;
                            }
                            b'\r' | b'\n' => {
                                self.emit_str("\r\n");
                                return LineReadOutcome::Line(buf.into_iter().collect());
                            }
                            0x03 => {
                                // Ctrl-C
                                self.emit_str("^C\r\n");
                                return LineReadOutcome::Interrupt;
                            }
                            0x04 => {
                                // Ctrl-D
                                if buf.is_empty() {
                                    self.emit_str("\r\n");
                                    return LineReadOutcome::Eof;
                                }
                                idx += 1;
                            }
                            0x7f | 0x08 => {
                                // Backspace
                                idx += 1;
                                if cursor > 0 {
                                    cursor -= 1;
                                    buf.remove(cursor);
                                    if !masked {
                                        let tail: String = buf[cursor..].iter().collect();
                                        let back = tail.chars().count() + 1;
                                        self.emit_str(&format!("\x08{tail} \x1b[{back}D"));
                                    }
                                }
                            }
                            0x01 if !masked => {
                                // Ctrl-A
                                idx += 1;
                                if cursor > 0 {
                                    self.emit_str(&format!("\x1b[{cursor}D"));
                                    cursor = 0;
                                }
                            }
                            0x05 if !masked => {
                                // Ctrl-E
                                idx += 1;
                                if cursor < buf.len() {
                                    self.emit_str(&format!("\x1b[{}C", buf.len() - cursor));
                                    cursor = buf.len();
                                }
                            }
                            0x15 => {
                                // Ctrl-U: clear line
                                idx += 1;
                                if !masked {
                                    self.replace_line_display(&mut buf, &mut cursor, Vec::new());
                                } else {
                                    buf.clear();
                                    cursor = 0;
                                }
                            }
                            0x17 => {
                                // Ctrl-W: delete previous word
                                idx += 1;
                                let orig = cursor;
                                while cursor > 0 && buf[cursor - 1].is_whitespace() {
                                    cursor -= 1;
                                }
                                while cursor > 0 && !buf[cursor - 1].is_whitespace() {
                                    cursor -= 1;
                                }
                                if cursor < orig {
                                    let mut next = buf.clone();
                                    next.drain(cursor..orig);
                                    if !masked {
                                        self.replace_line_display(&mut buf, &mut cursor, next);
                                    } else {
                                        buf = next;
                                    }
                                }
                            }
                            0x0c if !masked && enable_history => {
                                // Ctrl-L: clear screen & redraw prompt
                                idx += 1;
                                let line_str: String = buf.iter().collect();
                                let prompt = self.prompt_str();
                                self.emit_str(&format!("\x1b[2J\x1b[H{prompt}{line_str}"));
                                if cursor < buf.len() {
                                    self.emit_str(&format!("\x1b[{}D", buf.len() - cursor));
                                }
                            }
                            b if b < 0x20 => {
                                idx += 1;
                            }
                            _ => {
                                // Decode UTF-8 scalar cleanly (supports CJK / emoji).
                                let remaining = &utf8_pending[idx..];
                                match std::str::from_utf8(remaining) {
                                    Ok(valid) => {
                                        if let Some(ch) = valid.chars().next() {
                                            idx += ch.len_utf8();
                                            self.insert_char(&mut buf, &mut cursor, ch, masked);
                                        } else {
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        if err.valid_up_to() > 0 {
                                            let valid = std::str::from_utf8(&remaining[..err.valid_up_to()]).unwrap();
                                            for ch in valid.chars() {
                                                self.insert_char(&mut buf, &mut cursor, ch, masked);
                                            }
                                            idx += err.valid_up_to();
                                        } else if err.error_len().is_none() {
                                            // Incomplete multi-byte UTF-8 sequence — wait for next chunk.
                                            break;
                                        } else {
                                            idx += err.error_len().unwrap_or(1);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    utf8_pending.drain(..idx);
                }
            }
        }
        self.closed = true;
        LineReadOutcome::Eof
    }

    fn insert_char(&self, buf: &mut Vec<char>, cursor: &mut usize, ch: char, masked: bool) {
        buf.insert(*cursor, ch);
        *cursor += 1;
        if masked {
            return;
        }
        if *cursor == buf.len() {
            let mut tmp = [0u8; 4];
            self.emit_str(ch.encode_utf8(&mut tmp));
        } else {
            let tail: String = buf[*cursor - 1..].iter().collect();
            let back = buf.len() - *cursor;
            self.emit_str(&format!("{tail}\x1b[{back}D"));
        }
    }

    fn replace_line_display(&self, buf: &mut Vec<char>, cursor: &mut usize, next: Vec<char>) {
        if *cursor > 0 {
            self.emit_str(&format!("\x1b[{}D", *cursor));
        }
        self.emit_str("\x1b[K");
        let text: String = next.iter().collect();
        self.emit_str(&text);
        *cursor = next.len();
        *buf = next;
    }

    async fn execute_line(&mut self, line: &str) {
        let pipelines = match parse_line(line, &self.env) {
            Ok(p) => p,
            Err(e) => {
                self.emit_line(&format!("\x1b[31m{e}\x1b[0m"));
                self.set_status(2);
                return;
            }
        };

        let mut prev_op: Option<ChainOp> = None;
        for pipe in pipelines {
            if self.closed {
                break;
            }
            let should_run = match prev_op {
                None | Some(ChainOp::Seq) => true,
                Some(ChainOp::And) => self.last_status == 0,
                Some(ChainOp::Or) => self.last_status != 0,
            };
            prev_op = pipe.next_op.clone();
            if !should_run {
                continue;
            }
            self.execute_pipeline(&pipe).await;
        }
    }

    fn set_status(&mut self, code: i32) {
        self.last_status = code;
        self.env.insert("?".into(), code.to_string());
    }

    async fn execute_pipeline(&mut self, pipe: &Pipeline) {
        // Single-stage interactive commands (ssh, clear, exit) run directly against terminal.
        if pipe.stages.len() == 1 && pipe.stages[0].redirect_out.is_none() {
            let cmd = &pipe.stages[0];
            if let Some(name) = cmd.args.first().map(String::as_str) {
                match name {
                    "ssh" => {
                        let code = self.cmd_ssh(&cmd.args[1..]).await;
                        self.set_status(code);
                        return;
                    }
                    "clear" => {
                        self.emit_str("\x1b[2J\x1b[H");
                        self.set_status(0);
                        return;
                    }
                    "exit" | "quit" => {
                        let code = cmd
                            .args
                            .get(1)
                            .and_then(|s| s.parse::<i32>().ok())
                            .unwrap_or(0);
                        self.set_status(code);
                        self.closed = true;
                        return;
                    }
                    _ => {}
                }
            }
        }

        let mut stdin_buf = String::new();
        for (idx, stage) in pipe.stages.iter().enumerate() {
            let is_last = idx + 1 == pipe.stages.len();
            let (code, stdout, stderr) = self.run_builtin(&stage.args, &stdin_buf).await;
            if !stderr.is_empty() {
                self.emit_str(&stderr.replace("\r\n", "\n").replace('\n', "\r\n"));
                if !stderr.ends_with('\n') {
                    self.emit_str("\r\n");
                }
            }
            if let Some((ref target, append)) = stage.redirect_out {
                let (_, host) = virtual_to_host(&self.root, &self.cwd, target);
                if let Some(parent) = host.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let res = if append {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&host)
                        .and_then(|mut f| std::io::Write::write_all(&mut f, stdout.as_bytes()))
                } else {
                    std::fs::write(&host, stdout.as_bytes())
                };
                if let Err(e) = res {
                    self.emit_line(&format!("redirect error: {e}"));
                    self.set_status(1);
                    return;
                }
                stdin_buf.clear();
            } else if is_last {
                if !stdout.is_empty() {
                    self.emit_str(&stdout.replace("\r\n", "\n").replace('\n', "\r\n"));
                    if !stdout.ends_with('\n') {
                        self.emit_str("\r\n");
                    }
                }
            } else {
                stdin_buf = stdout;
            }
            self.set_status(code);
        }
    }

    async fn run_builtin(&mut self, args: &[String], stdin: &str) -> (i32, String, String) {
        let Some(cmd) = args.first().map(String::as_str) else {
            return (0, String::new(), String::new());
        };
        let rest = &args[1..];
        match cmd {
            "help" => (0, HELP_TEXT.to_string(), String::new()),
            "pwd" => (0, format!("{}\n", self.cwd), String::new()),
            "cd" => {
                let target = rest.first().map(String::as_str).unwrap_or("/");
                let (vpath, host) = virtual_to_host(&self.root, &self.cwd, target);
                if host.is_dir() {
                    self.cwd = vpath;
                    (0, String::new(), String::new())
                } else {
                    (1, String::new(), format!("cd: no such directory: {target}\n"))
                }
            }
            "ls" => self.builtin_ls(rest),
            "cat" => self.builtin_cat(rest, stdin),
            "head" => self.builtin_head_tail(rest, stdin, true),
            "tail" => self.builtin_head_tail(rest, stdin, false),
            "grep" => self.builtin_grep(rest, stdin),
            "wc" => self.builtin_wc(rest, stdin),
            "echo" => {
                let (no_nl, items) = if rest.first().map(String::as_str) == Some("-n") {
                    (true, &rest[1..])
                } else {
                    (false, rest)
                };
                let mut out = items.join(" ");
                if !no_nl {
                    out.push('\n');
                }
                (0, out, String::new())
            }
            "touch" => {
                if rest.is_empty() {
                    return (1, String::new(), "usage: touch <file...>\n".into());
                }
                for p in rest {
                    let (_, host) = virtual_to_host(&self.root, &self.cwd, p);
                    if let Some(parent) = host.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::OpenOptions::new().create(true).append(true).open(&host) {
                        return (1, String::new(), format!("touch: {p}: {e}\n"));
                    }
                }
                (0, String::new(), String::new())
            }
            "mkdir" => {
                let mut parents = false;
                let mut targets = Vec::new();
                for a in rest {
                    if a == "-p" {
                        parents = true;
                    } else {
                        targets.push(a);
                    }
                }
                if targets.is_empty() {
                    return (1, String::new(), "usage: mkdir [-p] <dir...>\n".into());
                }
                for t in targets {
                    let (_, host) = virtual_to_host(&self.root, &self.cwd, t);
                    let res = if parents {
                        std::fs::create_dir_all(&host)
                    } else {
                        std::fs::create_dir(&host)
                    };
                    if let Err(e) = res {
                        return (1, String::new(), format!("mkdir: {t}: {e}\n"));
                    }
                }
                (0, String::new(), String::new())
            }
            "rm" => self.builtin_rm(rest),
            "cp" => self.builtin_cp(rest),
            "mv" => {
                if rest.len() != 2 {
                    return (1, String::new(), "usage: mv <src> <dst>\n".into());
                }
                let (_, src) = virtual_to_host(&self.root, &self.cwd, &rest[0]);
                let (_, mut dst) = virtual_to_host(&self.root, &self.cwd, &rest[1]);
                if dst.is_dir() {
                    if let Some(name) = src.file_name() {
                        dst = dst.join(name);
                    }
                }
                match std::fs::rename(&src, &dst) {
                    Ok(()) => (0, String::new(), String::new()),
                    Err(e) => (1, String::new(), format!("mv: {e}\n")),
                }
            }
            "env" => {
                let mut pairs: Vec<(&String, &String)> = self.env.iter().filter(|(k, _)| k.as_str() != "?").collect();
                pairs.sort_by(|a, b| a.0.cmp(b.0));
                let out = pairs
                    .into_iter()
                    .map(|(k, v)| format!("{k}={v}\n"))
                    .collect::<String>();
                (0, out, String::new())
            }
            "export" => {
                for item in rest {
                    if let Some((k, v)) = item.split_once('=') {
                        if !k.is_empty() {
                            self.env.insert(k.to_string(), v.to_string());
                        }
                    }
                }
                (0, String::new(), String::new())
            }
            "unset" => {
                for k in rest {
                    self.env.remove(k);
                }
                (0, String::new(), String::new())
            }
            "whoami" => (0, format!("{}\n", self.env.get("USER").map(String::as_str).unwrap_or("mobile")), String::new()),
            "uname" => {
                let all = rest.iter().any(|a| a == "-a");
                let os = std::env::consts::OS;
                let arch = std::env::consts::ARCH;
                let out = if all {
                    format!("OhMyTerm-Ephemeral {os} {arch} (in-app sandbox)\n")
                } else {
                    format!("OhMyTerm-Ephemeral ({os})\n")
                };
                (0, out, String::new())
            }
            "date" => {
                let secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (0, format!("unix:{secs}\n"), String::new())
            }
            "history" => {
                let mut out = String::new();
                for (i, h) in self.history.iter().enumerate() {
                    out.push_str(&format!("{:>4}  {h}\n", i + 1));
                }
                (0, out, String::new())
            }
            "base64" => self.builtin_base64(rest, stdin),
            "sha256sum" => self.builtin_sha256(rest, stdin),
            "dns" => self.builtin_dns(rest).await,
            "nc" | "tcp" => self.builtin_tcp_probe(rest).await,
            "curl" => self.builtin_curl(rest).await,
            "ssh-keygen" => self.builtin_ssh_keygen(rest),
            "ssh" => {
                let code = self.cmd_ssh(rest).await;
                (code, String::new(), String::new())
            }
            other => (
                127,
                String::new(),
                format!("omt-ephemeral: {other}: command not found (type 'help' for built-in commands)\n"),
            ),
        }
    }

    fn builtin_ls(&self, rest: &[String]) -> (i32, String, String) {
        let mut long = false;
        let mut all = false;
        let mut target: Option<&str> = None;
        for a in rest {
            if a.starts_with('-') && a.len() > 1 {
                for ch in a[1..].chars() {
                    match ch {
                        'l' => long = true,
                        'a' => all = true,
                        _ => {}
                    }
                }
            } else {
                target = Some(a.as_str());
            }
        }
        let (_, host) = virtual_to_host(&self.root, &self.cwd, target.unwrap_or("."));
        if host.is_file() {
            let meta = std::fs::metadata(&host).ok();
            let name = host.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let line = if long {
                format!("-rw-r--r-- {:>8}  {name}\n", meta.map(|m| m.len()).unwrap_or(0))
            } else {
                format!("{name}\n")
            };
            return (0, line, String::new());
        }
        let entries = match std::fs::read_dir(&host) {
            Ok(rd) => rd,
            Err(e) => return (1, String::new(), format!("ls: {e}\n")),
        };
        let mut rows: Vec<(String, bool, u64)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !all && name.starts_with('.') {
                continue;
            }
            let meta = entry.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let len = meta.map(|m| m.len()).unwrap_or(0);
            rows.push((name, is_dir, len));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = String::new();
        for (name, is_dir, len) in rows {
            if long {
                let kind = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
                let suffix = if is_dir { "/" } else { "" };
                out.push_str(&format!("{kind} {len:>8}  {name}{suffix}\n"));
            } else if is_dir {
                out.push_str(&format!("\x1b[36m{name}/\x1b[0m  "));
            } else {
                out.push_str(&format!("{name}  "));
            }
        }
        if !long && !out.is_empty() {
            out.push('\n');
        }
        (0, out, String::new())
    }

    fn read_sandbox_file(&self, p: &str) -> Result<Vec<u8>, String> {
        let (_, host) = virtual_to_host(&self.root, &self.cwd, p);
        let meta = std::fs::metadata(&host).map_err(|e| format!("{p}: {e}"))?;
        if meta.len() > MAX_FILE_READ_BYTES {
            return Err(format!("{p}: file exceeds 4 MiB built-in shell limit"));
        }
        std::fs::read(&host).map_err(|e| format!("{p}: {e}"))
    }

    fn builtin_cat(&self, rest: &[String], stdin: &str) -> (i32, String, String) {
        if rest.is_empty() {
            return (0, stdin.to_string(), String::new());
        }
        let mut out = String::new();
        for p in rest {
            match self.read_sandbox_file(p) {
                Ok(bytes) => out.push_str(&String::from_utf8_lossy(&bytes)),
                Err(e) => return (1, out, format!("cat: {e}\n")),
            }
        }
        (0, out, String::new())
    }

    fn builtin_head_tail(&self, rest: &[String], stdin: &str, is_head: bool) -> (i32, String, String) {
        let mut count: usize = 10;
        let mut file: Option<&str> = None;
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == "-n" {
                i += 1;
                if let Some(n) = rest.get(i).and_then(|s| s.parse::<usize>().ok()) {
                    count = n;
                }
            } else if let Some(n) = rest[i].strip_prefix("-n").and_then(|s| s.parse::<usize>().ok()) {
                count = n;
            } else {
                file = Some(&rest[i]);
            }
            i += 1;
        }
        let content = match file {
            Some(p) => match self.read_sandbox_file(p) {
                Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                Err(e) => return (1, String::new(), format!("{}: {e}\n", if is_head { "head" } else { "tail" })),
            },
            None => stdin.to_string(),
        };
        let lines: Vec<&str> = content.lines().collect();
        let slice = if is_head {
            &lines[..count.min(lines.len())]
        } else {
            let start = lines.len().saturating_sub(count);
            &lines[start..]
        };
        let mut out = slice.join("\n");
        if !slice.is_empty() {
            out.push('\n');
        }
        (0, out, String::new())
    }

    fn builtin_grep(&self, rest: &[String], stdin: &str) -> (i32, String, String) {
        let mut ignore_case = false;
        let mut line_num = false;
        let mut invert = false;
        let mut positional = Vec::new();
        for a in rest {
            if a.starts_with('-') && a.len() > 1 {
                for ch in a[1..].chars() {
                    match ch {
                        'i' => ignore_case = true,
                        'n' => line_num = true,
                        'v' => invert = true,
                        _ => {}
                    }
                }
            } else {
                positional.push(a.as_str());
            }
        }
        let Some(&pattern) = positional.first() else {
            return (2, String::new(), "usage: grep [-i] [-n] [-v] <pattern> [file...]\n".into());
        };
        let needle = if ignore_case {
            pattern.to_lowercase()
        } else {
            pattern.to_string()
        };
        let files = &positional[1..];
        let mut out = String::new();
        let mut matched_any = false;

        let mut scan = |prefix: Option<&str>, text: &str| {
            for (idx, line) in text.lines().enumerate() {
                let hay = if ignore_case { line.to_lowercase() } else { line.to_string() };
                let hit = hay.contains(&needle);
                if hit ^ invert {
                    matched_any = true;
                    if let Some(p) = prefix {
                        out.push_str(p);
                        out.push(':');
                    }
                    if line_num {
                        out.push_str(&format!("{}:", idx + 1));
                    }
                    out.push_str(line);
                    out.push('\n');
                }
            }
        };

        if files.is_empty() {
            scan(None, stdin);
        } else {
            let multi = files.len() > 1;
            for f in files {
                match self.read_sandbox_file(f) {
                    Ok(b) => scan(if multi { Some(f) } else { None }, &String::from_utf8_lossy(&b)),
                    Err(e) => return (2, out, format!("grep: {e}\n")),
                }
            }
        }
        (if matched_any { 0 } else { 1 }, out, String::new())
    }

    fn builtin_wc(&self, rest: &[String], stdin: &str) -> (i32, String, String) {
        let mut lines_only = false;
        let mut words_only = false;
        let mut bytes_only = false;
        let mut file: Option<&str> = None;
        for a in rest {
            match a.as_str() {
                "-l" => lines_only = true,
                "-w" => words_only = true,
                "-c" => bytes_only = true,
                other => file = Some(other),
            }
        }
        let text = match file {
            Some(p) => match self.read_sandbox_file(p) {
                Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                Err(e) => return (1, String::new(), format!("wc: {e}\n")),
            },
            None => stdin.to_string(),
        };
        let l = text.lines().count();
        let w = text.split_whitespace().count();
        let c = text.len();
        let out = if lines_only {
            format!("{l}\n")
        } else if words_only {
            format!("{w}\n")
        } else if bytes_only {
            format!("{c}\n")
        } else {
            format!("{l:>8}{w:>8}{c:>8}\n")
        };
        (0, out, String::new())
    }

    fn builtin_rm(&self, rest: &[String]) -> (i32, String, String) {
        let mut recursive = false;
        let mut force = false;
        let mut targets = Vec::new();
        for a in rest {
            if a.starts_with('-') && a.len() > 1 {
                for ch in a[1..].chars() {
                    match ch {
                        'r' | 'R' => recursive = true,
                        'f' => force = true,
                        _ => {}
                    }
                }
            } else {
                targets.push(a.as_str());
            }
        }
        if targets.is_empty() {
            return (1, String::new(), "usage: rm [-r] [-f] <path...>\n".into());
        }
        for t in targets {
            let (vpath, host) = virtual_to_host(&self.root, &self.cwd, t);
            if vpath == "/" {
                return (1, String::new(), "rm: refusing to remove sandbox root '/'\n".into());
            }
            if !host.exists() {
                if force {
                    continue;
                }
                return (1, String::new(), format!("rm: {t}: no such file or directory\n"));
            }
            let res = if host.is_dir() {
                if recursive {
                    std::fs::remove_dir_all(&host)
                } else {
                    return (1, String::new(), format!("rm: {t}: is a directory (use -r)\n"));
                }
            } else {
                std::fs::remove_file(&host)
            };
            if let Err(e) = res {
                return (1, String::new(), format!("rm: {t}: {e}\n"));
            }
        }
        (0, String::new(), String::new())
    }

    fn builtin_cp(&self, rest: &[String]) -> (i32, String, String) {
        let mut paths = Vec::new();
        for a in rest {
            if !a.starts_with('-') {
                paths.push(a.as_str());
            }
        }
        if paths.len() != 2 {
            return (1, String::new(), "usage: cp <src> <dst>\n".into());
        }
        let (_, src) = virtual_to_host(&self.root, &self.cwd, paths[0]);
        let (_, mut dst) = virtual_to_host(&self.root, &self.cwd, paths[1]);
        if dst.is_dir() {
            if let Some(name) = src.file_name() {
                dst = dst.join(name);
            }
        }
        match std::fs::copy(&src, &dst) {
            Ok(_) => (0, String::new(), String::new()),
            Err(e) => (1, String::new(), format!("cp: {e}\n")),
        }
    }

    fn builtin_base64(&self, rest: &[String], stdin: &str) -> (i32, String, String) {
        let decode = rest.iter().any(|a| a == "-d" || a == "--decode");
        let file = rest.iter().find(|a| !a.starts_with('-'));
        let input = match file {
            Some(p) => match self.read_sandbox_file(p) {
                Ok(b) => b,
                Err(e) => return (1, String::new(), format!("base64: {e}\n")),
            },
            None => stdin.as_bytes().to_vec(),
        };
        if decode {
            let compact: String = String::from_utf8_lossy(&input)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            match base64::engine::general_purpose::STANDARD.decode(compact.as_bytes()) {
                Ok(bytes) => (0, String::from_utf8_lossy(&bytes).into_owned(), String::new()),
                Err(e) => (1, String::new(), format!("base64: invalid input: {e}\n")),
            }
        } else {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&input);
            (0, format!("{encoded}\n"), String::new())
        }
    }

    fn builtin_sha256(&self, rest: &[String], stdin: &str) -> (i32, String, String) {
        if rest.is_empty() {
            let h = Sha256::digest(stdin.as_bytes());
            return (0, format!("{}  -\n", hex_lower(&h)), String::new());
        }
        let mut out = String::new();
        for p in rest {
            match self.read_sandbox_file(p) {
                Ok(b) => {
                    let h = Sha256::digest(&b);
                    out.push_str(&format!("{}  {p}\n", hex_lower(&h)));
                }
                Err(e) => return (1, out, format!("sha256sum: {e}\n")),
            }
        }
        (0, out, String::new())
    }

    async fn builtin_dns(&self, rest: &[String]) -> (i32, String, String) {
        let Some(host) = rest.first() else {
            return (2, String::new(), "usage: dns <hostname>\n".into());
        };
        let target = if host.contains(':') {
            host.clone()
        } else {
            format!("{host}:80")
        };
        let res = match tokio::time::timeout(Duration::from_secs(8), tokio::net::lookup_host(&target)).await {
            Ok(Ok(addrs)) => {
                let mut seen = Vec::new();
                for addr in addrs {
                    let ip = addr.ip().to_string();
                    if !seen.contains(&ip) {
                        seen.push(ip);
                    }
                }
                if seen.is_empty() {
                    (1, String::new(), format!("dns: no addresses found for {host}\n"))
                } else {
                    (0, seen.join("\n") + "\n", String::new())
                }
            }
            Ok(Err(e)) => (1, String::new(), format!("dns: {host}: {e}\n")),
            Err(_) => (1, String::new(), format!("dns: {host}: lookup timed out\n")),
        };
        res
    }

    async fn builtin_tcp_probe(&self, rest: &[String]) -> (i32, String, String) {
        let positional: Vec<&str> = rest.iter().filter(|a| !a.starts_with('-')).map(String::as_str).collect();
        if positional.len() < 2 {
            return (2, String::new(), "usage: nc <host> <port>\n".into());
        }
        let host = positional[0];
        let port: u16 = match positional[1].parse() {
            Ok(p) => p,
            Err(_) => return (2, String::new(), format!("nc: invalid port '{}'\n", positional[1])),
        };
        let t0 = Instant::now();
        match tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect((host, port))).await {
            Ok(Ok(stream)) => {
                let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| format!("{host}:{port}"));
                let ms = t0.elapsed().as_millis();
                (0, format!("Connection to {host} ({peer}) port {port} [tcp] succeeded! ({ms} ms)\n"), String::new())
            }
            Ok(Err(e)) => (1, String::new(), format!("nc: connect to {host} port {port} failed: {e}\n")),
            Err(_) => (1, String::new(), format!("nc: connect to {host} port {port} timed out\n")),
        }
    }

    async fn builtin_curl(&self, rest: &[String]) -> (i32, String, String) {
        let mut method = "GET".to_string();
        let mut include_headers = false;
        let mut head_only = false;
        let mut headers: Vec<(String, String)> = Vec::new();
        let mut data: Option<String> = None;
        let mut out_file: Option<String> = None;
        let mut url: Option<String> = None;

        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "-i" => include_headers = true,
                "-I" => {
                    head_only = true;
                    include_headers = true;
                    method = "HEAD".into();
                }
                "-s" | "-S" | "-L" | "-sS" | "-fsSL" | "-sSL" => {}
                "-X" => {
                    i += 1;
                    if let Some(m) = rest.get(i) {
                        method = m.to_uppercase();
                    }
                }
                "-H" => {
                    i += 1;
                    if let Some(h) = rest.get(i) {
                        if let Some((k, v)) = h.split_once(':') {
                            headers.push((k.trim().to_string(), v.trim().to_string()));
                        }
                    }
                }
                "-d" | "--data" => {
                    i += 1;
                    if let Some(d) = rest.get(i) {
                        data = Some(d.clone());
                        if method == "GET" {
                            method = "POST".into();
                        }
                    }
                }
                "-o" => {
                    i += 1;
                    out_file = rest.get(i).cloned();
                }
                a if a.starts_with("http://") || a.starts_with("https://") => {
                    url = Some(a.to_string());
                }
                a if !a.starts_with('-') && url.is_none() => {
                    url = Some(format!("https://{a}"));
                }
                _ => {}
            }
            i += 1;
        }
        let Some(url) = url else {
            return (2, String::new(), "usage: curl [-i] [-I] [-X METHOD] [-H 'K: V'] [-d DATA] [-o FILE] <url>\n".into());
        };
        let client = match reqwest::Client::builder().timeout(Duration::from_secs(20)).build() {
            Ok(c) => c,
            Err(e) => return (1, String::new(), format!("curl: client init failed: {e}\n")),
        };
        let req_method = match reqwest::Method::from_bytes(method.as_bytes()) {
            Ok(m) => m,
            Err(_) => return (2, String::new(), format!("curl: invalid method '{method}'\n")),
        };
        let mut req = client.request(req_method, &url);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(body) = data {
            req = req.body(body);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return (1, String::new(), format!("curl: {e}\n")),
        };
        let mut out = String::new();
        if include_headers {
            out.push_str(&format!("{:?} {}\n", resp.version(), resp.status()));
            for (k, v) in resp.headers() {
                out.push_str(&format!("{k}: {}\n", v.to_str().unwrap_or("")));
            }
            out.push('\n');
        }
        if head_only {
            return (0, out, String::new());
        }
        match resp.bytes().await {
            Ok(bytes) => {
                if let Some(path) = out_file {
                    let (_, host) = virtual_to_host(&self.root, &self.cwd, &path);
                    if let Some(parent) = host.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::write(&host, &bytes) {
                        return (1, String::new(), format!("curl: write {path}: {e}\n"));
                    }
                    return (0, format!("Saved {} bytes to {path}\n", bytes.len()), String::new());
                }
                if bytes.len() > 256 * 1024 {
                    out.push_str(&String::from_utf8_lossy(&bytes[..256 * 1024]));
                    out.push_str(&format!("\n... [truncated, total {} bytes; use -o <file> to save]\n", bytes.len()));
                } else {
                    out.push_str(&String::from_utf8_lossy(&bytes));
                }
                (0, out, String::new())
            }
            Err(e) => (1, out, format!("curl: read body failed: {e}\n")),
        }
    }

    fn builtin_ssh_keygen(&mut self, rest: &[String]) -> (i32, String, String) {
        let mut out_path = "/.ssh/id_ed25519".to_string();
        let mut remove_host: Option<String> = None;
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == "-f" {
                i += 1;
                if let Some(p) = rest.get(i) {
                    out_path = p.clone();
                }
            } else if rest[i] == "-R" {
                i += 1;
                if let Some(h) = rest.get(i) {
                    remove_host = Some(h.clone());
                } else {
                    return (2, String::new(), "usage: ssh-keygen -R <host[:port]>\n".into());
                }
            }
            i += 1;
        }
        if let Some(host_spec) = remove_host {
            let mut map = load_known_hosts(&self.root);
            let removed = remove_known_host(&mut map, &host_spec);
            self.known_hosts = map;
            if removed {
                if let Err(e) = save_known_hosts(&self.root, &self.known_hosts) {
                    return (1, String::new(), format!("ssh-keygen: failed to update known_hosts: {e}\n"));
                }
                return (0, format!("Removed '{host_spec}' from /.ssh/known_hosts.\n"), String::new());
            }
            return (0, format!("Host '{host_spec}' not found in /.ssh/known_hosts.\n"), String::new());
        }
        let (vpath, host) = virtual_to_host(&self.root, &self.cwd, &out_path);
        if host.exists() {
            return (1, String::new(), format!("ssh-keygen: {vpath} already exists (remove it first or pass -f <path>)\n"));
        }
        if let Some(parent) = host.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut seed = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut OsRng, &mut seed);
        let priv_key = russh::keys::ssh_key::private::Ed25519PrivateKey::from_bytes(&seed);
        let keypair = russh::keys::ssh_key::private::Ed25519Keypair {
            public: russh::keys::ssh_key::public::Ed25519PublicKey::from(&priv_key),
            private: priv_key,
        };
        let key = match russh::keys::PrivateKey::new(
            russh::keys::ssh_key::private::KeypairData::Ed25519(keypair),
            "",
        ) {
            Ok(k) => k,
            Err(e) => return (1, String::new(), format!("ssh-keygen: {e}\n")),
        };
        let openssh = match key.to_openssh(russh::keys::ssh_key::LineEnding::LF) {
            Ok(s) => s,
            Err(e) => return (1, String::new(), format!("ssh-keygen: encode failed: {e}\n")),
        };
        if let Err(e) = std::fs::write(&host, openssh.as_bytes()) {
            return (1, String::new(), format!("ssh-keygen: write failed: {e}\n"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o600));
        }
        let pub_line = match key.public_key().to_openssh() {
            Ok(s) => format!("{s} omt-ephemeral\n"),
            Err(e) => return (1, String::new(), format!("ssh-keygen: pubkey encode failed: {e}\n")),
        };
        let pub_host = PathBuf::from(format!("{}.pub", host.display()));
        let _ = std::fs::write(&pub_host, pub_line.as_bytes());
        let fp = ssh_fingerprint_sha256(key.public_key());
        let out = format!(
            "Generated temporary Ed25519 key in {vpath}\nFingerprint: {fp}\nPublic key ({vpath}.pub):\n{pub_line}"
        );
        (0, out, String::new())
    }

    // -----------------------------------------------------------------------
    // Interactive & Exec SSH client via russh 0.64.1
    // -----------------------------------------------------------------------

    async fn cmd_ssh(&mut self, args: &[String]) -> i32 {
        let default_user = self.env.get("USER").map(String::as_str).unwrap_or("root");
        let parsed = match parse_ssh_args(args, default_user) {
            Ok(p) => p,
            Err(e) => {
                self.emit_line(&e);
                return 2;
            }
        };

        let endpoint_key = format!("{}:{}", parsed.host, parsed.port);
        let display_target = if parsed.port == 22 {
            format!("{}@{}", parsed.user, parsed.host)
        } else {
            format!("{}@{}:{}", parsed.user, parsed.host, parsed.port)
        };
        let proxy_url = parsed
            .proxy_url
            .clone()
            .or_else(|| self.env.get("ALL_PROXY").cloned())
            .or_else(|| self.env.get("HTTPS_PROXY").cloned())
            .or_else(|| self.env.get("https_proxy").cloned());

        self.emit_line(&format!(
            "\x1b[33m[temp-ssh]\x1b[0m Connecting to {display_target} (ephemeral — ends when app closes)..."
        ));

        let stream = match proxy_url.as_deref() {
            None => {
                match tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    tokio::net::TcpStream::connect((parsed.host.as_str(), parsed.port)),
                )
                .await
                {
                    Ok(Ok(s)) => Box::pin(s) as PinAsyncStream,
                    Ok(Err(e)) => {
                        self.emit_line(&format!("\x1b[31mssh: connect to {endpoint_key}: {e}\x1b[0m"));
                        return 255;
                    }
                    Err(_) => {
                        self.emit_line(&format!("\x1b[31mssh: connect to {endpoint_key} timed out\x1b[0m"));
                        return 255;
                    }
                }
            }
            Some(raw_proxy) => {
                let Some(proxy) = omt_common::proxy_tunnels::ProxyUrl::parse(raw_proxy) else {
                    self.emit_line("\x1b[31mssh: invalid proxy URL\x1b[0m");
                    return 255;
                };
                match omt_common::proxy_tunnels::tunnel_stream(
                    &proxy,
                    &parsed.host,
                    parsed.port,
                    CONNECT_TIMEOUT,
                )
                .await
                {
                    Ok(s) => Box::pin(s) as PinAsyncStream,
                    Err(e) => {
                        self.emit_line(&format!("\x1b[31mssh: proxy connect failed: {e}\x1b[0m"));
                        return 255;
                    }
                }
            }
        };

        // Host-key TOFU gate: handshake pauses on an interactive yes/no channel
        // while we prompt the user in the terminal. Reload from disk first so
        // manual edits or `ssh-keygen -R` take effect immediately.
        let (hk_req_tx, mut hk_req_rx) =
            mpsc::unbounded_channel::<(String, String, tokio::sync::oneshot::Sender<bool>)>();
        self.known_hosts = load_known_hosts(&self.root);
        let known_fp = self.known_hosts.get(&endpoint_key).cloned();

        let handler = SshClientHandler {
            known_fp: known_fp.clone(),
            hk_req_tx,
            seen_fp: Arc::new(Mutex::new(None)),
        };
        let seen_fp_ref = handler.seen_fp.clone();

        let config = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(20)),
            keepalive_max: 3,
            ..Default::default()
        });

        let mut connect_fut = Box::pin(russh::client::connect_stream(config, stream, handler));
        let mut handle: Handle<SshClientHandler> = loop {
            tokio::select! {
                res = &mut connect_fut => {
                    match res {
                        Ok(h) => break h,
                        Err(e) => {
                            self.emit_line(&format!("\x1b[31mssh: handshake failed: {e}\x1b[0m"));
                            return 255;
                        }
                    }
                }
                req = hk_req_rx.recv() => {
                    if let Some((alg, fp, reply)) = req {
                        if let Some(ref expected) = known_fp {
                            if expected == &fp {
                                let _ = reply.send(true);
                            } else {
                                self.emit_line(&format!(
                                    "\x1b[1;31mWARNING: HOST KEY MISMATCH FOR {endpoint_key}!\x1b[0m\r\nExpected: {expected}\r\nReceived: {fp} ({alg})\r\nIf the server key intentionally changed, run: ssh-keygen -R {endpoint_key}\r\nConnection aborted."
                                ));
                                let _ = reply.send(false);
                            }
                        } else {
                            self.emit_line(&format!(
                                "The authenticity of host '{endpoint_key}' can't be established.\r\n\
                                 {alg} key fingerprint is \x1b[1m{fp}\x1b[0m."
                            ));
                            self.emit_str("Are you sure you want to continue connecting (yes/no)? ");
                            let accepted = match self.read_line(false, false).await {
                                LineReadOutcome::Line(ans) => {
                                    let a = ans.trim().to_ascii_lowercase();
                                    a == "yes" || a == "y"
                                }
                                _ => false,
                            };
                            let _ = reply.send(accepted);
                        }
                    }
                }
            }
        };

        if let Some(fp) = seen_fp_ref.lock().ok().and_then(|g| g.clone()) {
            let is_new = self.known_hosts.get(&endpoint_key).map(String::as_str) != Some(fp.as_str());
            if is_new {
                self.known_hosts.insert(endpoint_key.clone(), fp);
                match save_known_hosts(&self.root, &self.known_hosts) {
                    Ok(()) => {
                        self.emit_line(&format!(
                            "Warning: Permanently added '{endpoint_key}' to the list of known hosts."
                        ));
                    }
                    Err(e) => {
                        self.emit_line(&format!(
                            "\x1b[33mssh: could not persist known_hosts: {e}\x1b[0m"
                        ));
                    }
                }
            }
        }

        // Authenticate: private key (explicit -i or sandbox /.ssh/id_ed25519) -> password / keyboard-interactive.
        let authed = self.authenticate_ssh(&mut handle, &parsed).await;
        if !authed {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "auth failed", "en")
                .await;
            return 255;
        }

        let mut channel = match handle.channel_open_session().await {
            Ok(ch) => ch,
            Err(e) => {
                self.emit_line(&format!("\x1b[31mssh: failed to open session channel: {e}\x1b[0m"));
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "channel error", "en").await;
                return 255;
            }
        };

        let want_pty = parsed.force_pty || (parsed.remote_cmd.is_none() && !parsed.no_pty);
        if want_pty {
            if let Err(e) = channel
                .request_pty(true, "xterm-256color", self.cols as u32, self.rows as u32, 0, 0, &[])
                .await
            {
                self.emit_line(&format!("\x1b[31mssh: PTY request failed: {e}\x1b[0m"));
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "pty error", "en").await;
                return 255;
            }
        }

        let start_res = if let Some(ref remote_cmd) = parsed.remote_cmd {
            channel.exec(true, remote_cmd.as_bytes()).await
        } else {
            channel.request_shell(true).await
        };
        if let Err(e) = start_res {
            self.emit_line(&format!("\x1b[31mssh: failed to start remote session: {e}\x1b[0m"));
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "start error", "en").await;
            return 255;
        }

        self.emit_mode("ssh", Some(display_target.clone()));

        let mut exit_code: i32 = 0;
        loop {
            tokio::select! {
                msg = channel.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { data }) => {
                            self.emit_bytes(data.as_ref());
                        }
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            self.emit_bytes(data.as_ref());
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            exit_code = exit_status as i32;
                        }
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                        _ => {}
                    }
                }
                ev = self.rx.recv() => {
                    match ev {
                        Some(ShellInput::Data(bytes)) => {
                            if channel.data(&bytes[..]).await.is_err() {
                                break;
                            }
                        }
                        Some(ShellInput::Resize { cols, rows }) => {
                            self.cols = cols;
                            self.rows = rows;
                            if want_pty {
                                let _ = channel.window_change(cols as u32, rows as u32, 0, 0).await;
                            }
                        }
                        Some(ShellInput::Close) | None => {
                            self.closed = true;
                            let _ = channel.eof().await;
                            let _ = channel.close().await;
                            break;
                        }
                    }
                }
            }
        }

        let _ = handle
            .disconnect(russh::Disconnect::ByApplication, "bye", "en")
            .await;
        self.emit_mode("local", None);
        if !self.closed {
            self.emit_line(&format!(
                "\r\n\x1b[33m[temp-ssh]\x1b[0m Connection to {} closed (exit {exit_code}).",
                parsed.host
            ));
        }
        exit_code
    }

    async fn authenticate_ssh(
        &mut self,
        handle: &mut Handle<SshClientHandler>,
        parsed: &SshArgs,
    ) -> bool {
        // 1. Try explicit `-i` key or sandbox default key first.
        let candidate_keys: Vec<String> = if let Some(ref explicit) = parsed.identity_file {
            vec![explicit.clone()]
        } else {
            let (_, default_host) = virtual_to_host(&self.root, &self.cwd, "/.ssh/id_ed25519");
            if default_host.is_file() {
                vec!["/.ssh/id_ed25519".into()]
            } else {
                Vec::new()
            }
        };

        for key_path in candidate_keys {
            let pem = match self.read_sandbox_file(&key_path) {
                Ok(b) => Zeroizing::new(String::from_utf8_lossy(&b).into_owned()),
                Err(e) => {
                    if parsed.identity_file.is_some() {
                        self.emit_line(&format!("\x1b[31mssh: cannot read key {key_path}: {e}\x1b[0m"));
                    }
                    continue;
                }
            };
            let decoded = match russh::keys::decode_secret_key(&pem, None) {
                Ok(k) => Some(k),
                Err(_) => {
                    self.emit_str(&format!("Enter passphrase for key '{key_path}': "));
                    match self.read_line(true, false).await {
                        LineReadOutcome::Line(pass) => {
                            let pass = Zeroizing::new(pass);
                            match russh::keys::decode_secret_key(&pem, Some(pass.as_str())) {
                                Ok(k) => Some(k),
                                Err(e) => {
                                    self.emit_line(&format!("\x1b[31mssh: key decode failed: {e}\x1b[0m"));
                                    None
                                }
                            }
                        }
                        _ => return false,
                    }
                }
            };
            if let Some(key) = decoded {
                let hash_alg = if key.algorithm().is_rsa() {
                    Some(russh::keys::HashAlg::Sha256)
                } else {
                    None
                };
                let with_hash = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
                match handle.authenticate_publickey(&parsed.user, with_hash).await {
                    Ok(client::AuthResult::Success) => return true,
                    Ok(client::AuthResult::Failure { .. }) => {
                        if parsed.identity_file.is_some() {
                            self.emit_line("Public key authentication failed; trying password...");
                        }
                    }
                    Err(e) => {
                        self.emit_line(&format!("\x1b[31mssh: publickey auth error: {e}\x1b[0m"));
                        return false;
                    }
                }
            }
        }

        // 2. Probe offered auth methods.
        let mut try_ki = false;
        if let Ok(res) = handle.authenticate_none(&parsed.user).await {
            match res {
                client::AuthResult::Success => return true,
                client::AuthResult::Failure { remaining_methods, .. } => {
                    try_ki = remaining_methods.contains(&russh::MethodKind::KeyboardInteractive)
                        && !remaining_methods.contains(&russh::MethodKind::Password);
                }
            }
        }

        // 3. Keyboard-interactive (if server requires it) or Password prompt (up to 3 tries).
        if try_ki {
            match handle.authenticate_keyboard_interactive_start(&parsed.user, None).await {
                Ok(mut resp) => loop {
                    match resp {
                        client::KeyboardInteractiveAuthResponse::Success => return true,
                        client::KeyboardInteractiveAuthResponse::Failure { .. } => {
                            self.emit_line("\x1b[31mPermission denied (keyboard-interactive).\x1b[0m");
                            return false;
                        }
                        client::KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                            if !name.is_empty() {
                                self.emit_line(&name);
                            }
                            if !instructions.is_empty() {
                                self.emit_line(&instructions);
                            }
                            let mut answers = Vec::with_capacity(prompts.len());
                            for p in prompts {
                                self.emit_str(&p.prompt);
                                match self.read_line(!p.echo, false).await {
                                    LineReadOutcome::Line(ans) => answers.push(ans),
                                    _ => return false,
                                }
                            }
                            match handle.authenticate_keyboard_interactive_respond(answers).await {
                                Ok(next) => resp = next,
                                Err(e) => {
                                    self.emit_line(&format!("\x1b[31mssh: auth error: {e}\x1b[0m"));
                                    return false;
                                }
                            }
                        }
                    }
                },
                Err(e) => {
                    self.emit_line(&format!("\x1b[31mssh: keyboard-interactive failed: {e}\x1b[0m"));
                    return false;
                }
            }
        }

        for attempt in 0..3 {
            self.emit_str(&format!("{}@{}'s password: ", parsed.user, parsed.host));
            let password = match self.read_line(true, false).await {
                LineReadOutcome::Line(p) => Zeroizing::new(p),
                _ => return false,
            };
            match handle.authenticate_password(&parsed.user, password.as_str()).await {
                Ok(client::AuthResult::Success) => return true,
                Ok(client::AuthResult::Failure { .. }) => {
                    if attempt < 2 {
                        self.emit_line("Permission denied, please try again.");
                    } else {
                        self.emit_line("\x1b[31mPermission denied (password).\x1b[0m");
                    }
                }
                Err(e) => {
                    self.emit_line(&format!("\x1b[31mssh: auth error: {e}\x1b[0m"));
                    return false;
                }
            }
        }
        false
    }
}

trait AsyncReadWriteUnpin: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> AsyncReadWriteUnpin for T {}
type PinAsyncStream = std::pin::Pin<Box<dyn AsyncReadWriteUnpin>>;

struct SshClientHandler {
    known_fp: Option<String>,
    hk_req_tx: mpsc::UnboundedSender<(String, String, tokio::sync::oneshot::Sender<bool>)>,
    seen_fp: Arc<Mutex<Option<String>>>,
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = match server_public_key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key,
            russh::keys::PublicKeyOrCertificate::Certificate(_) => return Ok(false),
        };
        let fp = ssh_fingerprint_sha256(key);
        let alg = key.algorithm().as_str().to_string();
        if let Ok(mut slot) = self.seen_fp.lock() {
            *slot = Some(fp.clone());
        }
        if let Some(ref known) = self.known_fp {
            if known == &fp {
                return Ok(true);
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self.hk_req_tx.send((alg, fp, tx)).is_err() {
            return Ok(false);
        }
        Ok(rx.await.unwrap_or(false))
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

const HELP_TEXT: &str = "\
Built-in temporary local shell commands (sandboxed, exits when app closes):
  ssh [-p port] [-l user] [-i key] [user@]host [cmd]   Temporary interactive SSH client
  ssh-keygen [-f path] | -R <host[:port]>              Generate key or remove known host
  curl [-i] [-I] [-X M] [-H K:V] [-d DATA] [-o FILE] <url>   HTTP(S) request
  nc / tcp <host> <port>                               TCP port reachability probe
  dns <hostname>                                       Resolve DNS addresses
  ls [-l] [-a] [path]                                  List sandbox files
  cd [path] · pwd · cat · head · tail · grep · wc      Inspect sandbox files
  touch · mkdir [-p] · cp · mv · rm [-r] [-f]          Manage sandbox files
  echo · env · export K=V · unset K · base64 · sha256sum
  whoami · uname [-a] · date · history · clear · exit
";

fn known_hosts_path(root: &Path) -> PathBuf {
    root.join(".ssh").join("known_hosts")
}

fn load_known_hosts(root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(known_hosts_path(root)) else {
        return map;
    };
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(endpoint), Some(fp)) = (parts.next(), parts.next()) else {
            continue;
        };
        if fp.starts_with("SHA256:") && !endpoint.is_empty() {
            map.insert(endpoint.to_string(), fp.to_string());
        }
    }
    map
}

fn save_known_hosts(root: &Path, map: &HashMap<String, String>) -> std::io::Result<()> {
    let path = known_hosts_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut entries: Vec<(&String, &String)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = String::from("# Oh My Term temporary shell known_hosts (host:port SHA256-fingerprint)\n");
    for (endpoint, fp) in entries {
        out.push_str(endpoint);
        out.push(' ');
        out.push_str(fp);
        out.push('\n');
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, out.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn remove_known_host(map: &mut HashMap<String, String>, spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    if map.remove(trimmed).is_some() {
        return true;
    }
    if !trimmed.contains(':') {
        let with_default_port = format!("{trimmed}:22");
        if map.remove(&with_default_port).is_some() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hosts_persists_and_removes_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut hosts = HashMap::new();
        hosts.insert("example.com:22".to_string(), "SHA256:abc123".to_string());
        hosts.insert("10.0.0.2:2222".to_string(), "SHA256:def456".to_string());
        save_known_hosts(dir.path(), &hosts).expect("save");

        let mut loaded = load_known_hosts(dir.path());
        assert_eq!(loaded.get("example.com:22").map(String::as_str), Some("SHA256:abc123"));
        assert_eq!(loaded.get("10.0.0.2:2222").map(String::as_str), Some("SHA256:def456"));

        // Bare hostname removes default port 22 entry.
        assert!(remove_known_host(&mut loaded, "example.com"));
        assert!(!loaded.contains_key("example.com:22"));
        assert!(remove_known_host(&mut loaded, "10.0.0.2:2222"));
        assert!(loaded.is_empty());

        save_known_hosts(dir.path(), &loaded).expect("save empty");
        assert!(load_known_hosts(dir.path()).is_empty());
    }

    #[test]
    fn virtual_path_clamps_parent_traversal_at_sandbox_root() {
        assert_eq!(normalize_virtual_path("/", "../../etc/passwd"), "/etc/passwd");
        assert_eq!(normalize_virtual_path("/a/b", "../c/./d"), "/a/c/d");
        assert_eq!(normalize_virtual_path("/a/b", "../../../../.."), "/");
        assert_eq!(normalize_virtual_path("/a", "~/sub"), "/sub");
    }

    #[test]
    fn parse_line_handles_quotes_vars_pipes_redirection_and_chains() {
        let mut env = HashMap::new();
        env.insert("HOST".into(), "demo.example".into());
        let pipes = parse_line("echo \"hi $HOST\" 'raw $HOST' | grep hi > out.txt && cat out.txt", &env)
            .expect("valid line");
        assert_eq!(pipes.len(), 2);
        assert_eq!(pipes[0].next_op, Some(ChainOp::And));
        assert_eq!(pipes[0].stages.len(), 2);
        assert_eq!(pipes[0].stages[0].args, vec!["echo", "hi demo.example", "raw $HOST"]);
        assert_eq!(pipes[0].stages[1].args, vec!["grep", "hi"]);
        assert_eq!(pipes[0].stages[1].redirect_out, Some(("out.txt".into(), false)));
        assert_eq!(pipes[1].stages[0].args, vec!["cat", "out.txt"]);
    }

    #[test]
    fn parse_ssh_args_supports_flags_user_host_port_and_remote_cmd() {
        let args: Vec<String> = ["-p", "2222", "-i", "/.ssh/k", "alice@192.0.2.10", "uname", "-a"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_ssh_args(&args, "mobile").expect("valid ssh args");
        assert_eq!(parsed.user, "alice");
        assert_eq!(parsed.host, "192.0.2.10");
        assert_eq!(parsed.port, 2222);
        assert_eq!(parsed.identity_file.as_deref(), Some("/.ssh/k"));
        assert_eq!(parsed.remote_cmd.as_deref(), Some("uname -a"));
    }

    #[test]
    fn parse_ssh_args_supports_host_colon_port_shorthand() {
        let args = vec!["bob@host.example:2200".to_string()];
        let parsed = parse_ssh_args(&args, "mobile").expect("valid shorthand");
        assert_eq!(parsed.user, "bob");
        assert_eq!(parsed.host, "host.example");
        assert_eq!(parsed.port, 2200);
        assert!(parsed.remote_cmd.is_none());
    }
}
