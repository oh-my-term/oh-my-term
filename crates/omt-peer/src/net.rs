//! Direct-TCP transport and local address enumeration (design §4.2, §5.1).
//!
//! Every frame is prefixed with a 4-byte big-endian length. Reads are
//! synchronous and happen only when the engine asks for the next frame, so a
//! slow receiver applies backpressure through the TCP receive window instead
//! of buffering an unbounded queue.

use crate::handshake::FrameIo;
use crate::{PeerError, Result, MAX_FRAME_LEN};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Big-endian length prefix of every direct-TCP frame.
pub const TCP_FRAME_PREFIX_LEN: usize = 4;
/// Handshake messages are far below the transport frame cap; this bound keeps
/// a malicious peer from making us allocate arbitrarily before the first
/// authenticated frame.
pub const MAX_HANDSHAKE_MESSAGE_LEN: usize = 64 * 1024;

/// Rank a few known routes by their TCP setup time. Send no application
/// frames and keep the open sockets for the normal authenticated handshake.
/// A slow route remains eligible for the caller's regular dial timeout.
pub fn sample_tcp_routes(addresses: &[SocketAddr]) -> Vec<(SocketAddr, DirectTcpTransport)> {
    const MAX_ROUTES: usize = 4;
    const SAMPLE_TIMEOUT: Duration = Duration::from_millis(300);
    if addresses.len() < 2 {
        return Vec::new();
    }
    let mut samples = std::thread::scope(|scope| {
        let probes: Vec<_> = addresses
            .iter()
            .copied()
            .take(MAX_ROUTES)
            .filter_map(|address| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let start = Instant::now();
                        let transport = DirectTcpTransport::connect(address, SAMPLE_TIMEOUT).ok()?;
                        Some((start.elapsed(), address, transport))
                    })
                    .ok()
            })
            .collect();
        probes
            .into_iter()
            .filter_map(|probe| probe.join().ok().flatten())
            .collect::<Vec<_>>()
    });
    samples.sort_by_key(|(elapsed, _, _)| *elapsed);
    samples
        .into_iter()
        .map(|(_, address, transport)| (address, transport))
        .collect()
}

/// Partial frame state. The engine's reader uses a 1 s socket read timeout as
/// a tick for its idle/auth deadlines, so a frame that straddles a timeout
/// must resume where it stopped — losing the consumed bytes would make the
/// next call parse body data as the next frame's length header.
enum ReadState {
    Header {
        buf: [u8; TCP_FRAME_PREFIX_LEN],
        got: usize,
    },
    Body {
        len: usize,
        buf: Vec<u8>,
        got: usize,
    },
}

impl Default for ReadState {
    fn default() -> Self {
        ReadState::Header {
            buf: [0u8; TCP_FRAME_PREFIX_LEN],
            got: 0,
        }
    }
}

pub struct DirectTcpTransport {
    stream: TcpStream,
    read_state: ReadState,
    /// Absolute deadline for the current frame, if the caller set one. The
    /// handshake uses it so a peer that trickles one byte per socket timeout
    /// cannot hold the connection (and its worker slot) open forever.
    read_deadline: Option<std::time::Instant>,
}

