//! WebView sockets use the native network path so app VPN and proxy rules apply.
//! Each accepted open must produce exactly one close, including on timeout.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use crate::connections::{Connection, DeviceStream, conns, take_open_generation, verify_doc_generation, LOCAL_CONNECTION_ADMISSION};
use crate::ws_proxy_driver::{self as driver, Outbound, ProxyEvents};
use crate::ws_proxy_pending::Opening;
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::http::Uri;

#[path = "../../ws_proxy_validation.rs"]
mod validation;
pub use validation::{CloseReq, ProxyOverride, SendReq};
use crate::proxy_config::proxy_tunnels;
use proxy_tunnels::{ProxyMode, ProxyUrl, system_proxy_for};

// A close notification is the renderer's handoff signal. The native task
// must release its stream slot before the renderer can act on that signal.
struct MobileProxyEvents {
    app: tauri::AppHandle,
    close: Mutex<Option<(u16, String)>>,
    allowed_sessions: Option<Arc<Mutex<std::collections::HashSet<String>>>>,
}

impl ProxyEvents for MobileProxyEvents {
    fn proxy_path(&self, id: &str, path: &str) {
        self.app.proxy_path(id, path);
    }

    fn proxy_open(&self, id: &str) {
        self.app.proxy_open(id);
    }

    fn proxy_message(&self, id: &str, data: &[u8], binary: bool) {
        if binary {
            if let Some(allowed) = &self.allowed_sessions {
                if let Ok((header, _)) = omt_common::proto::decode_frame(data) {
                    if !allowed.lock().unwrap().contains(&header.sid) {
                        // Drop frames for detached or unadmitted sessions so
                        // Play quota release strictly terminates delivery.
                        return;
                    }
                }
            }
        }
        self.app.proxy_message(id, data, binary);
    }

    fn proxy_close(&self, _id: &str, code: u16, reason: &str) {
        *self.close.lock().unwrap() = Some((code, reason.to_owned()));
    }

