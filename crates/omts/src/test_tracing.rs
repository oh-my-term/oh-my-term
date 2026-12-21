//! Shared helper for tests that need to assert on `tracing` output.
//!
//! # Why this exists
//!
//! `tracing::subscriber::with_default` installs a **thread-local** default
//! dispatcher. In isolation this is enough; under `cargo test` with
//! stdout-capture + Tokio's multi-worker scheduling, however, the event can
//! fire on a worker thread whose thread-local default is still the no-op
//! dispatcher — the capture buffer ends up empty and the test flakes.
//!
//! See `docs/mistakes.md` §2026-04-18 "Tracing-capture tests flake
//! under parallel `cargo test`" for the full postmortem.
//!
//! # What this provides
//!
//! - A **global** capture dispatcher installed exactly once via
//!   `set_global_default` + `OnceLock`, so every thread in the workspace
//!   routes every level into the same buffer.
//! - A **process-wide mutex** that serializes tests using the capture
//!   buffer, guaranteeing each test sees only its own events at assertion
//!   time.
//! - `capture_warns(...)` / `capture_infos(...)` helpers that lock the mutex,
//!   clear the buffer, run the test body, and return the collected log strings.
//!
//! Every test that asserts on tracing output **must** go through these helpers
//! — do not hand-roll `with_default` anywhere in this workspace.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tracing_subscriber::layer::SubscriberExt;

/// Line-separated capture of every WARN-or-above event's fields, formatted
/// as `" <field>=<value>"` segments (debug-style). One `String` per event.
pub type CaptureBuf = Arc<Mutex<Vec<String>>>;

struct CaptureLayer {
    buf: CaptureBuf,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct V(String);
        impl tracing::field::Visit for V {
            fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
                self.0.push_str(&format!(" {}={}", f.name(), v));
            }
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                self.0.push_str(&format!(" {}={:?}", f.name(), v));
            }
        }
        let mut v = V(format!(" level={}", event.metadata().level()));
        event.record(&mut v);
        self.buf.lock().unwrap().push(v.0);
    }
}

static GLOBAL_BUF: OnceLock<CaptureBuf> = OnceLock::new();
// Using a plain `Mutex<()>` here — poisoning is swallowed in `capture_warns`
// because a panicking test holding the guard must not wedge the whole
// suite. A poisoned mutex simply means a previous test failed; downstream
// tests can still run with a fresh cleared buffer.
static TEST_MUTEX: Mutex<()> = Mutex::new(());

/// Install the global capture dispatcher if it is not already installed,
/// and return a handle to the shared buffer.
fn init_global_capture() -> CaptureBuf {
    GLOBAL_BUF
        .get_or_init(|| {
            let buf: CaptureBuf = Arc::new(Mutex::new(vec![]));
            let layer = CaptureLayer { buf: buf.clone() };
            let subscriber = tracing_subscriber::Registry::default().with(layer);
            // No test binary in this workspace installs a competing global
            // default — if that changes in the future, this call will be a
            // no-op and the affected test will see an empty buffer, which
            // is a loud, immediate failure signal.
            let _ = tracing::subscriber::set_global_default(subscriber);
            buf
        })
        .clone()
}

/// Acquire the tracing-test lock, clear any residue from previous runs,
/// execute `body`, and return the collected capture lines **after** `body`
/// finishes. The lock is held for the entire duration of `body`, so no
/// other test using `capture_warns` can race on the buffer.
///
/// Panics in `body` propagate (after releasing the lock poison) — the
/// caller's `#[test]` frame will surface the original error.
fn level_rank(level: &str) -> Option<u8> {
    match level {
        "ERROR" => Some(5),
        "WARN" => Some(4),
        "INFO" => Some(3),
        "DEBUG" => Some(2),
        "TRACE" => Some(1),
        _ => None,
    }
}

fn filter_logs(logs: Vec<String>, min_level: &str) -> Vec<String> {
    let min_rank = level_rank(min_level).expect("known tracing level");
    logs.into_iter()
        .filter(|line| {
            let level = line
                .split_whitespace()
                .find_map(|part| part.strip_prefix("level="));
            level
                .and_then(level_rank)
                .is_some_and(|rank| rank >= min_rank)
        })
        .collect()
}

fn capture_logs<F, R>(body: F, min_level: &str) -> (R, Vec<String>)
where
    F: FnOnce(&CaptureBuf) -> R,
{
    let _guard: MutexGuard<'_, ()> = TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let buf = init_global_capture();
    buf.lock().unwrap().clear();
    let result = body(&buf);
    let logs = filter_logs(buf.lock().unwrap().clone(), min_level);
    (result, logs)
}

pub fn capture_warns<F, R>(body: F) -> (R, Vec<String>)
where
    F: FnOnce(&CaptureBuf) -> R,
{
    capture_logs(body, "WARN")
}

pub fn capture_infos<F, R>(body: F) -> (R, Vec<String>)
where
    F: FnOnce(&CaptureBuf) -> R,
{
    capture_logs(body, "INFO")
}