impl DirectTcpTransport {
    /// Connect with a bounded timeout. `TCP_NODELAY` is enabled so control frames are not delayed by
    /// Nagle while a file chunk is in flight.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        Self::from_stream(stream)
    }

    pub fn from_stream(stream: TcpStream) -> Result<Self> {
        // Accepted sockets can inherit the listener's nonblocking flag
        // on Darwin/BSD. Frame reads rely on blocking I/O and deadlines.
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            read_state: ReadState::default(),
            read_deadline: None,
        })
    }

    /// Bound the current and following frames by an absolute wall-clock
    /// deadline. Set the next phase's socket timeout after clearing it.
    pub fn set_read_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.read_deadline = deadline;
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(deadline) = self.read_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "frame read deadline exceeded",
                ));
            }
            self.stream.set_read_timeout(Some(remaining))?;
        }
        self.stream.read(buf)
    }

    /// Clone the socket handle so the reader and writer threads each own one.
    pub fn try_clone(&self) -> Result<Self> {
        Self::from_stream(self.stream.try_clone()?)
    }

    pub fn peer_addr(&self) -> Result<SocketAddr> {
        Ok(self.stream.peer_addr()?)
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.stream.local_addr()?)
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        Ok(self.stream.set_read_timeout(timeout)?)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        Ok(self.stream.set_write_timeout(timeout)?)
    }

    /// Write one length-prefixed frame.
    pub fn write_frame(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Err(PeerError::Protocol("refusing to write an empty frame"));
        }
        if bytes.len() > MAX_FRAME_LEN {
            return Err(PeerError::Protocol("frame exceeds the transport cap"));
        }
        let len = u32::try_from(bytes.len())
            .map_err(|_| PeerError::Protocol("frame length does not fit u32"))?;
        self.stream.write_all(&len.to_be_bytes())?;
        self.stream.write_all(bytes)?;
        self.stream.flush()?;
        Ok(())
    }

    /// Read one length-prefixed frame, refusing anything above `max`.
    /// Partial reads survive a read timeout: state is kept in the transport.
    pub fn read_frame(&mut self, max: usize) -> Result<Vec<u8>> {
        let max = max.min(MAX_FRAME_LEN);
        loop {
            match std::mem::take(&mut self.read_state) {
                ReadState::Header {
                    mut buf,
                    mut got,
                } => {
                    while got < TCP_FRAME_PREFIX_LEN {
                        match self.read_chunk(&mut buf[got..]) {
                            Ok(0) => {
                                return Err(PeerError::Io(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    "peer closed the connection",
                                )))
                            }
                            Ok(n) => got += n,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::Interrupted =>
                            {
                                continue
                            }
                            Err(error) => {
                                self.read_state = ReadState::Header { buf, got };
                                return Err(PeerError::Io(error));
                            }
                        }
                    }
                    let len = u32::from_be_bytes(buf) as usize;
                    if len == 0 {
                        return Err(PeerError::Protocol("peer sent an empty frame"));
                    }
                    if len > max {
                        return Err(PeerError::Protocol("frame exceeds the negotiated cap"));
                    }
                    self.read_state = ReadState::Body {
                        len,
                        buf: vec![0u8; len],
                        got: 0,
                    };
                }
                ReadState::Body {
                    len,
                    mut buf,
                    mut got,
                } => {
                    while got < len {
                        match self.read_chunk(&mut buf[got..]) {
                            Ok(0) => {
                                return Err(PeerError::Io(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    "peer closed the connection",
                                )))
                            }
                            Ok(n) => got += n,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::Interrupted =>
                            {
                                continue
                            }
                            Err(error) => {
                                self.read_state = ReadState::Body { len, buf, got };
                                return Err(PeerError::Io(error));
                            }
                        }
                    }
                    return Ok(buf);
                }
            }
        }
    }
}

/// Independent read/write handle to the same socket. Both halves may live in
/// different threads; TCP itself serialises the two directions.
pub trait FrameChannel: Send {
    fn read_frame(&mut self, max: usize) -> Result<Vec<u8>>;
    fn write_frame(&mut self, bytes: &[u8]) -> Result<()>;

    /// A duplicate handle that can shut the underlying connection down from
    /// another thread (`PeerConnection::disconnect`). In-memory test channels
    /// keep the default `None`.
    fn shutdown_handle(&self) -> Option<Box<dyn FrameChannel>> {
        None
    }

    /// Close the underlying connection for both directions.
    fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

impl FrameChannel for DirectTcpTransport {
    fn read_frame(&mut self, max: usize) -> Result<Vec<u8>> {
        DirectTcpTransport::read_frame(self, max)
    }

