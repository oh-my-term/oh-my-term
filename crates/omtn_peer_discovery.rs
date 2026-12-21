//! LAN discovery backend for `_omt-peer._tcp.local.` (gitea #19 §4.1),
//! mounted by both omtn-desktop and omtn-android.
//!
//! Owns the `mdns-sd` daemon: advertisement (single shared-port instance, or
//! one explicit instance per address family when the two listeners landed on
//! different ports), browsing, tag matching against the account LAN keys, the
//! 15-minute rotation, and the nearby UDP broadcast fallback for networks that
//! drop multicast DNS.
//!
//! Nothing stable is published: the instance name carries only a random
//! 6-byte id and the TXT record carries `v=1` plus the rotating HMAC tag.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
use rand_core::{OsRng, RngCore};
use omt_peer::discovery as disc;
use omt_peer::net::{is_usable_lan_ip, DirectTcpListener};

pub struct LanDiscovery {
    daemon: ServiceDaemon,
    keys: Arc<Mutex<Vec<[u8; 32]>>>,
    own: Arc<Mutex<HashSet<String>>>,
    stopped: Arc<AtomicBool>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn random_eph() -> [u8; 6] {
    let mut eph = [0u8; 6];
    OsRng.fill_bytes(&mut eph);
    eph
}

fn tag_for(keys: &[[u8; 32]], eph: &[u8; 6], now: u64) -> String {
    let key = keys.first().copied().unwrap_or([0u8; 32]);
    disc::tag_hex(&disc::lan_tag(&key, disc::tag_epoch(now), eph))
}

/// Unique per-daemon host name. Two omtn profiles on one machine must not
/// publish the same host: the second mDNS responder would treat the first as
/// a name conflict and the two services can stop resolving each other. A
/// random suffix avoids the conflict without carrying the stable `peer_id`
/// (which the spec forbids in the advertisement).
fn host_name() -> String {
    // Deliberately not derived from the machine hostname: the SRV target is
    // visible to anyone on the LAN, and hostnames often carry a person or an
    // asset tag. The random suffix is what keeps instances apart anyway.
    let mut suffix = [0u8; 2];
    OsRng.fill_bytes(&mut suffix);
    format!("omtn-peer-{:02x}{:02x}.local.", suffix[0], suffix[1])
}

/// Register this device's advertisement. Returns the registered fullnames so
/// the rotation loop can unregister them.
fn advertise(
    daemon: &ServiceDaemon,
    keys: &[[u8; 32]],
    listener_addrs: &[(IpAddr, u16)],
    own: &Arc<Mutex<HashSet<String>>>,
    host: &str,
) -> Vec<String> {
    let eph = random_eph();
    let tag = tag_for(keys, &eph, now_ms());
    let v4: Vec<IpAddr> = listener_addrs
        .iter()
        .filter(|(ip, _)| ip.is_ipv4())
        .map(|(ip, _)| *ip)
        .collect();
    let v6: Vec<IpAddr> = listener_addrs
        .iter()
        .filter(|(ip, _)| ip.is_ipv6())
        .map(|(ip, _)| *ip)
        .collect();
    let port_pair = |ips: &Vec<IpAddr>| ips.first().and_then(|ip| {
        listener_addrs
            .iter()
            .find(|(candidate, _)| candidate == ip)
            .map(|(_, port)| *port)
    });

    let mut out = Vec::new();
    let mut register = |name: String, target_host: &str, ips: Vec<IpAddr>, port: u16| {
        if ips.is_empty() {
            return;
        }
        let properties = [(disc::TXT_VERSION_KEY, disc::TXT_VERSION_VALUE), (disc::TXT_TAG_KEY, tag.as_str())];
        match ServiceInfo::new(
            disc::SERVICE_TYPE,
            &name,
            target_host,
            ips.as_slice(),
            port,
            &properties[..],
        ) {
            Ok(info) => {
                let fullname = info.get_fullname().to_string();
                if let Err(error) = daemon.register(info) {
                    tracing::warn!(%error, instance = %name, "peer discovery register failed");
                    return;
                }
                out.push(fullname.clone());
                if let Ok(mut own) = own.lock() {
                    own.insert(fullname);
                }
            }
            Err(error) => tracing::warn!(%error, instance = %name, "peer discovery service info failed"),
        }
    };

    let port_v4 = port_pair(&v4);
    let port_v6 = port_pair(&v6);
    match (port_v4, port_v6) {
        // Same port on both families (or only one family): one instance.
        (Some(port), Some(port6)) if port == port6 => {
            let mut ips = v4.clone();
            ips.extend(v6.iter().copied());
            register(disc::instance_name(&eph, ""), host, ips, port);
        }
        (Some(port), None) => {
            register(disc::instance_name(&eph, ""), host, v4.clone(), port);
        }
        (None, Some(port6)) => {
            register(disc::instance_name(&eph, ""), host, v6.clone(), port6);
        }
        // Different ports: one explicit instance per family — a single SRV
        // record cannot carry two different ports (spec §4.1).
        (Some(port), Some(port6)) => {
            // A single SRV target would resolve to the host's whole address
            // set, so the receiver could pair an IPv6 address with the IPv4
            // port (or vice versa). Give each family its own SRV target.
            let base = host.trim_end_matches(".local.").trim_end_matches('.');
            register(
                disc::instance_name(&eph, disc::INSTANCE_V4_SUFFIX),
                &format!("{base}-v4.local."),
                v4.clone(),
                port,
            );
            register(
                disc::instance_name(&eph, disc::INSTANCE_V6_SUFFIX),
                &format!("{base}-v6.local."),
                v6.clone(),
                port6,
            );
        }
        (None, None) => {}
    }
    out
}

impl LanDiscovery {
    /// Start advertisement + browsing. `emit` receives discovery events; it is
    /// called from the mdns-sd callback thread.
    pub fn start(
        keys: Vec<[u8; 32]>,
        listener: Arc<DirectTcpListener>,
        nearby: bool,
        emit: impl Fn(serde_json::Value) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if keys.is_empty() {
            return Err("no LAN discovery key".to_string());
        }
        let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
        let receiver: Receiver<ServiceEvent> = daemon
            .browse(disc::SERVICE_TYPE)
            .map_err(|e| e.to_string())?;
        let keys = Arc::new(Mutex::new(keys));
        let own = Arc::new(Mutex::new(HashSet::new()));
        let stopped = Arc::new(AtomicBool::new(false));

        let port_v4 = listener.port_v4();
        let emit = Arc::new(emit);
        let listen_addrs = move || listener.local_addrs().into_iter()
            .map(|addr| (addr.ip, addr.port))
            .collect::<Vec<_>>();
        let initial_keys = keys.lock().map(|keys| keys.clone()).unwrap_or_default();
        let addrs = listen_addrs();
        let host = host_name();
        advertise(&daemon, &initial_keys, &addrs, &own, &host);

        let mut threads = Vec::new();
        // Refresh when an interface changes (Wi-Fi or VPN), even if the
        // listener socket/port itself hasn't changed.
        {
            let daemon = daemon.clone();
            let keys = keys.clone();
            let own = own.clone();
            let stopped = stopped.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("omt-peer-mdns-rotate".into())
                    .spawn(move || {
                        let mut last = (disc::tag_epoch(now_ms()), initial_keys, addrs);
                        while !sleep_unless_stopped(&stopped, Duration::from_secs(3)) {
                            let current = (
                                disc::tag_epoch(now_ms()),
                                keys.lock().map(|keys| keys.clone()).unwrap_or_default(),
                                listen_addrs(),
                            );
                            if current != last {
                                readvertise(&daemon, &current.1, &current.2, &own, &host);
                                last = current;
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?,
            );
        }

        // Browser thread.
        {
            let emit = emit.clone();
            let keys = keys.clone();
            let own = own.clone();
            let stopped = stopped.clone();
            threads.push(
                std::thread::Builder::new()
                .name("omt-peer-mdns-browse".into())
                .spawn(move || {
                    while !stopped.load(Ordering::SeqCst) {
                        match receiver.recv_timeout(Duration::from_millis(500)) {
                            Ok(ServiceEvent::ServiceResolved(info)) => {
                                if own
                                    .lock()
                                    .map(|set| set.contains(info.get_fullname()))
                                    .unwrap_or(false)
                                {
                                    continue;
                                }
                                let Some(tag) = info.get_property_val_str(disc::TXT_TAG_KEY) else {
                                    continue;
                                };
                                let Some(version) = info.get_property_val_str(disc::TXT_VERSION_KEY) else {
                                    continue;
                                };
                                if version != disc::TXT_VERSION_VALUE {
                                    continue;
                                }
                                let instance = fullname_instance(info.get_fullname());
                                let keys = keys.lock().map(|k| k.clone()).unwrap_or_default();
                                if !disc::matches_tag(&keys, now_ms(), &instance, tag) {
                                    continue;
                                }
                                let mut addrs: Vec<IpAddr> = info
                                    .get_addresses()
                                    .iter()
                                    .map(|scope| scope.to_ip_addr())
                                    .filter(is_usable_lan_ip)
                                    .collect();
                                addrs.sort_unstable();
                                addrs.dedup();
                                if addrs.is_empty() {
                                    continue;
                                }
                                emit(serde_json::json!({
                                    "kind": "discovered",
                                    "instance": instance,
                                    "addrs": addrs.iter().map(ToString::to_string).collect::<Vec<_>>(),
                                    "port": info.get_port(),
                                }));
                            }
                            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                                emit(serde_json::json!({
                                    "kind": "discovered_removed",
                                    "instance": fullname_instance(&fullname),
                                }));
                            }
                            Ok(_) => {}
                            // A closed browse channel means the daemon is
                            // gone; spinning on it would burn a core.
                            Err(mdns_sd::RecvTimeoutError::Timeout) => {}
                            Err(mdns_sd::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                })
                .map_err(|e| e.to_string())?,
            );
        }

        if let Some(port) = port_v4.filter(|_| nearby) {
            match start_nearby_broadcast(port, stopped.clone(), emit) {
                Ok(thread) => threads.push(thread),
                Err(error) => tracing::info!(%error, "nearby broadcast unavailable"),
            }
        }

        Ok(Self {
            daemon,
            keys,
            own,
            stopped,
            threads: Mutex::new(threads),
        })
    }

    pub fn update_keys(&self, keys: Vec<[u8; 32]>) {
        if let Ok(mut current) = self.keys.lock() {
            *current = keys;
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Join before removing records so the rotation worker cannot
        // register a new record during shutdown.
        if let Ok(mut threads) = self.threads.lock() {
            for thread in threads.drain(..) {
                let _ = thread.join();
            }
        }
        let fullnames: Vec<String> = self
            .own
            .lock()
            .map(|mut set| set.drain().collect())
            .unwrap_or_default();
        for fullname in fullnames {
            let _ = self.daemon.unregister(&fullname);
        }
        let _ = self.daemon.shutdown();

    }
}

/// Nearby fallback on local networks that drop multicast DNS. A datagram
/// announces only an ephemeral instance and a TCP port. Its source address
/// and contents are hints; the TCP handshake verifies the device.
fn start_nearby_broadcast(
    port: u16,
    stopped: Arc<AtomicBool>,
    emit: Arc<impl Fn(serde_json::Value) + Send + Sync + 'static>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use std::time::Instant;

    const DISCOVERY_PORT: u16 = 42046;
    const MAGIC: &[u8; 6] = b"OMTPL1";
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT))?;
    socket.set_broadcast(true)?;
    socket.set_ttl(1)?;
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;

    let mut nonce = [0; 8];
    OsRng.fill_bytes(&mut nonce);
    let mut announcement = [0; 16];
    announcement[..6].copy_from_slice(MAGIC);
    announcement[6..14].copy_from_slice(&nonce);
    announcement[14..].copy_from_slice(&port.to_be_bytes());

    std::thread::Builder::new().name("omt-peer-nearby".into()).spawn(move || {
        let mut network = Vec::new();
        let mut next_announce = Instant::now();
        let mut seen = HashMap::new();
        let mut packet = [0; 17];
        while !stopped.load(Ordering::SeqCst) {
            let now = Instant::now();
            if now >= next_announce {
                next_announce = now + Duration::from_secs(2);
                network = omt_peer::net::nearby_ipv4_networks();
                for &(_, broadcast) in &network {
                    let _ = socket.send_to(&announcement, (broadcast, DISCOVERY_PORT));
                }
                seen.retain(|_, (instance, last): &mut (String, Instant)| {
                    let keep = now.duration_since(*last) < Duration::from_secs(8);
                    if !keep {
                        emit(serde_json::json!({ "kind": "discovered_removed", "instance": instance }));
                    }
                    keep
                });
            }
            let Ok((16, SocketAddr::V4(source))) = socket.recv_from(&mut packet) else {
                continue;
            };
            let port = u16::from_be_bytes([packet[14], packet[15]]);
            if &packet[..6] != MAGIC || packet[6..14] == nonce || port == 0
                || !network.iter().any(|&(mask, broadcast)| {
                    let mask = u32::from(mask);
                    let source = u32::from(*source.ip());
                    source & mask == u32::from(broadcast) & mask
                })
            {
                continue;
            }
            let ip = *source.ip();
            let instance = format!("nearby-{}-{ip}-{port}", omt_peer::domains::hex_encode(&packet[6..14]));
            if seen.len() >= 64 && !seen.contains_key(&ip) {
                continue;
            }
            if let Some((previous, _)) = seen.insert(ip, (instance.clone(), Instant::now())) {
                if previous == instance {
                    continue;
                }
                emit(serde_json::json!({ "kind": "discovered_removed", "instance": previous }));
            }
            emit(serde_json::json!({
                "kind": "discovered", "instance": instance,
                "addrs": [ip.to_string()], "port": port,
            }));
        }
    })
}

/// Sleep in short slices so `stop` can join the thread promptly.
fn sleep_unless_stopped(stopped: &AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    while std::time::Instant::now() < deadline {
        if stopped.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    stopped.load(Ordering::SeqCst)
}

fn readvertise(
    daemon: &ServiceDaemon,
    keys: &[[u8; 32]],
    addrs: &[(IpAddr, u16)],
    own: &Arc<Mutex<HashSet<String>>>,
    host: &str,
) {
    let fullnames: Vec<String> = own
        .lock()
        .map(|mut set| set.drain().collect())
        .unwrap_or_default();
    for fullname in fullnames {
        let _ = daemon.unregister(&fullname);
    }
    if !keys.is_empty() {
        advertise(daemon, keys, addrs, own, host);
    }
}

fn fullname_instance(fullname: &str) -> String {
    let tail = format!(".{}", disc::SERVICE_TYPE);
    fullname
        .strip_suffix(&tail)
        .unwrap_or(fullname)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::mpsc::{self, RecvTimeoutError};

    fn ports_of(listener: &DirectTcpListener) -> HashSet<u16> {
        listener.local_addrs().into_iter().map(|addr| addr.port).collect()
    }

    /// Manual two-daemon smoke test on a real host/network: both peers share
    /// `local_public_gate()`, enable nearby, and must resolve each other's
    /// listening port without ever emitting their own advertisement.
    /// Run with: `cargo test -p omtn-desktop -- --ignored two_peers_discover`.
    #[test]
    #[ignore = "needs real LAN interfaces and mDNS multicast; run manually"]
    fn two_peers_discover_each_others_ports_without_self() {
        let listener_a = Arc::new(DirectTcpListener::bind(None).expect("bind listener A"));
        let listener_b = Arc::new(DirectTcpListener::bind(None).expect("bind listener B"));
        let ports_a = ports_of(&listener_a);
        let ports_b = ports_of(&listener_b);
        assert!(!ports_a.is_empty(), "listener A has no usable address");
        assert!(!ports_b.is_empty(), "listener B has no usable address");
        assert!(
            ports_a.is_disjoint(&ports_b),
            "peers must listen on distinct ports: A={ports_a:?} B={ports_b:?}"
        );

        let (tx, rx) = mpsc::channel::<(u8, serde_json::Value)>();
        let tx = Arc::new(Mutex::new(tx));
        let emit_for = |side: u8| {
            let tx = tx.clone();
            move |payload: serde_json::Value| {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send((side, payload));
                }
            }
        };
        let key = vec![omt_peer::handshake::local_public_gate()];
        let discovery_a = LanDiscovery::start(key.clone(), listener_a, true, emit_for(0))
            .expect("start discovery A");
        let discovery_b =
            LanDiscovery::start(key, listener_b, true, emit_for(1)).expect("start discovery B");

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut seen_peer = [false, false];
        let mut self_events = Vec::new();
        let mut events = Vec::new();
        while (!seen_peer[0] || !seen_peer[1]) && std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(remaining.min(Duration::from_millis(500))) {
                Ok((side, payload)) => {
                    if payload.get("kind").and_then(|value| value.as_str())
                        != Some("discovered")
                    {
                        continue;
                    }
                    let Some(port) = payload
                        .get("port")
                        .and_then(|value| value.as_u64())
                        .and_then(|port| u16::try_from(port).ok())
                    else {
                        continue;
                    };
                    let (own_ports, peer_ports) = if side == 0 {
                        (&ports_a, &ports_b)
                    } else {
                        (&ports_b, &ports_a)
                    };
                    if own_ports.contains(&port) {
                        self_events.push((side, payload.clone()));
                    }
                    if peer_ports.contains(&port) {
                        seen_peer[usize::from(side)] = true;
                    }
                    events.push((side, payload));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        let stop_started = std::time::Instant::now();
        discovery_a.stop();
        discovery_b.stop();
        let stop_elapsed = stop_started.elapsed();

        assert!(
            stop_elapsed < Duration::from_secs(10),
            "shutdown took {stop_elapsed:?}"
        );
        assert!(
            seen_peer[0],
            "peer A did not discover peer B's port {ports_b:?}; events={events:?}"
        );
        assert!(
            seen_peer[1],
            "peer B did not discover peer A's port {ports_a:?}; events={events:?}"
        );
        assert!(
            self_events.is_empty(),
            "peer discovered its own advertisement as a remote peer: {self_events:?}"
        );
    }
}
