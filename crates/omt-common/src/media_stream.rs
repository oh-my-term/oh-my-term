//! In-process HTTP Range media stream manager shared by `omtn-desktop` and
//! `omtn-android` for the `omt-media://` custom URI scheme.
//!
//! Why custom URI scheme instead of `127.0.0.1:<port>`:
//! - Zero listening TCP sockets; no other local user or process can connect.
//! - No Android cleartext-traffic exception or loopback CSP hole required.
//! - `wry` forwards `Range` headers and `206 Partial Content` responses across
//!   macOS/iOS WKWebView, Android WebView, Windows WebView2, and WebKitGTK.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// Aligned fetch block size (512 KiB). Base64-encoded payload (~682 KiB) stays
/// comfortably below the 2 MiB v3 WebSocket frame limit.
pub const MEDIA_BLOCK_SIZE: u64 = 512 * 1024;
/// Maximum byte span served for a single bounded `Range: bytes=start-end`
/// request (8 MiB). Satisfies AVFoundation / VideoToolbox multi-block GOP
/// reads at 2x+ speed without truncating compressed frames at 512 KiB seams.
pub const MAX_BOUNDED_RANGE_BYTES: u64 = 8 * 1024 * 1024;
/// Window size served for an open-ended `Range: bytes=start-` request (1 MiB).
pub const OPEN_RANGE_WINDOW_BYTES: u64 = 1024 * 1024;
/// Maximum cached 512 KiB blocks per active stream (12 MiB).
pub const MAX_CACHED_BLOCKS_PER_STREAM: usize = 24;
/// Maximum concurrent open media streams per owner window before evicting oldest.
pub const MAX_STREAMS_PER_OWNER: usize = 8;
/// Timeout waiting for the frontend/omtc bridge to deliver a requested block.
pub const RANGE_FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Strict audio/video MIME allowlist. `omt-media://` must never serve HTML,
/// SVG, scripts, or arbitrary active document types.
pub fn validate_stream_mime(raw: &str) -> Option<&'static str> {
    let essence = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match essence.as_str() {
        "video/mp4" => Some("video/mp4"),
        "video/webm" => Some("video/webm"),
        "video/quicktime" => Some("video/quicktime"),
        "video/ogg" => Some("video/ogg"),
        "audio/mpeg" => Some("audio/mpeg"),
        "audio/mp4" => Some("audio/mp4"),
        "audio/wav" | "audio/x-wav" => Some("audio/wav"),
        "audio/ogg" => Some("audio/ogg"),
        "audio/flac" => Some("audio/flac"),
        "audio/webm" => Some("audio/webm"),
        "audio/aac" => Some("audio/aac"),
        _ => None,
    }
}

