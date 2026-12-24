//! Shared reconnect backoff jitter and Happy Eyeballs TCP dialling helpers
//! (used by `omtc-lib`, `omtc`, `omt-p2p`, and `ws_proxy_driver`).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, Sleep};

const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(250);
const PER_ADDR_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Add random 0..=50% positive jitter to a reconnect backoff duration while
/// preserving existing minimum floors (never shorter than `base`).
pub fn jitter_backoff(base: Duration) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return base;
    }
    let frac = (u32::from_le_bytes(bytes) as f64) / (u32::MAX as f64);
    let extra = base.mul_f64(frac * 0.5);
    base.saturating_add(extra)
}

/// Interleave IPv6 and IPv4 addresses (RFC 8305 style) so a blackholed address
/// family cannot starve a reachable alternate family.
pub fn interleave_addrs(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    let mut first_is_v6 = None;
    for addr in addrs {
        if first_is_v6.is_none() {
            first_is_v6 = Some(addr.is_ipv6());
        }
        if addr.is_ipv6() {
            if !v6.contains(&addr) {
                v6.push(addr);
            }
        } else if !v4.contains(&addr) {
            v4.push(addr);
        }
    }
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    let mut i6 = v6.into_iter();
    let mut i4 = v4.into_iter();
    let prefer_v6 = first_is_v6.unwrap_or(true);
    loop {
        let mut pushed = false;
        if prefer_v6 {
            if let Some(a) = i6.next() {
                out.push(a);
                pushed = true;
            }
            if let Some(a) = i4.next() {
                out.push(a);
                pushed = true;
            }
        } else {
            if let Some(a) = i4.next() {
                out.push(a);
                pushed = true;
            }
            if let Some(a) = i6.next() {
                out.push(a);
                pushed = true;
            }
        }
        if !pushed {
            break;
        }
    }
    out
}

/// Resolve `(host, port)` and connect with staggered Happy Eyeballs racing
/// (250ms stagger, 5s per-address timeout, bounded by `overall_timeout`).
/// Sets `TCP_NODELAY` on the winning stream.
pub async fn connect_tcp_happy_eyeballs(
    host: &str,
    port: u16,
    overall_timeout: Duration,
) -> Result<TcpStream, String> {
    let deadline = Instant::now() + overall_timeout;
    let bare_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let resolved = tokio::time::timeout_at(deadline, lookup_host((bare_host, port)))
        .await
        .map_err(|_| format!("DNS lookup timed out for {bare_host}:{port}"))?
        .map_err(|e| format!("DNS lookup failed for {bare_host}:{port}: {e}"))?;
    let candidates = interleave_addrs(resolved);
    if candidates.is_empty() {
        return Err(format!("no addresses resolved for {bare_host}:{port}"));
    }
    connect_addrs_happy_eyeballs(candidates, deadline).await
}

async fn connect_addrs_happy_eyeballs(
    candidates: Vec<SocketAddr>,
    deadline: Instant,
) -> Result<TcpStream, String> {
    type DialFut = Pin<Box<dyn Future<Output = Result<TcpStream, String>> + Send>>;

    let mut iter = candidates.into_iter();
    let mut pending: Vec<DialFut> = Vec::new();
    let mut stagger: Option<Pin<Box<Sleep>>> = None;
    let mut overall_sleep = Box::pin(tokio::time::sleep_until(deadline));
    let mut last_err = String::from("connection failed");

    let spawn_one = |addr: SocketAddr| -> DialFut {
        let per_deadline = (Instant::now() + PER_ADDR_CONNECT_TIMEOUT).min(deadline);
        Box::pin(async move {
            match tokio::time::timeout_at(per_deadline, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    Ok(stream)
                }
                Ok(Err(e)) => Err(format!("{addr}: {e}")),
                Err(_) => Err(format!("{addr}: connect timed out")),
            }
        })
    };

    if let Some(first) = iter.next() {
        pending.push(spawn_one(first));
        if iter.len() > 0 {
            stagger = Some(Box::pin(tokio::time::sleep(HAPPY_EYEBALLS_STAGGER)));
        }
    }

    std::future::poll_fn(|cx: &mut Context<'_>| {
        if overall_sleep.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(format!("connect timed out ({last_err})")));
        }

        let mut launched_now = false;
        if let Some(timer) = stagger.as_mut()
            && timer.as_mut().poll(cx).is_ready()
        {
            stagger = None;
            if let Some(next_addr) = iter.next() {
                pending.push(spawn_one(next_addr));
                launched_now = true;
                if iter.len() > 0 {
                    stagger = Some(Box::pin(tokio::time::sleep(HAPPY_EYEBALLS_STAGGER)));
                }
            }
        }

        let mut i = 0;
        while i < pending.len() {
            match pending[i].as_mut().poll(cx) {
                Poll::Ready(Ok(stream)) => return Poll::Ready(Ok(stream)),
                Poll::Ready(Err(err)) => {
                    last_err = err;
                    drop(pending.swap_remove(i));
                    // Immediate failover on fast refusal/error without waiting for stagger.
                    if let Some(next_addr) = iter.next() {
                        pending.push(spawn_one(next_addr));
                        launched_now = true;
                        stagger = if iter.len() > 0 {
                            Some(Box::pin(tokio::time::sleep(HAPPY_EYEBALLS_STAGGER)))
                        } else {
                            None
                        };
                    }
                }
                Poll::Pending => {
                    i += 1;
                }
            }
        }

        if pending.is_empty() {
            return Poll::Ready(Err(last_err.clone()));
        }

        // Poll any newly created stagger timer or newly pushed dial future so
        // their wakers are registered before returning Pending.
        if launched_now {
            if let Some(timer) = stagger.as_mut() {
                let _ = timer.as_mut().poll(cx);
            }
            let mut j = 0;
            while j < pending.len() {
                match pending[j].as_mut().poll(cx) {
                    Poll::Ready(Ok(stream)) => return Poll::Ready(Ok(stream)),
                    Poll::Ready(Err(err)) => {
                        last_err = err;
                        drop(pending.swap_remove(j));
                    }
                    Poll::Pending => {
                        j += 1;
                    }
                }
            }
            if pending.is_empty() {
                return Poll::Ready(Err(last_err.clone()));
            }
        }

        Poll::Pending
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn jitter_backoff_stays_within_base_to_150_percent() {
        assert_eq!(jitter_backoff(Duration::ZERO), Duration::ZERO);
        let base = Duration::from_secs(10);
        let max = Duration::from_secs(15);
        for _ in 0..64 {
            let d = jitter_backoff(base);
            assert!(d >= base, "jittered {d:?} < base {base:?}");
            assert!(d <= max, "jittered {d:?} > 1.5x base {max:?}");
        }
    }

    #[test]
    fn interleave_addrs_alternates_v6_and_v4_and_dedups() {
        let a6_1 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443);
        let a6_2 = SocketAddr::new(IpAddr::V6("2001:db8::2".parse().unwrap()), 443);
        let a4_1 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443);
        let out = interleave_addrs([a6_1, a6_2, a6_1, a4_1]);
        assert_eq!(out, vec![a6_1, a4_1, a6_2]);
    }
}
