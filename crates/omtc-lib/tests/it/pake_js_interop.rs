// gitea#25 wasm↔native interop: the vendored browser PAKE client (real
// wasm, real e2e.js mirrors) against the device-side state machine.
//
// The wasm crate mirrors the suite constants of src/pake.rs byte-for-byte
// and e2e.js mirrors build_context — this test is the proof neither mirror
// drifted: a full KE1 → KE2 → KE3 login must SUCCEED across the stack, the
// JS-built context must equal the Rust build_context output, and a wrong
// password must die at client-side KE2 verification (the browser UX path).
//
// Runs against the integrated view's artifacts (the standalone public-repo
// checkout has no web/), so it is ignored by default:
//   OMT_PAKE_INTEROP=1 cargo test -p omtc-lib --test pake_js_interop -- --ignored
// (make predeploy runs it from the view where it is part of the PAKE gate.)

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use omtc_lib::pake::{self, FrozenIntent, PendingLogins};

const SID: &str = "interop-sid";
const PASSWORD: &str = "interop-pass-1";
const TS: u64 = 1_770_000_000;

fn view_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug)]
struct RunOutput {
    ctx: Option<String>,
    ke3: Option<String>,
    err: Option<String>,
}

/// One browser-side login attempt through the node driver. `password`
/// varies between the positive and negative case.
fn run_browser_side(
    driver: &Path,
    vendor: &Path,
    e2e: &Path,
    password: &str,
    device_pk: &[u8],
    user_pk: &[u8],
    ecdh_pub: &[u8],
    make_ke2: impl FnOnce(Vec<u8>) -> Result<Vec<u8>, String>,
) -> Result<RunOutput, String> {
    let mut child = Command::new("node")
        .arg(driver)
        .arg(vendor)
        .arg(e2e)
        .arg(password)
        .arg(SID)
        .arg(hex(ecdh_pub))
        .arg(hex(user_pk))
        .arg(hex(device_pk))
        .arg("1")
        .arg(TS.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn node: {e}"))?;

    let mut stdin = child.stdin.take().expect("node stdin");
    let mut stdout = Vec::new();
    {
        let mut out = child.stdout.take().expect("node stdout");
        // Read until the driver's first line (KE1 or ERR). One byte at a
        // time so we never block past the newline.
        let mut byte = [0u8; 1];
        loop {
            match out.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    stdout.push(byte[0]);
                    if byte[0] == b'\n' {
                        break;
                    }
                }
                Err(e) => return Err(format!("read node stdout: {e}")),
            }
        }
        let first = String::from_utf8_lossy(&stdout).trim().to_string();
        if first.starts_with("ERR ") {
            drop(stdin);
            let _ = child.wait();
            return Ok(RunOutput { ctx: None, ke3: None, err: Some(first[4..].to_string()) });
        }
        let ke1_hex = first
            .strip_prefix("KE1 ")
            .ok_or_else(|| format!("unexpected driver output: {first:?}"))?;
        let ke1 = hex_to_vec(ke1_hex)?;
        let ke2 = make_ke2(ke1)?;
        writeln!(stdin, "KE2 {}", hex(&ke2))
            .map_err(|e| format!("write ke2 to node: {e}"))?;
        drop(stdin); // EOF → the driver finishes
        out.read_to_end(&mut stdout)
            .map_err(|e| format!("read node stdout tail: {e}"))?;
    }
    let status = child.wait().expect("node wait");
    let text = String::from_utf8_lossy(&stdout).to_string();
    let ctx = text
        .lines()
        .find_map(|l| l.strip_prefix("CTX "))
        .map(str::to_string);
    let ke3 = text
        .lines()
        .find_map(|l| l.strip_prefix("KE3 "))
        .map(str::to_string);
    let err = text
        .lines()
        .find_map(|l| l.strip_prefix("ERR "))
        .map(str::to_string);
    if !status.success() && err.is_none() {
        return Err(format!("node exited {status} without an ERR line: {text:?}"));
    }
    Ok(RunOutput { ctx, ke3, err })
}

