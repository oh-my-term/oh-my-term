use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Result, WebUpdaterError};

/// Atomic file replace. Uses `MoveFileExW` with `MOVEFILE_WRITE_THROUGH`
/// rather than `std::fs::rename`: the state file must be durable on disk
/// before `save_atomic` returns, so a crash immediately after does not lose
/// the freshly written state.
#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both paths are NUL-terminated UTF-16 buffers that remain alive
    // for the duration of the call.
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(source, destination)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum StateMachine {
    Active,
    UpdateReady,
    Swapping,
    HealthCheck,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub current_version: String,
    #[serde(default)]
    pub current_built_at: i64,
    #[serde(default)]
    pub previous_version: Option<String>,
    #[serde(default)]
    pub previous_built_at: Option<i64>,
    #[serde(default)]
    pub pending_version: Option<String>,
    #[serde(default)]
    pub pending_built_at: Option<i64>,
    #[serde(default)]
    pub failed_version: Option<String>,
    #[serde(default)]
    pub highest_seen_version: String,
    pub state: StateMachine,
    /// Highest accepted signed manifest timestamp. This is deliberately not
    /// rolled back after a failed health check.
    #[serde(default)]
    pub last_seen_built_at: i64,
    /// Rotation announced by the pending/current-under-health-check omta.
    /// It is returned to the caller only after health succeeds.
    #[serde(default)]
    pub pending_next_pubkey: Option<String>,
    /// A rollback is in progress. Remember whether it had a disk target so
    /// a retry can distinguish an already restored tree from the bad tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rollback_had_previous: Option<bool>,
}

impl State {
    pub fn new(current_version: impl Into<String>, current_built_at: i64) -> Self {
        let current_version = current_version.into();
        Self {
            highest_seen_version: current_version.clone(),
            current_version,
            current_built_at,
            previous_version: None,
            previous_built_at: None,
            pending_version: None,
            pending_built_at: None,
            failed_version: None,
            state: StateMachine::Active,
            last_seen_built_at: current_built_at,
            pending_next_pubkey: None,
            rollback_had_previous: None,
        }
    }

    pub(crate) fn normalize_after_load(&mut self) {
        if self.highest_seen_version.is_empty() {
            self.highest_seen_version = self.current_version.clone();
        }
        // Self-heal legacy state files where an opt-in pre-release (e.g.
        // 5.11.6-beta) polluted the monotonic anti-downgrade floor while the
        // effective active version is stable.
        if self.highest_seen_version.contains('-') && !self.current_version.contains('-') {
            self.highest_seen_version = self.current_version.clone();
            self.last_seen_built_at = self.current_built_at;
        }
        // Legacy state used last_seen_built_at as both current and highest.
        if self.current_built_at == 0 && self.last_seen_built_at != 0 {
            self.current_built_at = self.last_seen_built_at;
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|e| WebUpdaterError::State(e.to_string()))?;
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        replace_file(&tmp, path)?;
        // POSIX durability requires syncing the containing directory after a
        // rename. Opening a directory as File fails with Access denied on
        // Windows; MOVEFILE_WRITE_THROUGH above provides the Windows flush.
        #[cfg(unix)]
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        let mut state: Self =
            serde_json::from_slice(&bytes).map_err(|e| WebUpdaterError::State(e.to_string()))?;
        state.normalize_after_load();
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn state_round_trip() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("state.json");
        let mut state = State::new("3.41.2", 100);
        state.pending_version = Some("3.41.3".into());
        state.pending_built_at = Some(200);
        state.state = StateMachine::UpdateReady;
        state.save_atomic(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), state);
        assert!(!temp.path().join("state.json.tmp").exists());
    }

    #[test]
    fn state_save_atomically_replaces_existing_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("state.json");
        State::new("3.41.2", 100).save_atomic(&path).unwrap();

        let updated = State::new("3.41.3", 200);
        updated.save_atomic(&path).unwrap();

        assert_eq!(State::load(&path).unwrap(), updated);
        assert!(!temp.path().join("state.json.tmp").exists());
    }

    #[test]
    fn old_state_defaults_highest_to_current() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("state.json");
        fs::write(
            &path,
            br#"{"current_version":"3.20.12","state":"ACTIVE","last_seen_built_at":100}"#,
        )
        .unwrap();
        let state = State::load(&path).unwrap();
        assert_eq!(state.highest_seen_version, "3.20.12");
        assert_eq!(state.current_built_at, 100);
    }

    #[test]
    fn prerelease_highest_seen_self_heals_on_stable_current() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("state.json");
        fs::write(
            &path,
            br#"{"current_version":"5.11.2","current_built_at":100,"highest_seen_version":"5.11.6-beta","state":"ROLLEDBACK","last_seen_built_at":999}"#,
        )
        .unwrap();
        let state = State::load(&path).unwrap();
        assert_eq!(state.highest_seen_version, "5.11.2");
        assert_eq!(state.last_seen_built_at, 100);
    }
}
