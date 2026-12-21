use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

/// Open the autostart log in append mode, truncating first if it is larger than
/// `MAX_LOG_BYTES`. Returns a file handle suitable for duplicating onto stdout
/// and stderr.
pub fn open_truncate_if_large(path: &Path) -> io::Result<File> {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = File::create(path)?;
        }
    }
    OpenOptions::new().append(true).create(true).open(path)
}

pub fn writeln_utc(f: &mut File, msg: &str) -> io::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    writeln!(f, "[{now}] {msg}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn creates_missing_file() {
        let d = tempdir().unwrap();
        let p = d.path().join("autostart.log");
        let mut f = open_truncate_if_large(&p).unwrap();
        writeln!(f, "hello").unwrap();
        drop(f);
        let data = std::fs::read_to_string(&p).unwrap();
        assert_eq!(data, "hello\n");
    }

    #[test]
    fn appends_when_small() {
        let d = tempdir().unwrap();
        let p = d.path().join("autostart.log");
        std::fs::write(&p, "old\n").unwrap();
        let mut f = open_truncate_if_large(&p).unwrap();
        writeln!(f, "new").unwrap();
        drop(f);
        let data = std::fs::read_to_string(&p).unwrap();
        assert_eq!(data, "old\nnew\n");
    }

    #[test]
    fn truncates_when_too_large() {
        let d = tempdir().unwrap();
        let p = d.path().join("autostart.log");
        let big = vec![b'x'; (MAX_LOG_BYTES + 1) as usize];
        std::fs::write(&p, &big).unwrap();
        let mut f = open_truncate_if_large(&p).unwrap();
        writeln!(f, "fresh").unwrap();
        drop(f);
        let data = std::fs::read_to_string(&p).unwrap();
        assert_eq!(data, "fresh\n");
    }
}
