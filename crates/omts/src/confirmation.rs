use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};

/// Reauth purpose: authorize setting a first password on an OAuth-first
/// account (whose own password is a random undelivered string).
pub const REAUTH_PURPOSE_SET_PASSWORD: &str = "set-password";
/// Reauth purpose: authorize the irreversible account deletion.
pub const REAUTH_PURPOSE_ACCOUNT_DELETE: &str = "account-delete";

// ===========================================================================
// Per-user confirmation-failure budget
// ===========================================================================

const CONFIRM_MAX_FAILURES: u32 = 5;
const CONFIRM_WINDOW: Duration = Duration::from_secs(15 * 60);

/// A slot taken from the budget. Release only counts down when the budget's
/// current window is still the one this slot came from — otherwise a slow
/// verification spanning a window rollover would refund the NEW window
/// (codex r3: release must bind to the acquired window).
pub struct ConfirmationSlot {
    window: Instant,
}

pub struct ConfirmationBudget {
    max_failures: u32,
    window: Duration,
    entries: Mutex<HashMap<String, (u32, Instant)>>,
}

impl ConfirmationBudget {
    pub fn new() -> Self {
        Self {
            max_failures: CONFIRM_MAX_FAILURES,
            window: CONFIRM_WINDOW,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Test constructor with explicit limits.
    #[cfg(test)]
    pub(crate) fn with_config(max_failures: u32, window: Duration) -> Self {
        Self {
            max_failures,
            window,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Atomically take a failure slot. `None` = budget exhausted for this
    /// window (429 before any hashing/TOTP work happens).
    pub fn try_acquire(&self, user_id: &str) -> Option<ConfirmationSlot> {
        let mut entries = self.entries.lock().unwrap();
        let entry = entries
            .entry(user_id.to_string())
            .or_insert((0, Instant::now()));
        if entry.1.elapsed() >= self.window {
            *entry = (0, Instant::now());
        }
        if entry.0 >= self.max_failures {
            return None;
        }
        entry.0 += 1;
        Some(ConfirmationSlot { window: entry.1 })
    }

    /// Refund a slot after successful confirmation — same window only.
    pub fn release(&self, user_id: &str, slot: ConfirmationSlot) {
        let mut entries = self.entries.lock().unwrap();
        if let Some((count, window)) = entries.get_mut(user_id) {
            if *window == slot.window && *count > 0 {
                *count -= 1;
            }
        }
    }

    /// Drop elapsed windows (called from the periodic cleanup task; the map
    /// only ever holds one entry per user who failed confirmation).
    pub fn cleanup(&self) {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, (_, window)| window.elapsed() < self.window);
    }
}