    fn write_frame(&mut self, bytes: &[u8]) -> Result<()> {
        DirectTcpTransport::write_frame(self, bytes)
    }

    fn shutdown_handle(&self) -> Option<Box<dyn FrameChannel>> {
        self.try_clone()
            .ok()
            .map(|clone| Box::new(clone) as Box<dyn FrameChannel>)
    }

    fn shutdown(&self) -> Result<()> {
        match self.stream.shutdown(std::net::Shutdown::Both) {
            // Already gone: the desired end state.
            Err(error) if error.kind() == std::io::ErrorKind::NotConnected => Ok(()),
            other => other.map_err(PeerError::from),
        }
    }
}

impl FrameIo for DirectTcpTransport {
    fn write_message(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_frame(bytes)
    }

    fn read_message(&mut self, max: usize) -> Result<Vec<u8>> {
        loop {
            match self.read_frame(max) {
                Err(PeerError::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) && self.read_deadline.is_some() =>
                {
                    if self.read_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "frame read deadline exceeded",
                        ).into());
                    }
                }
                result => return result,
            }
        }
    }
}

/// IPv4 and IPv6 listeners with `IPV6_V6ONLY` so the two families never
/// shadow each other (§4.2.1). Each family may end up on a different port;
/// callers must pair every advertised address with the port of its family.
pub struct DirectTcpListener {
    v4: Option<TcpListener>,
    v6: Option<TcpListener>,
    port_v4: Option<u16>,
    port_v6: Option<u16>,
}

impl DirectTcpListener {
    /// Bind `0.0.0.0` and `[::]`. `preferred` is tried for both families
    /// first; on conflict (or `None`) an ephemeral port is used. At least one
    /// family must bind successfully.
    pub fn bind(preferred: Option<u16>) -> Result<Self> {
        let v4 = bind_v4(preferred)?;
        let port_v4 = v4.as_ref().map(|l| l.local_addr().map(|a| a.port())).transpose()?;
        let wanted_v6 = preferred.or(port_v4);
        let v6 = bind_v6(wanted_v6)?.or_else(|| {
            if wanted_v6.is_some() {
                bind_v6(None).ok().flatten()
            } else {
                None
            }
        });
        let port_v6 = v6.as_ref().map(|l| l.local_addr().map(|a| a.port())).transpose()?;
        if v4.is_none() && v6.is_none() {
            return Err(PeerError::Other("peer listener failed to bind any address family".into()));
        }
        Ok(Self {
            v4,
            v6,
            port_v4,
            port_v6,
        })
    }

    pub fn port_v4(&self) -> Option<u16> {
        self.port_v4
    }

    pub fn port_v6(&self) -> Option<u16> {
        self.port_v6
    }

    pub fn accept_v4(&self) -> Result<DirectTcpTransport> {
        let listener = self
            .v4
            .as_ref()
            .ok_or(PeerError::Other("no IPv4 listener".into()))?;
        let (stream, _) = listener.accept()?;
        DirectTcpTransport::from_stream(stream)
    }

    pub fn accept_v6(&self) -> Result<DirectTcpTransport> {
        let listener = self
            .v6
            .as_ref()
            .ok_or(PeerError::Other("no IPv6 listener".into()))?;
        let (stream, _) = listener.accept()?;
        DirectTcpTransport::from_stream(stream)
    }

    /// Advertised addresses paired with their own family's real port.
    pub fn local_addrs(&self) -> Vec<LocalListenAddr> {
        list_local_listen_addrs(self.port_v4, self.port_v6)
    }

