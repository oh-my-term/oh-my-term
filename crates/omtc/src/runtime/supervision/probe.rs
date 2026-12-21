use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderProbe {
    Ready,
    /// The endpoint is absent or the OS confirms that no listener owns it.
    ListenerGone,
    /// Inconclusive. A busy holder may still own live sessions.
    NoAnswer,
}

const HOLDER_PROBE_BACKOFF_MS: [u64; 2] = [200, 400];

pub(in crate::runtime) fn probe_with_retry(mut probe: impl FnMut() -> HolderProbe) -> HolderProbe {
    let mut last = probe();
    for wait_ms in HOLDER_PROBE_BACKOFF_MS {
        if last != HolderProbe::NoAnswer {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        last = probe();
    }
    last
}

pub(in crate::runtime) fn probe_holder_with_retry(sock_path: &std::path::Path) -> HolderProbe {
    probe_with_retry(|| probe_holder_once(sock_path))
}

/// A successor can publish a new endpoint while restart waits for the old holder.
pub(crate) fn probe_holder_endpoint() -> HolderProbe {
    probe_holder_with_retry(&holder::holder_socket_path())
}

/// The holder publishes its PID before it binds the endpoint.
pub(in crate::runtime) const HOLDER_START_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Treat future timestamps as fresh if the wall clock moved backwards.
pub(in crate::runtime) fn record_age(path: &std::path::Path) -> Option<std::time::Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        std::time::SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default(),
    )
}

pub(in crate::runtime) fn holder_record_is_starting(age: Option<std::time::Duration>) -> bool {
    age.is_some_and(|age| age < HOLDER_START_GRACE)
}

