use super::*;

#[derive(Debug)]
struct IpDerpCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    expected_sha256: Option<[u8; 32]>,
    observed_sha256: Arc<std::sync::Mutex<Option<[u8; 32]>>>,
}

impl ServerCertVerifier for IpDerpCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        *self.observed_sha256.lock().unwrap() = Some(digest);
        if let Some(expected) = self.expected_sha256 {
            if digest.ct_eq(&expected).unwrap_u8() != 1 {
                return Err(TlsError::General(
                    "IP-DERP TLS certificate SHA-256 pin mismatch".into(),
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct ObservingWebPkiVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    observed_sha256: Arc<std::sync::Mutex<Option<[u8; 32]>>>,
    /// Optional independent certificate verification hostname (Tailscale `CertName`
    /// when it differs from the TLS ClientHello SNI `HostName`).
    verify_name: Option<ServerName<'static>>,
}

impl ServerCertVerifier for ObservingWebPkiVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        *self.observed_sha256.lock().unwrap() = Some(digest);
        let check_name = self.verify_name.as_ref().unwrap_or(server_name);
        self.inner
            .verify_server_cert(end_entity, intermediates, check_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub(super) enum DerpIo {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for DerpIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DerpIo::Plain(s) => Pin::new(s).poll_read(cx, buf),
            DerpIo::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DerpIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            DerpIo::Plain(s) => Pin::new(s).poll_write(cx, buf),
            DerpIo::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DerpIo::Plain(s) => Pin::new(s).poll_flush(cx),
            DerpIo::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DerpIo::Plain(s) => Pin::new(s).poll_shutdown(cx),
            DerpIo::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

fn build_tls_connector(
    spec: &DerpServerSpec,
    observed_sha256: Arc<std::sync::Mutex<Option<[u8; 32]>>>,
) -> Result<TlsConnector, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let pin = match spec
        .cert_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_cert_sha256_pin(raw)?),
        None => None,
    };

    let config = if spec.ip_derp || pin.is_some() {
        rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls versions: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(IpDerpCertVerifier {
                provider,
                expected_sha256: pin,
                observed_sha256,
            }))
            .with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .map_err(|e| format!("webpki verifier: {e}"))?;
        let verify_name = match spec
            .cert_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(cn) => Some(if let Ok(ip) = cn.parse::<IpAddr>() {
                ServerName::IpAddress(ip.into())
            } else {
                ServerName::try_from(cn.to_string())
                    .map_err(|_| format!("invalid DERP TLS cert_name: {cn}"))?
            }),
            None => None,
        };
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls versions: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ObservingWebPkiVerifier {
                inner: webpki,
                observed_sha256,
                verify_name,
            }))
            .with_no_client_auth()
    };
    Ok(TlsConnector::from(Arc::new(config)))
}

pub(super) fn format_cert_sha256(digest: &[u8; 32]) -> String {
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

// ============================================================================
// DERP v2 Wire Framing & Handshake
// ============================================================================

pub(super) async fn write_derp_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    frame_type: u8,
    payload: &[u8],
) -> Result<(), String> {
    if payload.len() > MAX_DERP_FRAME_LEN {
        return Err(format!("DERP frame too large: {} bytes", payload.len()));
    }
    let mut hdr = [0u8; 5];
    hdr[0] = frame_type;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&hdr)
        .await
        .map_err(|e| format!("derp write header: {e}"))?;
    if !payload.is_empty() {
        w.write_all(payload)
            .await
            .map_err(|e| format!("derp write payload: {e}"))?;
    }
    w.flush().await.map_err(|e| format!("derp flush: {e}"))?;
    Ok(())
}

