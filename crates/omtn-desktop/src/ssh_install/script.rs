//! Install-script rendering + the OMT:STAGE marker protocol (gitea
//! oh-my-term#5).
//!
//! Templates live in `templates/` and are compiled in with include_str!.
//! Rendering substitutes `@@SLOT@@` markers with values that must pass a
//! strict per-slot charset check BEFORE splicing — stdin delivery does not
//! by itself remove the injection surface, so the templates carry no
//! shell-escape logic at all: a value that cannot pass its charset simply
//! fails the render.
//!
//! Two channels, one contract:
//! - channel A (`install-posix.sh` / `install-windows.ps1`): secret-free
//!   package unpack + verify + binary install.
//! - channel B (`finalize-posix.sh` / `finalize-windows.ps1`): register
//!   (credentials on stdin), bootstrap commit, autostart, authorized key.
//!   The POSIX variant is spliced into `bash -c '<script>'` and therefore
//!   asserted single-quote-free after rendering.

use std::fmt;

pub const TEMPLATE_INSTALL_POSIX: &str = include_str!("templates/install-posix.sh");
pub const TEMPLATE_FINALIZE_POSIX: &str = include_str!("templates/finalize-posix.sh");
pub const TEMPLATE_INSTALL_WINDOWS: &str = include_str!("templates/install-windows.ps1");
pub const TEMPLATE_FINALIZE_WINDOWS: &str = include_str!("templates/finalize-windows.ps1");

#[derive(Debug, PartialEq)]
pub enum RenderError {
    BadSlotValue { slot: &'static str, reason: String },
    ResidualMarker(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::BadSlotValue { slot, reason } => {
                write!(f, "slot {slot} rejected: {reason}")
            }
            RenderError::ResidualMarker(m) => {
                write!(f, "rendered script still contains a marker: {m}")
            }
        }
    }
}

/// One install plan, all values charset-checked by the renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanValues {
    /// Absolute path of the 0700 staging dir on the target. POSIX spelling
    /// (`$HOME` expanded by the renderer's caller on the remote via
    /// preflight — we render the literal absolute path the engine learned).
    pub task_dir_remote: String,
    /// Artifact file name from the signed metainfo, e.g.
    /// `omtc-linux-amd64-v4.1.36.gz`.
    pub pkg_name: String,
    /// 64-hex sha256 the signed manifest pins for the artifact.
    pub pkg_sha256: String,
    /// Display-only version string.
    pub omtc_version: String,
    /// Device name passed to `omtc register --name`.
    pub device_name: String,
    /// macOS autostart mode: empty (linux/windows), `--user` or `--system`.
    pub autostart_args: String,
    /// One ssh-ed25519 public key line (the browser key being authorized).
    pub authorized_pubkey: String,
    /// Stage recovery: a target that already holds client.conf skips
    /// register (a re-register would mint a new device identity).
    pub skip_register: bool,
    /// Self-signed test server: export DANGER_ACCEPT_INVALID_CERTS=1 and
    /// OMT_INTERNAL_DOMAINS=<server host> so `omtc register --insecure`'s
    /// public-host guard accepts the test rig (same semantics as
    /// install-v3.sh's OMT_INSECURE=1 path).
    pub insecure_server_tls: bool,
    /// The server host for OMT_INTERNAL_DOMAINS (empty unless insecure).
    pub internal_domain: String,
}

fn require_charset(
    slot: &'static str,
    value: &str,
    max_len: usize,
    ok: fn(char) -> bool,
) -> Result<(), RenderError> {
    if value.is_empty() {
        return Err(RenderError::BadSlotValue {
            slot,
            reason: "empty".into(),
        });
    }
    if value.len() > max_len {
        return Err(RenderError::BadSlotValue {
            slot,
            reason: format!("longer than {max_len} bytes"),
        });
    }
    if let Some(bad) = value.chars().find(|c| !ok(*c)) {
        return Err(RenderError::BadSlotValue {
            slot,
            reason: format!("disallowed character (code {:#x})", bad as u32),
        });
    }
    Ok(())
}

/// issue #16 codex round 1 (optional item): `render` substitutes the slots
/// one after another, so a value carrying a LATER slot's marker would be
/// rewritten by that substitution, and one carrying an EARLIER slot's marker
/// leaves a residual `@@` that only fails after the upload. No slot value may
/// contain the marker pattern at all; a single `@` stays legal (client-name
/// comments look like `name@host`, device names like `sshtest@host`).
fn reject_template_markers(slot: &'static str, value: &str) -> Result<(), RenderError> {
    if value.contains("@@") {
        return Err(RenderError::BadSlotValue {
            slot,
            reason: "must not contain the template marker pattern '@@'".into(),
        });
    }
    Ok(())
}