    /// Non-blocking mode for the poll-based accept loops used by the desktop
    /// service (so it can be stopped without closing the socket from another
    /// thread).
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        if let Some(listener) = &self.v4 {
            listener.set_nonblocking(nonblocking)?;
        }
        if let Some(listener) = &self.v6 {
            listener.set_nonblocking(nonblocking)?;
        }
        Ok(())
    }

    /// `Ok(None)` means no pending connection right now (non-blocking mode).
    pub fn try_accept_v4(&self) -> Result<Option<DirectTcpTransport>> {
        let listener = self
            .v4
            .as_ref()
            .ok_or(PeerError::Other("no IPv4 listener".into()))?;
        match listener.accept() {
            Ok((stream, _)) => DirectTcpTransport::from_stream(stream).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(PeerError::Io(e)),
        }
    }

    pub fn try_accept_v6(&self) -> Result<Option<DirectTcpTransport>> {
        let listener = self
            .v6
            .as_ref()
            .ok_or(PeerError::Other("no IPv6 listener".into()))?;
        match listener.accept() {
            Ok((stream, _)) => DirectTcpTransport::from_stream(stream).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(PeerError::Io(e)),
        }
    }
}

fn bind_v4(preferred: Option<u16>) -> Result<Option<TcpListener>> {
    match TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, preferred.unwrap_or(0)))) {
        Ok(listener) => Ok(Some(listener)),
        Err(_) if preferred.is_some() => {
            Ok(TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).map(Some)?)
        }
        Err(e) => Err(PeerError::Io(e)),
    }
}

fn bind_v6(preferred: Option<u16>) -> Result<Option<TcpListener>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = match Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)) {
        Ok(socket) => socket,
        // A machine without IPv6 support is not an error: IPv4 still works.
        Err(_) => return Ok(None),
    };
    socket.set_only_v6(true)?;
    socket.set_reuse_address(true)?;
    let addr: SocketAddr = SocketAddr::from((Ipv6Addr::UNSPECIFIED, preferred.unwrap_or(0)));
    match socket.bind(&addr.into()) {
        Ok(()) => {}
        Err(_) if preferred.is_some() => {
            socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into())?
        }
        Err(e) => return Err(PeerError::Io(e)),
    }
    socket.listen(128)?;
    let listener: TcpListener = socket.into();
    listener.set_nonblocking(false)?;
    Ok(Some(listener))
}

/// One advertised local address. The port always belongs to the same family
/// as `ip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalListenAddr {
    pub ip: IpAddr,
    pub port: u16,
}

impl LocalListenAddr {
    pub fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.port)
    }
}

impl std::fmt::Display for LocalListenAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.ip {
            IpAddr::V4(ip) => write!(f, "{ip}:{}", self.port),
            IpAddr::V6(ip) => write!(f, "[{ip}]:{}", self.port),
        }
    }
}

/// Addresses that may be shown as "本机可尝试地址": usable on a LAN, no
/// loopback, no link-local, no multicast, no FakeIP range.
pub fn is_usable_lan_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_usable_v4(v4),
        IpAddr::V6(v6) => is_usable_v6(v6),
    }
}

fn is_usable_v4(ip: &Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || (a == 169 && b == 254) // link-local
        || (a == 198 && (b == 18 || b == 19))) // FakeIP benchmark range
}

fn is_usable_v6(ip: &Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    // Reject multicast (ff00::/8), loopback (::1) and unspecified (::), plus
    // link-local (fe80::/10).
    seg0 & 0xff00 != 0xff00
        && !ip.is_loopback()
        && !ip.is_unspecified()
        && seg0 & 0xffc0 != 0xfe80
}

/// Enumerate local addresses paired with the real per-family listen ports.
pub fn list_local_listen_addrs(port_v4: Option<u16>, port_v6: Option<u16>) -> Vec<LocalListenAddr> {
    let mut out: Vec<LocalListenAddr> = platform::interface_ips()
        .into_iter()
        .filter(is_usable_lan_ip)
        .filter_map(|ip| match ip {
            IpAddr::V4(_) => port_v4.map(|port| LocalListenAddr { ip, port }),
            IpAddr::V6(_) => port_v6.map(|port| LocalListenAddr { ip, port }),
        })
        .collect();
    out.sort_by_key(sort_key);
    out.dedup_by(|a, b| a.ip == b.ip);
    out
}

