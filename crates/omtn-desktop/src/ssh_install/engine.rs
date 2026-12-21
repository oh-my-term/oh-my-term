//! Install engine for the SSH install channel (gitea oh-my-term#5).
//!
//! Pure orchestration — no tauri, no windows. Every user-facing decision
//! (host-key TOFU, install authorization, credential collection) and every
//! progress event is a callback, so:
//! - the desktop command layer wires them to the native confirm window /
//!   native credential window / Tauri Channel;
//! - tests and the lab E2E rig wire canned answers and drive a REAL
//!   install against a REAL target over SSH.
//!
//! Ordering guarantees (issue #5):
//! - host key gating happens DURING the handshake; the target's
//!   credentials are not even collected until its host key was accepted;
//! - probe and run each open a fresh connection and re-verify the same
//!   pinned fingerprint during the handshake (the "re-check the same pin"
//!   arm of the probe/run binding requirement);
//! - a pinned-key mismatch is a hard stop — no confirmation can re-accept
//!   it; removing a pin is a separate, confirmed operation.
//!
//! Stage recovery (issue #5): a target that already holds
//! `~/.omt/client.conf` is in resume mode — register (and the setup-token
//! exchange) is skipped because a re-register would mint a NEW device
//! identity and orphan the old one; init / autostart / authorized-key
//! still run.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::client::{
    self, Endpoint, HopCredentials, HostKeyDecision, SshConnection, SshError, Topology,
};
use super::known_hosts::{HostKeyVerdict, KnownHost, KnownHostsStore, FP_V1};
use super::script::{self, extract_device_fingerprint, parse_stage_line, PlanValues, StageResult};

/// Hard caps: collected remote output per channel, and the package size
/// sanity window (a real omtc .gz is a few MB).
const OUTPUT_BYTE_BUDGET: usize = 256 * 1024;
const PACKAGE_MAX_BYTES: u64 = 64 * 1024 * 1024;
const PACKAGE_MIN_BYTES: u64 = 1024 * 1024;
const STAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Target platform selection is explicit (issue #5: never guessed from the
/// omtn host platform); preflight cross-checks the remote `uname` against
/// it and aborts the push on mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    LinuxAmd64,
    LinuxArm64,
    WindowsAmd64,
    WindowsArm64,
    MacosArm64,
}

impl TargetPlatform {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "linux/amd64" => Some(Self::LinuxAmd64),
            "linux/arm64" => Some(Self::LinuxArm64),
            "windows/amd64" => Some(Self::WindowsAmd64),
            "windows/arm64" => Some(Self::WindowsArm64),
            "macos/arm64" => Some(Self::MacosArm64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LinuxAmd64 => "linux/amd64",
            Self::LinuxArm64 => "linux/arm64",
            Self::WindowsAmd64 => "windows/amd64",
            Self::WindowsArm64 => "windows/arm64",
            Self::MacosArm64 => "macos/arm64",
        }
    }

    fn is_windows(&self) -> bool {
        matches!(self, Self::WindowsAmd64 | Self::WindowsArm64)
    }

    /// Map probed OS/arch identifiers to a package platform. `os` is the
    /// POSIX `uname -s` value ("Linux"/"Darwin") or the literal "Windows"
    /// from the PowerShell probe; `arch` is `uname -m` or the .NET
    /// OSArchitecture spelling ("X64"/"Arm64"). Unknown → None (the caller
    /// reports the pair verbatim — never guess amd64).
    pub fn from_probe(os: &str, arch: &str) -> Option<Self> {
        let os_norm = os.trim();
        let arch_norm = arch.trim();
        match (os_norm.to_ascii_lowercase().as_str(), arch_norm.to_ascii_lowercase().as_str()) {
            ("linux", "x86_64" | "amd64") => Some(Self::LinuxAmd64),
            ("linux", "aarch64" | "arm64") => Some(Self::LinuxArm64),
            ("darwin", "arm64") => Some(Self::MacosArm64),
            ("windows", "x64" | "amd64") => Some(Self::WindowsAmd64),
            ("windows", "arm64" | "aarch64") => Some(Self::WindowsArm64),
            _ => None,
        }
    }
}

/// Connection-only parameters shared by probe and install. Probe uses this
/// alone; `InstallSpec` embeds the same fields via [`InstallSpec::probe_spec`].
/// The wizard v2 UI sends no platform here — detection fills it in. The
/// `expected_platform` slot only exists so a legacy omta (which still sends
/// its user-picked platform on probe) keeps its early mismatch error.
#[derive(Debug, Clone)]
pub struct ProbeSpec {
    pub target: Endpoint,
    pub username: String,
    /// Jump username — required (and explicitly separate) when a jump is
    /// configured: passwords are never reused across hops.
    pub jump_username: Option<String>,
    pub topology: Topology,
    /// Legacy omta compat: when Some, the probe cross-checks the detected
    /// platform against it (the v1 "wrong selection" error, surfaced before
    /// the legacy UI enables its install button).
    pub expected_platform: Option<TargetPlatform>,
}

/// Where the verified omtc package comes from. The desktop command layer
/// only ever constructs `VerifiedStaging` (an installer download it
/// resolved itself — pages cannot pass arbitrary local paths); `LocalFile`
/// exists for the engine test rig.
#[derive(Debug, Clone)]
pub enum PackageSource {
    VerifiedStaging {
        path: PathBuf,
        sha256: String,
        pkg_name: String,
        version: String,
    },
    LocalFile {
        path: PathBuf,
        sha256: String,
        pkg_name: String,
        version: String,
    },
}

impl PackageSource {
    fn parts(&self) -> (&PathBuf, &String, &String, &String) {
        match self {
            PackageSource::VerifiedStaging {
                path,
                sha256,
                pkg_name,
                version,
            }
            | PackageSource::LocalFile {
                path,
                sha256,
                pkg_name,
                version,
            } => (path, sha256, pkg_name, version),
        }
    }
}

/// Everything the engine needs for one install run.
#[derive(Debug, Clone)]
pub struct InstallSpec {
    pub target: Endpoint,
    pub username: String,
    /// Jump username — required (and explicitly separate) when a jump is
    /// configured: passwords are never reused across hops.
    pub jump_username: Option<String>,
    pub topology: Topology,
    pub platform: TargetPlatform,
    /// macOS autostart mode: `--user` or `--system` (ignored elsewhere).
    pub macos_autostart: Option<String>,
    pub device_name: String,
    /// omts base URL the exchanged reg token registers against.
    pub server_url: String,
    /// One-time setup token created by the page (JWT-authed POST). The
    /// engine exchanges it for a reg token itself — the reg token never
    /// returns to the page.
    pub setup_token: String,
    /// Self-signed test servers: skip TLS verification for the exchange
    /// call only (mirrors OMT_INSECURE=1 in install-v3.sh).
    pub insecure_server_tls: bool,
    /// issue #16 (codex round 2): the server address is plain `http://` —
    /// only a debug build accepts one, loopback only; the setup token then
    /// travels unencrypted and the confirm says so.
    pub plain_http_server: bool,
    /// The browser/omtn identity public key line to authorize on the box.
    pub authorized_pubkey: String,
    /// Release trust the target pins after register: the pubkey that
    /// verified the package (the shell's effective release pin) and the
    /// dist base URL it came from.
    pub release_pubkey_b64: String,
    pub release_host: Option<String>,
    pub package: PackageSource,
}

