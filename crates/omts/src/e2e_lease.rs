//! Global e2e lease (one lane at a time across all actors).
//!
//! Multi-node Phase 2 (#197 §1.3): the backing store moved from process
//! memory to the shared `e2e_leases` table (scope = 'global') — acquire is
//! serialized by the PRIMARY KEY and expiry is lazy. Renew reads and updates
//! the same row under a lock, and release is conditional. Error variants map 1:1
//! to the previous in-memory API; storage failures surface as the
//! `Storage` variant (mapped to 503 by the handler).

use std::time::Duration;

// Re-exported so handler_e2e's match arms keep working against one type set.
pub use omts_storage::multi_node::{
    AcquireLeaseError, E2eLease, ReleaseLeaseError, RenewLeaseError,
};

pub struct E2eLeaseStore {
    store: omts_storage::Store,
    default_ttl: Duration,
}

impl E2eLeaseStore {
    pub fn new(store: omts_storage::Store, default_ttl: Duration) -> Self {
        Self { store, default_ttl }
    }

    pub async fn current(&self) -> Option<E2eLease> {
        self.store.e2e_current_lease().await.ok().flatten()
    }

    pub async fn acquire(
        &self,
        holder: &str,
        ttl: Option<Duration>,
    ) -> Result<E2eLease, AcquireLeaseError> {
        self.store
            .e2e_acquire(holder, ttl.unwrap_or(self.default_ttl))
            .await
    }

    pub async fn renew(
        &self,
        holder: &str,
        lease_id: &str,
        ttl: Option<Duration>,
    ) -> Result<E2eLease, RenewLeaseError> {
        self.store
            .e2e_renew(holder, lease_id, ttl.unwrap_or(self.default_ttl))
            .await
    }

    pub async fn release(&self, holder: &str, lease_id: &str) -> Result<(), ReleaseLeaseError> {
        self.store.e2e_release(holder, lease_id).await
    }

    /// Lease expiry is lazy in the DB layer (cleared on read); the periodic
    /// cleanup task calls this for symmetry with the other buckets.
    pub async fn cleanup(&self) {
        let _ = self.current().await;
    }
}