/// Extract a validated 32-hex-char `stream_id` from a custom-protocol URI.
/// Handles both `omt-media://localhost/<id>` and `http(s)://omt-media.localhost/<id>`.
pub fn extract_stream_id(uri: &str) -> Option<&str> {
    let after_scheme = uri.split_once("://").map(|(_, rest)| rest).unwrap_or(uri);
    let path_part = after_scheme.split_once('/').map(|(_, rest)| rest)?;
    let trimmed = path_part
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(path_part);
    let trimmed = trimmed
        .split_once('#')
        .map(|(p, _)| p)
        .unwrap_or(trimmed)
        .trim_matches('/');
    if trimmed.len() == 32 && trimmed.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Some(trimmed)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeParseError {
    Malformed,
    Unsatisfiable,
}

/// Parse an HTTP `Range: bytes=...` header into an inclusive `[start, end]`
/// byte span.
///
/// Bounded ranges (`bytes=start-end`) are preserved intact across aligned
/// `MEDIA_BLOCK_SIZE` boundaries (up to `MAX_BOUNDED_RANGE_BYTES`) because
/// macOS `WKURLSchemeHandler` / `AVFoundation` treats a shortened 206 reply to
/// a bounded sample range as EOF for that range, feeding truncated NAL units
/// into VideoToolbox (manifesting as bright-green macroblocks during 2x speed).
/// Open-ended ranges (`bytes=start-`) are capped to `OPEN_RANGE_WINDOW_BYTES`.
pub fn parse_http_range(header: &str, total_size: u64) -> Result<(u64, u64), RangeParseError> {
    if total_size == 0 {
        return Err(RangeParseError::Unsatisfiable);
    }
    let trimmed = header.trim();
    let spec = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
        .ok_or(RangeParseError::Malformed)?
        .split(',')
        .next()
        .unwrap_or("")
        .trim();
    let (start_str, end_str) = spec.split_once('-').ok_or(RangeParseError::Malformed)?;
    let (start, req_end, is_open_ended) = if start_str.is_empty() {
        let suffix: u64 = end_str.trim().parse().map_err(|_| RangeParseError::Malformed)?;
        if suffix == 0 {
            return Err(RangeParseError::Unsatisfiable);
        }
        let s = total_size.saturating_sub(suffix);
        (s, total_size - 1, false)
    } else {
        let s: u64 = start_str.trim().parse().map_err(|_| RangeParseError::Malformed)?;
        if s >= total_size {
            return Err(RangeParseError::Unsatisfiable);
        }
        if end_str.trim().is_empty() {
            (s, total_size - 1, true)
        } else {
            let parsed_end: u64 = end_str.trim().parse().map_err(|_| RangeParseError::Malformed)?;
            if parsed_end < s {
                return Err(RangeParseError::Malformed);
            }
            (s, parsed_end.min(total_size - 1), false)
        }
    };

    let cap = if is_open_ended {
        OPEN_RANGE_WINDOW_BYTES
    } else {
        MAX_BOUNDED_RANGE_BYTES
    };
    let max_end = start
        .saturating_add(cap.saturating_sub(1))
        .min(total_size - 1);
    Ok((start, req_end.min(max_end)))
}

#[derive(Debug, Clone)]
pub struct OpenStreamInfo {
    pub stream_id: String,
    pub mime: &'static str,
    pub total_size: u64,
}

#[derive(Debug, Clone)]
pub struct MediaRangeFetch {
    pub owner_label: String,
    pub stream_id: String,
    pub req_id: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone)]
pub struct MediaHttpResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub content_range: Option<String>,
    pub content_length: u64,
    pub accept_ranges: bool,
    pub body: Vec<u8>,
}

impl MediaHttpResponse {
    fn error(status: u16, content_range: Option<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            content_range,
            content_length: 0,
            accept_ranges: false,
            body: Vec::new(),
        }
    }
}

struct InFlightBlock {
    req_id: String,
    waiters: Vec<oneshot::Sender<Result<Arc<Vec<u8>>, String>>>,
}

struct StreamEntry {
    owner_label: String,
    total_size: u64,
    mime: &'static str,
    seq: u64,
    cache: HashMap<u64, Arc<Vec<u8>>>,
    lru: VecDeque<u64>,
    in_flight: HashMap<u64, InFlightBlock>,
    req_to_block: HashMap<String, u64>,
}

impl StreamEntry {
    fn get_cached(&mut self, block_idx: u64) -> Option<Arc<Vec<u8>>> {
        let data = self.cache.get(&block_idx).cloned()?;
        self.lru.retain(|&b| b != block_idx);
        self.lru.push_back(block_idx);
        Some(data)
    }

    fn put_cached(&mut self, block_idx: u64, data: Arc<Vec<u8>>) {
        if self.cache.contains_key(&block_idx) {
            self.lru.retain(|&b| b != block_idx);
        } else if self.cache.len() >= MAX_CACHED_BLOCKS_PER_STREAM
            && let Some(evicted) = self.lru.pop_front()
        {
            self.cache.remove(&evicted);
        }
        self.cache.insert(block_idx, data);
        self.lru.push_back(block_idx);
    }

    fn cancel_all(&mut self, reason: &str) {
        self.req_to_block.clear();
        for (_, inflight) in self.in_flight.drain() {
            for waiter in inflight.waiters {
                let _ = waiter.send(Err(reason.to_string()));
            }
        }
    }
}

#[derive(Default)]
struct Inner {
    next_seq: u64,
    streams: HashMap<String, StreamEntry>,
}

#[derive(Clone, Default)]
pub struct MediaStreamManager {
    inner: Arc<Mutex<Inner>>,
}

