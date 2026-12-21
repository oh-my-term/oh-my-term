use super::{Outbound, ProxyEvents};
use std::{collections::HashMap, future::Future, sync::Mutex};
use tokio::sync::{mpsc, oneshot};

const CANCELLED: &str = "websocket open cancelled";

// A renderer close preserves the frame order. Revoking the owner must
// interrupt even a blocked write, so it has a separate, single-use signal.
pub(super) struct Control {
    tx: mpsc::UnboundedSender<Outbound>,
    revoke: Option<oneshot::Sender<&'static str>>,
}

impl Control {
    pub(super) fn revoke(&mut self, reason: &'static str) {
        if let Some(sender) = self.revoke.take() {
            let _ = sender.send(reason);
        }
    }

    pub(super) fn is_revoked(&self) -> bool {
        self.revoke.is_none()
    }

    pub(super) fn send(&self, message: Outbound) -> Result<(), ()> {
        if self.is_revoked() {
            return Err(());
        }
        self.tx.send(message).map_err(|_| ())
    }
}

pub(super) struct Input {
    rx: mpsc::UnboundedReceiver<Outbound>,
    revoked: oneshot::Receiver<&'static str>,
}

impl Input {
    pub(super) async fn run<F: Future<Output = ()>>(
        self,
        events: &dyn ProxyEvents,
        id: &str,
        drive: impl FnOnce(mpsc::UnboundedReceiver<Outbound>) -> F,
    ) {
        tokio::select! {
            biased;
            reason = self.revoked => events.proxy_close(id, 1001, reason.unwrap_or("owner disconnected")),
            () = drive(self.rx) => {}
        }
    }
}

// Until admission the only permitted input is Close. Close and admission
// both take the registry lock, so even a completed lookup can still lose.
pub(super) struct Opening<'a, C> {
    registry: &'a Mutex<HashMap<String, C>>,
    key: &'a str,
    input: Option<Input>,
}

impl<'a, C> Opening<'a, C> {
    #[cfg(test)]
    pub(super) fn reserve(
        registry: &'a Mutex<HashMap<String, C>>,
        key: &'a str,
        id: &str,
        make: impl FnOnce(Control) -> C,
    ) -> Result<Self, String> {
        Self::reserve_if(registry, key, id, || Ok(()), make)
    }

    pub(super) fn reserve_if(
        registry: &'a Mutex<HashMap<String, C>>,
        key: &'a str,
        id: &str,
        check: impl FnOnce() -> Result<(), String>,
        make: impl FnOnce(Control) -> C,
    ) -> Result<Self, String> {
        let mut map = registry.lock().unwrap();
        check()?;
        if map.contains_key(key) {
            return Err(format!("ws id already open: {id}"));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (revoke, revoked) = oneshot::channel();
        map.insert(
            key.to_owned(),
            make(Control {
                tx,
                revoke: Some(revoke),
            }),
        );
        Ok(Self {
            registry,
            key,
            input: Some(Input { rx, revoked }),
        })
    }

    pub(super) async fn wait<T>(&mut self, lookup: impl Future<Output = T>) -> Result<T, String> {
        let input = self.input.as_mut().unwrap();
        tokio::select! {
            biased;
            _ = input.rx.recv() => {},
            _ = &mut input.revoked => {},
            result = lookup => return Ok(result),
        }
        input.rx.close();
        Err(CANCELLED.into())
    }

    pub(super) fn admit(
        mut self,
        validate: impl FnOnce(&mut HashMap<String, C>) -> Result<(), String>,
    ) -> Result<Input, String> {
        let mut map = self.registry.lock().unwrap();
        let input = self.input.as_ref().unwrap();
        if input.rx.is_closed() || !input.rx.is_empty() || !input.revoked.is_empty() {
            return Err(CANCELLED.into());
        }
        validate(&mut map)?;
        Ok(self.input.take().unwrap())
    }
}

impl<C> Drop for Opening<'_, C> {
    fn drop(&mut self) {
        if self.input.is_some() {
            self.registry.lock().unwrap().remove(self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_flight_lookup_is_dropped_on_close_and_failed_admission_releases_key() {
        let registry = Mutex::new(HashMap::new());
        let reserve = || Opening::reserve(&registry, "key", "id", |tx| tx);
        let mut opening = reserve().unwrap();
        assert!(reserve().is_err());
        let (tx, mut dropped) = tokio::sync::oneshot::channel::<()>();
        let lookup = async {
            let _until_cancelled = tx;
            std::future::pending::<()>().await
        };
        let close = async {
            registry.lock().unwrap()["key"]
                .send(Outbound::Close {
                    code: 1001,
                    reason: String::new(),
                })
                .unwrap();
        };
        let (result, ()) = tokio::join!(biased; opening.wait(lookup), close);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(
            dropped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
        assert!(opening
            .admit(|_| panic!("cancelled lookup admitted"))
            .is_err());
        let denied = reserve().unwrap().admit(|_| Err("quota".into()));
        assert!(matches!(denied, Err(ref reason) if reason == "quota"));
        let _rx = reserve().unwrap().admit(|_| Ok(())).unwrap();
        assert!(registry.lock().unwrap().contains_key("key"));
    }
}