/// Async twin of [`capture_infos`] for test bodies that must `.await`
/// (async store calls) between lock acquisition and log collection.
// Holding a std MutexGuard across the await is the point here: this lock
// serializes capture sections across concurrently-running tests (including
// other async ones on different runtimes), and the body never re-enters
// this mutex, so there is no deadlock path. Test-only helper.
#[allow(clippy::await_holding_lock)]
pub async fn capture_infos_async<F, Fut, R>(body: F) -> (R, Vec<String>)
where
    F: FnOnce(&CaptureBuf) -> Fut,
    Fut: std::future::Future<Output = R>,
{
    let _guard: MutexGuard<'_, ()> = TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let buf = init_global_capture();
    buf.lock().unwrap().clear();
    let result = body(&buf).await;
    let logs = filter_logs(buf.lock().unwrap().clone(), "INFO");
    (result, logs)
}

#[cfg(test)]
mod tests {
    //! Self-tests for the tracing-capture helper.
    //!
    //! These MUST use `capture_warns` themselves — hand-rolled
    //! `with_default` here would defeat the whole point of the helper.
    use super::*;

    #[test]
    fn capture_warns_records_warn_events() {
        let (_, logs) = capture_warns(|_buf| {
            tracing::warn!(field_a = "alpha", field_b = 42, "anchor-ccc");
        });
        assert!(
            logs.iter().any(|l| l.contains("field_a=alpha")),
            "expected field_a in captured logs, got {:#?}",
            logs
        );
        assert!(
            logs.iter().any(|l| l.contains("field_b=42")),
            "expected field_b in captured logs, got {:#?}",
            logs
        );
    }

    #[test]
    fn capture_warns_clears_between_runs() {
        // Seed the global buffer with an event, then check that a fresh
        // `capture_warns` invocation starts from an empty slate.
        capture_warns(|_buf| {
            tracing::warn!("stale-previous-event-xyz");
        });
        let (_, logs) = capture_warns(|_buf| {
            tracing::warn!("fresh-event-uvw");
        });
        assert!(
            !logs.iter().any(|l| l.contains("stale-previous-event-xyz")),
            "buffer was not cleared between runs: {:#?}",
            logs
        );
        assert!(
            logs.iter().any(|l| l.contains("fresh-event-uvw")),
            "fresh event missing from captured logs: {:#?}",
            logs
        );
    }

    #[test]
    fn capture_warns_ignores_info_and_below() {
        let (_, logs) = capture_warns(|_buf| {
            tracing::info!("info-sentinel-should-not-appear");
            tracing::debug!("debug-sentinel-should-not-appear");
            tracing::warn!("warn-sentinel-present");
        });
        assert!(
            !logs.iter().any(|l| l.contains("info-sentinel")),
            "info event leaked into capture: {:#?}",
            logs
        );
        assert!(
            !logs.iter().any(|l| l.contains("debug-sentinel")),
            "debug event leaked into capture: {:#?}",
            logs
        );
        assert!(
            logs.iter().any(|l| l.contains("warn-sentinel-present")),
            "warn event missing: {:#?}",
            logs
        );
    }

    #[test]
    fn capture_infos_includes_info_and_warn() {
        let (_, logs) = capture_infos(|_buf| {
            tracing::info!(phase = "attach", "info-sentinel-visible");
            tracing::warn!("warn-sentinel-visible");
            tracing::debug!("debug-sentinel-should-not-appear");
        });
        assert!(
            logs.iter().any(|l| l.contains("info-sentinel-visible")),
            "info event missing from info capture: {:#?}",
            logs
        );
        assert!(
            logs.iter().any(|l| l.contains("warn-sentinel-visible")),
            "warn event missing from info capture: {:#?}",
            logs
        );
        assert!(
            !logs.iter().any(|l| l.contains("debug-sentinel")),
            "debug event leaked into info capture: {:#?}",
            logs
        );
    }

    #[test]
    fn capture_warns_serializes_concurrent_callers() {
        // Two threads race into `capture_warns`; each thread's logs must
        // contain only its own sentinel. If serialization broke, the
        // second thread's clear() would nuke the first thread's warn and
        // one of the assertions below would fail.
        use std::thread;

        let handles: Vec<_> = (0..2)
            .map(|i| {
                thread::spawn(move || {
                    let sentinel = format!("thread-{}-sentinel", i);
                    let (_, logs) = capture_warns(|_buf| {
                        tracing::warn!(tag = sentinel.as_str(), "threaded event");
                    });
                    assert!(
                        logs.iter().any(|l| l.contains(&sentinel)),
                        "thread {} missed its own sentinel: {:#?}",
                        i,
                        logs
                    );
                    // And the other thread's sentinel must NOT be in our
                    // slice — serialization + clear() guarantees this.
                    let other = format!("thread-{}-sentinel", 1 - i);
                    assert!(
                        !logs.iter().any(|l| l.contains(&other)),
                        "thread {} saw thread {}'s sentinel: {:#?}",
                        i,
                        1 - i,
                        logs
                    );
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}