impl InstallSpec {
    /// The connection-only view shared with probe (see [`ProbeSpec`]).
    pub fn probe_spec(&self) -> ProbeSpec {
        ProbeSpec {
            target: self.target.clone(),
            username: self.username.clone(),
            jump_username: self.jump_username.clone(),
            topology: self.topology.clone(),
            expected_platform: Some(self.platform),
        }
    }
}

/// What one install authorization confirm shows (issue #5: the FULL
/// context — target, fingerprint, user, server, key, package).
#[derive(Debug, Clone)]
pub struct InstallContext {
    pub target: Endpoint,
    pub username: String,
    pub jump: Option<Endpoint>,
    pub target_fingerprint_b64: String,
    pub server_url: String,
    pub authorized_pubkey: String,
    pub pkg_name: String,
    pub pkg_sha256: String,
    pub resume: bool,
    /// issue #16 W5-01: the confirm must show that the registration step
    /// will skip server certificate verification — it is part of what the
    /// user authorizes, exactly like the target and the key.
    pub insecure_server_tls: bool,
    /// issue #16 (codex round 2): plain `http://` server — the confirm
    /// warns about unencrypted transport separately from TLS verification
    /// being off.
    pub plain_http_server: bool,
}

/// One credential request: which hop, which username (usernames are
/// non-secret spec data; only the password/key/passphrase is a secret).
#[derive(Debug, Clone)]
pub struct CredentialRequest {
    pub hop: Endpoint,
    pub username: String,
    pub is_jump: bool,
}

