use std::ffi::OsStr;
use std::process::Command;

/// Shared `--test-token` value for tests that spawn omts with
/// `--enable-test-auth`. omts refuses tokens shorter than 32 characters
/// (R12b), so every spawn site and every `/auth/test?token=…` call must use
/// this constant.
pub const TEST_TOKEN: &str = "e2e-test-0123456789abcdef0123456789abcdef";

const ALWAYS_REMOVE: &[&str] = &[
    "OMT_TRUST_PROXY",
    "OMT_ENV_NAME",
    "OMT_ENV_ROLE",
    "OMT_ENV_URL_PREFIX",
    "OMT_ENV_SERVER_URL",
    "OMT_ENV_PUBLIC_URL",
    "OMT_ENV_SSH_HOST",
    "OMT_ENV_SSH_USER",
    "OMT_ENV_DEPLOY_PATH",
    "OMT_ENV_HOST_ROOT",
    "OMT_RELEASE_HOST",
    "OMT_RELEASE_KEY_PATH",
    "OMT_RELEASE_PUBKEY_B64",
];

fn is_deploy_env_key(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    matches!(key.as_ref(), "OMT_TRUST_PROXY")
        || key.starts_with("OMT_ENV_")
        || key.starts_with("OMT_E2E_")
        || key.starts_with("OMT_RELEASE_")
        // #208: OMT_STUN_* turns the child into a STUN responder that
        // binds :3478 — parallel test children then race for the port and
        // the losers die before listening (the device_rename flake).
        || key.starts_with("OMT_STUN_")
        || key.starts_with("SC_")
}

pub fn scrub_deploy_env(cmd: &mut Command) {
    for key in ALWAYS_REMOVE {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if is_deploy_env_key(&key) {
            cmd.env_remove(key);
        }
    }
}

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

static ADMIN_PASSWORD_HASH: LazyLock<String> = LazyLock::new(|| {
    use argon2::{Argon2, PasswordHasher};
    Argon2::default()
        .hash_password(b"admin")
        .expect("hash admin")
        .to_string()
});

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn cached_admin_password_hash() -> String {
    ADMIN_PASSWORD_HASH.clone()
}

/// Reserve a loopback port that has not been handed to another concurrent test
/// in this process. Eliminates intra-process bind/drop TOCTOU races.
pub fn allocate_test_addr() -> SocketAddr {
    let mut guard = ALLOCATED_PORTS.lock().expect("port lock");
    let mut held = Vec::new();
    for _ in 0..64 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        if guard.insert(addr.port()) {
            drop(listener);
            drop(held);
            return addr;
        }
        held.push(listener);
    }
    panic!("could not allocate a unique loopback test port");
}

/// Verify that an HTTP server (not a transient bind-probe socket) is actually
/// answering on `addr`.
pub fn is_http_ready(addr: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    if stream
        .write_all(b"GET /api/v1/version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 16];
    matches!(stream.read(&mut buf), Ok(n) if n >= 7 && buf.starts_with(b"HTTP/1."))
}