    fn proxy_error(&self, id: &str, error: &str) {
        self.app.proxy_error(id, error);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsTlsMode {
    Strict,
    DangerAcceptInvalid,
}

fn ws_tls_mode_for(debug_build: bool, _danger_accept_invalid_env: bool) -> WsTlsMode {
    if debug_build {
        WsTlsMode::DangerAcceptInvalid
    } else {
        WsTlsMode::Strict
    }
}

mod danger {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    pub struct NoCertificateVerification(rustls::crypto::CryptoProvider);

    impl NoCertificateVerification {
        pub fn new(provider: rustls::crypto::CryptoProvider) -> Self {
            Self(provider)
        }
    }

    impl ServerCertVerifier for NoCertificateVerification {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }
}

#[derive(serde::Deserialize)]
pub struct OpenReq {
    pub id: String,
    pub url: String,
    #[serde(default, rename = "profileId")]
    pub profile_id: Option<String>,
    #[serde(default, rename = "accountEndpointId")]
    pub account_endpoint_id: Option<String>,
    #[serde(default, rename = "accountToken")]
    pub account_token: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub protocols: Vec<String>,
    /// Per-connection proxy override (#3): omta resolves the DEVICE's
    /// effective proxy and passes it here. Absent (old omta) = the shell's
    /// global config decides (proxy_config_get/set's store); the target
    /// stays origin-pinned either way.
    #[serde(default)]
    pub proxy: Option<ProxyOverride>,
    /// Per-connection P2P policy propagated from omta (global toggle + per-device
    /// disable + proxy-forces-relay). Older clients opt out by default.
    #[serde(default, rename = "p2pEnabled")]
    pub p2p_enabled: Option<bool>,
}

/// Resolve the effective proxy: the override when present, else the shell's
/// global config (the same store proxy_config_get/set reads — desktop has
/// the identical fallback). `Ok(None)` = direct. The tunnel establishment
/// itself is shared (`proxy_tunnels::tunnel_stream`).
fn effective_proxy(
    override_spec: &Option<ProxyOverride>,
    target_host: &str,
    target_port: u16,
) -> Result<Option<ProxyUrl>, String> {
    let owned;
    let (mode, url): (&str, &str) = match override_spec {
        Some(spec) => (spec.mode.as_str(), spec.url.trim()),
        None => {
            owned = crate::proxy_config::read_proxy_config();
            (owned.0.as_str(), owned.1.as_str())
        }
    };
    match ProxyMode::parse(mode) {
        Some(ProxyMode::None) => Ok(None),
        Some(ProxyMode::System) => Ok(system_proxy_for(target_host, target_port)),
        Some(ProxyMode::Custom) => ProxyUrl::parse(url)
            .map(Some)
            // r3-p (review omtn-p3d-r13 [P2]): this leg validates/dials the
            // ORIGINAL string, so the error displays that reading's port —
            // an empty/TAB port must not be echoed as a repaired `:1080`.
            .ok_or_else(|| {
                format!(
                    "custom proxy URL invalid: {}",
                    ProxyUrl::redact_literal(url)
                )
            }),
        None => Err(format!("unknown proxy mode: {mode}")),
    }
}

fn validate_open_req(req: &OpenReq, saved: Option<&str>) -> Result<(), String> {
    // Legacy roots may end in an entry HTML filename. Match the root the
    // page gets at startup, with no new network probe.
    let root = crate::shell_config::cached_startup_url(saved, cfg!(debug_assertions));
    validation::validate_open_req(req, root.as_deref())
}

fn ws_tls_mode() -> WsTlsMode {
    #[cfg(debug_assertions)]
    {
        ws_tls_mode_for(true, std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok())
    }

    #[cfg(not(debug_assertions))]
    {
        WsTlsMode::Strict
    }
}

fn ws_connector(mode: WsTlsMode) -> Option<Connector> {
    match mode {
        WsTlsMode::Strict => None,
        WsTlsMode::DangerAcceptInvalid => {
            let config = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(danger::NoCertificateVerification::new(
                    rustls::crypto::ring::default_provider(),
                )))
                .with_no_client_auth();
            Some(Connector::Rustls(Arc::new(config)))
        }
    }
}

/// What a proxied WS URL is for, from omts's route table (issue #229).
/// Only terminal session streams count against the Play free-tier
/// concurrent-stream quota; remote-debug and everything else is exempt.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WsStreamClass {
    Terminal { session_id: String },
    Device { device_id: String },
    Exempt,
}

/// Classify by path SUFFIX, never by prefix: terminal URLs are
/// `{prefix}/ws/terminal/{sid}` and multi-node front doors insert a hop —
/// `{prefix}/n{nodeId}/ws/terminal/{sid}` — so the prefix and any
/// `/n{nodeId}` segment vary per deployment/node. remote-debug pages use
/// `/ws/remote-debug/...` paths (they ride the plain browser WebSocket
/// today, but the exemption here keeps them quota-free even if a future
/// caller ever routes them through the proxy).
fn classify_ws_path(url: &str) -> WsStreamClass {
    let Ok(uri) = url.parse::<Uri>() else {
        return WsStreamClass::Exempt;
    };
    let Some(path) = validation::decode_routing_path(uri.path()) else {
        return WsStreamClass::Exempt;
    };
    let mut parts = path.trim_end_matches('/').rsplit('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(id), Some("terminal"), Some("ws")) => WsStreamClass::Terminal {
            session_id: id.to_string(),
        },
        (Some(id), Some("device"), Some("ws")) => WsStreamClass::Device {
            device_id: id.to_string(),
        },
        _ => WsStreamClass::Exempt,
    }
}

