use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeResult {
    Sent,
    Ok,
    Timeout,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeSample {
    pub result: ProbeResult,
    pub handover: bool,
    pub attempt: u8,
    pub rtt_ms: Option<u64>,
    pub budget_ms: u64,
}

pub type ProbeObserver = Arc<dyn Fn(crate::transport::TransportKind, ProbeSample) + Send + Sync>;
type Observer = (crate::transport::TransportKind, ProbeObserver);
const MIN_CONFIRM_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct Ping {
    token: u64,
    sent_at: Instant,
    expires: Instant,
}

struct Confirmation {
    handover: bool,
    budget: Duration,
    expires: Instant,
    first_ping: Option<Ping>,
}

/// Tracks round trips on one authenticated Direct TCP or UDP connection.
#[derive(Default)]
pub(crate) struct PathProbe {
    rtt: Option<(f64, f64)>,
    last_token: u64,
    ping: Option<Ping>,
    confirmation: Option<Confirmation>,
    weak_level: u8,
    clean_samples: u8,
    observer: Option<Observer>,
}

impl PathProbe {
    pub(crate) fn with_observer(
        transport: crate::transport::TransportKind,
        observer: Option<ProbeObserver>,
    ) -> Self {
        Self {
            observer: observer.map(|observer| (transport, observer)),
            ..Self::default()
        }
    }

    fn report(&self, result: ProbeResult, ping: Ping, rtt: Option<Duration>) {
        if let Some((transport, observer)) = &self.observer {
            observer(
                *transport,
                ProbeSample {
                    result,
                    handover: self
                        .confirmation
                        .as_ref()
                        .is_some_and(|check| check.handover),
                    attempt: if self
                        .confirmation
                        .as_ref()
                        .is_some_and(|h| h.first_ping.is_some_and(|p| p.token != ping.token))
                    {
                        2
                    } else {
                        1
                    },
                    rtt_ms: rtt.map(|rtt| rtt.as_millis() as u64),
                    budget_ms: ping.expires.duration_since(ping.sent_at).as_millis() as u64,
                },
            );
        }
    }

    pub(crate) fn begin_handover(&mut self, now: Instant) {
        let budget = match self.rtt {
            Some((mean, deviation)) => {
                Duration::from_secs_f64((mean + 4.0 * deviation).clamp(1.0, 2.5))
            }
            None => Duration::from_millis(1250),
        };
        // Only a Ping sent after the latest path event can confirm a handover.
        self.ping = None;
        self.confirmation = Some(Confirmation {
            handover: true,
            budget,
            expires: now
                + if self.weak_level == 0 {
                    Duration::from_millis(4500)
                } else {
                    Duration::from_secs(7 + u64::from(self.weak_level))
                },
            first_ping: None,
        });
    }

    pub(crate) fn confirmation_due(&self) -> bool {
        self.confirmation.is_some() && self.ping.is_none()
    }

    pub(crate) fn idle(&self) -> bool {
        self.ping.is_none() && self.confirmation.is_none()
    }

    /// An authenticated inbound data frame proves the path is alive for a
    /// routine (non-handover) keepalive probe whose pong may be queued behind
    /// bulk transfer traffic. Handover confirmations still require their pong.
    pub(crate) fn note_inbound_frame(&mut self) {
        if self.confirmation.is_none() {
            self.ping = None;
        }
    }

    pub(crate) fn next_token(&self) -> u64 {
        self.last_token.wrapping_add(1).max(1)
    }

    pub(crate) fn sent(&mut self, token: u64, now: Instant, idle_timeout: Duration) {
        self.last_token = token;
        let expires = match self.confirmation.as_mut() {
            Some(check) => {
                let expires = if check.first_ping.is_some() {
                    // Keep the remaining window for a late first reply and
                    // give the retry time to return even if it was sent late.
                    check.expires
                } else {
                    (now + check.budget).min(check.expires)
                }
                .max(now + MIN_CONFIRM_WAIT);
                check.expires = check.expires.max(expires);
                expires
            }
            None => now + idle_timeout + Duration::from_secs(u64::from(self.weak_level)),
        };
        let ping = Ping {
            token,
            sent_at: now,
            expires,
        };
        self.ping = Some(ping);
        if self.confirmation.is_some() {
            self.report(ProbeResult::Sent, ping, None);
        }
    }

    pub(crate) fn wake_at(&self) -> Option<Instant> {
        self.ping
            .map(|ping| ping.expires)
            .or_else(|| self.confirmation.as_ref().map(|check| check.expires))
    }

    pub(crate) fn expired(&mut self, now: Instant) -> bool {
        let Some(ping) = self.ping else {
            // A failed enqueue cannot prove the path is gone. Wait a
            // bounded time for the send queue, then abandon this check.
            if self
                .confirmation
                .as_ref()
                .is_some_and(|check| now >= check.expires)
            {
                self.confirmation = None;
            }
            return false;
        };
        if now < ping.expires {
            return false;
        }
        self.report(ProbeResult::Timeout, ping, None);
        self.ping = None;
        if let Some(check) = self.confirmation.as_mut() {
            if check.first_ping.is_some() {
                self.confirmation = None;
                return true;
            }
            check.first_ping = Some(ping);
            check.expires = check.expires.max(now + MIN_CONFIRM_WAIT);
        } else {
            let window = if self.weak_level == 0 {
                8
            } else {
                9 + u64::from(self.weak_level)
            };
            self.confirmation = Some(Confirmation {
                handover: false,
                budget: Duration::ZERO,
                expires: (ping.sent_at + Duration::from_secs(window)).max(now + MIN_CONFIRM_WAIT),
                first_ping: Some(ping),
            });
        }
        false
    }

    pub(crate) fn receive(&mut self, token: u64, now: Instant) -> Option<(Duration, bool)> {
        let ping = self.ping.filter(|p| p.token == token).or_else(|| {
            self.confirmation
                .as_ref()?
                .first_ping
                .filter(|p| p.token == token)
        })?;
        let rtt = now.duration_since(ping.sent_at);
        self.report(ProbeResult::Ok, ping, Some(rtt));
        let confirmation = self.confirmation.take();
        let handover = confirmation.as_ref().is_some_and(|check| check.handover);
        let late =
            now > ping.expires || confirmation.is_some_and(|check| check.first_ping.is_some());
        self.ping = None;
        let seconds = rtt.as_secs_f64();
        let (mean, deviation) = match self.rtt {
            Some((mean, deviation)) => (
                mean + (seconds - mean) / 8.0,
                deviation + ((mean - seconds).abs() - deviation) / 4.0,
            ),
            _ => (seconds, seconds / 2.0),
        };
        self.rtt = Some((mean, deviation));
        if late || mean > 0.4 || deviation > 0.15 {
            self.weak_level = (self.weak_level + 1).min(3);
            self.clean_samples = 0;
        } else if self.weak_level != 0 {
            self.clean_samples += 1;
            if self.clean_samples >= 6 {
                self.weak_level -= 1;
                self.clean_samples = 0;
            }
        }
        Some((rtt, handover))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_post_handover_pings_are_proof_and_one_retry_is_bounded() {
        let start = Instant::now();
        let mut probe = PathProbe::default();
        let idle = probe.next_token();
        probe.sent(idle, start, Duration::from_secs(10));
        probe.begin_handover(start);
        assert_eq!(probe.receive(idle, start), None);
        let first = probe.next_token();
        probe.sent(first, start, Duration::from_secs(10));
        let retry = probe.wake_at().unwrap();
        assert!(!probe.expired(retry));
        assert!(probe.confirmation_due());
        let second = probe.next_token();
        probe.sent(second, retry, Duration::from_secs(10));
        let deadline = probe.wake_at().unwrap();
        assert_eq!(deadline, start + Duration::from_millis(4500));
        assert!(probe.expired(deadline));
        assert!(probe.idle());
    }

    #[test]
    fn a_new_handover_disregards_replies_from_before_the_event() {
        let start = Instant::now();
        let mut probe = PathProbe::default();
        probe.begin_handover(start);
        let token = probe.next_token();
        probe.sent(token, start, Duration::from_secs(5));
        let next = start + Duration::from_millis(100);
        probe.begin_handover(next);
        assert_eq!(probe.receive(token, next), None);
        assert!(probe.confirmation_due());
        let token = probe.next_token();
        probe.sent(token, next, Duration::from_secs(5));
        let reply = next + Duration::from_millis(100);
        assert_eq!(probe.receive(token, reply), Some((reply - next, true)));
    }

    #[test]
    fn delayed_probes_get_a_reply_window_after_the_original_deadline() {
        let start = Instant::now();
        let mut probe = PathProbe::default();
        probe.begin_handover(start);
        let original_deadline = probe.wake_at().unwrap();
        let first = probe.next_token();
        let first_send = original_deadline - Duration::from_millis(100);
        probe.sent(first, first_send, Duration::from_secs(5));
        assert!(!probe.expired(original_deadline));
        let retry = first_send + MIN_CONFIRM_WAIT;
        assert!(!probe.expired(retry));
        assert!(probe.confirmation_due());

        let late_send = retry + Duration::from_millis(900);
        probe.sent(probe.next_token(), late_send, Duration::from_secs(5));
        assert_eq!(probe.wake_at(), Some(late_send + MIN_CONFIRM_WAIT));
        assert!(!probe.expired(late_send));
        assert!(probe.expired(late_send + MIN_CONFIRM_WAIT));
        assert!(probe.idle());

        // A retry that never enters the queue is not another failed ping.
        probe.sent(probe.next_token(), start, Duration::from_secs(5));
        assert!(!probe.expired(start + Duration::from_secs(5)));
        assert!(probe.confirmation_due());
        assert!(!probe.expired(probe.wake_at().unwrap()));
        assert!(probe.idle());
    }

    #[test]
    fn late_first_reply_still_proves_path_during_retry() {
        let start = Instant::now();
        let mut probe = PathProbe::default();
        probe.begin_handover(start);
        let first = probe.next_token();
        probe.sent(first, start, Duration::from_secs(10));
        let retry = probe.wake_at().unwrap();
        assert!(!probe.expired(retry));
        probe.sent(probe.next_token(), retry, Duration::from_secs(10));
        assert_eq!(probe.receive(first, retry), Some((retry - start, true)));
        assert!(probe.idle());
    }

    #[test]
    fn routine_timeout_confirms_before_fallback_and_learns_a_late_reply() {
        let start = Instant::now();
        let mut probe = PathProbe::default();
        let first = probe.next_token();
        probe.sent(first, start, Duration::from_secs(5));
        let retry = start + Duration::from_secs(5);
        assert!(!probe.expired(retry));
        assert!(probe.confirmation_due());
        probe.sent(probe.next_token(), retry, Duration::from_secs(5));
        let response = retry + Duration::from_secs(1);
        assert_eq!(
            probe.receive(first, response),
            Some((Duration::from_secs(6), false))
        );
        probe.begin_handover(response);
        probe.sent(probe.next_token(), response, Duration::from_secs(5));
        let retry = probe.wake_at().unwrap();
        assert!(!probe.expired(retry));
        probe.sent(probe.next_token(), retry, Duration::from_secs(5));
        assert_eq!(probe.wake_at(), Some(response + Duration::from_secs(8)));
        assert!(probe.expired(response + Duration::from_secs(8)));
    }
}
