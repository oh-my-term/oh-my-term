/// What this process knows, BEFORE it connects, about the holder whose
/// endpoint it is about to use (issue #16, old-holder compatibility).
///
/// Only `omtc` decides this — from the installation's own records and the
/// identity of the process they name (`runtime::holder_trust`). The client
/// code here takes it as given and never widens it: an entry that was told
/// nothing demands the proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderTrust {
    /// Nothing vouches for the peer. With a token to send, the peer proves
    /// it holds the token FIRST (the challenge round) — or nothing is sent.
    ProveFirst,
    /// The installation's records name a LIVE holder of this installation
    /// whose recorded HOLDER predates the proof round. Such a holder cannot
    /// prove anything; this build's clients greet it the way its own
    /// contemporaries did — token first — and say so
    /// ([`note_legacy_holder`]), once per process and holder.
    ///
    /// That permission is bound to ONE connection (issue #16, codex round
    /// 6): it names the loopback `endpoint` the holder was verified on and
    /// the process `instance` (creation time, as the platform counts it — a
    /// pid alone is recycled). The token goes first only on a socket whose
    /// peer is exactly that ([`legacy_greeting_allowed`]).
    VerifiedLegacyHolder {
        pid: u32,
        version: String,
        endpoint: std::net::SocketAddr,
        instance: u64,
    },
}

/// One IPv4 connection as the system's TCP table lists it (Windows:
/// `GetExtendedTcpTable`, class `TCP_TABLE_OWNER_PID_CONNECTIONS` — every
/// row carries both ends, the owning process and the connection's own
/// state, `dwState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpConnectionRow {
    pub local: std::net::SocketAddrV4,
    pub remote: std::net::SocketAddrV4,
    pub pid: u32,
    /// The connection's own state (`MIB_TCP_STATE_*`); only
    /// [`TCP_STATE_ESTABLISHED`] may vouch for the peer the client is
    /// writing to.
    pub state: u32,
}

/// `MIB_TCP_STATE_ESTAB`: the connection is established. A row in any
/// other state (a close in progress, a listener's cousin, half-open) names
/// a connection the client is NOT writing to — it must not vouch for the
/// holder (issue #16, codex round 7: the state used to be dropped on the
/// way out of the table, so no test could even say it).
pub const TCP_STATE_ESTABLISHED: u32 = 5;

/// Who owns the one connection a lookup asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionOwner {
    /// Exactly one established connection matches, owned by this process.
    One(u32),
    /// None does.
    Missing,
    /// More than one does — which of them is the peer cannot be told.
    Ambiguous,
}

/// The owner of the ESTABLISHED connection from `our_end` to `holder_end`:
/// the row the table itself marks established (`TCP_STATE_ESTABLISHED`)
/// whose local end is the holder's and whose remote end is ours. The state
/// is filtered FIRST, on the raw rows, before any end or owner is compared
/// — a close-in-progress row that happens to name both ends vouches for
/// nothing, and a stale row lying on top of the live one does not make the
/// lookup ambiguous. The pair of ends names one TCP connection, so one row
/// is the answer; anything else is nothing to go by. Both ends are
/// compared — a row with the holder's port but somebody else's address, or
/// the mirrored row of OUR socket (which we own), does not count.
pub fn owner_of_connection(
    rows: &[TcpConnectionRow],
    our_end: std::net::SocketAddrV4,
    holder_end: std::net::SocketAddrV4,
) -> ConnectionOwner {
    let mut owners = rows
        .iter()
        .filter(|row| row.state == TCP_STATE_ESTABLISHED)
        .filter(|row| row.local == holder_end && row.remote == our_end)
        .map(|row| row.pid);
    match (owners.next(), owners.next()) {
        (Some(pid), None) => ConnectionOwner::One(pid),
        (None, _) => ConnectionOwner::Missing,
        (Some(_), Some(_)) => ConnectionOwner::Ambiguous,
    }
}

/// What the socket a client is about to greet on says about its peer, read
/// AFTER connecting, from the socket itself and the system's table
/// ([`peer_facts_of`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerFacts {
    /// The address the socket is connected to (`peer_addr`).
    pub endpoint: std::net::SocketAddr,
    /// Owner of the ESTABLISHED connection from our end to the peer's.
    pub owner: ConnectionOwner,
    /// Creation time of the owner process as it is NOW; `None` when it
    /// cannot be read.
    pub instance_now: Option<u64>,
}

