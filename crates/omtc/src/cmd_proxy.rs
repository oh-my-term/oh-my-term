//! Change only the WebSocket proxy settings. Preserve unrelated configuration and comments.

use omtc_lib::config::{ClientConfig, WsProxyMode};
use std::path::Path;

pub(crate) const USAGE: &str = "omtc proxy [status]
omtc proxy follow        Use OMTC_WS_PROXY (default)
omtc proxy none          Connect directly
omtc proxy system        Use https_proxy or all_proxy
omtc proxy custom <url>  Use a fixed HTTP, SOCKS5 or SOCKS5H proxy

Changes apply to the next WebSocket connection after restarting the transport.
Agents follow this setting on launch unless disabled in device settings.";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(1);
}

// Status output must redact credentials using the same parser as the transport.
fn status_lines(
    mode: Option<WsProxyMode>,
    stored_url: Option<&str>,
    env_proxy: Option<&str>,
) -> Vec<String> {
    let mode_label = mode
        .map(WsProxyMode::as_str)
        .unwrap_or("follow (unset — OMTC_WS_PROXY env decides)");
    let mut lines = vec![format!("ws proxy mode: {mode_label}")];
    if let Some(url) = stored_url {
        lines.push(format!(
            "ws proxy url:  {}",
            omt_common::proxy_tunnels::ProxyUrl::redact_literal(url)
        ));
    } else if mode == Some(WsProxyMode::Custom) {
        lines.push("ws proxy url:  <unset — `omtc proxy custom <url>` is required>".to_string());
    }
    match env_proxy {
        Some(v) if !v.trim().is_empty() => lines.push(format!(
            "OMTC_WS_PROXY is set ({}) — used by the follow mode",
            omt_common::proxy_tunnels::ProxyUrl::redact_literal(v.trim())
        )),
        _ => lines.push("OMTC_WS_PROXY: not set".to_string()),
    }
    lines.push("changes take effect on the next `omtc start`/`restart`".to_string());
    lines
}

fn show_status(cfg: &ClientConfig) {
    let env_proxy = std::env::var("OMTC_WS_PROXY").ok();
    for line in status_lines(
        cfg.ws_proxy_mode,
        cfg.ws_proxy_url.as_deref(),
        env_proxy.as_deref(),
    ) {
        println!("{line}");
    }
}