pub(in crate::runtime) fn wait_out_startup_grace(sock_path: &std::path::Path) -> HolderProbe {
    let deadline = std::time::Instant::now() + HOLDER_START_GRACE;
    loop {
        let probe = probe_holder_once(sock_path);
        if probe == HolderProbe::Ready || std::time::Instant::now() >= deadline {
            return probe;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A refused or missing Unix socket endpoint means no listener owns the
/// recorded path. Any other connect failure is inconclusive and must never
/// be read as "the holder is gone".
#[cfg(unix)]
fn probe_from_connect_error(e: &std::io::Error) -> HolderProbe {
    match e.kind() {
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound => {
            HolderProbe::ListenerGone
        }
        _ => HolderProbe::NoAnswer,
    }
}

/// Broadcasts before list_result consume the same deadline as the reply.
#[cfg(any(test, unix, windows))]
const PROBE_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(any(test, unix, windows))]
pub(in crate::runtime) fn read_list_answer<R: std::io::BufRead>(
    reader: &mut R,
    arm_read_timeout: &mut dyn FnMut(std::time::Duration) -> std::io::Result<()>,
) -> HolderProbe {
    read_list_answer_until(
        reader,
        arm_read_timeout,
        std::time::Instant::now() + PROBE_ANSWER_DEADLINE,
    )
}

/// A session list includes previews and can exceed the handshake frame limit.
#[cfg(any(test, unix, windows))]
pub(in crate::runtime) const MAX_LIST_LINE_BYTES: usize = 1024 * 1024;

#[cfg(any(test, unix, windows))]
pub(in crate::runtime) fn read_list_answer_until<R: std::io::BufRead>(
    reader: &mut R,
    arm_read_timeout: &mut dyn FnMut(std::time::Duration) -> std::io::Result<()>,
    deadline: std::time::Instant,
) -> HolderProbe {
    loop {
        if std::time::Instant::now() >= deadline {
            return HolderProbe::NoAnswer;
        }
        let line = match read_list_line(reader, deadline, arm_read_timeout) {
            Ok(line) => line,
            Err(_) => return HolderProbe::NoAnswer,
        };
        if std::time::Instant::now() >= deadline {
            return HolderProbe::NoAnswer;
        }
        match serde_json::from_str::<omtc_lib::holder::HolderMessage>(&line) {
            Ok(message) if message.msg_type == "list_result" => return HolderProbe::Ready,
            Ok(message) if message.msg_type == "error" => return HolderProbe::NoAnswer,
            Ok(_) => continue,
            Err(_) => return HolderProbe::NoAnswer,
        }
    }
}

/// Check the deadline between reads so trickled bytes cannot extend it.
#[cfg(any(test, unix, windows))]
fn read_list_line<R: std::io::BufRead>(
    reader: &mut R,
    deadline: std::time::Instant,
    arm_read_timeout: &mut dyn FnMut(std::time::Duration) -> std::io::Result<()>,
) -> std::io::Result<String> {
    use std::io::ErrorKind;
    let too_long = || {
        std::io::Error::new(
            ErrorKind::InvalidData,
            "the holder's list reply line exceeds the probe's cap",
        )
    };
    let past_deadline = || {
        std::io::Error::new(
            ErrorKind::TimedOut,
            "the holder did not answer the list before the probe's deadline",
        )
    };
    let mut bytes = Vec::new();
    loop {
        if bytes.len() > MAX_LIST_LINE_BYTES {
            return Err(too_long());
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(past_deadline());
        }
        // The read may block for at most what is left of the total budget.
        arm_read_timeout(PROBE_IO_TIMEOUT.min(deadline - now))?;
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                // Nothing at all within the first read's budget: the
                // answer is not coming. A frame that has begun may keep
                // trickling, but only until the deadline.
                if bytes.is_empty() {
                    return Err(error);
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "the connection ended before the holder's reply line did",
            ));
        }
        let in_line = available
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(available.len(), |newline| newline + 1);
        // One byte of slack past the cap, so an over-long line is DETECTED
        // rather than silently cut off; what is past this frame stays in
        // the reader.
        let take = in_line.min(MAX_LIST_LINE_BYTES + 1 - bytes.len());
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if bytes.last() == Some(&b'\n') {
            break;
        }
    }
    if std::time::Instant::now() >= deadline {
        return Err(past_deadline());
    }
    if bytes.len() > MAX_LIST_LINE_BYTES {
        return Err(too_long());
    }
    String::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(ErrorKind::InvalidData, "the holder's reply line is not UTF-8")
    })
}

#[cfg(any(test, unix, windows))]
pub(in crate::runtime) const PROBE_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Unreadable records and refused connections alone do not prove listener loss.
#[cfg(any(test, windows))]
pub(crate) fn probe_port_file(port_path: &std::path::Path) -> HolderProbe {
    probe_port_file_with(port_path, omtc_lib::uds_client::peer_facts_of_blocking)
}

/// [`probe_port_file`] with the way the connected socket's peer is read
/// supplied by the caller (the production one is the system's TCP table; a
/// test can state what the table would say).
#[cfg(any(test, windows))]
pub(in crate::runtime) fn probe_port_file_with(
    port_path: &std::path::Path,
    peer_of: impl Fn(&std::net::TcpStream) -> Option<omtc_lib::uds_client::PeerFacts>,
) -> HolderProbe {
    probe_port_file_with_listener_check(
        port_path,
        peer_of,
        omtc_lib::uds_client::is_loopback_port_listening,
    )
}

