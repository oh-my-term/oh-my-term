//! Opt-in exceptions on a public punch-only server. Keys are the identities
//! authenticated by DERP, never values taken from a tunnel payload.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

use super::{DerpHub, MAX_PACKET_PAYLOAD};

type Key = [u8; 32];

struct Budget {
    rate: u32,
    available: f64,
    updated: Instant,
    sent: u64,
    received: u64,
}

impl Budget {
    fn new(rate: u32, now: Instant) -> Self {
        Self {
            rate,
            available: rate.into(),
            updated: now,
            sent: 0,
            received: 0,
        }
    }

    // One second of burst, shared across both directions and all viewers.
    fn wait(&mut self, bytes: f64, now: Instant) -> Duration {
        let rate = f64::from(self.rate);
        self.available =
            (self.available + now.duration_since(self.updated).as_secs_f64() * rate).min(rate);
        self.updated = now;
        Duration::from_secs_f64(((bytes - self.available) / rate).max(0.0))
    }
}

#[derive(Default)]
pub(super) struct Allowlist(Mutex<HashMap<Key, Budget>>);

fn parse(text: &str) -> Result<HashMap<Key, u32>, String> {
    let mut rates = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let mut fields = line.split('#').next().unwrap_or("").split_whitespace();
        let Some(key) = fields.next() else { continue };
        let invalid = || format!("invalid DERP relay allowance at line {}", i + 1);
        let key = omt_common::models::parse_derp_node_key(key).map_err(|_| invalid())?;
        let rate = fields
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or_else(invalid)?;
        if key == [0; 32]
            || rate < MAX_PACKET_PAYLOAD as u32
            || fields.next().is_some()
            || rates.insert(key, rate).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(rates)
}

impl Allowlist {
    fn replace(&self, rates: HashMap<Key, u32>) {
        let mut entries = self.0.lock().unwrap();
        let now = Instant::now();
        entries.retain(|key, _| rates.contains_key(key));
        for (key, rate) in rates {
            let b = entries.entry(key).or_insert_with(|| Budget::new(rate, now));
            b.rate = rate;
        }
    }

    // None means the usual punch-only rules apply. Do not hold the lock during
    // backpressure. Recheck membership and both budgets after every wait.
    fn reserve(&self, src: Key, dst: Key, len: usize, now: Instant) -> Option<Duration> {
        let mut entries = self.0.lock().unwrap();
        let keys = [src, dst];
        let mut delay = None;
        for key in keys {
            if let Some(b) = entries.get_mut(&key) {
                delay = delay.max(Some(b.wait(len as f64, now)));
            }
        }
        if delay == Some(Duration::ZERO) {
            for key in keys {
                if let Some(b) = entries.get_mut(&key) {
                    b.available -= len as f64;
                    if key == src {
                        b.sent += len as u64;
                    } else {
                        b.received += len as u64;
                    }
                }
            }
        }
        delay
    }

    pub(super) async fn admit(&self, src: Key, dst: Key, len: usize) -> bool {
        if src == dst {
            return false;
        }
        while let Some(delay) = self.reserve(src, dst, len, Instant::now()) {
            if delay.is_zero() {
                return true;
            }
            tokio::time::sleep(delay).await;
        }
        false
    }

    fn report(&self, hub: &DerpHub) {
        for (key, b) in self.0.lock().unwrap().iter() {
            let node = omt_common::models::format_derp_node_key(key);
            tracing::info!(
                node = &node[..20],
                connected = hub.peers.contains_key(key),
                sent_bytes = b.sent,
                received_bytes = b.received,
                rate = b.rate,
                "DERP relay allowance"
            );
        }
    }
}

pub(super) async fn watch(hub: Weak<DerpHub>, path: PathBuf) {
    let mut previous = None;
    let mut last_report = Instant::now();
    loop {
        let result = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| e.to_string())
            .and_then(|text| parse(&text));
        {
            let Some(hub) = hub.upgrade() else { break };
            let list = hub.relay_allowlist.get().unwrap();
            if previous.as_ref() != Some(&result) {
                match &result {
                    Ok(rates) => tracing::info!(count = rates.len(), "DERP relay allowlist loaded"),
                    Err(error) => tracing::warn!(%error, "DERP relay allowances disabled"),
                }
                list.replace(result.clone().unwrap_or_default());
                previous = Some(result);
                list.report(&hub);
            } else if last_report.elapsed() >= Duration::from_secs(30) {
                list.report(&hub);
                last_report = Instant::now();
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowances_are_bidirectional_limited_and_revocable() {
        let list = Allowlist::default();
        let (a, b, c) = ([1; 32], [2; 32], [3; 32]);
        let rates = parse(&format!(
            "{} 65536 # lab\n",
            omt_common::models::format_derp_node_key(&a)
        ))
        .unwrap();
        list.replace(rates.clone());
        let t = Instant::now();
        assert_eq!(list.reserve(b, c, 1, t), None);
        assert_eq!(list.reserve(a, b, 32768, t), Some(Duration::ZERO));
        assert_eq!(list.reserve(c, a, 32768, t), Some(Duration::ZERO));
        list.replace(rates);
        assert_eq!(
            list.reserve(a, b, 32768, t),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            list.reserve(a, b, 32768, t + Duration::from_millis(500)),
            Some(Duration::ZERO)
        );
        list.replace(HashMap::new());
        assert_eq!(list.reserve(a, b, 1, t), None);
    }

    #[test]
    fn no_partial_grants() {
        let row = format!("{} 65536", "ab".repeat(32));
        for bad in [
            "* 65536",
            &row,
            "invalid",
            &format!("{} 0", "cd".repeat(32)),
        ] {
            assert!(parse(&format!("{row}\n{bad}")).is_err());
        }
    }
}