/// Replace the two proxy keys in the config, line by line: every other
/// line (comments, unknown keys, ordering, CRLF endings, trailing blanks)
/// is preserved verbatim. Key matching mirrors `ClientConfig::load`'s
/// parsing (`split_once('=')` + trimmed key), so `ws_proxy_mode =x` with
/// stray spaces is replaced, not duplicated. A read error after the load
/// gate is propagated — never treated as an empty file, which would write
/// out a proxy-only config and drop the device identity.
fn write_proxy_keys(path: &Path, mode: WsProxyMode, url: Option<&str>) -> Result<(), String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("re-reading config: {e}"))?;
    // Match the file's own newline style so a CRLF config stays CRLF.
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(raw.len() + 64);
    for segment in raw.split_inclusive('\n') {
        let body = segment.trim_end_matches(['\r', '\n']);
        let is_proxy_key = body
            .split_once('=')
            .is_some_and(|(k, _)| matches!(k.trim(), "ws_proxy_mode" | "ws_proxy_url"));
        if !is_proxy_key {
            out.push_str(segment);
        }
    }
    // A last line without a newline (or a fully emptied file) still needs
    // one separator before the new keys.
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(&format!("ws_proxy_mode={}{}", mode.as_str(), nl));
    if let Some(u) = url.filter(|s| !s.is_empty()) {
        out.push_str(&format!("ws_proxy_url={u}{nl}"));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating config dir: {e}"))?;
    }
    std::fs::write(path, out).map_err(|e| format!("writing config: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn save_keys(path: &Path, mode: WsProxyMode, url: Option<&str>, what: &str) {
    if let Err(e) = write_proxy_keys(path, mode, url) {
        eprintln!("omtc proxy: {e} ({})", path.display());
        std::process::exit(1);
    }
    println!("saved {what} to {}", path.display());
    println!("changes take effect on the next `omtc start`/`restart`");
}

pub fn cmd_proxy(args: &[String]) {
    let path = ClientConfig::default_config_path();
    let cfg = match ClientConfig::load(&path) {
        Ok(cfg) if !cfg.device_id.trim().is_empty() => cfg,
        Ok(_) => {
            // Parsable but no device_id: nothing registered to configure —
            // refuse rather than edit a file this omtc never owned.
            eprintln!("omtc proxy: {} has no device_id", path.display());
            eprintln!("register this device first (omtc register)");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("omtc proxy: reading {}: {e}", path.display());
            eprintln!("register this device first (omtc register)");
            std::process::exit(1);
        }
    };
    match args {
        [] => show_status(&cfg),
        [s] if s == "status" => show_status(&cfg),
        [s] if s == "follow" => save_keys(
            &path,
            WsProxyMode::Follow,
            cfg.ws_proxy_url.as_deref(),
            "ws_proxy_mode=follow",
        ),
        [s] if s == "none" => save_keys(
            &path,
            WsProxyMode::None,
            cfg.ws_proxy_url.as_deref(),
            "ws_proxy_mode=none",
        ),
        [s] if s == "system" => save_keys(
            &path,
            WsProxyMode::System,
            cfg.ws_proxy_url.as_deref(),
            "ws_proxy_mode=system",
        ),
        [cmd, url] if cmd == "custom" => {
            // Same parser the transport uses at connect time: a bad URL
            // must fail HERE, not on the device's next start.
            let url = url.trim();
            if omt_common::proxy_tunnels::ProxyUrl::parse(url).is_none() {
                eprintln!(
                    "omtc proxy: not a valid proxy URL: {}",
                    omt_common::proxy_tunnels::ProxyUrl::redact_literal(url)
                );
                std::process::exit(1);
            }
            save_keys(
                &path,
                WsProxyMode::Custom,
                Some(url),
                "ws_proxy_mode=custom + ws_proxy_url",
            );
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            "# hand-written note\n\
             device_id=dev-1\n\
             device_token=tok\n\
             server_url_cache=https://omt.example\n\
             release_host=https://mirror.example/omt/\n\
             # future key omtc does not know yet\n\
             future_key=keepme\n",
        )
        .unwrap();
        (dir, path)
    }

    /// codex13 P3: the edit must be line-level — comments, unknown keys and
    /// ordering survive; only the two proxy keys move (to the end).
    #[test]
    fn write_preserves_comments_unknown_keys_and_order() {
        let (_keep, path) = conf("client.conf");
        write_proxy_keys(&path, WsProxyMode::Custom, Some("socks5://127.0.0.1:1080")).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# hand-written note\n"), "raw:\n{raw}");
        assert!(raw.contains("future_key=keepme\n"), "raw:\n{raw}");
        assert!(
            raw.contains("release_host=https://mirror.example/omt/\n"),
            "raw:\n{raw}"
        );
        // Proxy keys appended once, replacing any earlier ones.
        assert_eq!(raw.matches("ws_proxy_mode=").count(), 1);
        assert_eq!(raw.matches("ws_proxy_url=").count(), 1);
        assert!(raw.ends_with("ws_proxy_mode=custom\nws_proxy_url=socks5://127.0.0.1:1080\n"));
        // Reload: the config still parses to the same identity + new keys.
        let cfg = ClientConfig::load(&path).unwrap();
        assert_eq!(cfg.device_id, "dev-1");
        assert_eq!(cfg.ws_proxy_mode, Some(WsProxyMode::Custom));
        assert_eq!(cfg.ws_proxy_url.as_deref(), Some("socks5://127.0.0.1:1080"));

        // Re-edit replaces the previous values in place (no duplicates) and
        // can drop the url again (follow ignores it).
        write_proxy_keys(&path, WsProxyMode::Follow, None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.matches("ws_proxy_mode=").count(), 1);
        assert!(!raw.contains("ws_proxy_url="), "raw:\n{raw}");
        assert!(raw.contains("future_key=keepme\n"), "raw:\n{raw}");
    }

    /// codex13b P3: CRLF endings and trailing blank lines survive; the new
    /// keys follow the file's own newline style.
    #[test]
    fn write_preserves_crlf_and_trailing_blanks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.conf");
        std::fs::write(&path, "device_id=dev-1\r\ndevice_token=tok\r\n\r\n").unwrap();
        write_proxy_keys(&path, WsProxyMode::System, None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.starts_with("device_id=dev-1\r\ndevice_token=tok\r\n\r\n"),
            "raw:\n{raw:?}"
        );
        assert!(raw.ends_with("ws_proxy_mode=system\r\n"), "raw:\n{raw:?}");
        // A last line without any newline gets one separator, not a splice.
        std::fs::write(&path, "device_id=dev-1").unwrap();
        write_proxy_keys(&path, WsProxyMode::None, None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.contains("device_id=dev-1\nws_proxy_mode=none\n"),
            "raw:\n{raw:?}"
        );
    }

    /// codex13b P2: key matching must mirror load()'s split_once+trim, so
    /// `ws_proxy_mode = x` (stray spaces) is replaced, not duplicated; a
    /// value containing '=' survives intact.
    #[test]
    fn write_replaces_sloppy_keys_and_keeps_equals_in_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.conf");
        std::fs::write(
            &path,
            "device_id=dev-1\nws_proxy_mode = custom\nws_proxy_url=http://u:p==@h:1\n",
        )
        .unwrap();
        write_proxy_keys(&path, WsProxyMode::Custom, Some("socks5://x:1080")).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.matches("ws_proxy_mode").count(), 1, "raw:\n{raw}");
        assert!(!raw.contains("http://u:p==@h:1"), "raw:\n{raw}");
        assert!(
            raw.contains("ws_proxy_url=socks5://x:1080\n"),
            "raw:\n{raw}"
        );
        // And load() still parses the edited file exactly as written.
        let cfg = ClientConfig::load(&path).unwrap();
        assert_eq!(cfg.device_id, "dev-1");
        assert_eq!(cfg.ws_proxy_mode, Some(WsProxyMode::Custom));
        assert_eq!(cfg.ws_proxy_url.as_deref(), Some("socks5://x:1080"));
    }

    /// codex13b P3: a config-less or comment-only file must not be turned
    /// into a synthesized empty skeleton by the caller gate (cmd_proxy
    /// exits before any write) — write_proxy_keys itself never invents
    /// identity fields.
    #[test]
    fn write_never_synthesizes_identity_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.conf");
        std::fs::write(&path, "# only a comment\n").unwrap();
        write_proxy_keys(&path, WsProxyMode::None, None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("device_id="), "raw:\n{raw}");
        assert!(raw.contains("# only a comment\n"), "raw:\n{raw}");
        assert!(raw.contains("ws_proxy_mode=none\n"), "raw:\n{raw}");
    }

    /// r3-j (review omtn-p3d-r7 [P2]): `proxy status` must not print a
    /// field the two parsers disagree about. With a backslash + `@`, the
    /// tunnel puts `first.invalid\path` in the USERINFO and dials
    /// `second.invalid`; the old status line named `first.invalid` — a
    /// slice of the credentials — as the proxy host. The shared display
    /// omits a conflicting value entirely; unambiguous authenticated URLs
    /// still show the tunnel's host with `***`.
    #[test]
    fn status_output_agrees_with_the_tunnel_interpretation() {
        use omt_common::proxy_tunnels::ProxyUrl;
        let ambiguous = "http://first.invalid\\path@second.invalid:80";
        let tunnel = ProxyUrl::parse(ambiguous).expect("the tunnel dials this shape");
        assert_eq!(tunnel.display, "http://***@second.invalid:80");
        let lines = status_lines(Some(WsProxyMode::Custom), Some(ambiguous), None);
        let url_line = lines
            .iter()
            .find(|line| line.starts_with("ws proxy url:"))
            .expect("custom mode prints the url line");
        assert_eq!(url_line, "ws proxy url:  ", "conflicting value must be omitted");
        assert!(
            !url_line.contains("first.invalid"),
            "credential fragment shown as a host: {url_line}"
        );
        assert!(
            !url_line.contains("second.invalid"),
            "display must not pick one parser's side: {url_line}"
        );
        // An unambiguous authenticated endpoint: same host/placeholder the
        // tunnel would report.
        let normal = "socks5://alice:s3cret@proxy.invalid:1080";
        let tunnel = ProxyUrl::parse(normal).unwrap();
        let lines = status_lines(Some(WsProxyMode::Custom), Some(normal), None);
        assert_eq!(lines[1], format!("ws proxy url:  {}", tunnel.display));
        // The env line shares the same boundary.
        let lines = status_lines(None, None, Some(ambiguous));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set () — used by the follow mode"
        );
    }

    /// r3-k (review omtn-p3d-r8 [P2]): the tunnel dials the literal host
    /// `pro%78y.invalid`, but the URL parser percent-decodes it to
    /// `proxy.invalid`. Both the stored-status line and the environment
    /// line must omit the value instead of naming a host the transport
    /// never connects to. A normal endpoint keeps its explicit-port form.
    #[test]
    fn status_output_omits_hosts_the_tunnel_would_not_dial() {
        use omt_common::proxy_tunnels::ProxyUrl;
        let encoded = "http://u:p@pro%78y.invalid:80";
        assert_eq!(
            ProxyUrl::parse(encoded).unwrap().host(),
            "pro%78y.invalid",
            "the tunnel dials the literal spelling"
        );
        let lines = status_lines(Some(WsProxyMode::Custom), Some(encoded), None);
        assert_eq!(lines[1], "ws proxy url:  ");
        assert!(
            !lines[1].contains("proxy.invalid") && !lines[1].contains("pro%78y.invalid"),
            "neither parser's host may be presented: {}",
            lines[1]
        );
        // The environment line shares the same boundary.
        let lines = status_lines(None, None, Some(encoded));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set () — used by the follow mode"
        );
        // An ordinary authenticated endpoint still shows the tunnel target.
        let normal = "http://u:p@proxy.invalid:80";
        let lines = status_lines(Some(WsProxyMode::Custom), Some(normal), None);
        assert_eq!(lines[1], "ws proxy url:  http://***@proxy.invalid:80");
        let lines = status_lines(None, None, Some(normal));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set (http://***@proxy.invalid:80) — used by the follow mode"
        );
        // r3-l (review omtn-p3d-r9 [P2]): an IDN label does not make a
        // percent-decoded host safe — the tunnel dials the literal name.
        let mixed = "http://bücher.pro%78y.invalid:80";
        assert_eq!(
            ProxyUrl::parse(mixed).unwrap().host(),
            "bücher.pro%78y.invalid"
        );
        let lines = status_lines(Some(WsProxyMode::Custom), Some(mixed), None);
        assert_eq!(lines[1], "ws proxy url:  ");
        let lines = status_lines(None, None, Some(mixed));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set () — used by the follow mode"
        );
        // r3-m (review omtn-p3d-r10 [P2]): a SOCKS host is opaque, so the
        // literal `%78` the tunnel dials is also the URL parser's
        // serialization — both status lines must show it instead of an
        // empty address.
        let socks = "socks5://bücher.pro%78y.invalid:1080";
        assert_eq!(
            ProxyUrl::parse(socks).unwrap().host(),
            "bücher.pro%78y.invalid"
        );
        let lines = status_lines(Some(WsProxyMode::Custom), Some(socks), None);
        assert_eq!(
            lines[1],
            "ws proxy url:  socks5://b%C3%BCcher.pro%78y.invalid:1080"
        );
        let lines = status_lines(None, None, Some(socks));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set (socks5://b%C3%BCcher.pro%78y.invalid:1080) — used by the follow mode"
        );
        // r3-n (review omtn-p3d-r11 [P2]): a TAB inside the SOCKS host is
        // part of the bytes the tunnel dials, but the URL parser deletes it
        // before reading the host. Both status lines used to print the
        // TAB-free name — a host the tunnel never dials. The serializer
        // refuses the character, so the address is omitted (parent
        // behavior) for both spellings.
        for scheme in ["socks5", "socks5h"] {
            let raw = format!("{scheme}://bücher.pro%78\ty.invalid:1080");
            assert!(
                ProxyUrl::parse(&raw).unwrap().host().contains('\t'),
                "{raw}: the tunnel dials the literal host bytes"
            );
            let lines = status_lines(Some(WsProxyMode::Custom), Some(&raw), None);
            assert_eq!(lines[1], "ws proxy url:  ", "{raw}");
            let lines = status_lines(None, None, Some(&raw));
            assert_eq!(
                lines[1],
                "OMTC_WS_PROXY is set () — used by the follow mode",
                "{raw}"
            );
        }
        // r3-l: the same IPv6 address in expanded spelling is not an empty
        // value; both lines show the URL parser's compressed form.
        let expanded = "http://[2001:0db8:0:0:0:0:0:1]:8080";
        let lines = status_lines(Some(WsProxyMode::Custom), Some(expanded), None);
        assert_eq!(lines[1], "ws proxy url:  http://[2001:db8::1]:8080");
        let lines = status_lines(None, None, Some(expanded));
        assert_eq!(
            lines[1],
            "OMTC_WS_PROXY is set (http://[2001:db8::1]:8080) — used by the follow mode"
        );
    }

    /// r3-p (review omtn-p3d-r13 [P2]): `omtc proxy status` (and the WS
    /// error messages) must display the port/auth branch the ACTUAL runtime
    /// entry (`ProxyUrl::parse` on the original string) chooses. The shared
    /// URL-library display hid `:+1080`, printed refused empty/TAB ports as
    /// a legal `:1080`, and dropped `***@` for TAB-only credentials that the
    /// runtime really sends.
    #[test]
    fn status_port_and_auth_follow_the_literal_runtime_entry() {
        use omt_common::proxy_tunnels::ProxyUrl;
        for scheme in ["socks5", "socks5h"] {
            // The literal entry refuses these; the status prints nothing
            // instead of a repaired address.
            for raw in [
                format!("{scheme}://proxy.invalid:"),
                format!("{scheme}://proxy.invalid:10\t80"),
                format!("{scheme}://proxy.invalid: +1080"),
                format!("{scheme}://proxy.invalid:0"),
            ] {
                assert!(ProxyUrl::parse(&raw).is_none(), "{raw}: runtime refuses it");
                let lines = status_lines(Some(WsProxyMode::Custom), Some(&raw), None);
                assert_eq!(lines[1], "ws proxy url:  ", "{raw}");
                let lines = status_lines(None, None, Some(&raw));
                assert_eq!(
                    lines[1], "OMTC_WS_PROXY is set () — used by the follow mode",
                    "{raw}"
                );
                // The validation error path uses the same reading, so a
                // refused port is not echoed as a usable one.
                assert_eq!(ProxyUrl::redact_literal(&raw), "", "{raw}");
            }
            // `+1080` IS dialed (as 1080): both lines keep the endpoint.
            for (raw, shown) in [
                (
                    format!("{scheme}://proxy.invalid:+1080"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
                (
                    format!("{scheme}://[::1]:+1080"),
                    format!("{scheme}://[::1]:1080"),
                ),
            ] {
                let tunnel = ProxyUrl::parse(&raw).expect("runtime dials +1080");
                assert_eq!(tunnel.port(), 1080, "{raw}");
                let lines = status_lines(Some(WsProxyMode::Custom), Some(&raw), None);
                assert_eq!(lines[1], format!("ws proxy url:  {shown}"), "{raw}");
                let lines = status_lines(None, None, Some(&raw));
                assert_eq!(
                    lines[1],
                    format!("OMTC_WS_PROXY is set ({shown}) — used by the follow mode"),
                    "{raw}"
                );
            }
            // TAB-only credentials select the password branch at runtime;
            // both lines must show the account marker (the URL library sees
            // none). The host stays the literal one.
            let raw = format!("{scheme}://\t:\t@proxy.invalid:1080");
            let tunnel = ProxyUrl::parse(&raw).expect("runtime sends the TAB bytes");
            assert_eq!(tunnel.socks_credentials(), Some(("\t", "\t")), "{raw}");
            let shown = format!("{scheme}://***@proxy.invalid:1080");
            let lines = status_lines(Some(WsProxyMode::Custom), Some(&raw), None);
            assert_eq!(lines[1], format!("ws proxy url:  {shown}"), "{raw}");
            let lines = status_lines(None, None, Some(&raw));
            assert_eq!(
                lines[1],
                format!("OMTC_WS_PROXY is set ({shown}) — used by the follow mode"),
                "{raw}"
            );
            // An explicit empty userinfo is also the literal auth branch.
            let raw = format!("{scheme}://:@proxy.invalid:1080");
            assert_eq!(
                ProxyUrl::parse(&raw).unwrap().socks_credentials(),
                Some(("", ""))
            );
            assert_eq!(
                ProxyUrl::redact_literal(&raw),
                format!("{scheme}://***@proxy.invalid:1080")
            );
        }
    }
}
