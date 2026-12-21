//! Testing-environment E2E rig for the SSH install channel (gitea oh-my-term#5).
//!
//! These tests are `#[ignore]`d: they drive a REAL install against a REAL
//! target and server, so they only run when explicitly asked with the env
//! rig in place:
//!
//! ```text
//! OMT_SSH_E2E=1 \
//! OMT_SSH_E2E_HOST=test-host.example \
//! OMT_SSH_E2E_USER=<user on the target> \
//! OMT_SSH_E2E_PASSWORD=... \
//! OMT_SSH_E2E_JUMP_HOST=jump.example \
//! OMT_SSH_E2E_JUMP_USER=<user on the jump host> \
//! OMT_SSH_E2E_JUMP_KEY=/home/you/.ssh/id_ed25519 \   # jump auth by key (password optional)
//! OMT_SSH_E2E_PACKAGE=/path/to/omtc-linux-amd64-vX.Y.Z.gz \
//! OMT_SSH_E2E_SERVER=https://test-host.example/omt \
//! OMT_SSH_E2E_SETUP_TOKEN=<fresh one-time token>   # or JWT via OMT_SSH_E2E_JWT
//! cargo test -p omtn-desktop --release ssh_e2e -- --ignored --nocapture
//! ```
//!
//! The canned hooks auto-approve TOFU/authorization and feed the password —
//! the window flow is exercised separately; here we verify the install
//! chain itself: connect, gate, auth, preflight, push+hash, script channels,
//! register --stdin-creds, bootstrap, autostart, authorized key.

use std::sync::{Arc, Mutex};

use super::client::{Endpoint, HopCredentials};
use super::engine::{self, EngineEvent, Hooks, InstallSpec, PackageSource, TargetPlatform};
use super::known_hosts::KnownHostsStore;