pub(super) fn spawn_derp_writer(
    mut writer: tokio::io::WriteHalf<DerpIo>,
    stop: tokio_util::sync::CancellationToken,
    capacity: usize,
) -> (mpsc::Sender<DerpOutMsg>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel(capacity);
    let task = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(DERP_KEEPALIVE_INTERVAL);
        keepalive.tick().await;
        loop {
            let msg = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = keepalive.tick() => DerpOutMsg::Frame(FRAME_KEEP_ALIVE, Vec::new()),
                msg = rx.recv() => match msg {
                    Some(msg) => msg,
                    None => break,
                },
            };
            let (kind, payload, ack) = match msg {
                DerpOutMsg::Frame(kind, payload) => (kind, payload, None),
                DerpOutMsg::FlushedFrame(kind, payload, ack) => (kind, payload, Some(ack)),
            };
            // write_derp_frame flushes before returning, including on TLS.
            let result = write_derp_frame(&mut writer, kind, &payload).await;
            let failed = result.is_err();
            if let Some(ack) = ack {
                let _ = ack.send(result);
            }
            if failed {
                break;
            }
        }
        stop.cancel();
    });
    (tx, task)
}

pub(super) async fn read_derp_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)
        .await
        .map_err(|e| format!("derp read header: {e}"))?;
    let frame_type = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_DERP_FRAME_LEN {
        return Err(format!("DERP frame exceeds max length ({len})"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)
            .await
            .map_err(|e| format!("derp read payload: {e}"))?;
    }
    Ok((frame_type, payload))
}

pub(super) struct DerpClientConn {
    pub(super) io: DerpIo,
    server_key: [u8; 32],
    cert_sha256: Option<String>,
    pub(super) peer_ip: Option<IpAddr>,
}

// Prefetch DNS while trying fixed addresses. Each failure releases the next
// candidate immediately. Dropping the race cancels every unfinished handshake.
pub(super) async fn first_connected<T>(
    attempts: impl Stream<Item = impl Future<Output = Result<T, String>>>,
    mut error: String,
) -> Result<T, String> {
    let mut attempts = std::pin::pin!(attempts.fuse());
    let mut pending = FuturesUnordered::new();
    let mut waiting = None;
    let mut next_at = tokio::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            Some(result) = pending.next(), if !pending.is_empty() => match result {
                Ok(connection) => return Ok(connection),
                Err(reason) => {
                    error = reason;
                    next_at = tokio::time::Instant::now();
                }
            },
            attempt = attempts.next(), if waiting.is_none() && !attempts.is_terminated() => {
                waiting = attempt;
            }
            _ = tokio::time::sleep_until(next_at), if waiting.is_some() => {}
            else => return Err(error),
        }
        if let Some(attempt) = waiting.take_if(|_| tokio::time::Instant::now() >= next_at) {
            pending.push(attempt);
            next_at = tokio::time::Instant::now() + DERP_DIAL_STAGGER;
        }
    }
}