/// Callback surface. Every hook may block on a user decision.
pub trait Hooks: Send + Sync {
    /// TOFU: show the fingerprint, await the user's call. `Ok(())` pins
    /// and continues; `Err(reason)` aborts the handshake.
    fn confirm_hostkey_trust(
        &self,
        endpoint: &Endpoint,
        fingerprint_b64: &str,
        key_type: &str,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;

    /// Final gate before anything is pushed or executed.
    fn authorize_install(
        &self,
        ctx: &InstallContext,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;

    /// Collect the secret part of one hop's credentials. Called for the
    /// jump hop (if any) before connecting and for the target AFTER its
    /// host key was accepted.
    fn collect_credentials(
        &self,
        request: &CredentialRequest,
    ) -> impl std::future::Future<Output = Result<HopCredentials, String>> + Send;

    /// A submitted credential was accepted by the server. The desktop
    /// layer marks it reusable for the rest of this wizard session.
    fn credentials_accepted(&self, _request: &CredentialRequest) {}

    /// A submitted credential was rejected (wrong password / bad key).
    /// The desktop layer must drop any cached copy immediately; the engine
    /// will ask for fresh input on the same connection.
    fn credentials_rejected(&self, _request: &CredentialRequest) {}

    /// Does this hop already have server-ACCEPTED credentials cached (the
    /// v2 wizard session)? The default-key pass skips such hops: replaying
    /// the cached credential costs nothing, while key attempts would burn
    /// the server's per-connection auth budget the replay needs (gitea #9).
    fn cached_credentials(&self, _request: &CredentialRequest) -> bool {
        false
    }

    /// May this wizard silently try the HOST machine's default SSH key files
    /// (`~/.ssh/id_*`)? Issue #18: only the legacy default profile keeps the
    /// ssh-CLI behavior; a new profile must not authenticate another server
    /// with the user's global key just because it exists.
    fn allow_default_ssh_keys(&self) -> bool {
        true
    }

    fn emit(&self, event: EngineEvent);

    fn cancelled(&self) -> bool;
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Connecting {
        hop: String,
    },
    /// A default ~/.ssh key authenticated a hop without any window (gitea
    /// #9). `which` is "jump" or "target"; `source` the display path.
    AutoAuthenticated {
        which: &'static str,
        source: String,
    },
    Authenticated,
    Preflight(Box<PreflightReport>),
    Authorized,
    ReadingPackage {
        bytes: u64,
    },
    Pushing {
        bytes_total: u64,
    },
    Pushed,
    RemoteHashVerified,
    RegisterExchanged,
    ChannelOutput {
        channel: u8,
        line: String,
    },
    Stage {
        channel: u8,
        name: String,
        result: StageResult,
    },
    DeviceFingerprint(String),
    Done(Box<InstallOutcome>),
    Failed(String),
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PreflightReport {
    pub uname_os: Option<String>,
    pub uname_arch: Option<String>,
    /// Platform derived from the probe itself ("linux/amd64" spelling) —
    /// the v2 wizard downloads the package from THIS, not a user pick.
    pub detected_platform: Option<String>,
    pub platform_matches: bool,
    pub tools_missing: Vec<String>,
    pub home: Option<String>,
    pub disk_kb_free: Option<u64>,
    pub disk_ok: bool,
    pub sftp_available: bool,
    pub resume_mode: bool,
    pub keyboard_interactive_only: bool,
}

/// Raw OS/arch result of the detection phase (before platform mapping).
#[derive(Debug, Clone, Default)]
pub struct DetectedPlatform {
    pub uname_os: Option<String>,
    pub uname_arch: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct InstallOutcome {
    pub binary_installed: bool,
    pub registered: bool,
    pub register_skipped: bool,
    pub bootstrap_fingerprint: Option<String>,
    pub autostart: Option<StageResult>,
    pub authorized_key: bool,
    pub resume_mode: bool,
}

#[derive(Debug)]
pub enum EngineError {
    Ssh(SshError),
    Declined(String),
    Cancelled,
    Stage(String),
    Preflight(String),
    Exchange(String),
    Package(String),
    Io(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Ssh(e) => write!(f, "{e}"),
            EngineError::Declined(m) => write!(f, "{m}"),
            EngineError::Cancelled => write!(f, "cancelled"),
            EngineError::Stage(m) => write!(f, "remote install step failed: {m}"),
            EngineError::Preflight(m) => write!(f, "preflight failed: {m}"),
            EngineError::Exchange(m) => write!(f, "setup-token exchange failed: {m}"),
            EngineError::Package(m) => write!(f, "package error: {m}"),
            EngineError::Io(m) => write!(f, "i/o error: {m}"),
        }
    }
}

fn check_cancel<H: Hooks>(hooks: &H) -> Result<(), EngineError> {
    if hooks.cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}

/// Build the async host-key gate: pin check → TOFU hook (pins on approval)
/// → Accept/Reject. A mismatch NEVER goes through the hook.
fn build_gate<H: Hooks + 'static>(
    hooks: Arc<H>,
    hosts: Arc<Mutex<KnownHostsStore>>,
) -> client::HostKeyGate {
    client::make_gate(move |endpoint, fp, key_type| {
        let hooks = hooks.clone();
        let hosts = hosts.clone();
        async move {
            let verdict = hosts
                .lock()
                .unwrap()
                .check(&endpoint.host, endpoint.port, &fp);
            match verdict {
                HostKeyVerdict::Trusted => HostKeyDecision::Accept,
                HostKeyVerdict::Mismatch => HostKeyDecision::Reject(format!(
                    "host {}:{} presented a DIFFERENT key than the pinned one — possible \
                         interception. The install was aborted. Only remove the pin in the SSH \
                         hosts settings if you know exactly why the key changed.",
                    endpoint.host, endpoint.port
                )),
                HostKeyVerdict::Unpinned => {
                    match hooks.confirm_hostkey_trust(&endpoint, &fp, &key_type).await {
                        Ok(()) => {
                            let pinned = hosts.lock().unwrap().pin(KnownHost {
                                host: endpoint.host.clone(),
                                port: endpoint.port,
                                fingerprint_b64: fp,
                                key_type,
                                scheme: FP_V1.to_string(),
                                pinned_at_unix: now_unix(),
                                username_hint: None,
                            });
                            match pinned {
                                Ok(()) => HostKeyDecision::Accept,
                                Err(e) => HostKeyDecision::Reject(e),
                            }
                        }
                        Err(reason) => HostKeyDecision::Reject(reason),
                    }
                }
            }
        }
    })
}

/// Hostname of an https?:// URL (bare, no port/path) for the test-rig
/// internal-domain whitelist.
fn server_host(url: &str) -> Option<String> {
    let rest = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = rest
        .split(&['/', ':'][..])
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '[' || c == ']');
    if host.is_empty() || !host.contains('.') {
        None
    } else {
        Some(host.to_string())
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Connect (handshake + host-key gating + jump auth), then collect target
/// credentials and authenticate. Shared by probe and run — each caller
/// gets a fresh connection whose handshake re-verifies the same pin.
/// A rejected credential (wrong password / bad key) drops any cached copy
/// and asks again on the SAME connection — the user mistypes, the window
/// reopens; cancelling the window aborts.
async fn connect_authenticated<H: Hooks + 'static>(
    spec: &ProbeSpec,
    hooks: &Arc<H>,
    hosts: &Arc<Mutex<KnownHostsStore>>,
) -> Result<SshConnection, EngineError> {
    if let Some(jump) = spec.topology.jump.as_ref() {
        hooks.emit(EngineEvent::Connecting {
            hop: format!("{}:{}", jump.host, jump.port),
        });
    }
    hooks.emit(EngineEvent::Connecting {
        hop: format!("{}:{}", spec.target.host, spec.target.port),
    });

    // Jump credentials first (its hop authenticates during connect). A
    // rejected jump credential drops the cached copy and retries the WHOLE
    // connect (the pin from the first handshake suppresses repeat TOFU
    // prompts); cancelling the window aborts. Before ANY window opens, the
    // default ~/.ssh key files get one silent pass (gitea #9) — one full
    // connect per key, since the jump authenticates inside connect_session.
    let jump = spec.topology.jump.clone();
    let jump_username = match jump.as_ref() {
        Some(_) => Some(spec.jump_username.clone().ok_or_else(|| {
            EngineError::Preflight("jump host configured but no jump username supplied".into())
        })?),
        None => None,
    };
    let mut default_jump_tried = false;
    // The jump hop's credential request, built once for the default-key
    // pass, the window collection and the accept/reject callbacks.
    let jump_request = jump.as_ref().map(|jump_endpoint| CredentialRequest {
        hop: jump_endpoint.clone(),
        username: jump_username.clone().unwrap_or_default(),
        is_jump: true,
    });
    let mut conn = loop {
        // Default-key pass (gitea #9): one full connect per key, skipped
        // entirely when this hop already has server-accepted credentials
        // cached in the wizard session (they cost nothing to reuse; the
        // key attempts would only burn the server's auth budget).
        if let Some(request) = jump_request.as_ref() {
            if !default_jump_tried
                && hooks.allow_default_ssh_keys()
                && !hooks.cached_credentials(request)
            {
                default_jump_tried = true;
                let mut auto = None;
                for (display, pem) in client::default_key_files() {
                    check_cancel(hooks.as_ref())?;
                    let creds = client::HopCredentials {
                        username: request.username.clone(),
                        password: None,
                        private_key_pem: Some(zeroize::Zeroizing::new(pem)),
                        key_passphrase: None,
                    };
                    let gate = build_gate(hooks.clone(), hosts.clone());
                    match client::connect_session(&spec.target, &spec.topology, gate, Some(&creds))
                        .await
                    {
                        Ok(conn) => {
                            auto = Some((conn, display));
                            break;
                        }
                        // This key was not accepted (or would not decode) —
                        // try the next default; anything else is a real
                        // failure. NOTE: russh maps a transport drop during
                        // auth to AuthFailed too, so a dead network shows up
                        // here as one wasted reconnect before the NEXT key's
                        // connect fails outright — accepted, it converges.
                        Err(SshError::AuthFailed) | Err(SshError::KeyRejected(_)) => continue,
                        Err(e) => return Err(EngineError::Ssh(e)),
                    }
                }
                if let Some((conn, display)) = auto {
                    hooks.emit(EngineEvent::AutoAuthenticated {
                        which: "jump",
                        source: display,
                    });
                    break conn;
                }
                // All defaults rejected — the cancel flag must be honored
                // BEFORE the credential window parks for minutes (codex P1).
                check_cancel(hooks.as_ref())?;
            }
        }
        let jump_creds = match jump_request.as_ref() {
            Some(request) => {
                let creds = hooks
                    .collect_credentials(request)
                    .await
                    .map_err(EngineError::Declined)?;
                Some(HopCredentials {
                    username: request.username.clone(),
                    ..creds
                })
            }
            None => None,
        };
        let gate = build_gate(hooks.clone(), hosts.clone());
        match client::connect_session(&spec.target, &spec.topology, gate, jump_creds.as_ref()).await
        {
            Ok(conn) => {
                if let (Some(request), Some(_)) = (jump_request.as_ref(), jump_creds.as_ref()) {
                    hooks.credentials_accepted(request);
                }
                break conn;
            }
            // AuthFailed/KeyRejected from inside connect_session can only
            // be the jump hop (the target authenticates later, on the
            // handle) — re-collect and reconnect.
            Err(e @ SshError::AuthFailed) | Err(e @ SshError::KeyRejected(_)) if jump.is_some() => {
                if let Some(request) = jump_request.as_ref() {
                    hooks.credentials_rejected(request);
                }
                check_cancel(hooks.as_ref())?;
                let _ = e;
            }
            Err(e) => return Err(EngineError::Ssh(e)),
        }
    };

    // Target credentials: collected only now, after its host key decision.
    let request = CredentialRequest {
        hop: spec.target.clone(),
        username: spec.username.clone(),
        is_jump: false,
    };

    // Auth-method probe before asking the user for a password: a
    // keyboard-interactive-only server fails fast with a clear message
    // instead of a confusing password rejection. When the server offers
    // publickey AND this hop has no server-accepted credentials cached
    // yet, the default ~/.ssh keys get one silent pass first (gitea #9)
    // — no window when the user's own key already works, and no burned
    // auth budget when a cached password is about to be replayed (codex
    // P2: every key attempt consumes the same per-connection MaxAuthTries
    // the password will need).
    match conn.auth_methods(&spec.username).await {
        Ok(client::AuthMethods::KeyboardInteractiveOnly) => {
            return Err(EngineError::Ssh(SshError::KeyboardInteractiveUnsupported));
        }
        Ok(client::AuthMethods::List { publickey: true })
            if hooks.allow_default_ssh_keys() && !hooks.cached_credentials(&request) =>
        {
            check_cancel(hooks.as_ref())?;
            match conn.try_default_keys(&spec.username).await {
                Ok(Some(source)) => {
                    hooks.emit(EngineEvent::AutoAuthenticated {
                        which: "target",
                        source,
                    });
                    hooks.emit(EngineEvent::Authenticated);
                    return Ok(conn);
                }
                // None accepted — fall through to the credential window.
                Ok(None) => {}
                Err(e) => return Err(EngineError::Ssh(e)),
            }
            // The defaults burned auth attempts on THIS connection;
            // honor a cancellation that landed meanwhile before the
            // credential window parks for minutes (codex P1).
            check_cancel(hooks.as_ref())?;
        }
        Ok(_) => {}
        // "none" may fail for other reasons (server closes etc.) — let the
        // real authentication attempt produce the error.
        Err(_) => {}
    }
    loop {
        let creds = hooks
            .collect_credentials(&request)
            .await
            .map_err(EngineError::Declined)?;
        let creds = HopCredentials { username: spec.username.clone(), ..creds };
        match conn.authenticate(&creds).await {
            Ok(()) => {
                hooks.credentials_accepted(&request);
                hooks.emit(EngineEvent::Authenticated);
                return Ok(conn);
            }
            Err(e @ SshError::AuthFailed) | Err(e @ SshError::KeyRejected(_)) => {
                hooks.credentials_rejected(&request);
                // The server refused this attempt. The SSH session may
                // still accept further auth requests; sshd also enforces
                // its own MaxAuthTries — the loop exits via the user
                // cancelling the window or the connection dropping.
                check_cancel(hooks.as_ref())?;
                let _ = e;
            }
            Err(e) => return Err(EngineError::Ssh(e)),
        }
    }
}

/// The remote home directory is REMOTE OUTPUT interpolated into commands
/// (mkdir/hash) that run before the template plan is validated — so it
/// gets its own charset gate up front (codex review P2): a POSIX home
/// containing `$( … )` or a quote would execute inside the double-quoted
/// mkdir; a Windows profile with a quote would escape the PowerShell
/// string.
fn validate_remote_home(home: &str, windows: bool) -> Result<(), EngineError> {
    let bad = |why: &str| {
        Err(EngineError::Preflight(format!(
            "remote profile path rejected: {why}"
        )))
    };
    if home.is_empty() || home.len() > 512 {
        return bad("empty or implausibly long");
    }
    if windows {
        if home.contains(['\'', '"', '`', '$', ';']) {
            return bad("unexpected characters");
        }
        Ok(())
    } else {
        // Absolute or a bare ~ prefix; then no shell-active bytes.
        let starts_ok = home.starts_with('/') || home == "~" || home.starts_with("~/");
        if !starts_ok {
            return bad("not an absolute path");
        }
        if home
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '@')))
        {
            return bad("unexpected characters");
        }
        Ok(())
    }
}