/// The one page-supplied free-text slot that reaches the target's
/// `authorized_keys`, validated for what it IS — not just for what it looks
/// like (issue #16 codex round 1). Runs at plan intake, so a bad line is
/// refused before any connection, confirm window or package upload — and
/// again in `validate_plan` as the last line of defense before rendering.
///
/// - one line of printable ASCII, at most 400 bytes;
/// - `ssh-ed25519 <base64>` with an optional comment; base64 at most 100
///   chars; comment words free of quotes, backslash, `$`, `;` and backtick
///   (the row is spliced into shell / PowerShell);
/// - no `@@` (see [`reject_template_markers`]);
/// - a REAL Ed25519 key: ssh-key must decode the blob (32-byte key) — a
///   well-formed-looking line that is not a key used to pass and be written.
pub(crate) fn validate_authorized_pubkey(line: &str) -> Result<(), String> {
    // `code: detail` — the page translates by the code (issue #16, codex
    // round 2); the detail says which rule the line broke.
    let bad = |reason: String| format!("authorized_pubkey_invalid: {reason}");
    if line.is_empty() {
        return Err(bad("is required".to_string()));
    }
    if line.len() > 400 {
        return Err(bad("is longer than 400 bytes".to_string()));
    }
    if line.chars().any(|c| !c.is_ascii() || c.is_ascii_control()) {
        // Control bytes include the newline that would smuggle a second row;
        // non-ASCII whitespace (U+00A0) would ride the ORIGINAL string past
        // the per-word check below.
        return Err(bad(
            "must be a single line of printable ASCII".to_string(),
        ));
    }
    let mut parts = line.split_whitespace();
    let blob = match (parts.next(), parts.next()) {
        (Some("ssh-ed25519"), Some(blob)) => blob,
        _ => return Err(bad("must be a single `ssh-ed25519 <key>` line".to_string())),
    };
    if blob.is_empty()
        || blob.len() > 100
        || !blob
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
    {
        return Err(bad("has a malformed key blob".to_string()));
    }
    if parts.clone().any(|word| {
        word.chars()
            .any(|c| !c.is_ascii_graphic() || matches!(c, '\'' | '"' | '`' | '$' | ';' | '\\'))
    }) {
        return Err(bad(
            "comment contains a disallowed character".to_string(),
        ));
    }
    if line.contains("@@") {
        return Err(bad("comment must not contain '@@'".to_string()));
    }
    ssh_key::PublicKey::from_openssh(line)
        .map(|_| ())
        .map_err(|e| bad(format!("is not a valid Ed25519 public key: {e}")))
}
fn validate_plan(values: &PlanValues) -> Result<(), RenderError> {
    // task dir: the engine derived it as $HOME/.omt/ssh-install-<16hex>;
    // on Windows the separator is a backslash.
    let is_path_char = |c: char| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '\\' | '.' | '-' | '_' | ':' | '$')
    };
    require_charset(
        "task_dir_remote",
        &values.task_dir_remote,
        512,
        is_path_char,
    )?;

    // package name must be an omtc artifact key from the signed metainfo.
    let looks_like_artifact = values.pkg_name.starts_with("omtc-")
        && values.pkg_name.ends_with(".gz")
        && values.pkg_name.len() <= 128;
    if !looks_like_artifact {
        return Err(RenderError::BadSlotValue {
            slot: "pkg_name",
            reason: format!("not an omtc .gz artifact name: {}", values.pkg_name),
        });
    }
    require_charset("pkg_name", &values.pkg_name, 128, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')
    })?;

    // sha256: strict lowercase hex.
    if !values
        .pkg_sha256
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        || values.pkg_sha256.len() != 64
    {
        return Err(RenderError::BadSlotValue {
            slot: "pkg_sha256",
            reason: "must be 64 lowercase hex characters".into(),
        });
    }

    require_charset("omtc_version", &values.omtc_version, 32, |c| {
        c.is_ascii_digit() || c == '.'
    })?;

    // device name: hostname-like. omtc's own register accepts more, but the
    // SSH channel has no reason to.
    require_charset("device_name", &values.device_name, 64, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_')
    })?;
    reject_template_markers("device_name", &values.device_name)?;

    match values.autostart_args.as_str() {
        "" | "--user" | "--system" => {}
        other => {
            return Err(RenderError::BadSlotValue {
                slot: "autostart_args",
                reason: format!("must be empty, --user or --system (got {other:?})"),
            })
        }
    }

    if !values.internal_domain.is_empty() {
        require_charset("internal_domain", &values.internal_domain, 253, |c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
        })?;
    }

    // authorized pubkey: validated for REAL (format, single line, charset,
    // AND parseable as an Ed25519 key) — see validate_authorized_pubkey.
    validate_authorized_pubkey(&values.authorized_pubkey).map_err(|reason| {
        RenderError::BadSlotValue {
            slot: "authorized_pubkey",
            reason,
        }
    })?;
    Ok(())
}