/// Prefer RFC 1918 / ULA (real LANs) over routable addresses, IPv4 first.
fn sort_key(addr: &LocalListenAddr) -> (u8, u8, IpAddr) {
    let private = match addr.ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)) as u8
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00 != 0xfc00) as u8,
    };
    let family = if addr.ip.is_ipv4() { 0 } else { 1 };
    (private, family, addr.ip)
}

/// Attached private IPv4 networks for nearby discovery. Point-to-point
/// and virtual interfaces without a subnet broadcast address are skipped.
pub fn nearby_ipv4_networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    if_addrs::get_if_addrs().unwrap_or_default().into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) if v4.ip.is_private() || v4.ip.is_link_local() => {
                v4.broadcast.map(|broadcast| (v4.netmask, broadcast))
            }
            _ => None,
        })
        .collect()
}

/// Parse a user-typed `IP:port` / `[v6]:port`. Port 0, unspecified and
/// multicast targets are refused; loopback is allowed for local multi-profile
/// testing (§4.2.3).
pub fn parse_manual_addr(input: &str) -> Result<SocketAddr> {
    let trimmed = input.trim();
    let addr: SocketAddr = trimmed
        .parse()
        .map_err(|_| PeerError::Protocol("expected IP:port or [IPv6]:port"))?;
    if addr.port() == 0 {
        return Err(PeerError::Protocol("port 0 is not dialable"));
    }
    if addr.ip().is_unspecified() {
        return Err(PeerError::Protocol("unspecified address is not dialable"));
    }
    if addr.ip().is_multicast() {
        return Err(PeerError::Protocol("multicast address is not dialable"));
    }
    Ok(addr)
}

#[cfg(unix)]
mod platform {
    use std::ffi::CStr;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    pub(super) fn interface_ips() -> Vec<IpAddr> {
        let mut out = Vec::new();
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills a caller-owned list; every node is valid
        // until freeifaddrs is called below.
        unsafe {
            if libc::getifaddrs(&mut head) != 0 {
                return out;
            }
            let mut cursor = head;
            while !cursor.is_null() {
                let ifa = &*cursor;
                let flags = ifa.ifa_flags as i32;
                let up = flags & libc::IFF_UP != 0;
                let loopback = flags & libc::IFF_LOOPBACK != 0;
                if up && !loopback && !ifa.ifa_addr.is_null() {
                    let family = (*ifa.ifa_addr).sa_family as i32;
                    if let Some(ip) = read_ip(ifa.ifa_addr, family) {
                        out.push(ip);
                    }
                }
                cursor = ifa.ifa_next;
            }
            libc::freeifaddrs(head);
        }
        out
    }

    unsafe fn read_ip(addr: *const libc::sockaddr, family: i32) -> Option<IpAddr> {
        if family == libc::AF_INET {
            let v4 = &*(addr as *const libc::sockaddr_in);
            // s_addr is already network byte order in memory.
            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr))))
        } else if family == libc::AF_INET6 {
            let v6 = &*(addr as *const libc::sockaddr_in6);
            Some(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr)))
        } else {
            None
        }
    }

    // Keep the `CStr` import referenced on platforms where it is only used by
    // future interface-name reporting.
    #[allow(dead_code)]
    fn _iface_name(name: *const libc::c_char) -> String {
        unsafe { CStr::from_ptr(name).to_string_lossy().into_owned() }
    }
}

