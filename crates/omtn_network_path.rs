//! Native network change hints for WebViews. The page verifies each live
//! path before acting on a hint. The shell does not collect network names.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use tauri::Manager;
use tokio::sync::watch;

// UDP connect chooses a local source address without transmitting datagrams.
// The addresses are documentation prefixes and never leave this process.
fn local_sources() -> [Option<IpAddr>; 2] {
    [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")].map(|(bind, route)| {
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(route).ok()?;
        socket.local_addr().ok().map(|addr: SocketAddr| addr.ip())
    })
}

pub(crate) fn start(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Preserve a status transition even when a later route event is
        // coalesced into the same notification.
        let (tx, mut rx) = watch::channel(0_u64);
        let _monitor = match platform::Monitor::new(tx) {
            Ok(monitor) => monitor,
            Err(error) => {
                tracing::warn!(%error, "could not subscribe to network path changes");
                return;
            }
        };
        #[cfg(any(target_os = "linux", windows))]
        let mut previous_route = platform::routes()
            .ok()
            .map(|routes| (routes, local_sources()));
        let mut change_id = 0_u32;
        let mut last_status_generation = 0;
        while rx.changed().await.is_ok() {
            // One snapshot and one hint per burst of route/address events.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let status_generation = *rx.borrow_and_update();
            let kind = if status_generation != last_status_generation {
                "status_change"
            } else {
                "path_change"
            };
            last_status_generation = status_generation;
            #[cfg(any(target_os = "linux", windows))]
            let kind = match platform::routes() {
                Ok(routes) => {
                    let current = Some((routes, local_sources()));
                    if previous_route == current && kind != "status_change" {
                        continue;
                    }
                    previous_route = current;
                    kind
                }
                Err(_) => "status_change",
            };
            change_id = change_id.wrapping_add(1);
            for window in app.webview_windows().values() {
                let _ = window.eval(format!(
                    "window.dispatchEvent(new CustomEvent('omt:network-path-changed', {{detail:{{id:{change_id},kind:'{kind}'}}}}))"
                ));
            }
        }
    });
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use tokio::io::Interest;
    use tokio::io::unix::AsyncFd;
    use tokio::sync::watch;

    pub(super) fn routes() -> io::Result<Vec<String>> {
        let mut routes = Vec::new();
        for line in std::fs::read_to_string("/proc/net/route")?.lines().skip(1) {
            let columns: Vec<_> = line.split_whitespace().collect();
            if let [interface, dest, gateway, flags, _, _, metric, mask, ..] = columns.as_slice() {
                if matches!(*mask, "00000000" | "00000080") && *interface != "lo" {
                    routes.push(format!(
                        "4 {interface} {dest} {gateway} {flags} {metric} {mask}"
                    ));
                }
            }
        }
        if let Ok(ipv6) = std::fs::read_to_string("/proc/net/ipv6_route") {
            for line in ipv6.lines() {
                let columns: Vec<_> = line.split_whitespace().collect();
                if let [
                    dest,
                    bits,
                    source,
                    source_bits,
                    gateway,
                    metric,
                    _,
                    _,
                    _,
                    interface,
                ] = columns.as_slice()
                {
                    if matches!(*bits, "00" | "01") && *interface != "lo" {
                        routes.push(format!(
                            "6 {interface} {dest} {bits} {source} {source_bits} {gateway} {metric}"
                        ));
                    }
                }
            }
        }
        routes.sort_unstable();
        Ok(routes)
    }

    pub(super) struct Monitor(tokio::task::JoinHandle<()>);

    impl Monitor {
        pub(super) fn new(tx: watch::Sender<u64>) -> io::Result<Self> {
            // NETLINK_ROUTE multicast has no elevated permission requirement.
            let fd = unsafe {
                libc::socket(
                    libc::AF_NETLINK,
                    libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                    libc::NETLINK_ROUTE,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: socket returned a new, exclusively owned fd.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            addr.nl_groups = (libc::RTMGRP_LINK
                | libc::RTMGRP_IPV4_IFADDR
                | libc::RTMGRP_IPV4_ROUTE
                | libc::RTMGRP_IPV6_IFADDR
                | libc::RTMGRP_IPV6_ROUTE) as u32;
            // SAFETY: addr is a valid initialized sockaddr_nl for this socket.
            if unsafe {
                libc::bind(
                    fd.as_raw_fd(),
                    std::ptr::from_ref(&addr).cast(),
                    std::mem::size_of_val(&addr) as libc::socklen_t,
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OwnedFd does not change the fd and closes it only after
            // AsyncFd deregisters it. The socket is nonblocking.
            let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }?;
            Ok(Self(tokio::spawn(async move {
                let mut buffer = [0u8; 8192];
                while let Ok(mut ready) = fd.readable().await {
                    let data = ready.try_io(|fd| {
                        // SAFETY: buffer is writable for the specified length.
                        let n = unsafe {
                            libc::recv(
                                fd.get_ref().as_raw_fd(),
                                buffer.as_mut_ptr().cast(),
                                buffer.len(),
                                0,
                            )
                        };
                        if n < 0 {
                            Err(io::Error::last_os_error())
                        } else {
                            Ok(n)
                        }
                    });
                    match data {
                        Ok(Ok(0)) => break,
                        Ok(Ok(_)) => {
                            tx.send_modify(|_| {});
                        }
                        Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => {
                            tx.send_modify(|generation| *generation = generation.wrapping_add(1));
                        }
                        Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                        Ok(Err(e)) => {
                            tracing::warn!(%e, "network route subscription ended");
                            break;
                        }
                        Err(_) => {}
                    }
                }
            })))
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod platform {
    use block2::{Block, RcBlock};
    use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, GlobalQueueIdentifier};
    use objc2::encode::{Encode, Encoding};
    use std::cell::RefCell;
    use std::ffi::{CStr, c_char, c_void};
    use std::io;
    use std::net::IpAddr;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::Mutex;
    use tokio::sync::watch;

    #[repr(transparent)]
    struct ContinueEnumeration(bool);

    // Network.framework enumeration blocks return C bool.
    unsafe impl Encode for ContinueEnumeration {
        const ENCODING: Encoding = Encoding::Bool;
    }

    #[link(name = "Network", kind = "framework")]
    unsafe extern "C" {
        fn nw_path_monitor_create() -> *mut c_void;
        fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: &DispatchQueue);
        fn nw_path_monitor_set_update_handler(
            monitor: *mut c_void,
            handler: &Block<dyn Fn(*mut c_void)>,
        );
        fn nw_path_monitor_start(monitor: *mut c_void);
        fn nw_path_monitor_cancel(monitor: *mut c_void);
        fn nw_path_get_status(path: *mut c_void) -> u32;
        fn nw_path_enumerate_interfaces(
            path: *mut c_void,
            visit: &Block<dyn Fn(*mut c_void) -> ContinueEnumeration>,
        );
        fn nw_path_enumerate_gateways(
            path: *mut c_void,
            visit: &Block<dyn Fn(*mut c_void) -> ContinueEnumeration>,
        );
        fn nw_interface_get_name(interface: *mut c_void) -> *const c_char;
        fn nw_endpoint_get_address(endpoint: *mut c_void) -> *const libc::sockaddr;
        fn nw_release(object: *mut c_void);
    }

    #[derive(PartialEq, Eq)]
    struct Path {
        status: u32,
        interfaces: Vec<Vec<u8>>,
        gateways: Vec<IpAddr>,
        sources: [Option<IpAddr>; 2],
    }

    fn snapshot(path: *mut c_void) -> Path {
        let names = Rc::new(RefCell::new(Vec::new()));
        let collected = names.clone();
        let visit_interface = RcBlock::new(move |interface: *mut c_void| {
            // Network.framework owns the interface for the enumeration.
            let name = unsafe { nw_interface_get_name(interface) };
            if !name.is_null() {
                let name = unsafe { CStr::from_ptr(name) }.to_bytes();
                if ![b"awdl".as_slice(), b"llw", b"nan"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                {
                    let mut interfaces = collected.borrow_mut();
                    if !interfaces.iter().any(|seen: &Vec<u8>| seen.as_slice() == name) {
                        interfaces.push(name.to_vec());
                    }
                }
            }
            ContinueEnumeration(true)
        });
        let gateways = Rc::new(RefCell::new(Vec::new()));
        let collected = gateways.clone();
        let visit_gateway = RcBlock::new(move |endpoint: *mut c_void| {
            let address = unsafe { nw_endpoint_get_address(endpoint) };
            if !address.is_null() {
                // Address family determines the size of the framework-owned sockaddr.
                match i32::from(unsafe { (*address).sa_family }) {
                    libc::AF_INET => {
                        let address = unsafe { &*address.cast::<libc::sockaddr_in>() };
                        collected
                            .borrow_mut()
                            .push(IpAddr::from(address.sin_addr.s_addr.to_ne_bytes()));
                    }
                    libc::AF_INET6 => {
                        let address = unsafe { &*address.cast::<libc::sockaddr_in6>() };
                        collected
                            .borrow_mut()
                            .push(IpAddr::from(address.sin6_addr.s6_addr));
                    }
                    _ => {}
                }
            }
            ContinueEnumeration(true)
        });
        // These enumerators run their blocks synchronously for this path.
        let status = unsafe {
            nw_path_enumerate_interfaces(path, &visit_interface);
            nw_path_enumerate_gateways(path, &visit_gateway);
            nw_path_get_status(path)
        };
        drop(visit_interface);
        drop(visit_gateway);
        let mut gateways = gateways.take();
        gateways.sort_unstable();
        gateways.dedup();
        Path {
            status,
            interfaces: names.take(),
            gateways,
            sources: super::local_sources(),
        }
    }

    pub(super) struct Monitor(NonNull<c_void>);
    // SAFETY: Network.framework runs the copied update block on its dispatch
    // queue. Cancelling and releasing the owned monitor may run on any queue.
    unsafe impl Send for Monitor {}

    impl Monitor {
        pub(super) fn new(tx: watch::Sender<u64>) -> io::Result<Self> {
            let monitor = Self(
                NonNull::new(unsafe { nw_path_monitor_create() })
                    .ok_or_else(|| io::Error::other("NWPathMonitor creation failed"))?,
            );
            let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
                DispatchQueueGlobalPriority::Default,
            ));
            let baseline: Mutex<Option<Path>> = Mutex::new(None);
            let handler = RcBlock::new(move |path: *mut c_void| {
                let current = snapshot(path);
                let mut baseline = baseline.lock().unwrap();
                if let Some(previous) = baseline.as_ref() {
                    if previous != &current {
                        tx.send_modify(|generation| {
                            if previous.status != current.status {
                                *generation = generation.wrapping_add(1);
                            }
                        });
                    }
                }
                *baseline = Some(current);
            });
            // SAFETY: monitor is live, and the framework retains the queue
            // and copies the block before returning.
            unsafe {
                nw_path_monitor_set_queue(monitor.0.as_ptr(), &queue);
                nw_path_monitor_set_update_handler(monitor.0.as_ptr(), &handler);
                nw_path_monitor_start(monitor.0.as_ptr());
            }
            Ok(monitor)
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            unsafe {
                nw_path_monitor_cancel(self.0.as_ptr());
                nw_release(self.0.as_ptr());
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{ffi::c_void, io, net::IpAddr, ptr};
    use tokio::sync::watch;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        CancelMibChangeNotify2, FreeMibTable, GetIpForwardTable2, MIB_IPFORWARD_ROW2,
        MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, NotifyRouteChange2,
        NotifyUnicastIpAddressChange,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_INET};

    fn ip(address: SOCKADDR_INET) -> Option<IpAddr> {
        // Read only the union member selected by the family tag.
        unsafe {
            match address.si_family {
                AF_INET => Some(IpAddr::from(
                    address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes(),
                )),
                AF_INET6 => Some(IpAddr::from(address.Ipv6.sin6_addr.u.Byte)),
                _ => None,
            }
        }
    }

    pub(super) fn routes() -> io::Result<Vec<(u32, u8, IpAddr, IpAddr, u32)>> {
        let mut table = ptr::null_mut();
        let result = unsafe { GetIpForwardTable2(AF_UNSPEC, &mut table) };
        if result != 0 || table.is_null() {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        // The API allocates a flexible array of NumEntries aligned route rows.
        let mut routes: Vec<_> = unsafe {
            std::slice::from_raw_parts(
                ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
                (*table).NumEntries as usize,
            )
        }
        .iter()
        .filter_map(|row| {
            let prefix = row.DestinationPrefix;
            if row.Loopback || prefix.PrefixLength > 1 {
                return None;
            }
            Some((
                row.InterfaceIndex,
                prefix.PrefixLength,
                ip(prefix.Prefix)?,
                ip(row.NextHop)?,
                row.Metric,
            ))
        })
        .collect();
        unsafe { FreeMibTable(table.cast()) };
        routes.sort_unstable();
        Ok(routes)
    }

    pub(super) struct Monitor {
        // Keep the stable callback context alive until both registrations end.
        _tx: Box<watch::Sender<u64>>,
        registrations: Vec<usize>,
    }

    impl Monitor {
        pub(super) fn new(tx: watch::Sender<u64>) -> io::Result<Self> {
            let tx = Box::new(tx);
            let context = ptr::from_ref(tx.as_ref()).cast();
            let (mut route, mut address) = (ptr::null_mut(), ptr::null_mut());
            // SAFETY: context stays valid until CancelMibChangeNotify2 returns.
            let (route_error, address_error) = unsafe {
                (
                    NotifyRouteChange2(AF_UNSPEC, Some(route_changed), context, false, &mut route),
                    NotifyUnicastIpAddressChange(
                        AF_UNSPEC,
                        Some(address_changed),
                        context,
                        false,
                        &mut address,
                    ),
                )
            };
            let mut registrations = Vec::new();
            if route_error == 0 {
                registrations.push(route as usize);
            }
            if address_error == 0 {
                registrations.push(address as usize);
            }
            if registrations.is_empty() {
                return Err(io::Error::from_raw_os_error(route_error as i32));
            }
            Ok(Self {
                _tx: tx,
                registrations,
            })
        }
    }

    unsafe extern "system" fn route_changed(
        context: *const c_void,
        _row: *const MIB_IPFORWARD_ROW2,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        unsafe { &*context.cast::<watch::Sender<u64>>() }.send_modify(|_| {});
    }

    unsafe extern "system" fn address_changed(
        context: *const c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        unsafe { &*context.cast::<watch::Sender<u64>>() }.send_modify(|_| {});
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            for &registration in &self.registrations {
                // Called on the watcher task, never from its callback.
                unsafe { CancelMibChangeNotify2(registration as *mut c_void) };
            }
        }
    }
}
