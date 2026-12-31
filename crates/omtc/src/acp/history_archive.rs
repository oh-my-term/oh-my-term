use crate::acp::AcpWireEvent;
use serde::Deserialize;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Per-session disk history archive ceilings.
///
/// The hot in-memory ring in `SessionState` stays small (`MAX_HISTORY_EVENTS` /
/// `MAX_HISTORY_BYTES`), while this append-only JSONL archive retains a bounded
/// session timeline on disk so viewers can page back to the very beginning of
/// long sessions and inspect evicted tool/thought details on demand.
pub(crate) const MAX_ARCHIVE_EVENTS: usize = 250_000;
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArchiveEntry {
    seq: u64,
    offset: u64,
    len: u32,
}

#[derive(Deserialize)]
struct SeqHeader {
    seq: u64,
}

pub(crate) fn persisted_history_archive_path(store_dir: &Path, sid: &str) -> PathBuf {
    let safe: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    store_dir.join(format!("{safe}.history.jsonl"))
}

pub(crate) struct AcpHistoryArchive {
    path: PathBuf,
    entries: Vec<ArchiveEntry>,
    total_bytes: u64,
    max_events: usize,
    max_bytes: u64,
    writer: Option<File>,
    disabled: bool,
}

impl AcpHistoryArchive {
    pub(crate) fn create_fresh(path: PathBuf) -> Self {
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            entries: Vec::new(),
            total_bytes: 0,
            max_events: MAX_ARCHIVE_EVENTS,
            max_bytes: MAX_ARCHIVE_BYTES,
            writer: None,
            disabled: false,
        }
    }

    pub(crate) fn open_or_load(path: PathBuf) -> Self {
        Self::open_or_load_with_limits(path, MAX_ARCHIVE_EVENTS, MAX_ARCHIVE_BYTES)
    }

    pub(crate) fn open_or_load_with_limits(
        path: PathBuf,
        max_events: usize,
        max_bytes: u64,
    ) -> Self {
        let mut archive = Self {
            path,
            entries: Vec::new(),
            total_bytes: 0,
            max_events: max_events.max(1),
            max_bytes: max_bytes.max(1024),
            writer: None,
            disabled: false,
        };
        archive.load_existing();
        archive
    }

    /// Open an existing archive read-only and index contiguous entries up to
    /// `max_seq` without ever mutating or truncating the underlying file (safe
    /// to call on a live parent session's archive).
    pub(crate) fn open_read_only_up_to(path: PathBuf, max_seq: u64) -> Self {
        let mut archive = Self {
            path,
            entries: Vec::new(),
            total_bytes: 0,
            max_events: MAX_ARCHIVE_EVENTS,
            max_bytes: MAX_ARCHIVE_BYTES,
            writer: None,
            disabled: false,
        };
        if max_seq == 0 {
            archive.disabled = true;
            return archive;
        }
        let Ok(file) = File::open(&archive.path) else {
            archive.disabled = true;
            return archive;
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut offset = 0u64;
        loop {
            line.clear();
            let Ok(read_len) = reader.read_until(b'\n', &mut line) else {
                break;
            };
            if read_len == 0 || !line.ends_with(b"\n") {
                break;
            }
            let mut json_len = line.len() - 1;
            if json_len > 0 && line[json_len - 1] == b'\r' {
                json_len -= 1;
            }
            let Ok(header) = serde_json::from_slice::<SeqHeader>(&line[..json_len]) else {
                break;
            };
            if header.seq == 0 {
                break;
            }
            if header.seq > max_seq {
                break;
            }
            if let Some(prev) = archive.entries.last()
                && header.seq != prev.seq.saturating_add(1)
            {
                break;
            }
            let Ok(entry_len) = u32::try_from(json_len) else {
                break;
            };
            archive.entries.push(ArchiveEntry {
                seq: header.seq,
                offset,
                len: entry_len,
            });
            offset = offset.saturating_add(read_len as u64);
            if header.seq == max_seq {
                break;
            }
        }
        archive.total_bytes = offset;
        if archive.entries.is_empty() {
            archive.disabled = true;
        }
        archive
    }

    pub(crate) fn path_exists(&self) -> bool {
        !self.disabled && self.path.exists()
    }

    fn load_existing(&mut self) {
        let Ok(file) = File::open(&self.path) else {
            return;
        };
        let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut offset = 0u64;
        let mut truncated = false;

        loop {
            line.clear();
            let Ok(read_len) = reader.read_until(b'\n', &mut line) else {
                truncated = true;
                break;
            };
            if read_len == 0 {
                break;
            }
            if !line.ends_with(b"\n") {
                // Incomplete trailing line from a crash mid-write.
                truncated = true;
                break;
            }
            let mut json_len = line.len() - 1;
            if json_len > 0 && line[json_len - 1] == b'\r' {
                json_len -= 1;
            }
            let Ok(header) = serde_json::from_slice::<SeqHeader>(&line[..json_len]) else {
                truncated = true;
                break;
            };
            if header.seq == 0 {
                truncated = true;
                break;
            }
            if let Some(prev) = self.entries.last()
                && header.seq != prev.seq.saturating_add(1)
            {
                truncated = true;
                break;
            }
            let Ok(entry_len) = u32::try_from(json_len) else {
                truncated = true;
                break;
            };
            self.entries.push(ArchiveEntry {
                seq: header.seq,
                offset,
                len: entry_len,
            });
            offset = offset.saturating_add(read_len as u64);
        }

        drop(reader);
        self.total_bytes = offset;
        if truncated
            && offset < file_len
            && let Ok(f) = OpenOptions::new().write(true).open(&self.path)
        {
            let _ = f.set_len(offset);
        }
    }

    pub(crate) fn floor(&self) -> Option<u64> {
        if self.disabled {
            return None;
        }
        self.entries.first().map(|e| e.seq)
    }

    pub(crate) fn last_seq(&self) -> Option<u64> {
        if self.disabled {
            return None;
        }
        self.entries.last().map(|e| e.seq)
    }

    pub(crate) fn append_encoded(&mut self, seq: u64, encoded_json: &[u8]) {
        if self.disabled || seq == 0 || encoded_json.is_empty() {
            return;
        }
        if let Some(last) = self.entries.last() {
            if seq <= last.seq {
                return;
            }
            if seq != last.seq.saturating_add(1) {
                tracing::warn!(
                    path = %self.path.display(),
                    expected_seq = last.seq.saturating_add(1),
                    actual_seq = seq,
                    "ACP history archive sequence gap; disabling archive for session"
                );
                self.disable_on_error();
                return;
            }
        }
        let Ok(entry_len) = u32::try_from(encoded_json.len()) else {
            self.disable_on_error();
            return;
        };
        if let Err(err) = self.write_line(encoded_json) {
            tracing::warn!(
                path = %self.path.display(),
                %err,
                "failed appending ACP history archive; falling back to RAM history"
            );
            self.disable_on_error();
            return;
        }
        let offset = self.total_bytes;
        self.entries.push(ArchiveEntry {
            seq,
            offset,
            len: entry_len,
        });
        self.total_bytes = self
            .total_bytes
            .saturating_add(encoded_json.len() as u64)
            .saturating_add(1);
        if (self.entries.len() > self.max_events || self.total_bytes > self.max_bytes)
            && let Err(err) = self.compact_oldest()
        {
            tracing::warn!(
                path = %self.path.display(),
                %err,
                "failed compacting ACP history archive; falling back to RAM history"
            );
            self.disable_on_error();
        }
    }

    pub(crate) fn reset_with_events(&mut self, events: &[(Arc<AcpWireEvent>, usize)]) {
        self.writer = None;
        self.entries.clear();
        self.total_bytes = 0;
        self.disabled = false;
        if events.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        if let Err(err) = self.rewrite_all_events(events) {
            tracing::warn!(
                path = %self.path.display(),
                %err,
                "failed resetting ACP history archive; falling back to RAM history"
            );
            self.disable_on_error();
        }
    }

    pub(crate) fn backfill_missing_from(&mut self, events: &[AcpWireEvent]) {
        if self.disabled || events.is_empty() {
            return;
        }
        let Some(first) = events.first() else {
            return;
        };
        let Some(last) = events.last() else {
            return;
        };
        if first.seq == 0
            || !events
                .windows(2)
                .all(|pair| pair[0].seq.checked_add(1) == Some(pair[1].seq))
        {
            return;
        }
        match self.last_seq() {
            None => {
                for ev in events {
                    let bytes = ev.encode();
                    self.append_encoded(ev.seq, &bytes);
                }
            }
            Some(arch_last) if arch_last >= last.seq => {
                // Archive already holds the full snapshot range (and possibly a crash tail).
                if self.floor().is_some_and(|f| f > first.seq) {
                    let wrapped: Vec<_> = events
                        .iter()
                        .map(|ev| {
                            let bytes = ev.encode().len();
                            (Arc::new(ev.clone()), bytes)
                        })
                        .collect();
                    self.reset_with_events(&wrapped);
                }
            }
            Some(arch_last) if arch_last.saturating_add(1) >= first.seq => {
                for ev in events.iter().filter(|ev| ev.seq > arch_last) {
                    let bytes = ev.encode();
                    self.append_encoded(ev.seq, &bytes);
                }
            }
            Some(_) => {
                // Gap between stale archive and persisted snapshot: re-seed cleanly from snapshot.
                let wrapped: Vec<_> = events
                    .iter()
                    .map(|ev| {
                        let bytes = ev.encode().len();
                        (Arc::new(ev.clone()), bytes)
                    })
                    .collect();
                self.reset_with_events(&wrapped);
            }
        }
    }

    pub(crate) fn read_event(&self, seq: u64) -> Option<(Arc<AcpWireEvent>, usize)> {
        if self.disabled {
            return None;
        }
        let idx = self.entries.binary_search_by_key(&seq, |e| e.seq).ok()?;
        let entry = self.entries[idx];
        let mut file = File::open(&self.path).ok()?;
        Self::read_entry(&mut file, entry)
    }

    pub(crate) fn read_tail_events(&self, after_seq: u64) -> Vec<(Arc<AcpWireEvent>, usize)> {
        if self.disabled || self.entries.is_empty() {
            return Vec::new();
        }
        let start = self.entries.partition_point(|e| e.seq <= after_seq);
        if start >= self.entries.len() {
            return Vec::new();
        }
        let Ok(mut file) = File::open(&self.path) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(self.entries.len() - start);
        for &entry in &self.entries[start..] {
            if let Some(item) = Self::read_entry(&mut file, entry) {
                out.push(item);
            } else {
                break;
            }
        }
        out
    }

    pub(crate) fn extend_window_descending(
        &self,
        after: u64,
        before: u64,
        limit: usize,
        max_bytes: usize,
        out: &mut Vec<Arc<AcpWireEvent>>,
        total_bytes: &mut usize,
    ) -> bool {
        if self.disabled || self.entries.is_empty() || out.len() >= limit {
            return false;
        }
        let end = self.entries.partition_point(|e| e.seq < before);
        if end == 0 {
            return false;
        }
        let Ok(mut file) = File::open(&self.path) else {
            return false;
        };
        for &entry in self.entries[..end].iter().rev() {
            if entry.seq <= after || out.len() >= limit {
                break;
            }
            let Some((event, raw_len)) = Self::read_entry(&mut file, entry) else {
                break;
            };
            let (summary, len) = event.history_summary(raw_len);
            if !out.is_empty() && *total_bytes + len > max_bytes {
                return true;
            }
            out.push(summary);
            *total_bytes += len;
        }
        false
    }

    pub(crate) fn extend_after_ascending(
        &self,
        cursor: u64,
        through: u64,
        limit: usize,
        max_bytes: usize,
        out: &mut Vec<Arc<AcpWireEvent>>,
        total_bytes: &mut usize,
    ) -> bool {
        if self.disabled || self.entries.is_empty() || out.len() >= limit {
            return false;
        }
        let start = self.entries.partition_point(|e| e.seq <= cursor);
        if start >= self.entries.len() {
            return false;
        }
        let Ok(mut file) = File::open(&self.path) else {
            return false;
        };
        for &entry in &self.entries[start..] {
            if entry.seq > through || out.len() >= limit {
                break;
            }
            let Some((event, raw_len)) = Self::read_entry(&mut file, entry) else {
                break;
            };
            let (summary, len) = event.history_summary(raw_len);
            if !out.is_empty() && *total_bytes + len > max_bytes {
                return true;
            }
            out.push(summary);
            *total_bytes += len;
        }
        false
    }

    fn read_entry(file: &mut File, entry: ArchiveEntry) -> Option<(Arc<AcpWireEvent>, usize)> {
        file.seek(SeekFrom::Start(entry.offset)).ok()?;
        let mut buf = vec![0u8; entry.len as usize];
        file.read_exact(&mut buf).ok()?;
        let ev: AcpWireEvent = serde_json::from_slice(&buf).ok()?;
        if ev.seq != entry.seq {
            return None;
        }
        Some((Arc::new(ev), buf.len()))
    }

    fn write_line(&mut self, encoded_json: &[u8]) -> std::io::Result<()> {
        if self.writer.is_none() {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.writer = Some(file);
        }
        let writer = self.writer.as_mut().expect("writer initialized above");
        writer.write_all(encoded_json)?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    fn rewrite_all_events(&mut self, events: &[(Arc<AcpWireEvent>, usize)]) -> std::io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("archive path missing parent"))?;
        std::fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let mut offset = 0u64;
        let mut new_entries = Vec::with_capacity(events.len());
        for (ev, _) in events {
            let encoded = ev.encode();
            let entry_len = u32::try_from(encoded.len())
                .map_err(|_| std::io::Error::other("ACP wire event exceeds u32 length"))?;
            tmp.write_all(&encoded)?;
            tmp.write_all(b"\n")?;
            new_entries.push(ArchiveEntry {
                seq: ev.seq,
                offset,
                len: entry_len,
            });
            offset = offset
                .saturating_add(encoded.len() as u64)
                .saturating_add(1);
        }
        tmp.flush()?;
        tmp.persist(&self.path).map_err(|e| e.error)?;
        self.entries = new_entries;
        self.total_bytes = offset;
        if self.entries.len() > self.max_events || self.total_bytes > self.max_bytes {
            self.compact_oldest()?;
        }
        Ok(())
    }

    // Under byte pressure reclaim optional content before losing whole turns.
    // Keep every sequence number, and leave the newest event intact.
    fn reclaim_details(&mut self, target: u64) -> std::io::Result<()> {
        self.writer = None;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("missing parent"))?;
        let mut src = BufReader::new(File::open(&self.path)?);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let mut out = std::io::BufWriter::new(&mut tmp);
        let mut entries = self.entries.clone();
        let mut saved = 0u64;
        let mut line = Vec::new();
        for (i, entry) in entries.iter_mut().enumerate() {
            entry.offset -= saved;
            line.clear();
            src.read_until(b'\n', &mut line)?;
            let old_len = line.len();
            if !line.ends_with(b"\n") {
                return Err(std::io::Error::other("incomplete archive row"));
            }
            if self.total_bytes - saved > target
                && i + 1 < self.entries.len()
                && entry.len > 192
                && let Ok(event) = serde_json::from_slice::<AcpWireEvent>(&line)
                && event.has_detail()
            {
                let (mut summary, _) = Arc::new(event).history_summary(old_len);
                let fields = Arc::make_mut(&mut summary).event.as_object_mut().unwrap();
                fields.remove("detail_deferred");
                fields.insert("detail_expired".into(), true.into());
                let encoded = summary.encode();
                if !encoded.is_empty() && encoded.len() < entry.len as usize {
                    entry.len = encoded.len() as u32;
                    line = encoded;
                    line.push(b'\n');
                    saved += (old_len - line.len()) as u64;
                }
            }
            out.write_all(&line)?;
        }
        out.flush()?;
        drop(out);
        drop(src);
        if saved > 0 {
            tmp.persist(&self.path).map_err(|e| e.error)?;
            self.entries = entries;
            self.total_bytes -= saved;
        }
        Ok(())
    }

    fn compact_oldest(&mut self) -> std::io::Result<()> {
        if self.entries.len() <= 1 {
            return Ok(());
        }
        // Drop oldest entries down to 75% of both count and byte ceilings so
        // compaction runs rarely while keeping a strictly contiguous tail.
        let target_events = (self.max_events * 3 / 4).max(1);
        let target_bytes = (self.max_bytes * 3 / 4).max(1);
        if self.total_bytes > self.max_bytes {
            self.reclaim_details(target_bytes)?;
            if self.entries.len() <= self.max_events && self.total_bytes <= target_bytes {
                return Ok(());
            }
        }
        let mut drop_idx = 0usize;
        while drop_idx + 1 < self.entries.len() {
            let remaining_events = self.entries.len() - drop_idx;
            let remaining_bytes = self
                .total_bytes
                .saturating_sub(self.entries[drop_idx].offset);
            if remaining_events <= target_events && remaining_bytes <= target_bytes {
                break;
            }
            drop_idx += 1;
        }
        if drop_idx == 0 {
            return Ok(());
        }
        let cut_offset = self.entries[drop_idx].offset;
        self.writer = None;

        let parent = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("archive path missing parent"))?;
        let mut src = File::open(&self.path)?;
        src.seek(SeekFrom::Start(cut_offset))?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        std::io::copy(&mut src, &mut tmp)?;
        tmp.flush()?;
        drop(src);
        tmp.persist(&self.path).map_err(|e| e.error)?;

        self.entries.drain(..drop_idx);
        for entry in &mut self.entries {
            entry.offset = entry.offset.saturating_sub(cut_offset);
        }
        self.total_bytes = self.total_bytes.saturating_sub(cut_offset);
        Ok(())
    }

    fn disable_on_error(&mut self) {
        self.writer = None;
        self.entries.clear();
        self.total_bytes = 0;
        self.disabled = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_event(seq: u64, text: &str) -> AcpWireEvent {
        AcpWireEvent {
            v: 1,
            seq,
            ts: 1_700_000_000_000 + seq,
            event: json!({ "type": "user_message", "text": text }),
        }
    }

    #[test]
    fn archive_roundtrip_window_and_crash_tail_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = persisted_history_archive_path(dir.path(), "acct~dev~sid-1");
        let mut archive = AcpHistoryArchive::create_fresh(path.clone());
        for seq in 1..=25u64 {
            let ev = make_event(seq, &format!("msg-{seq}"));
            let encoded = ev.encode();
            archive.append_encoded(seq, &encoded);
        }
        assert_eq!(archive.floor(), Some(1));
        assert_eq!(archive.last_seq(), Some(25));
        drop(archive);

        // Simulate crash leaving a half-written JSON line at the end.
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(b"{\"v\":1,\"seq\":26,\"ts\":1").unwrap();
        }

        let reopened = AcpHistoryArchive::open_or_load(path);
        assert_eq!(reopened.floor(), Some(1));
        assert_eq!(reopened.last_seq(), Some(25));
        let (ev1, _) = reopened.read_event(1).unwrap();
        assert_eq!(ev1.event["text"], "msg-1");
        let (ev25, _) = reopened.read_event(25).unwrap();
        assert_eq!(ev25.event["text"], "msg-25");

        let mut page = Vec::new();
        let mut bytes = 0usize;
        reopened.extend_window_descending(0, 15, 5, 192 * 1024, &mut page, &mut bytes);
        page.reverse();
        let seqs: Vec<u64> = page.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![10, 11, 12, 13, 14]);
    }

    #[test]
    fn byte_pressure_keeps_dialogue_and_contiguous_ids_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("details.jsonl");
        let mut archive = AcpHistoryArchive::open_or_load_with_limits(path.clone(), 100, 2048);
        for (i, event) in [
            json!({"type":"user_message","text":"question"}),
            json!({"type":"agent_thought_chunk","text":"x".repeat(800)}),
            json!({"type":"tool_call","title":"Read","raw_output":"y".repeat(800)}),
            json!({"type":"agent_message_chunk","text":"answer".repeat(120)}),
        ]
        .into_iter()
        .enumerate()
        {
            let seq = (i + 1) as u64;
            archive.append_encoded(
                seq,
                &AcpWireEvent {
                    v: 1,
                    seq,
                    ts: seq,
                    event,
                }
                .encode(),
            );
        }
        drop(archive);
        let archive = AcpHistoryArchive::open_or_load_with_limits(path, 100, 2048);
        assert_eq!(archive.floor(), Some(1));
        assert_eq!(archive.last_seq(), Some(4));
        assert!(archive.total_bytes <= 2048);
        assert_eq!(archive.read_event(1).unwrap().0.event["text"], "question");
        for seq in [2, 3] {
            let event = archive.read_event(seq).unwrap().0;
            assert_eq!(event.event["detail_expired"], true);
            assert!(!event.has_detail());
        }
        assert_eq!(archive.read_event(3).unwrap().0.event["title"], "Read");
        assert_eq!(
            archive.read_event(4).unwrap().0.event["text"],
            "answer".repeat(120)
        );
    }

    #[test]
    fn archive_compacts_cleanly_when_exceeding_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = persisted_history_archive_path(dir.path(), "compact-sid");
        let mut archive =
            AcpHistoryArchive::open_or_load_with_limits(path.clone(), 20, 1024 * 1024);
        for seq in 1..=25u64 {
            let ev = make_event(seq, &format!("line-{seq}"));
            archive.append_encoded(seq, &ev.encode());
        }
        let floor = archive.floor().unwrap();
        assert!(floor > 1, "compaction should advance floor");
        assert_eq!(archive.last_seq(), Some(25));
        for seq in floor..=25 {
            let (ev, _) = archive.read_event(seq).unwrap();
            assert_eq!(ev.seq, seq);
            assert_eq!(ev.event["text"], format!("line-{seq}"));
        }
        let reopened = AcpHistoryArchive::open_or_load_with_limits(path, 20, 1024 * 1024);
        assert_eq!(reopened.floor(), Some(floor));
        assert_eq!(reopened.last_seq(), Some(25));
    }
}