#[cfg(windows)]
mod platform {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };
    use windows_sys::Win32::Networking::WinSock::{IN_ADDR, IN6_ADDR};

    const IF_OPER_STATUS_UP: i32 = 1;
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;

    pub(super) fn interface_ips() -> Vec<IpAddr> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        let mut buffer: Vec<u64> = Vec::new();
        for _ in 0..3 {
            buffer = vec![0u64; (size as usize).div_ceil(8)];
            let rc = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC as u32,
                    flags,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                )
            };
            if rc == ERROR_SUCCESS || rc == NO_ERROR {
                break;
            }
            if rc != ERROR_BUFFER_OVERFLOW {
                return Vec::new();
            }
        }
        if buffer.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut adapter = buffer.as_mut_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: the adapter list and every unicast node stay valid for the
        // lifetime of `buffer`; each pointer is null-checked before use.
        unsafe {
            while !adapter.is_null() {
                let a = &*adapter;
                if a.OperStatus == IF_OPER_STATUS_UP && a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                    let mut unicast = a.FirstUnicastAddress;
                    while !unicast.is_null() {
                        if let Some(ip) = read_ip(&*unicast) {
                            out.push(ip);
                        }
                        unicast = (*unicast).Next;
                    }
                }
                adapter = a.Next;
            }
        }
        out
    }

    unsafe fn read_ip(node: &IP_ADAPTER_UNICAST_ADDRESS_LH) -> Option<IpAddr> {
        let addr = node.Address.lpSockaddr;
        if addr.is_null() {
            return None;
        }
        let family = (*addr).sa_family;
        if family == AF_INET {
            let v4 = &*(addr as *const SOCKADDR_IN);
            let IN_ADDR { S_un } = v4.sin_addr;
            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(S_un.S_addr))))
        } else if family == AF_INET6 {
            let v6 = &*(addr as *const SOCKADDR_IN6);
            let IN6_ADDR { u } = v6.sin6_addr;
            Some(IpAddr::V6(Ipv6Addr::from(u.Byte)))
        } else {
            None
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::net::IpAddr;

    pub(super) fn interface_ips() -> Vec<IpAddr> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_sampling_caps_sockets_and_keeps_them_for_authentication() {
        let listeners: Vec<_> = (0..5)
            .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
            .collect();
        let addresses: Vec<_> = listeners
            .iter()
            .map(|listener| listener.local_addr().unwrap())
            .collect();
        assert!(sample_tcp_routes(&addresses[..1]).is_empty());
        let samples = sample_tcp_routes(&addresses);
        assert_eq!(samples.len(), 4);
        for (address, mut transport) in samples {
            let index = addresses.iter().position(|candidate| *candidate == address).unwrap();
            assert!(index < 4);
            assert_eq!(transport.peer_addr().unwrap(), address);
            transport.write_frame(b"handshake on sampled socket").unwrap();
            let (stream, _) = listeners[index].accept().unwrap();
            let mut receiver = DirectTcpTransport::from_stream(stream).unwrap();
            assert_eq!(receiver.read_frame(1024).unwrap(), b"handshake on sampled socket");
        }
        listeners[4].set_nonblocking(true).unwrap();
        assert_eq!(listeners[4].accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn framed_transport_waits_for_data_on_an_inherited_nonblocking_socket() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut receiver = DirectTcpTransport::from_stream(stream).unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(40));
                DirectTcpTransport::from_stream(sender).unwrap().write_frame(b"hello").unwrap();
            });
            assert_eq!(receiver.read_frame(1024).unwrap(), b"hello");
        });
    }

    #[test]
    fn manual_address_parsing_is_strict() {
        assert_eq!(
            parse_manual_addr("192.168.1.5:7451").unwrap(),
            "192.168.1.5:7451".parse().unwrap()
        );
        assert_eq!(
            parse_manual_addr("[2001:db8::1]:7451").unwrap(),
            "[2001:db8::1]:7451".parse().unwrap()
        );
        assert!(parse_manual_addr("127.0.0.1:0").is_err());
        assert!(parse_manual_addr("0.0.0.0:7451").is_err());
        assert!(parse_manual_addr("224.0.0.1:7451").is_err());
        assert!(parse_manual_addr("192.168.1.5").is_err());
    }

    #[test]
    fn lan_address_filter_rejects_special_ranges() {
        for bad in [
            "127.0.0.1",
            "169.254.1.2",
            "198.18.0.1",
            "224.0.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "ff02::1",
            "::",
        ] {
            assert!(!is_usable_lan_ip(&bad.parse().unwrap()), "{bad}");
        }
        for good in ["192.168.1.10", "10.0.0.2", "172.20.3.4", "fd00::1", "2001:db8::5"] {
            assert!(is_usable_lan_ip(&good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn listener_pairs_each_family_with_its_own_port() {
        let listener = DirectTcpListener::bind(None).unwrap();
        let addrs = listener.local_addrs();
        for addr in &addrs {
            match addr.ip {
                IpAddr::V4(_) => assert_eq!(Some(addr.port), listener.port_v4()),
                IpAddr::V6(_) => assert_eq!(Some(addr.port), listener.port_v6()),
            }
        }
    }

    #[test]
    fn loopback_roundtrip_with_frame_limit() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut transport = DirectTcpTransport::from_stream(stream).unwrap();
            let frame = transport.read_frame(1024).unwrap();
            assert_eq!(frame, b"ping");
            transport.write_frame(b"pong").unwrap();
        });
        let mut client =
            DirectTcpTransport::connect(addr, Duration::from_secs(2)).unwrap();
        client.write_frame(b"ping").unwrap();
        assert_eq!(client.read_frame(1024).unwrap(), b"pong");
        handle.join().unwrap();
    }

    #[test]
    fn partial_frame_survives_a_read_timeout() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(&[0, 0, 0, 8]).unwrap();
            stream.write_all(b"ab").unwrap();
            std::thread::sleep(Duration::from_millis(200));
            stream.write_all(b"cdefgh").unwrap();
        });
        let (stream, _) = listener.accept().unwrap();
        let mut transport = DirectTcpTransport::from_stream(stream).unwrap();
        transport.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        // First call hits the timeout with the body half-read; the resumed
        // call must continue at the right offset, not treat "cdefgh" as a
        // new length header.
        assert!(transport.read_frame(1024).is_err());
        let mut frame = None;
        for _ in 0..40 {
            match transport.read_frame(1024) {
                Ok(bytes) => {
                    frame = Some(bytes);
                    break;
                }
                // Still waiting for the rest of the body.
                Err(_) => continue,
            }
        }
        assert_eq!(frame.unwrap(), b"abcdefgh");
        handle.join().unwrap();
    }

    #[test]
    fn handshake_deadline_bounds_a_silent_tcp_route() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let peer = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(3));
        });
        let mut transport = DirectTcpTransport::connect(addr, Duration::from_secs(2)).unwrap();
        transport.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let start = Instant::now();
        transport.set_read_deadline(Some(start + Duration::from_millis(60)));
        let error = transport.read_message(1024).unwrap_err();
        release.send(()).unwrap();
        peer.join().unwrap();
        assert!(matches!(error, PeerError::Io(cause) if cause.kind() == std::io::ErrorKind::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn expired_read_deadline_refuses_to_read() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let _ = listener.accept();
            std::thread::sleep(Duration::from_millis(100));
        });
        let mut transport =
            DirectTcpTransport::connect(addr, Duration::from_secs(2)).unwrap();
        transport.set_read_deadline(Some(std::time::Instant::now()));
        match transport.read_frame(1024) {
            Err(PeerError::Io(error)) => {
                assert_eq!(error.kind(), std::io::ErrorKind::TimedOut)
            }
            other => panic!("expected a deadline timeout, got {other:?}"),
        }
        handle.join().unwrap();
    }

    #[test]
    fn oversized_or_empty_frames_are_refused_before_allocation() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Declare a 1 GiB frame; the reader must refuse it from the prefix.
            stream.write_all(&(1u32 << 30).to_be_bytes()).unwrap();
        });
        let mut client =
            DirectTcpTransport::connect(addr, Duration::from_secs(2)).unwrap();
        assert!(client.read_frame(MAX_FRAME_LEN).is_err());
        assert!(client.write_frame(b"").is_err());
        handle.join().unwrap();
    }
}
