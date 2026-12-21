use super::*;

pub(super) const TXT_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(300);
pub(super) const DERP_TXT_CONCURRENCY: usize = 4;

pub(super) type TxtDiscoveryCache = HashMap<String, (Instant, Vec<DerpServerSpec>)>;

pub(super) fn txt_discovery_cache() -> &'static std::sync::Mutex<TxtDiscoveryCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<TxtDiscoveryCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(super) fn derp_sources(
    servers: &[DerpServerSpec],
) -> impl Iterator<Item = (&DerpServerSpec, Option<&str>)> {
    let mut domains = HashSet::new();
    servers.iter().filter_map(move |spec| {
        let domain = spec.txt_discovery_domain();
        if domain.is_some_and(|name| !domains.insert(name.to_ascii_lowercase())) {
            return None;
        }
        Some((spec, domain))
    })
}

pub(super) async fn discover_derp_domain(name: &str) -> Result<Vec<DerpServerSpec>, String> {
    lookup_derp_txt_cached(name)
        .await
        .map_err(|err| format!("DERP TXT lookup for {name}: {err}"))
}

// A TXT alias must use the first explicit configuration for the same relay,
// especially its certificate pin.
pub(super) struct DerpCandidateSet<'a> {
    configured: HashMap<Url, &'a DerpServerSpec>,
    seen: HashSet<Url>,
}

impl<'a> DerpCandidateSet<'a> {
    pub(super) fn new(servers: &'a [DerpServerSpec], has_txt: bool) -> Self {
        let mut configured = HashMap::new();
        if has_txt {
            for spec in servers.iter().filter(|s| !s.is_txt_discovery()) {
                if let Ok(url) = derp_upgrade_url(&spec.url) {
                    configured.entry(url).or_insert(spec);
                }
            }
        }
        Self { configured, seen: HashSet::new() }
    }

    pub(super) fn full(&self) -> bool {
        self.seen.len() == MAX_DERP_SERVERS
    }

    pub(super) fn include(&mut self, server: DerpServerSpec) -> Result<Option<(Url, DerpServerSpec)>, String> {
        let url = derp_upgrade_url(&server.url)?;
        if self.seen.insert(url.clone()) {
            let server = self.configured.remove(&url).cloned().unwrap_or(server);
            return Ok(Some((url, server)));
        }
        Ok(None)
    }
}

// Preserve configured order for the list and listener refresh.
pub(super) fn derp_candidates(
    servers: &[DerpServerSpec],
) -> impl Stream<Item = Result<(Url, DerpServerSpec), String>> + '_ {
    let lookups = derp_sources(servers).map(|(spec, domain)| async move {
        match domain {
            Some(name) => discover_derp_domain(name).await,
            None => Ok(vec![spec.clone()]),
        }
    });
    let mut batches = stream::iter(lookups)
        .buffered(DERP_TXT_CONCURRENCY)
        .flat_map(|batch| stream::iter(match batch {
            Ok(entries) => entries.into_iter().map(Ok).collect(),
            Err(error) => vec![Err(error)],
        }));
    let mut candidates = DerpCandidateSet::new(servers, servers.iter().any(DerpServerSpec::is_txt_discovery));
    stream::poll_fn(move |cx| {
        while !candidates.full() {
            let Some(candidate) = std::task::ready!(batches.poll_next_unpin(cx)) else { break };
            if let Some(candidate) = candidates.include(candidate?)? {
                return Poll::Ready(Some(Ok(candidate)));
            }
        }
        Poll::Ready(None)
    })
}

pub async fn resolve_derp_servers(servers: &[DerpServerSpec]) -> Result<Vec<DerpServerSpec>, String> {
    let mut candidates = derp_candidates(servers);
    let mut out = Vec::new();
    let mut last_error = None;
    while let Some(candidate) = candidates.next().await {
        match candidate {
            Ok((_, server)) => out.push(server),
            Err(error) => last_error = Some(error),
        }
    }
    if out.is_empty() {
        return Err(last_error.unwrap_or_else(|| "no DERP servers configured".into()));
    }
    Ok(out)
}

const TXT_DISCOVERY_MAX_STALE: Duration = Duration::from_secs(3600);

