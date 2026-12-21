//! WS-ingress flood guard (device-side self-protection).
//!
//! omtc trusts its transport only up to the E2E crypto boundary: every
//! inbound WS frame must be header-parsed, class-checked, and AEAD-decrypted
//! before any of its content means anything. A broken or hostile relay can
//! keep that pipeline busy forever — garbage bytes, message-plane violations,
//! or frames that fail the MAC — and each attempt costs CPU plus a log line.
//! [`IngressGuard`] bounds that cost with two independent budgets on the
//! WS read loop (P2P-injected frames are a separate ingress: they come from
//! the user's own devices behind the #210 S3 source gate and never feed
//! these budgets):
//!
//! - **Frame-rate bucket** — a loose dam over ALL delivered WS messages.
//!   Sized far above legitimate inbound traffic (the largest legit inbound
//!   frame is a ~512 KiB upload chunk at a couple hundred frames/s, plus
//!   input/ACK/heartbeat/control), tight enough that a flood dies in
//!   burst-size frames instead of running the loop forever.
//! - **Violation bucket** — a tight windowed budget fed only by decoding,
//!   message-plane, and decrypt failures. A few per window are normal
//!   (key-rotation races, a stale browser racing reconnect); a flood of
//!   them means the peer is sending traffic it cannot possibly have
//!   encrypted correctly.
//!
//! Either budget tripping returns a "trip" verdict; the read loop turns
//! that into a transport error whose message deliberately avoids the
//! `"read error"` / `"stream ended"` substrings that `run()`'s backoff-reset
//! path matches on, so a tripped connection reconnects on the escalating
//! backoff (1s → 30s) instead of a 1-second hammering loop. Trip state is
//! one-shot per connection epoch: the violation window keeps counting until
//! it slides, and the frame bucket keeps refilling, so a peer that stops
//! flooding recovers without process restart.
//!
//! The guard lives on `TerminalClient` and is NOT reset by `connect_once`:
//! connection-level state (buckets) refill naturally, and a peer that
//! reconnects to flood again pays the reconnect backoff each round.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Loose dam: WS messages admitted per second, sustained.
const FRAME_REFILL_PER_SEC: u32 = 1024;
/// Loose dam: burst size (bucket capacity) in frames.
const FRAME_BURST: u32 = 4096;
/// Tight budget: window length for protocol/decrypt violations.
const VIOLATION_WINDOW: Duration = Duration::from_secs(10);
/// Tight budget: violations allowed per window before the breaker trips.
const VIOLATION_BUDGET: u32 = 64;
/// Violations logged in full per window; further ones are counted silently
/// (a per-frame warn under flood is itself a log-disk DoS).
const VIOLATION_LOG_BUDGET: u32 = 8;

/// What [`IngressGuard::record_violation`] decided for one failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationVerdict {
    /// Counted; the caller may log at warn.
    Allowed,
    /// Counted; the per-window log budget is spent — log at debug instead.
    LogSuppressed,
    /// Budget exhausted — the connection must be dropped (breaker trip).
    Trip,
}

struct Inner {
    /// Token-bucket level for the frame-rate dam (fractional tokens kept
    /// as millis to refill on every frame without a float).
    frame_tokens_millis: u32,
    frame_last_refill: Instant,
    violations_this_window: u32,
    window_start: Instant,
    tripped: bool,
}

/// Device-side WS-ingress flood guard. See module docs. Lock-free reads are
/// not a goal: one mutex on the single read loop is cheap next to frame
/// decode/decrypt.
pub struct IngressGuard {
    inner: Mutex<Inner>,
}