async fn connect_derp_tcp(
    spec: &DerpServerSpec,
    host_for_dial: &str,
    port: u16,
) -> Result<TcpStream, String> {
    enum FamilyRule<T> {
        Dns,
        Disabled,
        Fixed(T),
    }

    let v4_rule = match spec.ipv4.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => FamilyRule::Dns,
        Some(v) if v.eq_ignore_ascii_case("none") => FamilyRule::Disabled,
        Some(v) => FamilyRule::Fixed(
            v.parse::<Ipv4Addr>()
                .map_err(|_| format!("invalid DERP ipv4 override: {v}"))?,
        ),
    };
    let v6_rule = match spec
        .ipv6
        .as_deref()
        .map(|s| s.trim().trim_matches(|c| c == '[' || c == ']'))
        .filter(|s| !s.is_empty())
    {
        None => FamilyRule::Dns,
        Some(v) if v.eq_ignore_ascii_case("none") => FamilyRule::Disabled,
        Some(v) => FamilyRule::Fixed(
            v.parse::<Ipv6Addr>()
                .map_err(|_| format!("invalid DERP ipv6 override: {v}"))?,
        ),
    };

    let host_ip = host_for_dial.parse::<IpAddr>().ok();
    let mut explicit_addrs: Vec<SocketAddr> = Vec::new();
    match v4_rule {
        FamilyRule::Fixed(ip4) => explicit_addrs.push(SocketAddr::new(IpAddr::V4(ip4), port)),
        FamilyRule::Dns => {
            if let Some(IpAddr::V4(ip4)) = host_ip {
                explicit_addrs.push(SocketAddr::new(IpAddr::V4(ip4), port));
            }
        }
        FamilyRule::Disabled => {}
    }
    match v6_rule {
        FamilyRule::Fixed(ip6) => explicit_addrs.push(SocketAddr::new(IpAddr::V6(ip6), port)),
        FamilyRule::Dns => {
            if let Some(IpAddr::V6(ip6)) = host_ip {
                explicit_addrs.push(SocketAddr::new(IpAddr::V6(ip6), port));
            }
        }
        FamilyRule::Disabled => {}
    }

    let need_dns_v4 = host_ip.is_none() && matches!(v4_rule, FamilyRule::Dns);
    let need_dns_v6 = host_ip.is_none() && matches!(v6_rule, FamilyRule::Dns);

    if explicit_addrs.is_empty() && !need_dns_v4 && !need_dns_v6 {
        return Err(format!(
            "DERP server has no enabled IPv4/IPv6 dial targets ({host_for_dial}:{port})"
        ));
    }

    let label = format!("{host_for_dial}:{port}");
    let resolve = async {
        if !need_dns_v4 && !need_dns_v6 {
            return Vec::new();
        }
        let addrs = match tokio::net::lookup_host((host_for_dial, port)).await {
            Ok(addrs) => addrs,
            Err(e) => return vec![Err(format!("DERP DNS lookup failed ({label}): {e}"))],
        };
        let mut seen = HashSet::new();
        let (v4, v6): (Vec<_>, Vec<_>) = addrs
            .filter(|a| if a.is_ipv4() { need_dns_v4 } else { need_dns_v6 })
            .filter(|a| seen.insert(*a))
            .partition(SocketAddr::is_ipv4);
        let mut out = Vec::with_capacity(v4.len() + v6.len());
        for i in 0..v4.len().max(v6.len()) {
            out.extend([v4.get(i), v6.get(i)].into_iter().flatten().copied().map(Ok));
        }
        out
    };
    let attempts = stream::iter(explicit_addrs.into_iter().map(Ok))
        .chain(stream::once(resolve).flat_map(stream::iter))
        .map(|addr| async move {
            let addr = addr?;
            TcpStream::connect(addr)
                .await
                .map_err(|e| format!("DERP TCP connect failed ({addr}): {e}"))
        });
    let connect = first_connected(attempts, format!("DERP DNS returned no enabled addresses ({label})"));
    tokio::time::timeout(DERP_CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| format!("DERP TCP connect timed out ({label})"))?
}

pub(super) struct DerpTransport {
    io: DerpIo,
    peer_ip: Option<IpAddr>,
    cert_sha256: Option<String>,
    url: Url,
    host_header: String,
    tls_identity_verified: bool,
}

async fn connect_derp_transport(spec: &DerpServerSpec) -> Result<DerpTransport, String> {
    spec.validate()?;
    let url = derp_upgrade_url(&spec.url)?;
    let host = url.host_str().ok_or("DERP URL missing host")?;
    let is_tls = match url.scheme() {
        "https" => true,
        "http" => false,
        other => return Err(format!("unsupported DERP URL scheme: {other}")),
    };
    let port = url.port().unwrap_or(if is_tls { 443 } else { 80 });
    let host_for_dial = host.trim_matches(|c| c == '[' || c == ']');

    let tcp = connect_derp_tcp(spec, host_for_dial, port).await?;
    let peer_ip = tcp.peer_addr().ok().map(|a| a.ip());
    let _ = tcp.set_nodelay(true);

    let observed_sha256 = Arc::new(std::sync::Mutex::new(None));
    let io = if is_tls {
        let connector = build_tls_connector(spec, observed_sha256.clone())?;
        let sni_host = spec
            .sni
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(host_for_dial);
        let server_name = if let Ok(ip) = sni_host.parse::<IpAddr>() {
            ServerName::IpAddress(ip.into())
        } else {
            ServerName::try_from(sni_host.to_string())
                .map_err(|_| format!("invalid DERP TLS SNI: {sni_host}"))?
        };
        let tls = tokio::time::timeout(DERP_CONNECT_TIMEOUT, connector.connect(server_name, tcp))
            .await
            .map_err(|_| "DERP TLS handshake timed out")?
            .map_err(|e| format!("DERP TLS handshake failed: {e}"))?;
        DerpIo::Tls(Box::new(tls))
    } else {
        DerpIo::Plain(tcp)
    };

    let cert_sha256 = observed_sha256
        .lock()
        .unwrap()
        .as_ref()
        .map(format_cert_sha256);

    let host_header = spec
        .host_header
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if (is_tls && port == 443) || (!is_tls && port == 80) {
                host.to_owned()
            } else {
                format!("{host}:{port}")
            }
        });
    Ok(DerpTransport {
        io,
        peer_ip,
        cert_sha256,
        url,
        host_header,
        tls_identity_verified: is_tls && (!spec.ip_derp || spec.cert_sha256.is_some()),
    })
}

