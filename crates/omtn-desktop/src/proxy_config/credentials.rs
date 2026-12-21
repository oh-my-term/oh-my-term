use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use zeroize::Zeroizing;

/// Upper bound on remembered endpoints. One proxy is configured at a time;
/// the cap only keeps a compromised page from growing native memory by
/// saving a stream of distinct `user:pass@host` URLs.
const MAX_REMEMBERED_ENDPOINTS: usize = 8;

/// The custom proxy's credentials, in memory only. Endpoint → raw userinfo
/// (`user:pass`), zeroized on replacement and drop.
#[derive(Default)]
pub struct ProxyCredentials {
    remembered: Mutex<Vec<(String, Zeroizing<String>)>>,
}

impl ProxyCredentials {
    /// Hold `userinfo` for `endpoint`, replacing any earlier entry.
    pub fn remember(&self, endpoint: &str, userinfo: &str) {
        let mut remembered = self
            .remembered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        remembered.retain(|(held, _)| held != endpoint);
        remembered.push((endpoint.to_string(), Zeroizing::new(userinfo.to_string())));
        while remembered.len() > MAX_REMEMBERED_ENDPOINTS {
            remembered.remove(0);
        }
    }

    /// Drop every held credential (the user saved a URL without credentials,
    /// or left custom mode).
    pub fn forget_all(&self) {
        self.remembered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    pub(super) fn userinfo_for(&self, endpoint: &str) -> Option<Zeroizing<String>> {
        self.remembered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(held, _)| held == endpoint)
            .map(|(_, userinfo)| userinfo.clone())
    }
}

/// Native credentials are isolated even when two profiles use the same endpoint.
fn profile_proxy_credentials() -> &'static Mutex<HashMap<String, Arc<ProxyCredentials>>> {
    static STORES: OnceLock<Mutex<HashMap<String, Arc<ProxyCredentials>>>> = OnceLock::new();
    STORES.get_or_init(Mutex::default)
}

pub(crate) fn proxy_credentials_for(profile_id: &str) -> Arc<ProxyCredentials> {
    Arc::clone(
        profile_proxy_credentials()
            .lock()
            .unwrap()
            .entry(profile_id.to_string())
            .or_default(),
    )
}

pub(crate) fn forget_profile_proxy_credentials(profile_id: &str) {
    if let Some(credentials) = profile_proxy_credentials().lock().unwrap().remove(profile_id) {
        credentials.forget_all();
    }
}