/// POSIX detection one-liner. Marked fields (not "first two lines") plus a
/// zero exit code — `uname` missing on the default shell yields rc!=0 and
/// no OMT_* lines, which is exactly the "try PowerShell next" signal.
const POSIX_DETECT_CMD: &str =
    "echo \"OMT_OS=$(uname -s 2>/dev/null)\"; echo \"OMT_ARCH=$(uname -m 2>/dev/null)\"; \
     test -n \"$(uname -s 2>/dev/null)\"";

/// PowerShell detection script (sent via -EncodedCommand; see
/// [`powershell_encoded`]). `exit 3` when running on pwsh-on-Linux so a
/// PowerShell installed on a POSIX box can never masquerade as Windows;
/// RuntimeInformation gives the NATIVE arch (PROCESSOR_ARCHITECTURE lies
/// under WoW64), with the W6432/legacy env vars as the old-PS fallback.
const WINDOWS_DETECT_PS: &str = "\
if ($IsWindows -eq $false) { exit 3 }\n\
try { $a=[System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() } \
catch { $a=$env:PROCESSOR_ARCHITEW6432; if(-not $a){$a=$env:PROCESSOR_ARCHITECTURE} }\n\
Write-Output ('OMT_OS=Windows')\n\
Write-Output ('OMT_ARCH=' + $a)\n";

/// Base64(UTF-16LE) of a PowerShell script — the -EncodedCommand form
/// sidesteps the default-shell quoting lottery on Windows.
fn powershell_encoded(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// Parse `OMT_OS=` / `OMT_ARCH=` marked lines out of a detection output.
/// CRLF-safe; duplicate markers keep the first occurrence.
fn parse_omt_probe(stdout: &str) -> (Option<String>, Option<String>) {
    let mut os = None;
    let mut arch = None;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if os.is_none() {
            if let Some(v) = line.strip_prefix("OMT_OS=") {
                os = Some(v.trim().to_string());
            }
        }
        if arch.is_none() {
            if let Some(v) = line.strip_prefix("OMT_ARCH=") {
                arch = Some(v.trim().to_string());
            }
        }
    }
    (os, arch)
}

/// A hung remote command must not park the probe forever — each detection
/// exec gets its own deadline (the byte budget caps memory, not time).
const DETECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Stage 1: identify the remote OS/arch. Short POSIX probe first; when the
/// default shell cannot run it (Windows), one PowerShell round. A dropped
/// connection, a timeout or a cancel surfaces as an error — never as "try
/// the other probe".
async fn detect_platform(conn: &mut SshConnection) -> Result<DetectedPlatform, EngineError> {
    let out = tokio::time::timeout(
        DETECT_TIMEOUT,
        conn.exec(POSIX_DETECT_CMD, None, |_| {}, 16 * 1024),
    )
    .await
    .map_err(|_| EngineError::Preflight("OS detection timed out (POSIX probe)".into()))?
    .map_err(EngineError::Ssh)?;
    if out.exit_code.is_none() {
        return Err(EngineError::Preflight(
            "OS detection channel closed before the command finished".into(),
        ));
    }
    if out.exit_code == Some(0) {
        let (os, arch) = parse_omt_probe(&out.stdout);
        if let (Some(os), Some(arch)) = (os, arch) {
            if !os.is_empty() && !arch.is_empty() {
                return Ok(DetectedPlatform { uname_os: Some(os), uname_arch: Some(arch) });
            }
        }
    }
    // The default shell has no uname — Windows OpenSSH territory.
    let cmd = format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        powershell_encoded(WINDOWS_DETECT_PS)
    );
    let out = tokio::time::timeout(
        DETECT_TIMEOUT,
        conn.exec(&cmd, None, |_| {}, 16 * 1024),
    )
    .await
    .map_err(|_| {
        EngineError::Preflight("OS detection timed out (PowerShell probe)".into())
    })?
    .map_err(EngineError::Ssh)?;
    if out.exit_code == Some(0) {
        let (os, arch) = parse_omt_probe(&out.stdout);
        if let (Some(os), Some(arch)) = (os, arch) {
            if os.eq_ignore_ascii_case("windows") && !arch.is_empty() {
                return Ok(DetectedPlatform { uname_os: Some(os), uname_arch: Some(arch) });
            }
        }
    }
    Err(EngineError::Preflight(
        "cannot identify the target OS/architecture (neither the POSIX nor the PowerShell \
         probe returned a usable answer)"
            .into(),
    ))
}