fn render(template: &str, values: &PlanValues) -> Result<String, RenderError> {
    validate_plan(values)?;
    let skip = if values.skip_register { "1" } else { "0" };
    let mut out = template.to_string();
    for (slot, value) in [
        ("@@TASK_DIR@@", values.task_dir_remote.as_str()),
        ("@@PKG_NAME@@", values.pkg_name.as_str()),
        ("@@PKG_SHA256@@", values.pkg_sha256.as_str()),
        ("@@OMTC_VERSION@@", values.omtc_version.as_str()),
        ("@@DEVICE_NAME@@", values.device_name.as_str()),
        ("@@AUTOSTART_ARGS@@", values.autostart_args.as_str()),
        ("@@AUTHORIZED_PUBKEY@@", values.authorized_pubkey.as_str()),
        ("@@SKIP_REGISTER@@", skip),
        (
            "@@INSECURE_TLS@@",
            if values.insecure_server_tls { "1" } else { "0" },
        ),
        ("@@INTERNAL_DOMAIN@@", values.internal_domain.as_str()),
    ] {
        out = out.replace(slot, value);
    }
    if let Some(rest) = out.find("@@") {
        let tail = &out[rest..rest + 24.min(out.len() - rest)];
        return Err(RenderError::ResidualMarker(tail.to_string()));
    }
    Ok(out)
}

pub fn render_install_posix(values: &PlanValues) -> Result<String, RenderError> {
    render(TEMPLATE_INSTALL_POSIX, values)
}

pub fn render_finalize_posix(values: &PlanValues) -> Result<String, RenderError> {
    let out = render(TEMPLATE_FINALIZE_POSIX, values)?;
    // The finalize script is spliced into `bash -c '<script>'`: a single
    // quote anywhere in the rendered body would break out of the wrapper.
    if out.contains('\'') {
        return Err(RenderError::ResidualMarker(
            "rendered finalize script contains a single quote — cannot wrap in bash -c".into(),
        ));
    }
    Ok(out)
}

pub fn render_install_windows(values: &PlanValues) -> Result<String, RenderError> {
    render(TEMPLATE_INSTALL_WINDOWS, values)
}

pub fn render_finalize_windows(values: &PlanValues) -> Result<String, RenderError> {
    render(TEMPLATE_FINALIZE_WINDOWS, values)
}

/// Windows delivery: -EncodedCommand wants UTF-16LE base64.
pub fn powershell_encoded_command(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

// ---------------------------------------------------------------------------
// Stage marker protocol
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StageEvent {
    pub name: String,
    pub result: StageResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StageResult {
    Ok,
    Fail,
    /// Non-fatal partial completion (e.g. autostart on a cron-less box).
    Partial,
    /// Explicit skip (stage recovery).
    Skipped,
}

impl StageResult {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "ok" => Some(StageResult::Ok),
            "fail" => Some(StageResult::Fail),
            "partial" => Some(StageResult::Partial),
            "skipped" => Some(StageResult::Skipped),
            _ => None,
        }
    }
}

/// Parse one output line into a stage event. Anything that is not exactly
/// `OMT:STAGE <name> <result>` (with a charset-validated name) is ignored —
/// remote chatter must never be able to forge or corrupt the protocol by
/// embedding control characters or extra fields.
pub fn parse_stage_line(line: &str) -> Option<StageEvent> {
    let rest = line.trim_end_matches('\r').strip_prefix("OMT:STAGE ")?;
    let (name, result) = rest.split_once(' ')?;
    // name: one word, no spaces, bounded length.
    if name.is_empty()
        || name.len() > 32
        || !name.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    {
        return None;
    }
    // result must be the LAST word — trailing content disqualifies the line.
    if result.contains(' ') {
        return None;
    }
    StageResult::parse(result).map(|result| StageEvent {
        name: name.to_string(),
        result,
    })
}