/// Only DNS, TCP and server-only TLS may overlap registration. Finish setup
/// before sending the HTTP Upgrade, shared token, viewer key or destination.
pub(super) async fn prepare_derp_transport<T>(
    spec: &DerpServerSpec,
    setup: impl Future<Output = T>,
) -> Result<(DerpTransport, T), String> {
    let dial = connect_derp_transport(spec);
    tokio::pin!(dial, setup);
    let mut transport = tokio::select! {
        biased;
        status = &mut setup => return Ok((dial.await?, status)),
        result = &mut dial => result?,
    };
    let mut byte = [0];
    tokio::select! {
        biased;
        // A proxy can close an idle socket or send a timeout response. We
        // have not sent a request yet, so we can safely dial once after setup.
        _ = transport.io.read(&mut byte) => {
            drop(transport);
            let status = setup.await;
            Ok((connect_derp_transport(spec).await?, status))
        }
        status = &mut setup => Ok((transport, status)),
    }
}

pub(super) async fn connect_derp_client(
    spec: &DerpServerSpec,
    keypair: &DerpKeypair,
    preferred: bool,
    derp_token: Option<&str>,
) -> Result<DerpClientConn, String> {
    let transport = connect_derp_transport(spec).await?;
    upgrade_derp_transport(transport, keypair, preferred, derp_token).await
}