/// THE rule for the old, token-first greeting, the same at every entry —
/// the transport / attach connection, the session list and the synchronous
/// probe (issue #16, codex round 6): allowed only for a holder the
/// installation vouched for BEFORE the connection AND whose verified
/// identity is the process at the other end of THIS connection. The
/// socket is connected to the verified endpoint; the system's table shows
/// exactly one established connection between the two ends, owned by the
/// verified pid; and that pid is still the same process instance (same
/// creation time) as when it was verified. Anything else — no facts, a
/// peer elsewhere, the row missing or ambiguous, another owner, a recycled
/// pid — proves first, and a holder that cannot prove gets no token.
pub fn legacy_greeting_allowed(trust: &HolderTrust, peer: Option<&PeerFacts>) -> bool {
    let HolderTrust::VerifiedLegacyHolder {
        pid,
        endpoint,
        instance,
        ..
    } = trust
    else {
        return false;
    };
    let Some(peer) = peer else {
        return false;
    };
    peer.endpoint == *endpoint
        && peer.owner == ConnectionOwner::One(*pid)
        && peer.instance_now == Some(*instance)
}

/// IPv4 only: the product's holder binds `127.0.0.1` and its clients
/// connect to `127.0.0.1`, so an IPv6 peer is not a combination this build
/// makes — such a socket has no facts, and no facts never allow the old
/// greeting.
#[cfg(windows)]
fn ipv4(addr: std::net::SocketAddr) -> Option<std::net::SocketAddrV4> {
    match addr {
        std::net::SocketAddr::V4(addr) => Some(addr),
        std::net::SocketAddr::V6(_) => None,
    }
}

/// [`PeerFacts`] for a socket connected from `our_end` to `endpoint`.
/// Windows reads the system's table and the owner's creation time; nothing
/// is inferred. `None` wherever a fact cannot be read, and on platforms
/// without the table — the old greeting needs all three.
#[cfg(windows)]
pub fn peer_facts(our_end: std::net::SocketAddr, endpoint: std::net::SocketAddr) -> Option<PeerFacts> {
    let (our_end, endpoint_v4) = (ipv4(our_end)?, ipv4(endpoint)?);
    let rows = connection_rows()?;
    let owner = owner_of_connection(&rows, our_end, endpoint_v4);
    let instance_now = match owner {
        ConnectionOwner::One(pid) => process_instance(pid),
        _ => None,
    };
    Some(PeerFacts {
        endpoint,
        owner,
        instance_now,
    })
}

#[cfg(not(windows))]
pub fn peer_facts(_our_end: std::net::SocketAddr, _endpoint: std::net::SocketAddr) -> Option<PeerFacts> {
    None
}

/// [`peer_facts`] on a connected loopback stream, with its two ends.
#[cfg(windows)]
pub async fn peer_facts_of(stream: &tokio::net::TcpStream) -> Option<PeerFacts> {
    let our_end = stream.local_addr().ok()?;
    let endpoint = stream.peer_addr().ok()?;
    // The table and process lookups are short blocking calls.
    tokio::task::spawn_blocking(move || peer_facts(our_end, endpoint))
        .await
        .ok()
        .flatten()
}

/// [`peer_facts`] on a connected loopback stream, with its two ends (the
/// synchronous probe's socket).
pub fn peer_facts_of_blocking(stream: &std::net::TcpStream) -> Option<PeerFacts> {
    let our_end = stream.local_addr().ok()?;
    let endpoint = stream.peer_addr().ok()?;
    peer_facts(our_end, endpoint)
}

/// Whether ANY IPv4 socket is currently in `LISTEN` on `127.0.0.1:port` (or
/// `0.0.0.0:port`). Used on Windows after a `ConnectionRefused` probe of a
/// recorded `pty.port` to distinguish a stale port file left behind by a
/// terminated/crashed/rebooted holder (`Some(false)`) from a live holder whose
/// listen backlog is momentarily saturated (`Some(true)`). Returns `None` if
/// the OS table cannot be read (fail closed).
#[cfg(windows)]
pub fn is_loopback_port_listening(port: u16) -> Option<bool> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let mut size: u32 = 0;
    let first_status = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first_status != ERROR_INSUFFICIENT_BUFFER && first_status != NO_ERROR {
        return None;
    }
    if size == 0 {
        return None;
    }
    let mut buffer = vec![0u32; (size as usize).div_ceil(4) + 256];
    size = (buffer.len() * 4) as u32;
    let status = unsafe {
        GetExtendedTcpTable(
            buffer.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if status != NO_ERROR || size as usize > buffer.len() * 4 {
        return None;
    }
    if (size as usize) < std::mem::size_of::<u32>() {
        return None;
    }
    let table = unsafe { &*(buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>()) };
    let rows = unsafe {
        std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize)
    };
    let found = rows.iter().any(|row| {
        let addr = std::net::Ipv4Addr::from(u32::from_be(row.dwLocalAddr));
        let local_port = u16::from_be((row.dwLocalPort & 0xffff) as u16);
        local_port == port && (addr == std::net::Ipv4Addr::LOCALHOST || addr.is_unspecified())
    });
    Some(found)
}

#[cfg(not(windows))]
pub fn is_loopback_port_listening(_port: u16) -> Option<bool> {
    None
}