fn random_hex_16() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("rng failed: {e}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

impl MediaStreamManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_stream(
        &self,
        owner_label: &str,
        total_size: u64,
        mime: &str,
    ) -> Result<OpenStreamInfo, String> {
        if total_size == 0 {
            return Err("media stream requires non-empty file".into());
        }
        let validated_mime = validate_stream_mime(mime)
            .ok_or_else(|| format!("unsupported media stream mime: {mime}"))?;
        let stream_id = random_hex_16()?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // Enforce per-owner cap by evicting the oldest stream of this owner.
        let mut owner_streams: Vec<(u64, String)> = guard
            .streams
            .iter()
            .filter(|(_, s)| s.owner_label == owner_label)
            .map(|(id, s)| (s.seq, id.clone()))
            .collect();
        if owner_streams.len() >= MAX_STREAMS_PER_OWNER {
            owner_streams.sort_by_key(|(seq, _)| *seq);
            let remove_count = owner_streams.len() + 1 - MAX_STREAMS_PER_OWNER;
            for (_, old_id) in owner_streams.into_iter().take(remove_count) {
                if let Some(mut old) = guard.streams.remove(&old_id) {
                    old.cancel_all("evicted by newer media stream");
                }
            }
        }

        guard.next_seq = guard.next_seq.saturating_add(1);
        let seq = guard.next_seq;
        guard.streams.insert(
            stream_id.clone(),
            StreamEntry {
                owner_label: owner_label.to_string(),
                total_size,
                mime: validated_mime,
                seq,
                cache: HashMap::new(),
                lru: VecDeque::new(),
                in_flight: HashMap::new(),
                req_to_block: HashMap::new(),
            },
        );
        Ok(OpenStreamInfo {
            stream_id,
            mime: validated_mime,
            total_size,
        })
    }

    pub fn close_stream(&self, owner_label: &str, stream_id: &str) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches_owner = guard
            .streams
            .get(stream_id)
            .is_some_and(|s| s.owner_label == owner_label);
        if !matches_owner {
            return false;
        }
        if let Some(mut entry) = guard.streams.remove(stream_id) {
            entry.cancel_all("media stream closed");
            return true;
        }
        false
    }

    pub fn close_owner(&self, owner_label: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = guard
            .streams
            .iter()
            .filter(|(_, s)| s.owner_label == owner_label)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(mut entry) = guard.streams.remove(&id) {
                entry.cancel_all("owner window closed");
            }
        }
    }

    pub fn complete_range(
        &self,
        owner_label: &str,
        stream_id: &str,
        req_id: &str,
        result: Result<Vec<u8>, String>,
    ) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.streams.get_mut(stream_id) else {
            return false;
        };
        if entry.owner_label != owner_label {
            return false;
        }
        let Some(block_idx) = entry.req_to_block.remove(req_id) else {
            return false;
        };
        let Some(inflight) = entry.in_flight.remove(&block_idx) else {
            return false;
        };
        match result {
            Ok(bytes) => {
                let arc = Arc::new(bytes);
                entry.put_cached(block_idx, arc.clone());
                for waiter in inflight.waiters {
                    let _ = waiter.send(Ok(arc.clone()));
                }
            }
            Err(err) => {
                for waiter in inflight.waiters {
                    let _ = waiter.send(Err(err.clone()));
                }
            }
        }
        true
    }

    /// Resolve a custom-protocol HTTP request (`GET` / `HEAD` / `OPTIONS`) for
    /// an `omt-media://` stream. Calls `emit_fetch` once per uncached aligned
    /// block covering the requested range (pipelined in parallel).
    pub async fn handle_request<F>(
        &self,
        uri: &str,
        method: &str,
        range_header: Option<&str>,
        emit_fetch: F,
    ) -> MediaHttpResponse
    where
        F: Fn(MediaRangeFetch),
    {
        if method.eq_ignore_ascii_case("OPTIONS") {
            return MediaHttpResponse {
                status: 204,
                content_type: "text/plain; charset=utf-8",
                content_range: None,
                content_length: 0,
                accept_ranges: true,
                body: Vec::new(),
            };
        }

        let Some(stream_id) = extract_stream_id(uri) else {
            return MediaHttpResponse::error(404, None);
        };

        let (total_size, mime) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.streams.get(stream_id) else {
                return MediaHttpResponse::error(404, None);
            };
            (entry.total_size, entry.mime)
        };

        if method.eq_ignore_ascii_case("HEAD") {
            return MediaHttpResponse {
                status: 200,
                content_type: mime,
                content_range: None,
                content_length: total_size,
                accept_ranges: true,
                body: Vec::new(),
            };
        }

        if !method.eq_ignore_ascii_case("GET") {
            return MediaHttpResponse::error(405, None);
        }

        let (is_partial, start, end) = match range_header {
            Some(raw) if !raw.trim().is_empty() => match parse_http_range(raw, total_size) {
                Ok((s, e)) => (true, s, e),
                Err(RangeParseError::Unsatisfiable) => {
                    return MediaHttpResponse::error(416, Some(format!("bytes */{total_size}")));
                }
                Err(RangeParseError::Malformed) => {
                    return MediaHttpResponse::error(400, None);
                }
            },
            _ => {
                if total_size <= MEDIA_BLOCK_SIZE {
                    (false, 0, total_size - 1)
                } else {
                    (true, 0, MEDIA_BLOCK_SIZE - 1)
                }
            }
        };

        let first_block = start / MEDIA_BLOCK_SIZE;
        let last_block = end / MEDIA_BLOCK_SIZE;

        enum BlockStep {
            Cached(u64, Arc<Vec<u8>>),
            Wait(
                u64,
                oneshot::Receiver<Result<Arc<Vec<u8>>, String>>,
                Option<String>,
            ),
        }

        let mut steps = Vec::with_capacity((last_block - first_block + 1) as usize);
        let mut fetches_to_emit = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.streams.get_mut(stream_id) else {
                return MediaHttpResponse::error(404, None);
            };
            for block_idx in first_block..=last_block {
                if let Some(cached) = entry.get_cached(block_idx) {
                    steps.push(BlockStep::Cached(block_idx, cached));
                } else {
                    let (tx, rx) = oneshot::channel();
                    if let Some(existing) = entry.in_flight.get_mut(&block_idx) {
                        existing.waiters.push(tx);
                        steps.push(BlockStep::Wait(block_idx, rx, None));
                    } else {
                        let req_id = match random_hex_16() {
                            Ok(id) => id,
                            Err(_) => return MediaHttpResponse::error(500, None),
                        };
                        let block_offset = block_idx * MEDIA_BLOCK_SIZE;
                        let block_len = MEDIA_BLOCK_SIZE.min(total_size - block_offset);
                        let fetch = MediaRangeFetch {
                            owner_label: entry.owner_label.clone(),
                            stream_id: stream_id.to_string(),
                            req_id: req_id.clone(),
                            offset: block_offset,
                            length: block_len,
                        };
                        entry.req_to_block.insert(req_id.clone(), block_idx);
                        entry.in_flight.insert(
                            block_idx,
                            InFlightBlock {
                                req_id: req_id.clone(),
                                waiters: vec![tx],
                            },
                        );
                        fetches_to_emit.push(fetch);
                        steps.push(BlockStep::Wait(block_idx, rx, Some(req_id)));
                    }
                }
            }
        }

        for fetch in fetches_to_emit {
            emit_fetch(fetch);
        }

        let deadline = tokio::time::Instant::now() + RANGE_FETCH_TIMEOUT;
        let expected_len = (end - start + 1) as usize;
        let mut assembled = Vec::with_capacity(expected_len);

        for step in steps {
            let (block_idx, block) = match step {
                BlockStep::Cached(idx, data) => (idx, data),
                BlockStep::Wait(idx, rx, timed_req_id) => {
                    match tokio::time::timeout_at(deadline, rx).await {
                        Ok(Ok(Ok(data))) => (idx, data),
                        Ok(Ok(Err(_))) => return MediaHttpResponse::error(502, None),
                        Ok(Err(_)) => return MediaHttpResponse::error(404, None),
                        Err(_) => {
                            if let Some(req_id) = timed_req_id {
                                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(entry) = guard.streams.get_mut(stream_id)
                                    && entry
                                        .in_flight
                                        .get(&idx)
                                        .is_some_and(|i| i.req_id == req_id)
                                {
                                    entry.req_to_block.remove(&req_id);
                                    if let Some(inflight) = entry.in_flight.remove(&idx) {
                                        for waiter in inflight.waiters {
                                            let _ = waiter.send(Err("timeout".into()));
                                        }
                                    }
                                }
                            }
                            return MediaHttpResponse::error(504, None);
                        }
                    }
                }
            };
            let block_offset = block_idx * MEDIA_BLOCK_SIZE;
            let slice_start = start.max(block_offset);
            let slice_end_incl = end.min(block_offset + MEDIA_BLOCK_SIZE - 1);
            let rel_start = (slice_start - block_offset) as usize;
            let rel_end_excl = (slice_end_incl - block_offset + 1) as usize;
            if rel_end_excl > block.len() || rel_start >= rel_end_excl {
                return MediaHttpResponse::error(502, None);
            }
            assembled.extend_from_slice(&block[rel_start..rel_end_excl]);
        }

        if assembled.len() != expected_len {
            return MediaHttpResponse::error(502, None);
        }
        let content_length = assembled.len() as u64;
        MediaHttpResponse {
            status: if is_partial { 206 } else { 200 },
            content_type: mime,
            content_range: if is_partial {
                Some(format!("bytes {start}-{end}/{total_size}"))
            } else {
                None
            },
            content_length,
            accept_ranges: true,
            body: assembled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_allowlist_accepts_media_and_rejects_active_docs() {
        assert_eq!(validate_stream_mime("video/mp4"), Some("video/mp4"));
        assert_eq!(validate_stream_mime("Audio/MPEG; charset=utf-8"), Some("audio/mpeg"));
        assert_eq!(validate_stream_mime("audio/x-wav"), Some("audio/wav"));
        assert_eq!(validate_stream_mime("text/html"), None);
        assert_eq!(validate_stream_mime("image/svg+xml"), None);
        assert_eq!(validate_stream_mime("application/javascript"), None);
    }

    #[test]
    fn extract_stream_id_handles_all_platform_uri_forms() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(extract_stream_id(&format!("omt-media://localhost/{id}")), Some(id));
        assert_eq!(extract_stream_id(&format!("http://omt-media.localhost/{id}?t=1")), Some(id));
        assert_eq!(extract_stream_id(&format!("https://omt-media.localhost/{id}#frag")), Some(id));
        assert_eq!(extract_stream_id("omt-media://localhost/../etc/passwd"), None);
        assert_eq!(extract_stream_id("omt-media://localhost/short"), None);
    }

    #[test]
    fn parse_http_range_preserves_bounded_cross_block_and_caps_open_ended() {
        let total = 3 * MEDIA_BLOCK_SIZE + 100;
        assert_eq!(parse_http_range("bytes=0-1", total), Ok((0, 1)));
        // Open-ended range caps to OPEN_RANGE_WINDOW_BYTES (1 MiB).
        assert_eq!(parse_http_range("bytes=0-", total), Ok((0, OPEN_RANGE_WINDOW_BYTES - 1)));
        // Bounded range straddling block 0 -> block 1 is preserved intact (never truncated at 512 KiB).
        assert_eq!(
            parse_http_range(&format!("bytes={}-{}", MEDIA_BLOCK_SIZE - 10, MEDIA_BLOCK_SIZE + 10), total),
            Ok((MEDIA_BLOCK_SIZE - 10, MEDIA_BLOCK_SIZE + 10))
        );
        // Suffix range at end of file.
        assert_eq!(parse_http_range("bytes=-50", total), Ok((total - 50, total - 1)));
        assert_eq!(parse_http_range(&format!("bytes={total}-"), total), Err(RangeParseError::Unsatisfiable));
        assert_eq!(parse_http_range("items=0-1", total), Err(RangeParseError::Malformed));
    }

    #[tokio::test]
    async fn handle_request_serves_206_caches_block_and_enforces_owner() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mgr = MediaStreamManager::new();
        let total = 2 * MEDIA_BLOCK_SIZE + 128;
        let info = mgr.open_stream("main", total, "video/mp4").unwrap();
        let uri = format!("omt-media://localhost/{}", info.stream_id);

        // HEAD returns metadata without fetching bytes.
        let head_fetched = Arc::new(AtomicBool::new(false));
        let hf = Arc::clone(&head_fetched);
        let head = mgr
            .handle_request(&uri, "HEAD", None, move |_| {
                hf.store(true, Ordering::SeqCst);
            })
            .await;
        assert_eq!(head.status, 200);
        assert_eq!(head.content_length, total);
        assert!(head.accept_ranges);
        assert!(!head_fetched.load(Ordering::SeqCst));

        // First Range request triggers a single 512 KiB block fetch.
        let mgr_reply = mgr.clone();
        let resp1 = mgr
            .handle_request(&uri, "GET", Some("bytes=0-1"), move |fetch| {
                assert_eq!(fetch.offset, 0);
                assert_eq!(fetch.length, MEDIA_BLOCK_SIZE);
                // Wrong owner must be ignored.
                assert!(!mgr_reply.complete_range("other", &fetch.stream_id, &fetch.req_id, Ok(vec![9; 2])));
                let mut payload = vec![0xABu8; MEDIA_BLOCK_SIZE as usize];
                payload[0] = 0x11;
                payload[1] = 0x22;
                payload[(MEDIA_BLOCK_SIZE - 1) as usize] = 0xEE;
                assert!(mgr_reply.complete_range("main", &fetch.stream_id, &fetch.req_id, Ok(payload)));
            })
            .await;
        assert_eq!(resp1.status, 206);
        assert_eq!(resp1.content_range.as_deref(), Some(format!("bytes 0-1/{total}").as_str()));
        assert_eq!(resp1.body, vec![0x11, 0x22]);

        // Second Range inside the same 512 KiB block hits LRU cache with zero fetch.
        let second_fetched = Arc::new(AtomicBool::new(false));
        let sf = Arc::clone(&second_fetched);
        let resp2 = mgr
            .handle_request(&uri, "GET", Some("bytes=1-3"), move |_| {
                sf.store(true, Ordering::SeqCst);
            })
            .await;
        assert!(!second_fetched.load(Ordering::SeqCst));
        assert_eq!(resp2.status, 206);
        assert_eq!(resp2.body, vec![0x22, 0xAB, 0xAB]);

        // Cross-block bounded Range (block 0 cached + block 1 + block 2 uncached)
        // fetches missing blocks and assembles exact contiguous bytes without truncation.
        let cross_start = MEDIA_BLOCK_SIZE - 2;
        let cross_end = 2 * MEDIA_BLOCK_SIZE + 3;
        let fetch_count = Arc::new(AtomicUsize::new(0));
        let fc = Arc::clone(&fetch_count);
        let mgr_cross = mgr.clone();
        let resp_cross = mgr
            .handle_request(
                &uri,
                "GET",
                Some(&format!("bytes={cross_start}-{cross_end}")),
                move |fetch| {
                    fc.fetch_add(1, Ordering::SeqCst);
                    let fill = if fetch.offset == MEDIA_BLOCK_SIZE { 0xCDu8 } else { 0x55u8 };
                    let payload = vec![fill; fetch.length as usize];
                    assert!(mgr_cross.complete_range("main", &fetch.stream_id, &fetch.req_id, Ok(payload)));
                },
            )
            .await;
        assert_eq!(fetch_count.load(Ordering::SeqCst), 2);
        assert_eq!(resp_cross.status, 206);
        assert_eq!(
            resp_cross.content_range.as_deref(),
            Some(format!("bytes {cross_start}-{cross_end}/{total}").as_str())
        );
        assert_eq!(resp_cross.body.len(), (cross_end - cross_start + 1) as usize);
        assert_eq!(&resp_cross.body[..2], &[0xAB, 0xEE]);
        assert_eq!(resp_cross.body[2], 0xCD);
        assert_eq!(&resp_cross.body[resp_cross.body.len() - 4..], &[0x55, 0x55, 0x55, 0x55]);

        // Close by wrong owner fails; close by owner invalidates stream.
        assert!(!mgr.close_stream("other", &info.stream_id));
        assert!(mgr.close_stream("main", &info.stream_id));
        let gone = mgr.handle_request(&uri, "GET", Some("bytes=0-1"), |_| {}).await;
        assert_eq!(gone.status, 404);
    }
}