/// Scan one output line for the machine-parseable bootstrap commit printed
/// by `omtc init --bootstrap-only` (non-TTY spelling, 16 lowercase hex).
pub fn extract_device_fingerprint(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("Device Fingerprint: ")?;
    if rest.len() == 16
        && rest
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        Some(rest.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real Ed25519 public key line (wire blob = alg + 32 key bytes), the
    /// same shape the identity tests build.
    fn key_line(seed: u8, key_bytes: usize) -> String {
        let alg = b"ssh-ed25519";
        let mut wire = Vec::new();
        wire.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        wire.extend_from_slice(alg);
        wire.extend_from_slice(&(key_bytes as u32).to_be_bytes());
        wire.extend(std::iter::repeat_n(seed, key_bytes));
        use base64::Engine;
        format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(&wire)
        )
    }

    fn plan() -> PlanValues {
        PlanValues {
            task_dir_remote: "/home/sshtest/.omt/ssh-install-0123456789abcdef".into(),
            pkg_name: "omtc-linux-amd64-v4.1.36.gz".into(),
            pkg_sha256: "a".repeat(64),
            omtc_version: "4.1.36".into(),
            device_name: "sshtest@lab".into(),
            autostart_args: String::new(),
            authorized_pubkey: key_line(1, 32),
            skip_register: false,
            insecure_server_tls: false,
            internal_domain: String::new(),
        }
    }


    #[test]
    fn renders_all_four_templates_and_leaves_no_markers() {
        let v = plan();
        for out in [
            render_install_posix(&v),
            render_finalize_posix(&v),
            render_install_windows(&v),
            render_finalize_windows(&v),
        ] {
            let out = out.unwrap();
            assert!(!out.contains("@@"), "residual marker in rendered script");
        }
    }

    #[test]
    fn finalize_posix_is_single_quote_free() {
        let out = render_finalize_posix(&plan()).unwrap();
        assert!(!out.contains('\''));
    }

    #[test]
    fn accepts_the_authorized_keys_comment_shape() {
        // omta appends the client name as the standard third field (gitea
        // #9) — it must ride through into the target's authorized_keys.
        let mut v = plan();
        v.authorized_pubkey = format!("{} robin@browser", key_line(2, 32));
        // Only the finalize templates splice the key row.
        for out in [render_finalize_posix(&v), render_finalize_windows(&v)] {
            assert!(out.unwrap().contains("robin@browser"));
        }
    }

    #[test]
    fn rejects_injection_attempts_in_every_slot() {
        let base = plan();
        let cases: Vec<(&'static str, String)> = vec![
            ("task_dir_remote", "/tmp/x; rm -rf /".into()),
            ("task_dir_remote", "/tmp/$(reboot)".into()),
            ("pkg_name", "omtc-linux-amd64-v4.1.36.gz; echo pwn".into()),
            ("pkg_name", "../../etc/passwd".into()),
            ("pkg_sha256", "A".repeat(64)),
            ("pkg_sha256", "b".repeat(63)),
            ("device_name", "x' ; rm -rf /".into()),
            ("device_name", "a`id`".into()),
            ("device_name", "a$(id)".into()),
            ("authorized_pubkey", "ssh-ed25519 $(reboot)".into()),
            ("authorized_pubkey", "ssh-rsa AAAA".into()),
            ("authorized_pubkey", "ssh-ed25519".into()),
            // a second row smuggled via newline, and comment payloads that
            // could escape the spliced authorized_keys line
            ("authorized_pubkey", "ssh-ed25519 AAAA== x\nssh-rsa BBBB".into()),
            // Non-ASCII whitespace rides the ORIGINAL string past the
            // per-word check (split_whitespace eats it as a separator).
            ("authorized_pubkey", "ssh-ed25519 AAAA== a\u{00a0}b".into()),
            ("authorized_pubkey", "ssh-ed25519 AAAA== 名字".into()),
            ("authorized_pubkey", "ssh-ed25519 AAAA== it's".into()),
            ("authorized_pubkey", "ssh-ed25519 AAAA== a;b".into()),
            ("authorized_pubkey", "ssh-ed25519 AAAA== a$b".into()),
            ("authorized_pubkey", "ssh-ed25519 AAAA== a`b".into()),
            // issue #16 codex round 1: a line that LOOKS right but is not a
            // key, a blob of the wrong length, and a template marker in a
            // free-text slot (render substitutes slots one after another).
            ("authorized_pubkey", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample0Key==".into()),
            ("authorized_pubkey", key_line(3, 31)),
            ("authorized_pubkey", key_line(3, 33)),
            ("authorized_pubkey", format!("{} a@@SKIP_REGISTER@@b", key_line(4, 32))),
            ("authorized_pubkey", format!("{} a@@TASK_DIR@@b", key_line(4, 32))),
            ("device_name", "x@@INSECURE_TLS@@y".into()),
            ("autostart_args", "--user; reboot".into()),
            ("omtc_version", "4.1.36 ".into()),
        ];
        for (field, bad) in cases {
            let mut v = base.clone();
            match field {
                "task_dir_remote" => v.task_dir_remote = bad.clone(),
                "pkg_name" => v.pkg_name = bad.clone(),
                "pkg_sha256" => v.pkg_sha256 = bad.clone(),
                "device_name" => v.device_name = bad.clone(),
                "authorized_pubkey" => v.authorized_pubkey = bad.clone(),
                "autostart_args" => v.autostart_args = bad.clone(),
                "omtc_version" => v.omtc_version = bad.clone(),
                _ => unreachable!(),
            }
            let err = render_install_posix(&v).unwrap_err();
            assert!(
                matches!(err, RenderError::BadSlotValue { slot, .. } if slot == field),
                "slot {field} accepted {bad:?}"
            );
        }
    }

    /// issue #16 codex round 1: the intake check must refuse a line that only
    /// LOOKS like a key, with a reason the wizard can show — the old check
    /// accepted the right algorithm, length and charset and let the target's
    /// authorized_keys end up with a row nobody can log in with.
    #[test]
    fn authorized_pubkey_validation_is_for_real() {
        assert_eq!(validate_authorized_pubkey(&key_line(5, 32)), Ok(()));
        assert_eq!(
            validate_authorized_pubkey(&format!("{} robin@laptop", key_line(5, 32))),
            Ok(())
        );
        let refused = |line: &str, needle: &str| {
            let err = validate_authorized_pubkey(line).unwrap_err();
            assert!(err.starts_with("authorized_pubkey_invalid: "), "unexpected: {err}");
            assert!(err.contains(needle), "unexpected: {err}");
        };
        refused("", "is required");
        refused(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample0Key==",
            "not a valid Ed25519 public key",
        );
        // Blob lengths other than the 32-byte Ed25519 key.
        refused(&key_line(6, 31), "not a valid Ed25519 public key");
        refused(&key_line(6, 33), "not a valid Ed25519 public key");
        refused(&format!("{}\nssh-ed25519 x", key_line(6, 32)), "single line");
        refused("ssh-rsa AAAAB3", "must be a single");
        refused(&format!("{} a@@b", key_line(6, 32)), "'@@'");
        refused(&format!("{} it's", key_line(6, 32)), "disallowed character");
        refused(
            &format!("{} {}", key_line(6, 32), "x".repeat(390)),
            "longer than 400",
        );
    }

    #[test]
    fn windows_delivery_encoding_round_trips() {
        let script = render_install_windows(&plan()).unwrap();
        let encoded = powershell_encoded_command(&script);
        // base64 of UTF-16LE: decode and re-expand to verify.
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), script);
    }

    #[test]
    fn stage_line_parsing() {
        assert_eq!(
            parse_stage_line("OMT:STAGE register ok"),
            Some(StageEvent {
                name: "register".into(),
                result: StageResult::Ok
            })
        );
        assert_eq!(
            parse_stage_line("OMT:STAGE autostart partial\r"),
            Some(StageEvent {
                name: "autostart".into(),
                result: StageResult::Partial
            })
        );
        assert_eq!(
            parse_stage_line("OMT:STAGE register skipped"),
            Some(StageEvent {
                name: "register".into(),
                result: StageResult::Skipped
            })
        );
        // Forgery attempts and chatter are ignored, not errors.
        for line in [
            "OMT:STAGE register ok extra",
            "OMT:STAGE  ok",
            "OMT:STAGE register OK",
            "OMT:STAGE regis ter ok",
            "omt:stage register ok",
            "[omt-ssh-install] chatter",
            "Device Fingerprint: abcdef0123456789",
        ] {
            assert_eq!(
                parse_stage_line(line),
                None,
                "line parsed unexpectedly: {line}"
            );
        }
    }

    #[test]
    fn device_fingerprint_extraction_helper() {
        // The engine's bootstrap-commit scanner lives in engine.rs, but the
        // line shape is part of the channel contract — pin it here.
        for (line, want) in [
            (
                "    Device Fingerprint: 0123456789abcdef",
                Some("0123456789abcdef"),
            ),
            (
                "Device Fingerprint: 0123456789abcdef",
                Some("0123456789abcdef"),
            ),
            ("Device Fingerprint: 0123456789ABCDEF", None),
            ("Device Fingerprint: short", None),
        ] {
            assert_eq!(extract_device_fingerprint(line), want.map(str::to_string));
        }
    }
}