impl Default for IngressGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl IngressGuard {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                frame_tokens_millis: FRAME_BURST * 1000,
                frame_last_refill: Instant::now(),
                violations_this_window: 0,
                window_start: Instant::now(),
                tripped: false,
            }),
        }
    }

    /// Admit one delivered WS message against the frame-rate dam.
    /// Returns false when the caller must drop the connection (trip).
    pub fn admit_frame(&self) -> bool {
        self.admit_frame_at(Instant::now())
    }

    /// Clock-injectable variant of [`Self::admit_frame`] for deterministic
    /// tests; production callers use [`Self::admit_frame`].
    pub fn admit_frame_at(&self, now: Instant) -> bool {
        let mut inner = self.inner.lock().unwrap();
        refill_frames(&mut inner, now);
        if inner.frame_tokens_millis >= 1000 {
            inner.frame_tokens_millis -= 1000;
            true
        } else {
            inner.tripped = true;
            false
        }
    }

    /// Count one decode/message-plane/decrypt failure. `Ok` verdicts allow a
    /// warn; [`ViolationVerdict::Trip`] ends the connection.
    pub fn record_violation(&self) -> ViolationVerdict {
        self.record_violation_at(Instant::now())
    }

    /// Clock-injectable variant of [`Self::record_violation`].
    pub fn record_violation_at(&self, now: Instant) -> ViolationVerdict {
        let mut inner = self.inner.lock().unwrap();
        if now.duration_since(inner.window_start) >= VIOLATION_WINDOW {
            inner.window_start = now;
            inner.violations_this_window = 0;
        }
        inner.violations_this_window += 1;
        if inner.violations_this_window > VIOLATION_BUDGET {
            inner.tripped = true;
            return ViolationVerdict::Trip;
        }
        if inner.violations_this_window <= VIOLATION_LOG_BUDGET {
            ViolationVerdict::Allowed
        } else {
            ViolationVerdict::LogSuppressed
        }
    }

    /// Whether a trip has ever been recorded since construction. Diagnostic
    /// only (metrics/logs); flow control goes through the per-call verdicts.
    pub fn tripped(&self) -> bool {
        self.inner.lock().unwrap().tripped
    }
}

fn refill_frames(inner: &mut Inner, now: Instant) {
    let elapsed_ms = now.duration_since(inner.frame_last_refill).as_millis() as u64;
    if elapsed_ms == 0 {
        return;
    }
    inner.frame_last_refill = now;
    let cap_ms = FRAME_BURST * 1000;
    inner.frame_tokens_millis = inner
        .frame_tokens_millis
        .saturating_add((elapsed_ms * u64::from(FRAME_REFILL_PER_SEC)) as u32)
        .min(cap_ms);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard() -> IngressGuard {
        IngressGuard::new()
    }

    #[test]
    fn burst_frames_all_admitted_then_dam_trips() {
        let g = guard();
        let t0 = Instant::now();
        for i in 0..FRAME_BURST {
            // No real time passes between injected stamps (same instant).
            assert!(g.admit_frame_at(t0), "burst frame {} must be admitted", i);
        }
        assert!(!g.admit_frame_at(t0), "burst+1 must trip the frame dam");
        assert!(g.tripped());
    }

    #[test]
    fn dam_refills_over_time() {
        let g = guard();
        let t0 = Instant::now();
        for _ in 0..FRAME_BURST {
            g.admit_frame_at(t0);
        }
        assert!(!g.admit_frame_at(t0));
        // 2s of refill at 1024/s admits exactly 2048 more frames.
        let t1 = t0 + Duration::from_secs(2);
        for i in 0..(FRAME_REFILL_PER_SEC * 2) {
            assert!(
                g.admit_frame_at(t1),
                "refilled token {} must admit a frame",
                i
            );
        }
        assert!(!g.admit_frame_at(t1), "refill exhausted again");
    }

    #[test]
    fn violations_within_budget_are_allowed_then_log_suppressed() {
        let g = guard();
        let t0 = Instant::now();
        for i in 1..=VIOLATION_BUDGET {
            let v = g.record_violation_at(t0);
            if i <= VIOLATION_LOG_BUDGET {
                assert_eq!(v, ViolationVerdict::Allowed, "violation {}", i);
            } else {
                assert_eq!(v, ViolationVerdict::LogSuppressed, "violation {}", i);
            }
        }
        assert_eq!(g.record_violation_at(t0), ViolationVerdict::Trip);
    }

    #[test]
    fn violation_window_slides_and_budget_recovers() {
        let g = guard();
        let t0 = Instant::now();
        for _ in 0..VIOLATION_BUDGET {
            g.record_violation_at(t0);
        }
        assert_eq!(g.record_violation_at(t0), ViolationVerdict::Trip);
        // Past the window edge: the budget must be fresh again.
        let t1 = t0 + VIOLATION_WINDOW + Duration::from_secs(1);
        assert_eq!(g.record_violation_at(t1), ViolationVerdict::Allowed);
    }

    #[test]
    fn slow_legit_traffic_never_exhausts_the_dam() {
        let g = guard();
        let mut t = Instant::now();
        // ~10 frames/s for an hour: refill far outpaces spend.
        for _ in 0..36_000 {
            t += Duration::from_millis(100);
            assert!(g.admit_frame_at(t), "steady light traffic must never trip");
        }
        assert!(!g.tripped());
    }
}
