use anyhow::{Context, Result};
use std::path::Path;

/// What the worker record says, with "could not be read" kept apart from
/// "there is none" (issue #16, codex round 12, finding 5): folding a read
/// failure or garbage into `None` made the launcher treat an unreadable
/// record as an empty slot and copy the slot over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidFileReading {
    /// No record at the path.
    Missing,
    /// A record naming a process.
    Pid(u32),
    /// A record that is there but does not name a process (empty, garbage,
    /// or a torn write).
    Unparseable,
    /// The record could not be read at all.
    Unreadable(String),
}

pub fn read_record(path: &Path) -> PidFileReading {
    match std::fs::read_to_string(path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(pid) => PidFileReading::Pid(pid),
            Err(_) => PidFileReading::Unparseable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PidFileReading::Missing,
        Err(error) => PidFileReading::Unreadable(format!(
            "the worker record {} cannot be read ({error})",
            path.display()
        )),
    }
}

pub fn write_atomic(path: &Path, pid: u32) -> Result<()> {
    let tmp = path.with_extension("pid.tmp");
    std::fs::write(&tmp, format!("{pid}\n")).context("write tmp pidfile")?;
    std::fs::rename(&tmp, path).context("rename tmp pidfile")?;
    Ok(())
}

pub fn delete_best_effort(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn write_then_read() {
        let d = tempdir().unwrap();
        let p = d.path().join("worker.pid");
        write_atomic(&p, 1234).unwrap();
        assert_eq!(read_record(&p), PidFileReading::Pid(1234));
    }

    #[test]
    fn read_missing_is_missing() {
        let d = tempdir().unwrap();
        let p = d.path().join("nope.pid");
        assert_eq!(read_record(&p), PidFileReading::Missing);
    }

    #[test]
    fn read_garbage_is_unparseable_not_missing() {
        let d = tempdir().unwrap();
        let p = d.path().join("worker.pid");
        std::fs::write(&p, "not-a-number").unwrap();
        assert_eq!(read_record(&p), PidFileReading::Unparseable);
        std::fs::write(&p, "").unwrap();
        assert_eq!(read_record(&p), PidFileReading::Unparseable);
    }

    #[test]
    fn read_of_a_directory_is_unreadable_not_missing() {
        let d = tempdir().unwrap();
        let p = d.path().join("worker.pid");
        std::fs::create_dir(&p).unwrap();
        assert!(matches!(read_record(&p), PidFileReading::Unreadable(_)));
    }

    #[test]
    fn delete_missing_is_ok() {
        let d = tempdir().unwrap();
        let p = d.path().join("nope.pid");
        delete_best_effort(&p);
    }
}