/// Every IPv4 connection the system's table lists, with both ends, the
/// owning process and the connection's OWN state ([`TcpConnectionRow`]).
/// The state is kept: which rows say ESTABLISHED is the match's business
/// ([`owner_of_connection`]), not the reader's. `None` when the table
/// cannot be read (or grew between the two calls — a retry, i.e. the next
/// connection, sees it).
#[cfg(windows)]
fn connection_rows() -> Option<Vec<TcpConnectionRow>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let mut size: u32 = 0;
    // The first call only asks how large the table is.
    // SAFETY: plain Win32 calls; out-pointers to live locals, the buffer is
    // at least `size` bytes long and outlives the call.
    unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        );
    }
    if size == 0 {
        return Some(Vec::new());
    }
    // u32-aligned (the table is all u32 fields), with room for connections
    // that appear between the two calls.
    let mut buffer = vec![0u32; (size as usize).div_ceil(4) + 1024];
    size = (buffer.len() * 4) as u32;
    let status = unsafe {
        GetExtendedTcpTable(
            buffer.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        )
    };
    if status != 0 || size as usize > buffer.len() * 4 {
        return None;
    }
    // SAFETY: a successful call filled `buffer` with a `MIB_TCPTABLE_OWNER_PID`
    // — `dwNumEntries` followed by that many rows — aligned like the buffer.
    let table = unsafe { &*(buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>()) };
    let rows = unsafe {
        std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize)
    };
    // Addresses and ports are in network byte order; the port in the low 16 bits.
    let address = |raw: u32| std::net::Ipv4Addr::from(u32::from_be(raw));
    let port = |raw: u32| u16::from_be((raw & 0xffff) as u16);
    Some(
        rows.iter()
            .map(|row| TcpConnectionRow {
                local: std::net::SocketAddrV4::new(address(row.dwLocalAddr), port(row.dwLocalPort)),
                remote: std::net::SocketAddrV4::new(
                    address(row.dwRemoteAddr),
                    port(row.dwRemotePort),
                ),
                pid: row.dwOwningPid,
                state: row.dwState,
            })
            .collect(),
    )
}

/// What tells a process instance apart from the next one that gets the
/// same pid: its creation time, as the platform counts it (Windows
/// `GetProcessTimes`; Linux the start time from `/proc/<pid>/stat`, the
/// same number `omtc::runtime::process_start_ticks` pins holders by).
/// `None` when it cannot be read.
#[cfg(windows)]
pub fn process_instance(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls; out-pointers to live locals, and every
    // handle that is opened is closed.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let zero = || FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero(), zero(), zero(), zero());
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

#[cfg(target_os = "linux")]
pub fn process_instance(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens — fields resume after the LAST ')';
    // starttime (field 22) is the 20th after the state (field 3).
    let after = stat.rsplit_once(')')?.1;
    after
        .split_whitespace()
        .nth(19)
        .and_then(|field| field.parse().ok())
}

/// 内核签发的进程标识。用只读的 Mach 名称端口获取，无需控制目标任务。
#[cfg(target_os = "macos")]
pub fn process_audit_token(pid: u32) -> Option<[u32; 8]> {
    const TASK_AUDIT_TOKEN: libc::task_flavor_t = 15;
    unsafe extern "C" {
        static mach_task_self_: libc::mach_port_t;
        fn task_name_for_pid(
            task: libc::mach_port_t,
            pid: libc::pid_t,
            name: *mut libc::mach_port_t,
        ) -> libc::kern_return_t;
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    let number = libc::pid_t::try_from(pid).ok().filter(|n| *n > 0)?;
    let mut port = 0;
    let mut token = [0u32; 8];
    let mut count = token.len() as u32;
    // task_info 按 32 位字计数，取得的端口即使读取失败也要释放。
    let result = unsafe {
        let me = mach_task_self_;
        if task_name_for_pid(me, number, &mut port) != 0 {
            return None;
        }
        let status = libc::task_info(port, TASK_AUDIT_TOKEN, token.as_mut_ptr().cast(), &mut count);
        mach_port_deallocate(me, port);
        status
    };
    (result == 0 && count == token.len() as u32 && token[5] == pid).then_some(token)
}

#[cfg(target_os = "macos")]
pub fn process_instance(pid: u32) -> Option<u64> {
    // pidversion 在复用进程号时变化。ps 的启动时间只精确到秒。
    Some(u64::from(process_audit_token(pid)?[7]))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn process_instance(_pid: u32) -> Option<u64> {
    None
}

/// Whether [`process_instance`] can answer on this platform at all: the
/// instance is readable on Linux, Windows, and macOS, so a `None` there means a
/// failed read; elsewhere there is no reader and `None` means "never" —
/// a re-check that wants the instance must know the difference
/// (issue #16, codex round 7).
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn process_instance_supported() -> bool {
    true
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn process_instance_supported() -> bool {
    false
}