pub(super) async fn upgrade_derp_transport(
    transport: DerpTransport,
    keypair: &DerpKeypair,
    preferred: bool,
    derp_token: Option<&str>,
) -> Result<DerpClientConn, String> {
    let DerpTransport {
        mut io, peer_ip, cert_sha256, url, host_header, tls_identity_verified,
    } = transport;
    let upgrade_path = url.path();
    // Only send a shared DERP token over verified TLS (CA-verified HTTPS or
    // SHA-256-pinned IP-DERP); NEVER transmit credentials over plaintext HTTP or
    // unverified self-signed TLS.
    let clean_token = if tls_identity_verified {
        derp_token
            .map(str::trim)
            .filter(|t| !t.is_empty() && !t.contains('\r') && !t.contains('\n'))
    } else {
        None
    };
    let token_header = match clean_token {
        Some(tok) => format!("X-OMT-Derp-Token: {tok}\r\n"),
        None => String::new(),
    };
    let upgrade_req = format!(
        "GET {upgrade_path} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: DERP\r\nConnection: Upgrade\r\n{token_header}\r\n"
    );
    io.write_all(upgrade_req.as_bytes())
        .await
        .map_err(|e| format!("DERP upgrade write: {e}"))?;
    io.flush()
        .await
        .map_err(|e| format!("DERP upgrade flush: {e}"))?;

    // Read HTTP response headers byte-by-byte until \r\n\r\n so we never
    // over-read the first binary DERP frame that immediately follows.
    let mut resp_buf = Vec::with_capacity(256);
    let mut one = [0u8; 1];
    tokio::time::timeout(DERP_CONNECT_TIMEOUT, async {
        loop {
            io.read_exact(&mut one)
                .await
                .map_err(|e| format!("DERP upgrade read: {e}"))?;
            resp_buf.push(one[0]);
            if resp_buf.len() > 8192 {
                return Err("DERP HTTP upgrade response headers too large".into());
            }
            if resp_buf.ends_with(b"\r\n\r\n") {
                return Ok::<(), String>(());
            }
        }
    })
    .await
    .map_err(|_| "DERP HTTP upgrade timed out")??;

    let status_line = std::str::from_utf8(&resp_buf)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    if !status_line.contains(" 101 ") {
        return Err(format!("DERP server rejected upgrade: {status_line}"));
    }

    // 1. Read FrameServerKey (0x01)
    let (ftype, payload) = tokio::time::timeout(DERP_CONNECT_TIMEOUT, read_derp_frame(&mut io))
        .await
        .map_err(|_| "DERP ServerKey read timed out")??;
    if ftype != FRAME_SERVER_KEY || payload.len() < 8 + 32 || &payload[0..8] != DERP_MAGIC {
        return Err("invalid DERP ServerKey frame".into());
    }
    let mut server_key = [0u8; 32];
    server_key.copy_from_slice(&payload[8..40]);

    // 2. Send FrameClientInfo (0x02)
    let info_val = match clean_token {
        Some(tok) => serde_json::json!({"version": 2, "canAckPings": true, "token": tok}),
        None => serde_json::json!({"version": 2, "canAckPings": true}),
    };
    let info_json = serde_json::to_vec(&info_val).map_err(|e| format!("DERP info JSON: {e}"))?;
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce).map_err(|e| format!("RNG error: {e}"))?;
    let sealed = nacl_box_seal(&info_json, &nonce, &server_key, keypair.secret_bytes())
        .map_err(|e| format!("DERP ServerKey invalid: {e}"))?;
    let mut client_info = Vec::with_capacity(32 + 24 + sealed.len());
    client_info.extend_from_slice(keypair.public_bytes());
    client_info.extend_from_slice(&nonce);
    client_info.extend_from_slice(&sealed);
    write_derp_frame(&mut io, FRAME_CLIENT_INFO, &client_info).await?;

    // 3. Read FrameServerInfo (0x03)
    let (ftype, payload) = tokio::time::timeout(DERP_CONNECT_TIMEOUT, read_derp_frame(&mut io))
        .await
        .map_err(|_| "DERP ServerInfo read timed out")??;
    if ftype != FRAME_SERVER_INFO || payload.len() < 24 + 16 {
        return Err(format!("unexpected DERP ServerInfo frame (type={ftype:#x})"));
    }
    let srv_nonce: [u8; 24] = payload[0..24].try_into().unwrap();
    let _server_info = nacl_box_open(&payload[24..], &srv_nonce, &server_key, keypair.secret_bytes())
        .map_err(|e| format!("DERP ServerInfo decrypt failed: {e}"))?;

    // 4. Mark home preference so DERP routes packets to us.
    write_derp_frame(&mut io, FRAME_NOTE_PREFERRED, &[u8::from(preferred)]).await?;

    Ok(DerpClientConn {
        io,
        server_key,
        cert_sha256,
        peer_ip,
    })
}

/// Probe a DERP or IP-DERP server: performs TCP + TLS + HTTP Upgrade + DERP v2
/// handshake + Ping/Pong RTT measurement and returns observed cert SHA-256.
pub async fn probe_derp_server(spec: &DerpServerSpec) -> DerpProbeResult {
    probe_derp_server_with_token(spec, None).await
}