#[cfg(any(test, windows))]
pub(in crate::runtime) fn probe_port_file_with_listener_check(
    port_path: &std::path::Path,
    peer_of: impl Fn(&std::net::TcpStream) -> Option<omtc_lib::uds_client::PeerFacts>,
    is_listening: impl Fn(u16) -> Option<bool>,
) -> HolderProbe {
    let content = match std::fs::read_to_string(port_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return HolderProbe::ListenerGone;
        }
        Err(_) => return HolderProbe::NoAnswer,
    };
    // The record must carry its token: without
    // one nothing on that port can be told apart from the holder, so the
    // endpoint is not probed at all — "no answer", never "ready".
    // Exception: if the first line is a valid port and the OS TCP table proves
    // NO socket is listening on that port (`Some(false)`), a stale legacy
    // pre-token `pty.port` left by an interrupted upgrade/reboot can self-heal.
    let Ok(record) = omtc_lib::uds_client::parse_holder_port_record(&content) else {
        if let Some(port) = content
            .lines()
            .next()
            .and_then(|line| line.trim().parse::<u16>().ok())
            && port > 0
            && is_listening(port) == Some(false)
        {
            return HolderProbe::ListenerGone;
        }
        return HolderProbe::NoAnswer;
    };
    let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, record.port));
    // On Windows loopback, connecting to a closed port retries SYN for ~1-2s
    // before returning WSAECONNREFUSED, so a 200ms connect_timeout surfaces as
    // `TimedOut` rather than `ConnectionRefused`. Consult the OS TCP listener
    // table on BOTH `ConnectionRefused` and `TimedOut`: a live holder (even
    // with a saturated listen backlog) reports `Some(true)` -> `NoAnswer`,
    // while a stale `pty.port` with no listener reports `Some(false)` ->
    // `ListenerGone`.
    let stream =
        match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200)) {
            Ok(stream) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::TimedOut
                ) && is_listening(record.port) == Some(false) =>
            {
                return HolderProbe::ListenerGone;
            }
            Err(_) => return HolderProbe::NoAnswer,
        };
    probe_port_stream_with(stream, &record, peer_of)
}

/// Verify identity and protocol on the same connection.
#[cfg(any(test, windows))]
pub(in crate::runtime) fn probe_port_stream_with(
    stream: std::net::TcpStream,
    record: &omtc_lib::uds_client::HolderPortRecord,
    peer_of: impl Fn(&std::net::TcpStream) -> Option<omtc_lib::uds_client::PeerFacts>,
) -> HolderProbe {
    if stream.set_write_timeout(Some(PROBE_IO_TIMEOUT)).is_err() {
        return HolderProbe::NoAnswer;
    }
    // Winsock timeouts must be applied to the handle that performs the read.
    let mut writer = &stream;
    let mut reader = std::io::BufReader::new(&stream);
    // Only a locally verified legacy holder can receive the token without proof.
    let records = holder_records();
    let endpoint = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, record.port));
    let trust = holder_trust_for(records.pid, records.version, Some(endpoint));
    // The listening PID may differ from the owner of this connection.
    let peer = peer_of(&stream);
    match &trust {
        HolderTrust::VerifiedLegacyHolder { pid, version, .. }
            if omtc_lib::uds_client::legacy_greeting_allowed(&trust, peer.as_ref()) =>
        {
            let Ok(auth) = omtc_lib::uds_client::legacy_auth_line(&record.token) else {
                return HolderProbe::NoAnswer;
            };
            if std::io::Write::write_all(&mut writer, auth.as_bytes()).is_err() {
                return HolderProbe::NoAnswer;
            }
            omtc_lib::uds_client::note_legacy_holder(*pid, version);
        }
        _ => {
            if let HolderTrust::VerifiedLegacyHolder { endpoint, .. } = &trust {
                tracing::warn!("unverified holder connection to {endpoint} ({peer:?}), requesting proof");
            }
            if omtc_lib::uds_client::prove_holder_then_auth_blocking(
                &mut writer,
                &mut reader,
                &record.token,
                &mut |wait| stream.set_read_timeout(Some(wait)),
            )
            .is_err()
            {
                return HolderProbe::NoAnswer;
            }
        }
    }
    // The handshake leaves its LAST armed value on the socket — maybe a
    // few ms of budget. The reply below is another exchange: give it the
    // normal bound again, or do not wait for it at all.
    if stream.set_read_timeout(Some(PROBE_IO_TIMEOUT)).is_err() {
        return HolderProbe::NoAnswer;
    }
    let list_msg = match serde_json::to_string(&omtc_lib::holder::HolderMessage {
        msg_type: "list".into(),
        ..Default::default()
    }) {
        Ok(msg) => msg + "\n",
        Err(_) => return HolderProbe::NoAnswer,
    };
    if std::io::Write::write_all(&mut writer, list_msg.as_bytes()).is_err() {
        return HolderProbe::NoAnswer;
    }
    read_list_answer(&mut reader, &mut |wait| stream.set_read_timeout(Some(wait)))
}