async fn lookup_derp_txt_cached(domain: &str) -> Result<Vec<DerpServerSpec>, String> {
    let key = domain.to_ascii_lowercase();
    let cached_stale = {
        let guard = txt_discovery_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, list)) = guard.get(&key) {
            let age = at.elapsed();
            if age < TXT_DISCOVERY_CACHE_TTL {
                return Ok(list.clone());
            }
            if age <= TXT_DISCOVERY_MAX_STALE {
                Some(list.clone())
            } else {
                None
            }
        } else {
            None
        }
    };
    match query_dns_txt_records(&key).await {
        Ok(records) => {
            let parsed = parse_derp_txt_records(&records);
            if parsed.is_empty() {
                // Authoritative empty/non-DERP TXT response: evict any stale cache so
                // withdrawn nodes are not kept alive indefinitely.
                let mut guard = txt_discovery_cache().lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(&key);
                return Err(format!("DNS TXT for {key} contained no valid https:// DERP URLs"));
            }
            let mut guard = txt_discovery_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(key, (Instant::now(), parsed.clone()));
            Ok(parsed)
        }
        Err(err) => {
            if let Some(stale) = cached_stale {
                tracing::debug!(domain = %key, %err, "using bounded stale txt:// DERP cache");
                return Ok(stale);
            }
            Err(err)
        }
    }
}

/// Parse DNS TXT strings into validated `https://` `DerpServerSpec` entries.
/// Supports:
/// - `https://public.ohmyterm.cn` or comma/space-separated URLs
/// - `v=omt-derp1; urls=https://a.example.com,https://b.example.com; stun=3478`
pub fn parse_derp_txt_records(records: &[String]) -> Vec<DerpServerSpec> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in records {
        let mut stun_port = None;
        let mut lists = Vec::new();
        if raw.contains("urls=") {
            for (key, value) in raw.split(';').filter_map(|part| part.split_once('=')) {
                match key.trim().to_ascii_lowercase().as_str() {
                    "urls" | "url" | "derp" => lists.push(value),
                    "stun" | "stun_port" => {
                        if let Ok(port) = value.trim().parse::<u16>() {
                            stun_port = Some(port);
                        }
                    }
                    _ => {}
                }
            }
        } else {
            lists.push(raw.as_str());
        }
        for url in lists.into_iter().flat_map(|s| s.split([',', ';', ' ', '\t'])).map(str::trim) {
            let Ok(key) = derp_upgrade_url(url) else { continue };
            // Public discovery must never yield plaintext or recursive TXT entries.
            if key.scheme() != "https" {
                continue;
            }
            let spec = DerpServerSpec {
                url: url.to_string(),
                stun_port,
                ..DerpServerSpec::default_public()
            };
            if spec.validate().is_ok() && seen.insert(key) {
                out.push(spec);
                if out.len() == MAX_DERP_SERVERS {
                    return out;
                }
            }
        }
    }
    out
}

fn system_dns_servers() -> Vec<SocketAddr> {
    let mut servers = Vec::new();
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(rest) = line.strip_prefix("nameserver") {
                if let Ok(ip) = rest.trim().parse::<IpAddr>() {
                    let addr = SocketAddr::new(ip, 53);
                    if !servers.contains(&addr) {
                        servers.push(addr);
                    }
                }
            }
        }
    }
    // Public DNS fallbacks (especially needed on Android/iOS where /etc/resolv.conf is absent).
    for fallback in ["223.5.5.5:53", "1.1.1.1:53", "119.29.29.29:53", "8.8.8.8:53"] {
        if let Ok(addr) = fallback.parse::<SocketAddr>() {
            if !servers.contains(&addr) {
                servers.push(addr);
            }
        }
    }
    servers
}

pub(super) fn encode_dns_txt_query(domain: &str, txid: u16) -> Result<Vec<u8>, String> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&txid.to_be_bytes());
    pkt.extend_from_slice(&0x0100u16.to_be_bytes()); // standard query, RD=1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    for label in domain.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("invalid DNS label in {domain:?}"));
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0); // root terminator
    pkt.extend_from_slice(&16u16.to_be_bytes()); // QTYPE = TXT (16)
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN (1)
    Ok(pkt)
}