pub async fn probe_derp_server_with_token(
    spec: &DerpServerSpec,
    derp_token: Option<&str>,
) -> DerpProbeResult {
    if spec.is_txt_discovery() {
        let resolved = match resolve_derp_servers(std::slice::from_ref(spec)).await {
            Ok(list) => list,
            Err(err) => {
                return DerpProbeResult {
                    ok: false,
                    url: spec.url.clone(),
                    rtt_ms: None,
                    server_key: None,
                    cert_sha256: None,
                    ip_derp: false,
                    error: Some(err),
                };
            }
        };
        let mut last_res = None;
        for candidate in &resolved {
            let res = Box::pin(probe_derp_server_with_token(candidate, derp_token)).await;
            if res.ok {
                return DerpProbeResult {
                    ok: true,
                    url: format!("{} -> {} ({} nodes)", spec.url, res.url, resolved.len()),
                    rtt_ms: res.rtt_ms,
                    server_key: res.server_key,
                    cert_sha256: res.cert_sha256,
                    ip_derp: res.ip_derp,
                    error: None,
                };
            }
            last_res = Some(res);
        }
        return last_res.unwrap_or_else(|| DerpProbeResult {
            ok: false,
            url: spec.url.clone(),
            rtt_ms: None,
            server_key: None,
            cert_sha256: None,
            ip_derp: false,
            error: Some("no reachable DERP server in TXT record".into()),
        });
    }
    let kp = DerpKeypair::generate();
    match connect_derp_client(spec, &kp, false, derp_token).await {
        Ok(mut conn) => {
            let mut ping = [0u8; 8];
            let _ = getrandom::fill(&mut ping);
            let ping_start = Instant::now();
            if let Err(err) = write_derp_frame(&mut conn.io, FRAME_PING, &ping).await {
                return DerpProbeResult {
                    ok: false,
                    url: spec.url.clone(),
                    rtt_ms: None,
                    server_key: Some(omt_common::models::format_derp_node_key(&conn.server_key)),
                    cert_sha256: conn.cert_sha256,
                    ip_derp: spec.ip_derp,
                    error: Some(format!("DERP ping write failed: {err}")),
                };
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            let pong_res: Result<u64, String> = loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break Err("DERP ping timed out waiting for pong".into());
                }
                match tokio::time::timeout(remaining, read_derp_frame(&mut conn.io)).await {
                    Ok(Ok((FRAME_PONG, payload))) if payload == ping => {
                        break Ok(ping_start.elapsed().as_millis() as u64);
                    }
                    Ok(Ok((FRAME_PING, payload))) => {
                        let _ = write_derp_frame(&mut conn.io, FRAME_PONG, &payload).await;
                    }
                    Ok(Ok((FRAME_RESTARTING, _))) => {
                        break Err("DERP server is restarting".into());
                    }
                    Ok(Ok((FRAME_KEEP_ALIVE | FRAME_HEALTH | FRAME_SERVER_INFO | FRAME_RECV_PACKET | FRAME_PEER_GONE | FRAME_PONG, _))) => {
                        continue;
                    }
                    Ok(Ok((other, _))) => {
                        tracing::debug!(frame_type = other, "ignoring unexpected DERP frame during probe");
                        continue;
                    }
                    Ok(Err(err)) => {
                        break Err(format!("DERP probe read failed: {err}"));
                    }
                    Err(_) => {
                        break Err("DERP ping timed out waiting for pong".into());
                    }
                }
            };
            match pong_res {
                Ok(rtt_ms) => DerpProbeResult {
                    ok: true,
                    url: spec.url.clone(),
                    rtt_ms: Some(rtt_ms),
                    server_key: Some(omt_common::models::format_derp_node_key(&conn.server_key)),
                    cert_sha256: conn.cert_sha256,
                    ip_derp: spec.ip_derp,
                    error: None,
                },
                Err(err) => DerpProbeResult {
                    ok: false,
                    url: spec.url.clone(),
                    rtt_ms: None,
                    server_key: Some(omt_common::models::format_derp_node_key(&conn.server_key)),
                    cert_sha256: conn.cert_sha256,
                    ip_derp: spec.ip_derp,
                    error: Some(err),
                },
            }
        }
        Err(err) => DerpProbeResult {
            ok: false,
            url: spec.url.clone(),
            rtt_ms: None,
            server_key: None,
            cert_sha256: None,
            ip_derp: spec.ip_derp,
            error: Some(err),
        },
    }
}
