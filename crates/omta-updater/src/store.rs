//! Owns `<root>/web/{active,pending,previous,previous-old,staging-*,tmp}` + `state.json`.

use crate::error::{Result, WebUpdaterError};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Store {
    root: PathBuf, // e.g. <app-private>/web/
}

impl Store {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn active(&self) -> PathBuf {
        self.root.join("active")
    }
    pub fn previous(&self) -> PathBuf {
        self.root.join("previous")
    }
    pub fn pending(&self) -> PathBuf {
        self.root.join("pending")
    }
    pub fn previous_old(&self) -> PathBuf {
        self.root.join("previous-old")
    }
    pub fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }
    /// Activation anchor: the verified bundle bytes + signed manifest kept
    /// beside `pending/` (NOT inside it — `verify_inner_integrity` rejects
    /// unlisted files). `activate_pending` re-verifies both against the
    /// pinned release key, so a same-uid process that rewrites the extracted
    /// tree (files AND `FILES.sha256`) cannot get the tampered copy activated.
    pub fn pending_bundle(&self) -> PathBuf {
        self.root.join("pending-bundle.tar.gz")
    }
    pub fn pending_manifest(&self) -> PathBuf {
        self.root.join("pending-manifest.json")
    }
    pub fn clear_pending_anchor(&self) -> Result<()> {
        for path in [self.pending_bundle(), self.pending_manifest()] {
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn new_staging_dir(&self) -> Result<PathBuf> {
        let mut rnd = [0u8; 8];
        getrandom::fill(&mut rnd).map_err(|e| WebUpdaterError::Io(format!("getrandom: {e}")))?;
        let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let p = self.root.join(format!("staging-{suffix}"));
        fs::create_dir_all(&p)?;
        Ok(p)
    }

    pub fn ensure_layout(&self) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::create_dir_all(self.tmp_dir())?;
        Ok(())
    }

    /// Atomically expose a fully validated staging tree as the next-start
    /// pending version. The active tree is intentionally untouched.
    pub fn replace_pending(&self, staging: &Path) -> Result<()> {
        if self.pending().exists() {
            fs::remove_dir_all(self.pending())?;
        }
        fs::rename(staging, self.pending())?;
        Ok(())
    }

    /// Finish a pending activation. This is restart-safe for the two crash
    /// boundaries: after active→previous and after pending→active.
    pub fn finish_pending_activation(&self) -> Result<bool> {
        if !self.pending().exists() {
            return Ok(self.active().exists());
        }
        if self.active().exists() {
            if self.previous_old().exists() {
                fs::remove_dir_all(self.previous_old())?;
            }
            if self.previous().exists() {
                fs::rename(self.previous(), self.previous_old())?;
            }
            fs::rename(self.active(), self.previous())?;
        }
        fs::rename(self.pending(), self.active())?;
        Ok(true)
    }

    /// Remove stale scratch from prior runs. Safe to call at startup.
    pub fn cleanup_scratch(&self) -> Result<()> {
        if self.tmp_dir().exists() {
            for e in fs::read_dir(self.tmp_dir())? {
                let path = e?.path();
                if path.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
        if self.previous_old().exists() {
            fs::remove_dir_all(self.previous_old())?;
        }
        // staging-* left over from a crashed run
        for e in fs::read_dir(&self.root)? {
            let e = e?;
            let n = e.file_name();
            let s = n.to_string_lossy();
            if s.starts_with("staging-") {
                fs::remove_dir_all(e.path())?;
            }
        }
        Ok(())
    }

    /// Perform the swap: staging → active, active → previous, previous → previous-old.
    /// Caller MUST have written `state.state = SWAPPING` and called `save_atomic`
    /// beforehand, and MUST call `mark_health_check` afterwards.
    /// Pre-condition: `staging` fully validated; `previous-old` cleaned at start
    /// of swap by `cleanup_scratch`.
    pub fn swap_in(&self, staging: &Path) -> Result<()> {
        // `previous-old` must not exist. Caller is expected to have called
        // cleanup_scratch before reaching here; this is a belt-and-braces check.
        if self.previous_old().exists() {
            fs::remove_dir_all(self.previous_old())?;
        }
        if self.previous().exists() {
            fs::rename(self.previous(), self.previous_old())?;
        }
        if self.active().exists() {
            fs::rename(self.active(), self.previous())?;
        }
        fs::rename(staging, self.active())?;
        Ok(())
    }

    pub fn finalize_healthy(&self) -> Result<()> {
        // Drop one-generation rollback target.
        if self.previous().exists() {
            fs::remove_dir_all(self.previous())?;
        }
        if self.previous_old().exists() {
            fs::remove_dir_all(self.previous_old())?;
        }
        Ok(())
    }

    pub(crate) fn restore_previous_if_active_missing(&self) -> Result<()> {
        if !self.active().exists() && self.previous().exists() {
            fs::rename(self.previous(), self.active())?;
            #[cfg(unix)]
            fs::File::open(&self.root)?.sync_all()?;
        }
        Ok(())
    }

    /// Rollback: swap previous → active, move the bad active aside for post-mortem.
    pub(crate) fn rollback(&self, had_previous: bool) -> Result<()> {
        if had_previous && !self.previous().exists() {
            // A previous call already moved previous/ to active/.
            return Ok(());
        }
        if self.active().exists() {
            fs::rename(self.active(), self.new_failed_path()?)?;
        }
        if had_previous {
            fs::rename(self.previous(), self.active())?;
        }
        #[cfg(unix)]
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    fn new_failed_path(&self) -> Result<PathBuf> {
        let mut random = [0_u8; 8];
        getrandom::fill(&mut random)
            .map_err(|error| WebUpdaterError::Io(format!("getrandom: {error}")))?;
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(self.root().join(format!("failed-{suffix}")))
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ensure_layout_creates_dirs() {
        let td = TempDir::new().unwrap();
        let s = Store::new(td.path());
        s.ensure_layout().unwrap();
        assert!(s.tmp_dir().exists());
    }

    #[test]
    fn new_staging_dir_unique() {
        let td = TempDir::new().unwrap();
        let s = Store::new(td.path());
        s.ensure_layout().unwrap();
        let a = s.new_staging_dir().unwrap();
        let b = s.new_staging_dir().unwrap();
        assert_ne!(a, b);
        assert!(a.exists() && b.exists());
    }

    #[test]
    fn cleanup_scratch_removes_stale() {
        let td = TempDir::new().unwrap();
        let s = Store::new(td.path());
        s.ensure_layout().unwrap();
        // Leave a stale staging + tmp file + previous-old.
        fs::create_dir_all(s.root().join("staging-abc")).unwrap();
        fs::create_dir_all(s.previous_old()).unwrap();
        fs::write(s.tmp_dir().join("download.bin"), b"old").unwrap();
        s.cleanup_scratch().unwrap();
        assert!(!s.root().join("staging-abc").exists());
        assert!(!s.previous_old().exists());
        assert!(s.tmp_dir().read_dir().unwrap().next().is_none());
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;
    use tempfile::TempDir;

    fn setup(td: &Path) -> Store {
        let s = Store::new(td);
        s.ensure_layout().unwrap();
        s
    }

    fn mkdir_with(path: &Path, marker: &str) {
        fs::create_dir_all(path).unwrap();
        fs::write(path.join("_marker"), marker).unwrap();
    }

    #[test]
    fn swap_happy_no_existing() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        let st = s.new_staging_dir().unwrap();
        mkdir_with(&st, "new");
        s.swap_in(&st).unwrap();
        assert!(s.active().exists());
        assert_eq!(
            fs::read_to_string(s.active().join("_marker")).unwrap(),
            "new"
        );
        assert!(!s.previous().exists());
    }

    #[test]
    fn swap_with_existing_active() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        mkdir_with(&s.active(), "old");
        let st = s.new_staging_dir().unwrap();
        mkdir_with(&st, "new");
        s.swap_in(&st).unwrap();
        assert_eq!(
            fs::read_to_string(s.active().join("_marker")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(s.previous().join("_marker")).unwrap(),
            "old"
        );
    }

    #[test]
    fn swap_with_existing_previous() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        mkdir_with(&s.previous(), "older");
        mkdir_with(&s.active(), "old");
        let st = s.new_staging_dir().unwrap();
        mkdir_with(&st, "new");
        s.swap_in(&st).unwrap();
        assert_eq!(
            fs::read_to_string(s.active().join("_marker")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(s.previous().join("_marker")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(s.previous_old().join("_marker")).unwrap(),
            "older"
        );
    }

    #[test]
    fn finalize_healthy_clears_rollback_targets() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        mkdir_with(&s.active(), "cur");
        mkdir_with(&s.previous(), "prev");
        mkdir_with(&s.previous_old(), "prev-old");
        s.finalize_healthy().unwrap();
        assert!(s.active().exists());
        assert!(!s.previous().exists());
        assert!(!s.previous_old().exists());
    }

    #[test]
    fn rollback_restores_previous() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        mkdir_with(&s.previous(), "good");
        mkdir_with(&s.active(), "bad");
        s.rollback(true).unwrap();
        assert_eq!(
            fs::read_to_string(s.active().join("_marker")).unwrap(),
            "good"
        );
        // a `failed-*` dir holds the bad version
        let failed: Vec<_> = fs::read_dir(s.root())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("failed-"))
            .collect();
        assert_eq!(failed.len(), 1);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// active/ was already valid; promote to HEALTH_CHECK (swap completed,
    /// state.json write was interrupted).
    ActiveValid,
    /// active/ was missing/partial; recovered from previous/.
    RestoredFromPrevious,
    /// active/ and previous/ both missing; recovered from previous-old/.
    RestoredFromPreviousOld,
    /// All rollback targets missing; caller must reseed from APK assets.
    NeedsReseed,
}

impl Store {
    /// Called on launch when state == SWAPPING. Determines the safest way
    /// back to a consistent on-disk layout. Does NOT touch state.json —
    /// caller updates state based on the returned outcome.
    pub fn recover_from_swapping<F>(&self, is_active_valid: F) -> Result<RecoveryOutcome>
    where
        F: Fn(&Path) -> bool,
    {
        if self.active().exists() && is_active_valid(&self.active()) {
            return Ok(RecoveryOutcome::ActiveValid);
        }
        if self.active().exists() {
            fs::rename(self.active(), self.new_failed_path()?)?;
        }
        if self.previous().exists() {
            fs::rename(self.previous(), self.active())?;
            return Ok(RecoveryOutcome::RestoredFromPrevious);
        }
        if self.previous_old().exists() {
            fs::rename(self.previous_old(), self.active())?;
            return Ok(RecoveryOutcome::RestoredFromPreviousOld);
        }
        Ok(RecoveryOutcome::NeedsReseed)
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use tempfile::TempDir;

    fn setup(td: &Path) -> Store {
        let s = Store::new(td);
        s.ensure_layout().unwrap();
        s
    }

    #[test]
    fn active_valid_returns_active_valid() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        fs::create_dir_all(s.active()).unwrap();
        let out = s.recover_from_swapping(|_| true).unwrap();
        assert_eq!(out, RecoveryOutcome::ActiveValid);
        assert!(s.active().exists());
    }

    #[test]
    fn active_invalid_restores_from_previous() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        fs::create_dir_all(s.active()).unwrap();
        fs::create_dir_all(s.previous()).unwrap();
        fs::write(s.previous().join("_marker"), "p").unwrap();
        let out = s.recover_from_swapping(|_| false).unwrap();
        assert_eq!(out, RecoveryOutcome::RestoredFromPrevious);
        assert_eq!(fs::read_to_string(s.active().join("_marker")).unwrap(), "p");
        // Bad active moved aside to a failed-* dir.
        let failed: Vec<_> = fs::read_dir(s.root())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("failed-"))
            .collect();
        assert_eq!(failed.len(), 1);
    }

    #[test]
    fn no_previous_restores_from_previous_old() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        fs::create_dir_all(s.previous_old()).unwrap();
        fs::write(s.previous_old().join("_marker"), "po").unwrap();
        let out = s.recover_from_swapping(|_| false).unwrap();
        assert_eq!(out, RecoveryOutcome::RestoredFromPreviousOld);
        assert_eq!(
            fs::read_to_string(s.active().join("_marker")).unwrap(),
            "po"
        );
    }

    #[test]
    fn nothing_available_needs_reseed() {
        let td = TempDir::new().unwrap();
        let s = setup(td.path());
        let out = s.recover_from_swapping(|_| false).unwrap();
        assert_eq!(out, RecoveryOutcome::NeedsReseed);
    }
}