/// Remote preflight for an ALREADY detected platform: tool availability,
/// home, disk, resume mode, and — on Windows — the SFTP subsystem.
/// `expected` is the platform the caller prepared for — Some for a run
/// (the probe result / legacy pick)
/// which is re-verified here, None for a fresh probe (detection only has
/// to map to a supported package). Aborts on hard mismatches.
async fn preflight_for_platform<H: Hooks>(
    conn: &mut SshConnection,
    detected: &DetectedPlatform,
    expected: Option<TargetPlatform>,
    hooks: &H,
) -> Result<PreflightReport, EngineError> {
    let os = detected.uname_os.clone().unwrap_or_default();
    let arch = detected.uname_arch.clone().unwrap_or_default();
    let mapped = TargetPlatform::from_probe(&os, &arch);

    let mut report = PreflightReport {
        uname_os: Some(os.clone()),
        uname_arch: Some(arch.clone()),
        detected_platform: mapped.map(|p| p.as_str().to_string()),
        platform_matches: match expected {
            Some(exp) => mapped == Some(exp),
            None => mapped.is_some(),
        },
        ..PreflightReport::default()
    };

    let windows = matches!(mapped, Some(p) if p.is_windows());
    if windows {
        // Arch came from detection; here we only need profile + resume.
        let cmd = "powershell -NoProfile -Command \"[Console]::Out.Write($env:USERPROFILE); \
                   [Console]::Out.Write(';'); \
                   if (Test-Path (Join-Path $env:USERPROFILE '.omt\\client.conf')) { [Console]::Out.Write('conf') }\"";
        let out = conn
            .exec(cmd, None, |_| {}, 16 * 1024)
            .await
            .map_err(EngineError::Ssh)?;
        let text = out.stdout.trim();
        let mut parts = text.split(';');
        report.home = parts.next().map(str::to_string);
        report.resume_mode = matches!(parts.next(), Some("conf"));
        // SFTP probe below works the same way on Windows OpenSSH.
    } else {
        let cmd = "command -v gunzip || echo MISSING-gunzip; \
                   command -v sha256sum || command -v shasum || echo MISSING-sha256; \
                   echo HOME=$HOME; test -f \"$HOME/.omt/client.conf\" && echo HAVE_CONF=1 || echo HAVE_CONF=0; \
                   df -Pk \"$HOME\" 2>/dev/null | tail -1";
        let out = conn
            .exec(cmd, None, |_| {}, 16 * 1024)
            .await
            .map_err(EngineError::Ssh)?;
        for line in out.stdout.lines() {
            if let Some(v) = line.strip_prefix("HOME=") {
                report.home = Some(v.to_string());
            } else if let Some(v) = line.strip_prefix("MISSING-") {
                report.tools_missing.push(v.to_string());
            } else if line == "HAVE_CONF=1" {
                report.resume_mode = true;
            } else if let Some(fields) = df_available_kb(line) {
                report.disk_kb_free = Some(fields);
            }
        }
    }

    // SFTP subsystem probe: only the Windows push path needs it. POSIX
    // targets receive the package over the exec channel (`cat > file`),
    // which also avoids dropbear's channel-switch race (see the push
    // below) and removes the sftp-server requirement on minimal hosts.
    if windows {
        report.sftp_available = sftp_open(conn).await.is_ok();
    }
    report.disk_ok = report
        .disk_kb_free
        .map(|kb| kb >= 64 * 1024)
        .unwrap_or(false);
    hooks.emit(EngineEvent::Preflight(Box::new(report.clone())));

    if !report.platform_matches {
        return Err(EngineError::Preflight(match expected {
            Some(exp) => format!(
                "target now reports {os} {arch} but the install was prepared for {} — \
                 re-probe and retry (the target may have changed)",
                exp.as_str()
            ),
            None => format!(
                "target reports {os} {arch} — the SSH installer has no package for that \
                 platform"
            ),
        }));
    }
    if windows && !report.sftp_available {
        return Err(EngineError::Preflight(
            "target SSH server has no SFTP subsystem — cannot push the package".into(),
        ));
    }
    if !report.tools_missing.is_empty() {
        return Err(EngineError::Preflight(format!(
            "target is missing required tools: {}",
            report.tools_missing.join(", ")
        )));
    }
    if !report.disk_ok && report.disk_kb_free.is_some() {
        return Err(EngineError::Preflight(
            "target home filesystem has less than 64 MiB free".into(),
        ));
    }
    Ok(report)
}

/// Run-side preflight: detect fresh, then re-verify against the platform
/// the install was prepared for (the probe result — catches a target that
/// changed between probe and run).
async fn preflight<H: Hooks>(
    conn: &mut SshConnection,
    spec: &InstallSpec,
    hooks: &H,
) -> Result<PreflightReport, EngineError> {
    let detected = detect_platform(conn).await?;
    preflight_for_platform(conn, &detected, Some(spec.platform), hooks).await
}

/// `df -Pk` line → Available (1024-blocks, field 4 of 6). None when the
/// line doesn't look like df output.
fn df_available_kb(line: &str) -> Option<u64> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 6 || !fields[1].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    fields[3].parse().ok()
}

/// Open a russh-sftp session on the connection (one channel).
async fn sftp_open(conn: &mut SshConnection) -> Result<russh_sftp::client::SftpSession, SshError> {
    conn.sftp().await
}

/// Exchange the one-time setup token for a reg token (omtn-side HTTPS —
/// the target never makes this call). No redirects: the token-bearing URL
/// must hit exactly the server that issued it.
async fn exchange_setup_token(spec: &InstallSpec) -> Result<String, EngineError> {
    let url = format!(
        "{}/api/v1/devices/setup-token/{}",
        spec.server_url.trim_end_matches('/'),
        urlencoding_simple(&spec.setup_token)
    );
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if spec.insecure_server_tls {
        builder = builder
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true);
    }
    let client = builder
        .build()
        .map_err(|e| EngineError::Exchange(format!("{e}")))?;
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        // reqwest's Display embeds the request URL and the token IS the
        // URL path — strip it or a DNS/TLS/timeout error would leak the
        // still-valid token into the task error and the wizard log
        // (codex review P2).
        .map_err(|e| EngineError::Exchange(format!("{}", e.without_url())))?;
    if !resp.status().is_success() {
        return Err(EngineError::Exchange(format!(
            "server answered {} — token expired or already used?",
            resp.status()
        )));
    }
    let body_text = resp
        .text()
        .await
        .map_err(|e| EngineError::Exchange(format!("bad response body: {}", e.without_url())))?;
    let body: serde_json::Value = serde_json::from_str(&body_text)
        .map_err(|e| EngineError::Exchange(format!("bad response body: {e}")))?;
    body.get("reg_token")
        .and_then(|v| v.as_str())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| EngineError::Exchange("response carried no reg_token".into()))
}