fn read_dns_name(buf: &[u8], start_off: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut off = start_off;
    let mut next_after = None;
    let mut jumps = 0usize;
    let mut total_len = 0usize;
    let mut steps = 0usize;
    while off < buf.len() {
        steps += 1;
        if steps > 128 {
            return None;
        }
        let len = buf[off];
        if len == 0 {
            let end = next_after.unwrap_or(off + 1);
            return Some((labels.join("."), end));
        }
        if (len & 0xC0) == 0xC0 {
            if off + 2 > buf.len() {
                return None;
            }
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (buf[off + 1] as usize);
            if ptr >= buf.len() {
                return None;
            }
            if next_after.is_none() {
                next_after = Some(off + 2);
            }
            off = ptr;
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        let l = len as usize;
        let label_end = off.checked_add(1 + l)?;
        if label_end > buf.len() {
            return None;
        }
        total_len += l + 1;
        if total_len > 255 {
            return None;
        }
        let label = std::str::from_utf8(&buf[off + 1..label_end]).ok()?;
        labels.push(label.to_string());
        off = label_end;
    }
    None
}

pub(super) fn decode_dns_txt_response(
    buf: &[u8],
    expected_txid: u16,
    expected_domain: &str,
) -> Result<Vec<String>, String> {
    if buf.len() < 12 {
        return Err("DNS response too short".into());
    }
    let txid = u16::from_be_bytes([buf[0], buf[1]]);
    if txid != expected_txid {
        return Err("DNS transaction ID mismatch".into());
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    if (flags & 0x8000) == 0 {
        return Err("DNS packet is not a response".into());
    }
    let rcode = flags & 0x000F;
    if rcode != 0 {
        return Err(format!("DNS query failed with RCODE {rcode}"));
    }
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    if qdcount == 0 {
        return Err("DNS response missing question section".into());
    }
    let expected_norm = expected_domain.trim_end_matches('.');
    let mut off = 12usize;
    let mut matched_question = false;
    for q_idx in 0..qdcount {
        let (qname, next_off) = read_dns_name(buf, off).ok_or("malformed DNS question name")?;
        off = next_off;
        if off + 4 > buf.len() {
            return Err("truncated DNS question".into());
        }
        let qtype = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let qclass = u16::from_be_bytes([buf[off + 2], buf[off + 3]]);
        off += 4;
        if q_idx == 0 && qtype == 16 && qclass == 1 && qname.eq_ignore_ascii_case(expected_norm) {
            matched_question = true;
        }
    }
    if !matched_question {
        return Err("DNS response question does not match queried domain".into());
    }
    let mut results = Vec::new();
    for _ in 0..ancount {
        let (owner, next_off) = read_dns_name(buf, off).ok_or("malformed DNS answer name")?;
        off = next_off;
        if off + 10 > buf.len() {
            return Err("truncated DNS answer header".into());
        }
        let rtype = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let rclass = u16::from_be_bytes([buf[off + 2], buf[off + 3]]);
        let rdlen = u16::from_be_bytes([buf[off + 8], buf[off + 9]]) as usize;
        off += 10;
        if off + rdlen > buf.len() {
            return Err("truncated DNS answer RDATA".into());
        }
        if rtype == 16 && rclass == 1 && owner.eq_ignore_ascii_case(expected_norm) {
            let mut pos = off;
            let end = off + rdlen;
            let mut joined = Vec::with_capacity(rdlen);
            while pos < end {
                let seg_len = buf[pos] as usize;
                pos += 1;
                if pos + seg_len > end {
                    break;
                }
                joined.extend_from_slice(&buf[pos..pos + seg_len]);
                pos += seg_len;
            }
            if let Ok(s) = String::from_utf8(joined) {
                results.push(s);
            }
        }
        off += rdlen;
    }
    Ok(results)
}

async fn query_dns_txt_records(domain: &str) -> Result<Vec<String>, String> {
    let mut rand_bytes = [0u8; 2];
    let _ = getrandom::fill(&mut rand_bytes);
    let txid = u16::from_be_bytes(rand_bytes);
    let query = encode_dns_txt_query(domain, txid)?;
    let servers = system_dns_servers();
    let mut last_err = String::from("no DNS resolvers available");
    let mut saw_empty_noerror = false;
    for server in servers.into_iter().take(4) {
        let bind_addr: SocketAddr = if server.is_ipv6() {
            SocketAddr::from(([0u16; 8], 0))
        } else {
            SocketAddr::from(([0, 0, 0, 0], 0))
        };
        let Ok(sock) = tokio::net::UdpSocket::bind(bind_addr).await else {
            continue;
        };
        if sock.connect(server).await.is_err() {
            continue;
        }
        if sock.send(&query).await.is_err() {
            continue;
        }
        let mut resp = vec![0u8; 4096];
        match tokio::time::timeout(Duration::from_secs(3), sock.recv(&mut resp)).await {
            Ok(Ok(n)) => match decode_dns_txt_response(&resp[..n], txid, domain) {
                Ok(recs) if !recs.is_empty() => return Ok(recs),
                Ok(_) => {
                    saw_empty_noerror = true;
                    last_err = format!("DNS TXT {domain} returned empty answer from {server}");
                }
                Err(e) => last_err = e,
            },
            Ok(Err(e)) => last_err = format!("DNS UDP recv failed: {e}"),
            Err(_) => last_err = format!("DNS TXT lookup timed out on {server}"),
        }
    }
    if saw_empty_noerror {
        return Ok(Vec::new());
    }
    Err(last_err)
}