#[tauri::command]
pub async fn ws_proxy_open(app: tauri::AppHandle, window: tauri::WebviewWindow, mut req: OpenReq) -> Result<(), String> {
    tracing::info!("ws_proxy_open: id={} url={}", req.id, req.url);
    let expected_gen = take_open_generation(&req.id);
    let account_id = req.profile_id.as_deref().filter(|id| id.starts_with("acct_"));
    let direct = req.account_endpoint_id.is_some() || (req.profile_id.is_some() && account_id.is_none());
    let new_sessions = || Arc::new(Mutex::new(std::collections::HashSet::new()));
    let (quota_sid, device) = if direct {
        let scope = match (&req.profile_id, &req.account_endpoint_id) {
            (Some(profile), Some(endpoint)) => format!("{profile}~{endpoint}"),
            (Some(id), _) | (_, Some(id)) => id.clone(),
            _ => unreachable!("direct device without a source"),
        };
        (None, Some(DeviceStream { scope, sessions: new_sessions() }))
    } else {
        let profile_scope = req.profile_id.as_deref();
        match classify_ws_path(&req.url) {
            WsStreamClass::Terminal { session_id } => {
                let sid = profile_scope.map_or(session_id.clone(), |id| format!("{id}~{session_id}"));
                (Some(sid), profile_scope.map(|scope| DeviceStream { scope: scope.to_owned(), sessions: new_sessions() }))
            }
            WsStreamClass::Device { device_id } => {
                let scope = profile_scope.map_or(device_id.clone(), |id| format!("{id}~{device_id}"));
                (None, Some(DeviceStream { scope, sessions: new_sessions() }))
            }
            WsStreamClass::Exempt => (None, profile_scope.map(|scope| DeviceStream { scope: scope.to_owned(), sessions: new_sessions() })),
        }
    };

    let allowed_sessions = device.as_ref().map(|d| Arc::clone(&d.sessions));
    let mut opening = Opening::reserve_if(
        conns(),
        &req.id,
        &req.id,
        || verify_doc_generation(expected_gen),
        |tx| Connection {
            tx, pending: true, device,
        },
    )?;
    let mut direct_device = None;
    let mut derp_reg_ctx = None;
    let mut local_admission = None;
    if let Some(id) = account_id {
        crate::workspace_profiles::require_workspace(&window)?;
        if !req.headers.is_empty() || req.proxy.is_some() || req.account_token.is_some() {
            return Err("workspace sockets use the configured account".into());
        }
        let auth_gen = crate::workspace_profiles::profile_auth_gen(id);
        if let Some(endpoint_id) = &req.account_endpoint_id {
            if !req.protocols.is_empty() { return Err("invalid direct protocols".into()); }
            let profile = crate::workspace_profiles::account(id)?;
            let token = profile.token.ok_or("profile needs sign-in")?;
            let proxy = crate::proxy_config::egress_for_updater();
            let endpoint = opening.wait(crate::omtn_direct::fetch_account_direct_endpoint(
                &profile.web_base_url, &token, endpoint_id, &proxy,
            )).await??;
            if req.url != endpoint.ws_url() {
                return Err("direct WebSocket must match the account's device endpoint".into());
            }
            crate::workspace_profiles::require_workspace(&window)?;
            derp_reg_ctx = Some((profile.web_base_url, token));
            direct_device = Some(endpoint);
        }
        local_admission = Some(opening.wait(LOCAL_CONNECTION_ADMISSION.lock()).await?);
        let current = crate::workspace_profiles::account(id)?;
        let token = current.token.as_deref().ok_or("profile needs sign-in")?;
        if auth_gen != crate::workspace_profiles::profile_auth_gen(id) {
            return Err("account changed while opening the socket".into());
        }
        if let Some((root, credential)) = &mut derp_reg_ctx {
            if current.web_base_url != *root {
                return Err("account server changed while opening the socket".into());
            }
            token.clone_into(credential);
        } else {
            validation::validate_open_req(&req, Some(&current.web_base_url))?;
            req.protocols = crate::omtn_workspace::socket_protocols(
                &current.web_base_url, &req.url, &req.protocols, token,
            )?;
        }
    } else if let Some(id) = &req.profile_id {
        if req.account_endpoint_id.is_some() || req.account_token.is_some()
            || !req.headers.is_empty() || !req.protocols.is_empty() || req.proxy.is_some()
        {
            return Err("local direct connections use their configured endpoint".into());
        }
        let id_owned = id.clone();
        local_admission = Some(opening.wait(LOCAL_CONNECTION_ADMISSION.lock()).await?);
        let device = opening.wait(tokio::task::spawn_blocking(move || {
            crate::local_devices::load().map(|items| {
                items.into_iter().find(|item| item.id == id_owned)
            })
        })).await?
        .map_err(|e| e.to_string())??
        .ok_or("direct device is not configured on this client")?;
        device.direct_endpoint.validate()?;
        if req.url != device.direct_endpoint.ws_url() {
            return Err("direct WebSocket must match the local device endpoint".into());
        }
        direct_device = Some(device.direct_endpoint);
    } else {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let allowed_origin = opening
            .wait(tokio::task::spawn_blocking(crate::read_saved_web_base_url_sync))
            .await?
            .map_err(|e| e.to_string())??;
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let allowed_origin: Option<String> = None;
        if let Some(id) = &req.account_endpoint_id {
            if !req.headers.is_empty() || !req.protocols.is_empty() || req.proxy.is_some() {
                return Err("an account direct connection uses its registered address".into());
            }
            let server_url = allowed_origin.as_deref().ok_or("missing account server")?;
            let token = req.account_token.as_deref().ok_or("account sign-in required")?;
            let proxy = crate::proxy_config::egress_for_updater();
            let endpoint = opening.wait(crate::omtn_direct::fetch_account_direct_endpoint(
                server_url, token, id, &proxy,
            )).await??;
            if req.url != endpoint.ws_url() {
                return Err("direct WebSocket must match the account's device endpoint".into());
            }
            derp_reg_ctx = Some((server_url.to_string(), token.to_string()));
            direct_device = Some(endpoint);
        } else {
            validate_open_req(&req, allowed_origin.as_deref())?;
        }
    }

    let dial = driver::Dial::prepare(&req.url, &req.protocols, ws_connector(ws_tls_mode()), |host, port| {
        if direct { Ok(None) } else { effective_proxy(&req.proxy, host, port) }
    })?;
    let input = opening.admit(|map| {
        verify_doc_generation(expected_gen)?;
        if let Some(sid) = &quota_sid {
            crate::billing::quota_admit(&req.id, sid)?;
        }
        map.get_mut(&req.id).unwrap().pending = false;
        Ok(())
    })?;
    drop(local_admission);

    let app_bg = app.clone();
    let id = req.id.clone();
    tokio::spawn(async move {
        let events = MobileProxyEvents {
            app: app_bg,
            close: Mutex::new(None),
            allowed_sessions,
        };
        let account = derp_reg_ctx.map(|(root, token)| driver::RelayAccount {
            root,
            token,
            egress: Box::new(crate::proxy_config::egress_for_updater),
        });
        input.run(&events, &id, |rx| {
            dial.run(&events, &id, rx, direct_device, account, req.p2p_enabled.unwrap_or(false))
        }).await;
        {
            let mut map = conns().lock().unwrap();
            // Same lock order as admission. Retire the old slot and its
            // connection together before another open can reuse the id.
            crate::billing::quota_release(&id);
            map.remove(&id);
        }
        if let Some((code, reason)) = events.close.into_inner().unwrap() {
            events.app.proxy_close(&id, code, &reason);
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn ws_proxy_send(req: SendReq) -> Result<(), String> {
    let bytes = driver::b64_decode(&req.data_b64)?;
    let mut map = conns().lock().unwrap();
    let conn = map.get_mut(&req.id).ok_or_else(|| format!("no such ws id: {}", req.id))?;
    if conn.pending {
        return Err("websocket is still opening".into());
    }
    if conn.tx.is_revoked() {
        return Err("ws closed".into());
    }
    if let Some(device) = &mut conn.device {
        use omt_common::proto::{MsgType, decode_frame, is_device_control_sid};

        if !req.binary {
            return Err("device connections only accept binary frames".into());
        }
        let (header, _) = decode_frame(&bytes).map_err(|_| "invalid device frame")?;
        let mut sessions = device.sessions.lock().unwrap();
        if !sessions.contains(&header.sid) {
            if header.sid.is_empty() || header.r#type != MsgType::TypeAuth as i32 {
                return Err("device connection must begin with authentication".into());
            }
            if !is_device_control_sid(&header.sid) {
                let scoped_session = format!("{}~{}", device.scope, header.sid);
                let quota_key = format!("{}#{}", req.id, header.sid);
                crate::billing::quota_admit(&quota_key, &scoped_session)?;
            }
            sessions.insert(header.sid);
        }
    }
    let out = if req.binary {
        Outbound::Binary(bytes)
    } else {
        Outbound::Text(String::from_utf8(bytes).map_err(|e| format!("utf8: {e}"))?)
    };
    conn.tx.send(out).map_err(|_| "ws closed".to_string())
}

#[derive(serde::Deserialize)]
pub struct DetachSessionReq {
    pub id: String,
    pub sid: String,
}

/// Release a single multiplexed terminal session's stream registration and
/// billing quota slot on a shared device WebSocket without closing the link.
#[tauri::command]
pub async fn ws_proxy_detach_session(req: DetachSessionReq) -> Result<(), String> {
    let mut map = conns().lock().unwrap();
    if let Some(conn) = map.get_mut(&req.id) {
        if let Some(device) = &mut conn.device {
            if device.sessions.lock().unwrap().remove(&req.sid) {
                crate::billing::quota_release_session(&req.id, &req.sid);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn ws_proxy_close(req: CloseReq) -> Result<(), String> {
    if let Some(conn) = conns().lock().unwrap().get(&req.id) {
        let _ = conn.tx.send(Outbound::Close { code: req.code, reason: req.reason });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pending_open_releases_id_without_admitting_frames_or_surviving_navigation() {
        let id = "pending-mobile";
        let reserve = || Opening::reserve(conns(), id, id, |tx| Connection {
            tx, pending: true,
            device: Some(DeviceStream {
                scope: "acct_test~device".into(),
                sessions: Default::default(),
            }),
        }).unwrap();
        let mut pending = reserve();
        crate::connections::close_connections_for_scope("acct_t");
        pending.wait(std::future::ready(())).await.unwrap();
        let send = ws_proxy_send(SendReq { id: id.into(), data_b64: String::new(), binary: true }).await;
        assert_eq!(send.unwrap_err(), "websocket is still opening");
        crate::connections::close_connections_for_scope("acct_test");
        assert!(pending.admit(|_| panic!("stale result admitted")).is_err());

        let mut pending = reserve();
        ws_proxy_close(CloseReq { id: id.into(), code: 1000, reason: String::new() }).await.unwrap();
        assert!(pending.wait(std::future::ready(())).await.is_err());
        drop(pending);

        let pending = reserve();
        crate::connections::close_all_connections();
        assert!(pending.admit(|_| panic!("page navigated")).is_err());
        for navigation in [true, false] {
            let input = reserve().admit(|map| {
                map.get_mut(id).unwrap().pending = false;
                Ok(())
            }).unwrap();
            crate::connections::close_connections_for_scope("acct_t");
            assert!(!conns().lock().unwrap()[id].tx.is_revoked());
            if navigation {
                crate::connections::close_all_connections();
            } else {
                crate::connections::close_connections_for_scope("acct_test");
            }
            let send = ws_proxy_send(SendReq { id: id.into(), data_b64: String::new(), binary: true }).await;
            assert_eq!(send.unwrap_err(), "ws closed");
            drop(input);
            conns().lock().unwrap().remove(id);
        }
        assert!(!conns().lock().unwrap().contains_key(id));
    }

    #[test]
    fn legacy_web_root_keeps_its_mount_for_terminal_and_device_sockets() {
        for entry in [
            "index.html",
            "terminal.html",
            "onboarding.html",
            "index.html#saved",
            "",
        ] {
            let saved = format!("https://example.test:7443/Team%20A/{entry}");
            for route in [
                "ws/terminal/abc",
                "n17/ws/device/dev-1",
                "ws/remote-debug/page",
            ] {
                let mut req: OpenReq = serde_json::from_value(serde_json::json!({
                    "id": "test-ws",
                    "url": format!("wss://example.test:7443/Team%20A/{route}"),
                }))
                .unwrap();
                validate_open_req(&req, Some(&saved)).expect("use startup's normalized mount");
                req.url = req.url.replace("Team%20A", "Team%20B");
                assert!(validate_open_req(&req, Some(&saved)).is_err());
            }
        }
    }

    #[test]
    fn classify_ws_path_uses_decoded_route_segments_for_admission() {
        assert_eq!(
            classify_ws_path("wss://example.test/Team%20A/n17/ws/terminal/s%2D1"),
            WsStreamClass::Terminal {
                session_id: "s-1".into()
            }
        );
        assert_eq!(
            classify_ws_path("wss://example.test/Team%20A/ws/device/dev%2D1"),
            WsStreamClass::Device {
                device_id: "dev-1".into()
            }
        );
    }

    // Terminal-stream quota classification (issue #229).

    #[test]
    fn classify_terminal_stream_paths_with_and_without_node_hop() {
        assert_eq!(
            classify_ws_path("wss://omts.example.com:7443/omt/ws/terminal/abc123"),
            WsStreamClass::Terminal {
                session_id: "abc123".to_string()
            }
        );
        assert_eq!(
            classify_ws_path("wss://omts.example.com/n42/ws/terminal/s-9_8"),
            WsStreamClass::Terminal {
                session_id: "s-9_8".to_string()
            }
        );
        assert_eq!(
            classify_ws_path("wss://omts.example.com/ws/terminal/abc/"),
            WsStreamClass::Terminal {
                session_id: "abc".to_string()
            }
        );
    }

    #[test]
    fn classify_non_terminal_paths_are_exempt() {
        for url in [
            "wss://omts.example.com/omt/ws/client",
            "wss://omts.example.com/omt/ws/remote-debug/page/pcode?page_token=tok",
            "wss://omts.example.com/omt/ws/remote-debug/operator/ocode",
            "wss://omts.example.com/omt/api/v1/version",
            "wss://omts.example.com",
            "not a url at all",
        ] {
            assert_eq!(classify_ws_path(url), WsStreamClass::Exempt, "url: {url}");
        }
    }

    #[test]
    fn classify_terminal_path_with_empty_session_segment_is_exempt() {
        assert_eq!(
            classify_ws_path("wss://omts.example.com/omt/ws/terminal/"),
            WsStreamClass::Exempt
        );
    }

    #[test]
    fn ws_tls_mode_debug_build_allows_invalid_certs_even_without_env_override() {
        assert_eq!(ws_tls_mode_for(true, false), WsTlsMode::DangerAcceptInvalid);
    }

    #[test]
    fn ws_tls_mode_release_build_ignores_env_override() {
        assert_eq!(ws_tls_mode_for(false, true), WsTlsMode::Strict);
    }

    #[test]
    fn ws_tls_mode_release_build_without_env_is_strict() {
        assert_eq!(ws_tls_mode_for(false, false), WsTlsMode::Strict);
    }
}