/// Minimal percent-encoding for the token path segment: the setup token is
/// hex by construction; anything else is refused rather than encoded
/// creatively.
fn urlencoding_simple(token: &str) -> String {
    if token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        token.to_string()
    } else {
        String::new() // rejected upstream by the empty check
    }
}

/// Probe: connect, gate keys, authenticate, detect the platform, preflight
/// — no install, no authorization. The UI uses this for "test connection".
/// `expected_platform` (legacy callers only) re-uses the v1 early
/// mismatch error; the v2 wizard sends None and reads
/// `report.detected_platform`.
pub async fn probe<H: Hooks + 'static>(
    spec: &ProbeSpec,
    hooks: &Arc<H>,
    hosts: &Arc<Mutex<KnownHostsStore>>,
) -> Result<PreflightReport, EngineError> {
    let mut conn = connect_authenticated(spec, hooks, hosts).await?;
    let detected = detect_platform(&mut conn).await?;
    let report = preflight_for_platform(&mut conn, &detected, spec.expected_platform, hooks.as_ref())
        .await?;
    conn.disconnect().await;
    Ok(report)
}

/// The full install. See the module docs for the ordering guarantees.
pub async fn run_install<H: Hooks + 'static>(
    spec: &InstallSpec,
    hooks: &Arc<H>,
    hosts: &Arc<Mutex<KnownHostsStore>>,
) -> Result<InstallOutcome, EngineError> {
    let mut conn = connect_authenticated(&spec.probe_spec(), hooks, hosts).await?;
    check_cancel(hooks.as_ref())?;
    // macOS needs its autostart mode pinned BEFORE anything runs (the
    // templates cannot render without it).
    if spec.platform == TargetPlatform::MacosArm64
        && !matches!(
            spec.macos_autostart.as_deref(),
            Some("--user") | Some("--system")
        )
    {
        return Err(EngineError::Preflight(
            "macOS targets need an explicit autostart mode (--user or --system)".into(),
        ));
    }
    let pre = preflight(&mut conn, spec, hooks.as_ref()).await?;
    check_cancel(hooks.as_ref())?;

    let (pkg_path, pkg_sha, pkg_name, pkg_version) = spec.package.parts();
    let pkg_sha = pkg_sha.clone();
    let pkg_name = pkg_name.clone();
    let pkg_version = pkg_version.clone();

    // Authorization binds the full context (issue #5).
    let fingerprint = hosts
        .lock()
        .unwrap()
        .check_full(&spec.target.host, spec.target.port)
        .map(|h| h.fingerprint_b64)
        .unwrap_or_default();
    let ctx = InstallContext {
        target: spec.target.clone(),
        username: spec.username.clone(),
        jump: spec.topology.jump.clone(),
        target_fingerprint_b64: fingerprint,
        server_url: spec.server_url.clone(),
        plain_http_server: spec.plain_http_server,
        authorized_pubkey: spec.authorized_pubkey.clone(),
        pkg_name: pkg_name.clone(),
        pkg_sha256: pkg_sha.clone(),
        resume: pre.resume_mode,
        insecure_server_tls: spec.insecure_server_tls,
    };
    hooks
        .authorize_install(&ctx)
        .await
        .map_err(EngineError::Declined)?;
    hooks.emit(EngineEvent::Authorized);
    check_cancel(hooks.as_ref())?;

    // Read the locally verified package and re-verify its hash — the
    // installer verified it at download time; this re-check costs nothing
    // and covers a tampered cache file since then.
    hooks.emit(EngineEvent::ReadingPackage { bytes: 0 });
    let pkg_bytes = tokio::task::spawn_blocking({
        let path = pkg_path.clone();
        move || std::fs::read(&path)
    })
    .await
    .map_err(|e| EngineError::Io(format!("{e}")))?
    .map_err(|e| EngineError::Package(format!("cannot read verified package: {e}")))?;
    let len = pkg_bytes.len() as u64;
    if !(PACKAGE_MIN_BYTES..=PACKAGE_MAX_BYTES).contains(&len) {
        return Err(EngineError::Package(format!(
            "package file is {len} bytes — outside the plausible omtc range"
        )));
    }
    {
        use sha2::Digest;
        let got = hex_lower(&sha2::Sha256::digest(&pkg_bytes));
        if got != pkg_sha {
            return Err(EngineError::Package(
                "local package hash no longer matches the signed manifest — re-download it in \
                 the installer first"
                    .into(),
            ));
        }
    }
    hooks.emit(EngineEvent::ReadingPackage { bytes: len });

    // Remote staging: ~/.omt/ssh-install-<rand> with 0700/0600 discipline.
    let home = pre.home.clone().ok_or_else(|| {
        EngineError::Preflight("could not determine the remote home directory".into())
    })?;
    // Validate BEFORE the first command that interpolates it (mkdir) —
    // the full template validation only runs after the upload.
    validate_remote_home(&home, spec.platform.is_windows())?;
    let task_dir = if spec.platform.is_windows() {
        format!("{home}\\.omt\\ssh-install-{}", random_hex16())
    } else {
        format!("{home}/.omt/ssh-install-{}", random_hex16())
    };
    let mkdir_cmd = if spec.platform.is_windows() {
        format!("powershell -NoProfile -Command \"New-Item -ItemType Directory -Force -Path '{}' | Out-Null\"", task_dir)
    } else {
        format!(
            "mkdir -p \"{}/.omt\" && chmod 700 \"{}/.omt\" && mkdir \"{}\" && chmod 700 \"{}\"",
            home, home, task_dir, task_dir
        )
    };
    let mkdir_outcome = conn
        .exec(&mkdir_cmd, None, |_| {}, 4096)
        .await
        .map_err(EngineError::Ssh)?;
    if mkdir_outcome.exit_code != Some(0) {
        return Err(EngineError::Stage(format!(
            "cannot create the remote staging directory (exit={:?})",
            mkdir_outcome.exit_code
        )));
    }

    // Package push + remote hash re-check (the write returning is NOT proof
    // the bytes landed — the remote sha256sum is).
    //
    // POSIX: stream the package into `cat > file` on the exec channel.
    // SFTP is unnecessary to place one file, and dropbear does not reliably
    // service a new channel opened right after the SFTP subsystem channel
    // closes: the channel opens but the exec never runs (empty stdout, no
    // exit status). Reproduced against dropbear 2022.83 — 9/10 immediate
    // hash checks came back empty, 0/6 with a one-second gap. An exec
    // channel upload leaves every channel on the same code path.
    //
    // Windows keeps SFTP: OpenSSH there always ships sftp-server, and
    // `cat` is not available.
    hooks.emit(EngineEvent::Pushing { bytes_total: len });
    let remote_pkg = if spec.platform.is_windows() {
        format!("{}\\{}", task_dir, pkg_name)
    } else {
        format!("{}/{}", task_dir, pkg_name)
    };
    if spec.platform.is_windows() {
        let sftp = sftp_open(&mut conn).await.map_err(EngineError::Ssh)?;
        // One whole-file write per SFTP session (a few MB — no chunking
        // needed at this size). russh-sftp's `write()` helper opens with
        // WRITE only — no CREATE — so a NEW file needs explicit flags.
        let upload = async {
            use russh_sftp::protocol::OpenFlags;
            let mut file = sftp
                .open_with_flags(
                    remote_pkg.clone(),
                    OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE,
                )
                .await
                .map_err(|e| EngineError::Stage(format!("SFTP open failed: {e}")))?;
            use tokio::io::AsyncWriteExt as _;
            file.write_all(&pkg_bytes)
                .await
                .map_err(|e| EngineError::Stage(format!("SFTP upload failed: {e}")))?;
            file.shutdown()
                .await
                .map_err(|e| EngineError::Stage(format!("SFTP close failed: {e}")))?;
            Ok::<(), EngineError>(())
        };
        tokio::time::timeout(STAGE_TIMEOUT, upload)
            .await
            .map_err(|_| EngineError::Cancelled)??;
        let _ = sftp.close().await;
    } else {
        let upload_cmd = format!("cat > \"{remote_pkg}\"");
        let upload = tokio::time::timeout(
            STAGE_TIMEOUT,
            conn.exec(&upload_cmd, Some(&pkg_bytes), |_| {}, 4096),
        )
        .await
        .map_err(|_| EngineError::Cancelled)?
        .map_err(EngineError::Ssh)?;
        if upload.exit_code != Some(0) {
            return Err(EngineError::Stage(format!(
                "remote package upload failed (exit={:?})",
                upload.exit_code
            )));
        }
    }
    hooks.emit(EngineEvent::Pushed);

    let hash_cmd = if spec.platform.is_windows() {
        format!(
            "powershell -NoProfile -Command \"(Get-FileHash -Algorithm SHA256 -Path '{}').Hash.ToLower()\"",
            remote_pkg
        )
    } else {
        format!(
            "if command -v sha256sum >/dev/null; then sha256sum \"{}\" | awk '{{print $1}}'; \
             else shasum -a 256 \"{}\" | awk '{{print $1}}'; fi",
            remote_pkg, remote_pkg
        )
    };
    let hash_out = conn
        .exec(&hash_cmd, None, |_| {}, 256)
        .await
        .map_err(EngineError::Ssh)?;
    let got_hash = hash_out.stdout.trim().to_ascii_lowercase();
    if got_hash != pkg_sha {
        return Err(EngineError::Stage(
            "remote package hash mismatch after upload — the transfer was corrupted, retrying \
             is safe (nothing was installed)"
                .into(),
        ));
    }
    hooks.emit(EngineEvent::RemoteHashVerified);
    check_cancel(hooks.as_ref())?;

    // Channel A: package unpack + binary install (secret-free).
    let plan_values = PlanValues {
        task_dir_remote: task_dir.clone(),
        pkg_name: pkg_name.clone(),
        pkg_sha256: pkg_sha.clone(),
        omtc_version: pkg_version.clone(),
        device_name: spec.device_name.clone(),
        autostart_args: match spec.platform {
            TargetPlatform::MacosArm64 => spec.macos_autostart.clone().unwrap_or_default(),
            _ => String::new(),
        },
        authorized_pubkey: spec.authorized_pubkey.clone(),
        skip_register: pre.resume_mode,
        insecure_server_tls: spec.insecure_server_tls,
        internal_domain: if spec.insecure_server_tls {
            server_host(&spec.server_url).unwrap_or_default()
        } else {
            String::new()
        },
    };
    let (script_a, script_b) = if spec.platform.is_windows() {
        (
            script::render_install_windows(&plan_values)
                .map_err(|e| EngineError::Preflight(e.to_string()))?,
            script::render_finalize_windows(&plan_values)
                .map_err(|e| EngineError::Preflight(e.to_string()))?,
        )
    } else {
        (
            script::render_install_posix(&plan_values)
                .map_err(|e| EngineError::Preflight(e.to_string()))?,
            script::render_finalize_posix(&plan_values)
                .map_err(|e| EngineError::Preflight(e.to_string()))?,
        )
    };

    let mut outcome = InstallOutcome {
        binary_installed: false,
        registered: false,
        register_skipped: pre.resume_mode,
        bootstrap_fingerprint: None,
        autostart: None,
        authorized_key: false,
        resume_mode: pre.resume_mode,
    };

    // Channel A delivery: posix = bash -s with the script on stdin;
    // windows = -EncodedCommand.
    let (a_cmd, a_stdin) = if spec.platform.is_windows() {
        (
            format!(
                "powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand {}",
                script::powershell_encoded_command(&script_a)
            ),
            None,
        )
    } else {
        ("bash -s".to_string(), Some(script_a.as_bytes().to_vec()))
    };
    run_stage_channel(
        &mut conn,
        &a_cmd,
        a_stdin.as_deref(),
        1,
        hooks,
        &mut |name, result, _fp| {
            if name == "binary-install" && result == StageResult::Ok {
                outcome.binary_installed = true;
            }
        },
    )
    .await?;

    // Channel B: register (credentials on stdin) + init + autostart +
    // authorized key. In resume mode no credentials are needed at all.
    let creds_json = if pre.resume_mode {
        None
    } else {
        check_cancel(hooks.as_ref())?;
        let reg_token = exchange_setup_token(spec).await?;
        hooks.emit(EngineEvent::RegisterExchanged);
        let creds = serde_json::json!({
            "reg_token": reg_token,
            "server_url": spec.server_url.trim_end_matches('/'),
            "release_pubkey_b64": spec.release_pubkey_b64,
            "release_host": spec.release_host,
            "insecure": spec.insecure_server_tls,
        })
        .to_string();
        Some(format!("{creds}\n").into_bytes())
    };

    let (b_cmd, b_stdin) = if spec.platform.is_windows() {
        (
            format!(
                "powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand {}",
                script::powershell_encoded_command(&script_b)
            ),
            creds_json,
        )
    } else {
        // Single-quote-free by construction (script.rs asserts it).
        (format!("bash -c '{}'", script_b), creds_json)
    };
    let mut fingerprint = None;
    run_stage_channel(
        &mut conn,
        &b_cmd,
        b_stdin.as_deref(),
        2,
        hooks,
        &mut |name, result, fp| {
            if let Some(f) = fp.take() {
                fingerprint = Some(f);
            }
            match (name, result) {
                ("register", StageResult::Ok) => outcome.registered = true,
                ("autostart", r) => outcome.autostart = Some(r),
                ("authorized-key", StageResult::Ok) => outcome.authorized_key = true,
                _ => {}
            }
        },
    )
    .await?;
    outcome.bootstrap_fingerprint = fingerprint;

    // Completeness: the exit code alone is not proof — require every
    // binding stage to have reported in (codex review P2). bootstrap is
    // proven by the fingerprint line `omtc init` emits.
    if !outcome.binary_installed {
        return Err(EngineError::Stage(
            "install finished without a confirmed binary-install stage".into(),
        ));
    }
    if !outcome.registered && !pre.resume_mode {
        return Err(EngineError::Stage(
            "install finished without a confirmed register stage".into(),
        ));
    }
    if outcome.bootstrap_fingerprint.is_none() {
        return Err(EngineError::Stage(
            "install finished without the device fingerprint (init stage incomplete?)".into(),
        ));
    }
    if !outcome.authorized_key {
        return Err(EngineError::Stage(
            "install finished without the authorized-key stage".into(),
        ));
    }

    hooks.emit(EngineEvent::Done(Box::new(outcome.clone())));
    conn.disconnect().await;
    Ok(outcome)
}

