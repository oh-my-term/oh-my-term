//! Single-use login tickets (phase-2 of the password→JWT flow: the JSON
//! API cannot set cookies cross-site, so the browser page exchanges a
//! one-shot ticket for the cookie via a same-origin POST).
//!
//! Multi-node Phase 2 (#197 §1.3): the backing store moved from process
//! memory to the shared `login_tickets` table — only the SHA-256 of the
//! ticket is stored; consumption is the Phase-1 one-shot pattern
//! (FOR UPDATE + conditional UPDATE + affected==1). Errors surface as
//! "invalid ticket" — fail-closed for auth.

use omts_storage::multi_node::LoginTicketIdentity;
use std::time::Duration;

pub struct LoginTicketStore {
    store: omts_storage::Store,
    ttl: Duration,
}

impl LoginTicketStore {
    pub fn new(store: omts_storage::Store, ttl: Duration) -> Self {
        Self { store, ttl }
    }

    pub async fn create(&self, user_id: &str, auth_version: u64) -> String {
        self.create_with_role(user_id, "", auth_version).await
    }

    /// `role` is recorded for audit/future use; the cookie exchange only
    /// needs user_id + auth_version.
    pub async fn create_with_role(&self, user_id: &str, role: &str, auth_version: u64) -> String {
        let ticket = crate::token::generate_token();
        if let Err(e) = self
            .store
            .create_login_ticket(&ticket, user_id, role, auth_version, self.ttl)
            .await
        {
            // Fail-closed downstream: the consume() will find nothing and
            // the login falls back to the normal error path.
            tracing::error!("login ticket create failed: {e}");
        }
        ticket
    }

    /// Consume the ticket (single use). Returns its authentication snapshot if valid.
    pub async fn consume(&self, ticket: &str) -> Option<LoginTicketIdentity> {
        match self.store.consume_login_ticket(ticket).await {
            Ok(identity) => identity,
            Err(e) => {
                // DB failure must read as "invalid ticket" — never as valid.
                tracing::error!("login ticket consume failed: {e}");
                None
            }
        }
    }
}