/// Bool form of [`probe_port_file`] for the tests (the production probe
/// path goes through the tri-state `probe_holder_once`).
#[cfg(test)]
pub(in crate::runtime) fn holder_port_file_ready(port_path: &std::path::Path) -> bool {
    probe_port_file(port_path) == HolderProbe::Ready
}

#[cfg(unix)]
fn probe_unix_socket(sock_path: &std::path::Path) -> HolderProbe {
    let stream = match std::os::unix::net::UnixStream::connect(sock_path) {
        Ok(stream) => stream,
        Err(e) => return probe_from_connect_error(&e),
    };
    probe_unix_stream(stream)
}

#[cfg(unix)]
pub(in crate::runtime) fn probe_unix_stream(mut stream: std::os::unix::net::UnixStream) -> HolderProbe {
    if stream.set_read_timeout(Some(PROBE_IO_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(PROBE_IO_TIMEOUT)).is_err()
    {
        return HolderProbe::NoAnswer;
    }
    let list_msg = match serde_json::to_string(&omtc_lib::holder::HolderMessage {
        msg_type: "list".into(),
        ..Default::default()
    }) {
        Ok(msg) => msg + "\n",
        Err(_) => return HolderProbe::NoAnswer,
    };
    if std::io::Write::write_all(&mut stream, list_msg.as_bytes()).is_err() {
        return HolderProbe::NoAnswer;
    }
    let mut reader = std::io::BufReader::new(&stream);
    read_list_answer(&mut reader, &mut |wait| {
        let result = stream.set_read_timeout(Some(wait));
        // Darwin rejects SO_RCVTIMEO after peer close, even with unread replies.
        // Drain without blocking so that the original deadline still applies.
        #[cfg(target_os = "macos")]
        if let Err(error) = &result
            && error.raw_os_error() == Some(libc::EINVAL)
        {
            return stream.set_nonblocking(true);
        }
        result
    })
}

pub(in crate::runtime) fn probe_holder_once(sock_path: &std::path::Path) -> HolderProbe {
    #[cfg(unix)]
    {
        probe_unix_socket(sock_path)
    }
    #[cfg(windows)]
    {
        probe_port_file(&sock_path.with_extension("port"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = sock_path;
        HolderProbe::NoAnswer
    }
}

pub(in crate::runtime) fn holder_ipc_ready(sock_path: &std::path::Path) -> bool {
    probe_holder_once(sock_path) == HolderProbe::Ready
}

/// Resume must leave an unresponsive holder and its sessions intact.
pub(crate) fn probe_holder_safely() -> Result<(), String> {
    match is_holder_running() {
        Some(pid) => {
            let sock_path = holder::holder_socket_path();
            if holder_ipc_ready(&sock_path) {
                Ok(())
            } else {
                Err(format!(
                    "holder (pid {pid}) is not answering IPC — it may be busy; \
                     not touching it. Run `omtc restart` to force a rebuild if needed"
                ))
            }
        }
        None => Ok(()), // no holder: a fresh one starts normally
    }
}

pub(crate) fn daemon_holder_runtime_ready() -> bool {
    is_holder_running().is_some() && holder_ipc_ready(&holder::holder_socket_path())
}

/// Recovery checks the endpoint even when the PID record is unreadable.
pub(crate) fn holder_endpoint_answers() -> bool {
    holder_ipc_ready(&holder::holder_socket_path())
}