/// Run one channel script, streaming output to the UI and parsing the
/// stage protocol. A `fail` stage aborts the whole install. Returns via
/// the `on_stage` callback; the `fp` parameter hands the last seen Device
/// Fingerprint line to the caller exactly once.
#[allow(clippy::too_many_arguments)]
async fn run_stage_channel<H: Hooks>(
    conn: &mut SshConnection,
    command: &str,
    stdin_feed: Option<&[u8]>,
    channel_no: u8,
    hooks: &Arc<H>,
    on_stage: &mut (dyn FnMut(&str, StageResult, &mut Option<String>) + Send),
) -> Result<(), EngineError> {
    let mut stage_fail: Option<String> = None;
    let mut fingerprint: Option<String> = None;
    let chan = channel_no;
    // A remote that stays connected but never closes the channel would
    // wedge the single-flight slot forever: race the exec against both
    // the cancel flag and the stage deadline (codex review P2). Dropping
    // the exec future closes the channel, which ends the remote child.
    let cancelled = async {
        loop {
            if hooks.cancelled() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    };
    let outcome = tokio::select! {
        r = conn.exec(command, stdin_feed, |_| {}, OUTPUT_BYTE_BUDGET) => {
            r.map_err(EngineError::Ssh)?
        }
        () = cancelled => return Err(EngineError::Cancelled),
        _ = tokio::time::sleep(STAGE_TIMEOUT) => {
            return Err(EngineError::Stage(
                "remote step timed out (the host stopped responding)".into(),
            ));
        }
    };

    for line in outcome.stdout.lines() {
        hooks.emit(EngineEvent::ChannelOutput {
            channel: chan,
            line: line.to_string(),
        });
        if let Some(ev) = parse_stage_line(line) {
            hooks.emit(EngineEvent::Stage {
                channel: chan,
                name: ev.name.clone(),
                result: ev.result,
            });
            if ev.result == StageResult::Fail {
                stage_fail = Some(ev.name);
            } else {
                on_stage(&ev.name, ev.result, &mut None);
            }
        }
        if let Some(fp) = extract_device_fingerprint(line) {
            fingerprint = Some(fp);
        }
    }
    if let Some(fp) = fingerprint {
        hooks.emit(EngineEvent::DeviceFingerprint(fp.clone()));
        on_stage("__fingerprint__", StageResult::Ok, &mut Some(fp));
    }
    if let Some(failed) = stage_fail {
        return Err(EngineError::Stage(format!(
            "remote step '{failed}' reported failure"
        )));
    }
    if outcome.exit_code != Some(0) {
        return Err(EngineError::Stage(match outcome.exit_code {
            Some(c) => format!("remote command exited with status {c}"),
            // Connection dropped / killed by a signal: no exit status ever
            // arrived. Treating that as success would report Done with
            // half the stages missing (codex review P2).
            None => "remote command ended without an exit status (connection dropped?)".into(),
        }));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex16() -> String {
    use rand_core::RngCore;
    let mut b = [0u8; 8];
    rand_core::OsRng.fill_bytes(&mut b);
    hex_lower(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_probe_mapping_table() {
        // POSIX uname spellings.
        assert_eq!(
            TargetPlatform::from_probe("Linux", "x86_64"),
            Some(TargetPlatform::LinuxAmd64)
        );
        assert_eq!(
            TargetPlatform::from_probe("Linux", "aarch64"),
            Some(TargetPlatform::LinuxArm64)
        );
        assert_eq!(
            TargetPlatform::from_probe("Darwin", "arm64"),
            Some(TargetPlatform::MacosArm64)
        );
        // .NET OSArchitecture spellings (case-insensitive on both sides).
        assert_eq!(
            TargetPlatform::from_probe("Windows", "X64"),
            Some(TargetPlatform::WindowsAmd64)
        );
        assert_eq!(
            TargetPlatform::from_probe("windows", "Arm64"),
            Some(TargetPlatform::WindowsArm64)
        );
        // Explicitly unsupported — never guessed to amd64.
        assert_eq!(TargetPlatform::from_probe("Darwin", "x86_64"), None);
        assert_eq!(TargetPlatform::from_probe("Linux", "riscv64"), None);
        assert_eq!(TargetPlatform::from_probe("SunOS", "sun4u"), None);
        assert_eq!(TargetPlatform::from_probe("", ""), None);
        // Legacy env-var fallbacks still map.
        assert_eq!(
            TargetPlatform::from_probe("Windows", "AMD64"),
            Some(TargetPlatform::WindowsAmd64)
        );
        assert_eq!(
            TargetPlatform::from_probe("Linux", "amd64"),
            Some(TargetPlatform::LinuxAmd64)
        );
        assert!(!TargetPlatform::from_str("linux/amd64")
            .unwrap()
            .is_windows());
        assert!(TargetPlatform::from_str("windows/arm64")
            .unwrap()
            .is_windows());
    }

    #[test]
    fn omt_probe_line_parsing() {
        let (os, arch) = parse_omt_probe("OMT_OS=Linux\r\nOMT_ARCH=x86_64\r\n");
        assert_eq!(os.as_deref(), Some("Linux"));
        assert_eq!(arch.as_deref(), Some("x86_64"));
        // Startup noise before the markers is ignored; duplicates keep the
        // first occurrence; missing markers parse as None.
        let (os, arch) = parse_omt_probe("Welcome to ...\nOMT_OS=Windows\nOMT_ARCH=X64\nOMT_OS=again\n");
        assert_eq!(os.as_deref(), Some("Windows"));
        assert_eq!(arch.as_deref(), Some("X64"));
        let (os, arch) = parse_omt_probe("OMT_ARCH=arm64\n");
        assert_eq!(os, None);
        assert_eq!(arch.as_deref(), Some("arm64"));
        // Empty values are preserved as empty strings — callers treat them
        // as "did not answer".
        let (os, arch) = parse_omt_probe("OMT_OS=\nOMT_ARCH=\n");
        assert_eq!(os.as_deref(), Some(""));
        assert_eq!(arch.as_deref(), Some(""));
    }

    #[test]
    fn powershell_encoded_is_utf16le_base64() {
        use base64::Engine as _;
        let b64 = powershell_encoded("A");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(bytes, vec![b'A', 0]);
        // The shipped script must keep its pwsh-on-Linux guard.
        assert!(WINDOWS_DETECT_PS.contains("$IsWindows -eq $false"));
    }

    #[test]
    fn setup_token_url_rejects_exotic_characters() {
        assert_eq!(urlencoding_simple("abc123-XYZ"), "abc123-XYZ");
        assert_eq!(urlencoding_simple("bad/token"), "");
    }

    #[test]
    fn df_parsing_takes_available_field() {
        assert_eq!(
            df_available_kb("/dev/sda1 999320 123456 808644 14% /"),
            Some(808644)
        );
        assert_eq!(
            df_available_kb("Filesystem 1024-blocks Used Available Capacity Mounted on"),
            None
        );
        assert_eq!(df_available_kb("Linux"), None);
    }
}