fn hex_to_vec(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| format!("bad hex: {e}"))
        })
        .collect()
}

#[test]
#[ignore = "integration: needs node + the integrated view's web/ (OMT_PAKE_INTEROP=1 to run)"]
fn js_wasm_client_interops_with_native_server() {
    if std::env::var("OMT_PAKE_INTEROP").ok().as_deref() != Some("1") {
        return;
    }
    let root = view_root();
    let vendor = root.join("web/src/js/vendor/omt-pake.js");
    let e2e = root.join("web/src/js/e2e.js");
    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pake_js_driver.js");
    for p in [&vendor, &e2e, &driver] {
        assert!(p.is_file(), "missing interop input: {}", p.display());
    }

    let device_pk = [0x42u8; 32];
    let user_pk = [0x44u8; 32];
    let ecdh_pub = [0x11u8; 32];

    // Register through the real CLI path (setup + record files, 0600).
    let tmp = tempfile::tempdir().unwrap();
    let setup_path = tmp.path().join("pake-setup");
    let record_path = tmp.path().join("passwd");
    let mut password = PASSWORD.to_string();
    pake::set_password_at(&setup_path, &record_path, &device_pk, &mut password)
        .expect("registration");
    let (setup, record) = match pake::store_state_at(&setup_path, &record_path) {
        pake::StoreState::Ready { setup, record } => (setup, record),
        _ => panic!("store not ready after registration"),
    };
    let record_digest = pake::record_digest(&record);

    let pending = PendingLogins::default();
    // The PRODUCTION digest implementation — a third copy here would keep
    // passing while auth.rs drifted (codex P2-3).
    let digest = pake::transport_digest(&ecdh_pub, SID);
    let expected_ctx = pake::build_context(
        &device_pk, &digest, SID, &user_pk, true, TS,
    );

    let make_frozen = || FrozenIntent {
        register_key: true,
        auth_issued_at: TS,
        user_pubkey_raw: user_pk.to_vec(),
        browser_ecdh_pub: ecdh_pub.to_vec(),
        transport_transcript_digest: digest.to_vec(),
        record_digest,
    };

    // ── positive: full cross-stack login ─────────────────────────────────
    let run = run_browser_side(
        &driver, &vendor, &e2e, PASSWORD, &device_pk, &user_pk, &ecdh_pub,
        |ke1| {
            pending
                .begin(SID, &ke1, &setup, &record, &device_pk, make_frozen(), || Ok(()))
                .map_err(|e| format!("server begin: {e}"))
        },
    )
    .expect("browser run");
    assert!(run.err.is_none(), "positive run errored: {:?}", run.err);

    // The JS-built context must be byte-identical to the Rust mirror.
    let ctx = run.ctx.expect("driver did not report the context");
    assert_eq!(hex(&expected_ctx), ctx, "JS context mirror drifted");

    let ke3 = run.ke3.expect("driver did not produce a KE3");
    let ke3 = hex_to_vec(&ke3).expect("ke3 hex");
    let intent = pending
        .finish(SID, &ecdh_pub, &ke3, &device_pk)
        .expect("server-side KE3 verification");
    assert!(intent.register_key);
    assert_eq!(intent.auth_issued_at, TS);

    // ── negative: wrong password dies at client-side KE2 verification ────
    let bad = run_browser_side(
        &driver, &vendor, &e2e, "wrong-password-0", &device_pk, &user_pk, &ecdh_pub,
        |ke1| {
            pending
                .begin(SID, &ke1, &setup, &record, &device_pk, make_frozen(), || Ok(()))
                .map_err(|e| format!("server begin: {e}"))
        },
    )
    .expect("browser run (negative)");
    assert!(
        bad.err.is_some() && bad.ke3.is_none(),
        "wrong password must fail client-side, got: {bad:?}"
    );
}
