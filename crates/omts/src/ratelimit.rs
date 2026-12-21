use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Bucket {
    tokens: i32,
    last_check: Instant,
}

pub struct RateLimiter {
    name: &'static str,
    buckets: Mutex<HashMap<String, Bucket>>,
    max_rate: i32,
    window: Duration,
    // Aggregate denials so a flood across many IPs cannot also flood the log.
    blocked_since_sweep: AtomicU64,
}

impl RateLimiter {
    pub fn new(name: &'static str, max_rate: i32, window: Duration) -> Self {
        Self {
            name,
            buckets: Mutex::default(),
            max_rate,
            window,
            blocked_since_sweep: AtomicU64::new(0),
        }
    }

    pub fn take_blocked_count(&self) -> u64 {
        self.blocked_since_sweep.swap(0, Ordering::Relaxed)
    }

    fn refill(&self, bucket: &mut Bucket, now: Instant) {
        let elapsed = now.duration_since(bucket.last_check);
        let refill =
            (self.max_rate as f64 * elapsed.as_secs_f64() / self.window.as_secs_f64()) as i32;
        if refill > 0 {
            bucket.tokens = bucket.tokens.saturating_add(refill).min(self.max_rate);
            bucket.last_check = now;
        }
    }

    fn admit(&self, key: &str, consume: bool) -> bool {
        let mut buckets = self.buckets.lock().unwrap();
        if let Some(bucket) = buckets.get_mut(key) {
            self.refill(bucket, Instant::now());
            if bucket.tokens <= 0 {
                drop(buckets);
                self.blocked_since_sweep.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            if consume {
                bucket.tokens -= 1;
            }
        } else if consume {
            buckets.insert(
                key.to_owned(),
                Bucket {
                    tokens: self.max_rate - 1,
                    last_check: Instant::now(),
                },
            );
        }
        true
    }

    pub fn allow(&self, key: &str) -> bool {
        self.admit(key, true)
    }

    /// Inspect without reserving a token. Pair with record_failure when
    /// only failures count and concurrent attempts need no reservation.
    pub fn check(&self, key: &str) -> bool {
        self.admit(key, false)
    }

    /// Reserve atomically before expensive login work. Refund on success or
    /// when the password worker budget is busy.
    pub fn try_acquire(&self, key: &str) -> bool {
        self.admit(key, true)
    }

    /// A full window already replenished this reservation. Refunding it again
    /// after a second drain would allow an extra attempt.
    pub fn refund(&self, key: &str, acquired_at: Instant) -> bool {
        let mut buckets = self.buckets.lock().unwrap();
        let now = Instant::now();
        if now.duration_since(acquired_at) >= self.window {
            return false;
        }
        let Some(bucket) = buckets.get_mut(key) else {
            return false;
        };
        self.refill(bucket, now);
        bucket.tokens = bucket.tokens.saturating_add(1).min(self.max_rate);
        true
    }

    pub fn record_failure(&self, key: &str) {
        let mut buckets = self.buckets.lock().unwrap();
        let now = Instant::now();
        if let Some(bucket) = buckets.get_mut(key) {
            self.refill(bucket, now);
            bucket.tokens = (bucket.tokens - 1).max(0);
        } else {
            buckets.insert(
                key.to_owned(),
                Bucket {
                    tokens: self.max_rate - 1,
                    last_check: now,
                },
            );
        }
    }

    /// A negative balance keeps a drained bucket empty across scheduler delays.
    #[cfg(test)]
    pub(crate) fn set_bucket_for_test(&self, key: &str, tokens: i32) {
        self.buckets.lock().unwrap().insert(
            key.to_owned(),
            Bucket {
                tokens,
                last_check: Instant::now(),
            },
        );
    }

    pub fn cleanup(&self) {
        let cutoff = Instant::now() - self.window * 2;
        self.buckets
            .lock()
            .unwrap()
            .retain(|_, b| b.last_check > cutoff);
        let blocked = self.take_blocked_count();
        if blocked > 0 {
            tracing::warn!("{}: denied {blocked} attempts since last sweep", self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const WINDOW: Duration = Duration::from_secs(60);

    fn drain(expected: i32, acquire: impl Fn() -> bool) {
        for _ in 0..expected {
            assert!(acquire());
        }
        assert!(!acquire());
    }

    fn age(rl: &RateLimiter, key: &str, elapsed: Duration) -> Instant {
        let mut buckets = rl.buckets.lock().unwrap();
        let bucket = buckets.get_mut(key).unwrap();
        bucket.last_check -= elapsed;
        bucket.last_check
    }

    #[test]
    fn blocked_count_drains_on_cleanup() {
        let rl = RateLimiter::new("test", 2, WINDOW);
        assert_eq!(rl.take_blocked_count(), 0);
        drain(2, || rl.allow("k"));
        assert!(!rl.allow("k"));
        assert_eq!(rl.take_blocked_count(), 2);
        assert_eq!(rl.take_blocked_count(), 0);
        assert!(!rl.check("k"));
        assert!(!rl.check("k"));
        assert_eq!(rl.take_blocked_count(), 2);
        assert!(!rl.try_acquire("k"));
        rl.cleanup();
        assert_eq!(rl.take_blocked_count(), 0);
    }

    #[test]
    fn bursts_have_independent_per_key_limits() {
        // A zero limit historically admits the request that creates the bucket.
        for (limit, admitted) in [(0, 1), (1, 1), (2, 2), (5, 5)] {
            let rl = RateLimiter::new("test", limit, WINDOW);
            drain(admitted, || rl.allow("first"));
            drain(admitted, || rl.allow("second"));
            assert!(!rl.allow("first"));
            age(&rl, "first", WINDOW);
            drain(limit, || rl.allow("first"));
        }
    }

    #[test]
    fn checks_are_free_and_only_failures_consume() {
        let rl = RateLimiter::new("test", 3, WINDOW);
        for _ in 0..5 {
            assert!(rl.check("k"));
        }
        assert!(rl.buckets.lock().unwrap().is_empty());
        drain(3, || rl.allow("k"));
        for _ in 0..3 {
            assert!(rl.check("other"));
            rl.record_failure("other");
        }
        assert!(!rl.allow("other"));
    }

    #[test]
    fn try_acquire_bounds_concurrency_to_the_bucket() {
        let rl = RateLimiter::new("test", 5, WINDOW);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..32)
                .map(|_| scope.spawn(|| rl.try_acquire("acct")))
                .collect();
            let admitted = workers
                .into_iter()
                .filter_map(|h| h.join().unwrap().then_some(()))
                .count();
            assert_eq!(admitted, 5);
        });
        assert!(!rl.try_acquire("acct"));
    }

    #[test]
    fn refund_credits_the_bucket_and_caps_at_max_rate() {
        let rl = RateLimiter::new("test", 3, WINDOW);
        assert!(rl.try_acquire("acct"));
        let acquired_at = Instant::now();
        for _ in 0..10 {
            assert!(rl.refund("acct", acquired_at));
        }
        drain(3, || rl.try_acquire("acct"));
        assert!(!rl.refund("ghost", Instant::now()));
        drain(3, || rl.try_acquire("ghost"));
    }

    #[test]
    fn stale_refund_past_the_window_is_dropped() {
        let rl = RateLimiter::new("test", 2, WINDOW);
        assert!(rl.try_acquire("acct"));
        let acquired_at = age(&rl, "acct", WINDOW);
        drain(2, || rl.try_acquire("acct"));
        assert!(!rl.refund("acct", acquired_at));
        assert!(!rl.try_acquire("acct"));
    }

    #[test]
    fn cleanup_only_removes_expired_buckets() {
        let rl = RateLimiter::new("test", 5, WINDOW);
        drain(5, || rl.allow("expired"));
        drain(5, || rl.allow("active"));
        age(&rl, "expired", WINDOW * 2);
        age(&rl, "active", Duration::from_secs(25));
        rl.cleanup();
        assert_eq!(rl.buckets.lock().unwrap().len(), 1);
        drain(2, || rl.allow("active"));
        drain(5, || rl.allow("expired"));
    }

    #[test]
    fn refill_at_the_exact_window_boundary() {
        let rl = RateLimiter::new("test", 2, WINDOW);
        let start = Instant::now();
        let mut bucket = Bucket {
            tokens: 0,
            last_check: start,
        };
        rl.refill(&mut bucket, start + WINDOW);
        assert_eq!(bucket.tokens, 2);
        assert_eq!(bucket.last_check, start + WINDOW);
        rl.refill(&mut bucket, start + WINDOW * 10);
        assert_eq!(bucket.tokens, 2);
    }

    #[test]
    fn test_buckets_can_be_drained_and_reopened() {
        let rl = RateLimiter::new("test", 1000, WINDOW);
        rl.set_bucket_for_test("k", i32::MIN / 2);
        age(&rl, "k", WINDOW);
        assert!(!rl.allow("k"));
        rl.set_bucket_for_test("k", 3);
        drain(3, || rl.allow("k"));
    }
}