struct E2eHooks {
    password: String,
    jump_password: Option<String>,
    /// OpenSSH container loaded from OMT_SSH_E2E_JUMP_KEY, when set.
    jump_key_pem: Option<String>,
    events: Mutex<Vec<String>>,
    cancel_after_events: Option<String>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl Hooks for E2eHooks {
    async fn confirm_hostkey_trust(
        &self,
        _endpoint: &Endpoint,
        fingerprint_b64: &str,
        _key_type: &str,
    ) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("tofu:{fingerprint_b64}"));
        Ok(())
    }

    async fn authorize_install(&self, ctx: &engine::InstallContext) -> Result<(), String> {
        self.events.lock().unwrap().push(format!(
            "authorize:{}:{}/{}",
            ctx.target.host, ctx.target.port, ctx.resume
        ));
        Ok(())
    }

    async fn collect_credentials(
        &self,
        request: &engine::CredentialRequest,
    ) -> Result<HopCredentials, String> {
        if request.is_jump {
            let (password, private_key_pem) = match (&self.jump_password, &self.jump_key_pem) {
                (None, None) => {
                    return Err("no jump credentials supplied".into());
                }
                // An empty-string password env var means "key only".
                (pw, key) => (
                    pw.as_deref().filter(|p| !p.is_empty()).map(str::to_string),
                    key.clone(),
                ),
            };
            return Ok(HopCredentials {
                username: request.username.clone(),
                password: password.map(zeroize::Zeroizing::new),
                private_key_pem: private_key_pem.map(zeroize::Zeroizing::new),
                key_passphrase: None,
            });
        }
        Ok(HopCredentials {
            username: request.username.clone(),
            password: Some(zeroize::Zeroizing::new(self.password.clone())),
            private_key_pem: None,
            key_passphrase: None,
        })
    }

    fn emit(&self, event: EngineEvent) {
        if let EngineEvent::Stage { name, result, .. } = &event {
            self.events.lock().unwrap().push(format!(
                "stage:{name}:{}",
                serde_json::to_string(result).unwrap_or_default()
            ));
        }
        if let Some(marker) = &self.cancel_after_events {
            if format!("{event:?}").contains(marker.as_str()) {
                self.cancelled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn e2e_enabled() -> bool {
    std::env::var("OMT_SSH_E2E").ok().as_deref() == Some("1")
}

fn e2e_spec(with_jump: bool) -> InstallSpec {
    let host = std::env::var("OMT_SSH_E2E_HOST").expect("OMT_SSH_E2E_HOST");
    let user = std::env::var("OMT_SSH_E2E_USER").expect("OMT_SSH_E2E_USER");
    let package = std::env::var("OMT_SSH_E2E_PACKAGE").expect("OMT_SSH_E2E_PACKAGE");
    let server = std::env::var("OMT_SSH_E2E_SERVER").expect("OMT_SSH_E2E_SERVER");
    let (pkg_name, version) = package_sha_name(&package);
    let sha256 = package_sha256(&package);
    let topology = if with_jump {
        super::client::Topology {
            jump: Some(Endpoint {
                host: std::env::var("OMT_SSH_E2E_JUMP_HOST").expect("OMT_SSH_E2E_JUMP_HOST"),
                port: 22,
            }),
            proxy_url: None,
        }
    } else {
        super::client::Topology::default()
    };
    InstallSpec {
        target: Endpoint {
            host: host.clone(),
            port: 22,
        },
        username: user.clone(),
        jump_username: topology
            .jump
            .as_ref()
            .map(|_| std::env::var("OMT_SSH_E2E_JUMP_USER").expect("OMT_SSH_E2E_JUMP_USER")),
        topology,
        platform: TargetPlatform::LinuxAmd64,
        macos_autostart: None,
        device_name: format!("{user}@{host}"),
        plain_http_server: server.starts_with("http://"),
        server_url: server,
        setup_token: std::env::var("OMT_SSH_E2E_SETUP_TOKEN").unwrap_or_default(),
        insecure_server_tls: true,
        authorized_pubkey:
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB4V2TlNIGmxvCNlGNTK8ZlFIoLS0BVaFN4EFVycSyTz"
                .to_string(),
        release_pubkey_b64: "A".to_string(), // replaced by caller via real pin when needed
        release_host: None,
        package: PackageSource::LocalFile {
            path: package.into(),
            sha256,
            pkg_name,
            version,
        },
    }
}

fn package_sha256(path: &str) -> String {
    use sha2::Digest;
    let bytes = std::fs::read(path).expect("read package");
    sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn package_sha_name(path: &str) -> (String, String) {
    let name = std::path::Path::new(path)
        .file_name()
        .expect("package file name")
        .to_string_lossy()
        .to_string();
    let stem = name.trim_end_matches(".gz");
    let idx = stem.rfind("-v").expect("versioned artifact");
    (name.clone(), stem[idx + 2..].to_string())
}

fn fresh_store(tag: &str) -> Arc<Mutex<KnownHostsStore>> {
    let dir = std::env::temp_dir().join(format!("omt-ssh-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Wipe the test user's target state so every run is a fresh install.
    Arc::new(Mutex::new(
        KnownHostsStore::load(&dir.join("kh.json")).unwrap(),
    ))
}

fn hooks() -> E2eHooks {
    E2eHooks {
        password: std::env::var("OMT_SSH_E2E_PASSWORD").expect("OMT_SSH_E2E_PASSWORD"),
        jump_password: std::env::var("OMT_SSH_E2E_JUMP_PASSWORD").ok(),
        jump_key_pem: std::env::var("OMT_SSH_E2E_JUMP_KEY")
            .ok()
            .filter(|p| !p.is_empty())
            .map(|p| std::fs::read_to_string(p).expect("read OMT_SSH_E2E_JUMP_KEY")),
        events: Mutex::new(Vec::new()),
        cancel_after_events: None,
        cancelled: std::sync::atomic::AtomicBool::new(false),
    }
}

#[tokio::test]
#[ignore = "drives a real lab install; see module docs for the env rig"]
async fn ssh_e2e_01_probe_direct() {
    if !e2e_enabled() {
        eprintln!("OMT_SSH_E2E not set — skipping");
        return;
    }
    let spec = e2e_spec(false);
    let hosts = fresh_store("probe");
    let h = Arc::new(hooks());
    // The v2 wizard sends NO platform: pure detection (expected_platform
    // None) — this is the exact path the new UI exercises.
    let probe_spec = engine::ProbeSpec {
        target: spec.target.clone(),
        username: spec.username.clone(),
        jump_username: None,
        topology: super::client::Topology::default(),
        expected_platform: None,
    };
    let report = engine::probe(&probe_spec, &h, &hosts).await.expect("probe");
    assert!(report.platform_matches, "platform mismatch: {report:?}");
    // Auto-detection must land on the rig's real platform (lab is
    // linux/amd64) — the wizard downloads its package from THIS value.
    assert_eq!(report.detected_platform.as_deref(), Some("linux/amd64"));
    // POSIX targets are pushed over the exec channel, so the probe no longer
    // opens an SFTP subsystem (dropbear-safe — see engine.rs push block).
    assert!(!report.sftp_available);
    assert!(!report.resume_mode, "expected a clean target");
    eprintln!("probe ok: {report:?}");
}

#[tokio::test]
#[ignore = "drives a real lab install; see module docs for the env rig"]
async fn ssh_e2e_02_install_direct_with_password() {
    if !e2e_enabled() {
        eprintln!("OMT_SSH_E2E not set — skipping");
        return;
    }
    // Clean-slate target: the rig script wipes ~/.omt and the crontab for
    // the test user before this runs (see run-e2e.sh).
    let mut spec = e2e_spec(false);
    spec.release_pubkey_b64 = std::env::var("OMT_SSH_E2E_PIN_B64").expect("OMT_SSH_E2E_PIN_B64");
    let hosts = fresh_store("install");
    let h = Arc::new(hooks());
    let outcome = engine::run_install(&spec, &h, &hosts)
        .await
        .expect("install");
    eprintln!("outcome: {outcome:?}");
    eprintln!("events: {:?}", h.events.lock().unwrap());
    assert!(outcome.binary_installed);
    assert!(outcome.registered);
    assert!(!outcome.register_skipped);
    assert!(outcome.autostart == Some(super::script::StageResult::Ok));
    assert!(outcome.authorized_key);
    let fp = outcome
        .bootstrap_fingerprint
        .expect("bootstrap fingerprint");
    assert_eq!(fp.len(), 16);
    assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
}

#[tokio::test]
#[ignore = "drives a real lab install; see module docs for the env rig"]
async fn ssh_e2e_03_install_via_jump() {
    if !e2e_enabled() {
        eprintln!("OMT_SSH_E2E not set — skipping");
        return;
    }
    let mut spec = e2e_spec(true);
    spec.release_pubkey_b64 = std::env::var("OMT_SSH_E2E_PIN_B64").expect("OMT_SSH_E2E_PIN_B64");
    let hosts = fresh_store("jump");
    let h = Arc::new(hooks());
    let outcome = engine::run_install(&spec, &h, &hosts)
        .await
        .expect("install via jump");
    eprintln!("outcome: {outcome:?}");
    eprintln!("events: {:?}", h.events.lock().unwrap());
    assert!(outcome.binary_installed);
    assert!(outcome.authorized_key);
    // 02 installed this target already: the second run MUST take the
    // stage-recovery path (no re-register, no new token exchange).
    assert!(outcome.resume_mode);
    assert!(outcome.register_skipped);
    assert!(!outcome.registered);
}

#[tokio::test]
#[ignore = "drives a real lab install; see module docs for the env rig"]
async fn ssh_e2e_04_hostkey_mismatch_is_a_hard_stop() {
    if !e2e_enabled() {
        eprintln!("OMT_SSH_E2E not set — skipping");
        return;
    }
    // Pin a WRONG fingerprint first, then attempt an install: the gate must
    // abort during the handshake without ever asking for credentials.
    let spec = e2e_spec(false);
    let hosts = fresh_store("mismatch");
    {
        let mut store = hosts.lock().unwrap();
        store
            .pin(super::known_hosts::KnownHost {
                host: spec.target.host.clone(),
                port: 22,
                fingerprint_b64: "SGVsbG8gV29ybGQgMTIzNDU2Nzg5MDEyMw==".to_string(),
                key_type: "ssh-ed25519".to_string(),
                scheme: super::known_hosts::FP_V1.to_string(),
                pinned_at_unix: 1,
                username_hint: None,
            })
            .unwrap();
    }
    let h = Arc::new(hooks());
    let err = engine::run_install(&spec, &h, &hosts)
        .await
        .expect_err("must refuse");
    let msg = format!("{err}");
    assert!(msg.contains("DIFFERENT key"), "unexpected error: {msg}");
    // No credential collection may have happened for the target hop.
    let events = h.events.lock().unwrap().join(",");
    assert!(
        !events.contains("tofu:"),
        "TOFU confirm offered on a mismatch: {events}"
    );
}
