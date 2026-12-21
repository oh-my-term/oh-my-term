//! Server-side one-shot state-token → user_id map used to bind an OAuth
//! "link this account" callback to the user who initiated the link flow.
//!
//! Replaces the previous client-cookie-based link target, which was HttpOnly
//! but still freely editable via browser DevTools — allowing a user who knew
//! a victim's UUID to bind their own OAuth identity to the victim's account.
//!
//! Multi-node Phase 2 (#197 §1.3): the backing store moved from process
//! memory to the shared `oauth_states` table — an LB may land the two legs
//! of one flow on different nodes. Four buckets share the table via
//! `kind` ("link" / "init" / "native-app" / "link_ticket"), each with its
//! own TTL. `link_ticket` rows carry a verified provider identity for a
//! visitor with no linked account: after they sign in, the claim endpoint
//! trades the one-shot ticket for the actual user-OAuth link.
//! One-shot semantics are the Phase-1 pattern (FOR UPDATE + DELETE in one
//! transaction, in omts-storage). Errors are logged and surfaced as
//! "missing state" — fail-closed for auth.

use omts_storage::multi_node::OAuthStatePayload;
use std::time::Duration;

pub struct OAuthLinkStateStore {
    store: omts_storage::Store,
    kind: &'static str,
    ttl: Duration,
}

impl OAuthLinkStateStore {
    pub fn new(store: omts_storage::Store, kind: &'static str, ttl: Duration) -> Self {
        Self { store, kind, ttl }
    }

    pub async fn put(&self, state_token: &str, user_id: &str) {
        self.put_inner(state_token, user_id, None, None).await;
    }

    /// Like [`put`], but propagates the storage error: a system-browser
    /// parked grant MUST NOT report success when the persist failed — the
    /// shell would poll an empty slot until timeout (codex r3 P2-7).
    pub async fn try_put(
        &self,
        state_token: &str,
        user_id: &str,
    ) -> Result<(), omts_storage::StorageError> {
        let payload = OAuthStatePayload {
            user_id: user_id.to_string(),
            provider_id: None,
            auth_version: None,
            external_username: None,
            flow_nonce: None,
        };
        self.store
            .put_oauth_state(self.kind, state_token, &payload, self.ttl)
            .await
    }

    /// Same as [`put`], but also binds the entry to the provider chosen when
    /// the flow was initiated, so the callback can reject a provider mismatch.
    pub async fn put_with_provider(
        &self,
        state_token: &str,
        user_id: &str,
        provider_id: &str,
        auth_version: u64,
    ) {
        self.put_inner(
            state_token,
            user_id,
            Some(provider_id.to_string()),
            Some(auth_version),
        )
        .await;
    }

    async fn put_inner(
        &self,
        state_token: &str,
        user_id: &str,
        provider_id: Option<String>,
        auth_version: Option<u64>,
    ) {
        let payload = OAuthStatePayload {
            user_id: user_id.to_string(),
            provider_id,
            auth_version,
            external_username: None,
            flow_nonce: None,
        };
        if let Err(e) = self
            .store
            .put_oauth_state(self.kind, state_token, &payload, self.ttl)
            .await
        {
            // Fail-closed downstream: the callback's take() will find
            // nothing and the flow errors out visibly.
            tracing::error!("oauth state put failed (kind={}): {e}", self.kind);
        }
    }

    /// Consume the entry for `state_token`. Returns `None` if the entry is
    /// missing or expired. Always removes the entry — one-shot semantics.
    pub async fn take(&self, state_token: &str) -> Option<String> {
        self.take_with_provider(state_token)
            .await
            .map(|(user_id, _, _)| user_id)
    }

    /// Consume the entry, returning both the stored value and the provider it
    /// was bound to (if any). One-shot semantics, same as [`take`].
    pub async fn take_with_provider(
        &self,
        state_token: &str,
    ) -> Option<(String, Option<String>, Option<u64>)> {
        self.take_full(state_token)
            .await
            .map(|p| (p.user_id, p.provider_id, p.auth_version))
    }

    /// Consume the whole payload row (includes `external_username`).
    /// One-shot semantics, same as [`take`].
    pub async fn take_full(&self, state_token: &str) -> Option<OAuthStatePayload> {
        match self.store.take_oauth_state(self.kind, state_token).await {
            Ok(payload) => payload,
            Err(e) => {
                // DB failure must read as "no state" — never as valid.
                tracing::error!("oauth state take failed (kind={}): {e}", self.kind);
                None
            }
        }
    }

    /// Read an entry WITHOUT consuming it. `Ok(None)` = missing or expired —
    /// never "present": for deciding how a caller may spend a state before
    /// anything is spent (issue #16 W1-01 step 2: a refused probe of a
    /// shell-exchange state must leave that state intact for the shell's own
    /// exchange). A storage failure is reported, not folded into `None`: the
    /// exchange handler reads `None` as "not a shell-exchange state" and
    /// takes the legacy path, which spends a state it could not classify
    /// (issue #16, independent review).
    pub async fn try_peek(
        &self,
        state_token: &str,
    ) -> Result<Option<OAuthStatePayload>, omts_storage::StorageError> {
        self.store.peek_oauth_state(self.kind, state_token).await
    }

    /// Store a `link_ticket` row: the verified provider identity of a
    /// visitor who has no linked account yet. `user_id` carries the
    /// provider-side external id; `auth_version` is meaningless here (the
    /// visitor is unauthenticated when the ticket is issued). `flow_nonce`
    /// (gitea#24 S1) binds the ticket to the browser tab that started the
    /// OAuth flow — the claimer must present the same value.
    ///
    /// A failed write is returned to the caller (issue #16 codex r2): a
    /// ticket handed out for a row that never landed can never be claimed,
    /// so the exchange must surface the failure instead of reporting a
    /// parked ticket.
    pub async fn put_link_ticket(
        &self,
        state_token: &str,
        provider_id: &str,
        external_user_id: &str,
        external_username: &str,
        flow_nonce: Option<&str>,
    ) -> Result<(), omts_storage::StorageError> {
        let payload = OAuthStatePayload {
            user_id: external_user_id.to_string(),
            provider_id: Some(provider_id.to_string()),
            auth_version: None,
            external_username: Some(bound_username(external_username)),
            flow_nonce: flow_nonce
                .filter(|n| !n.trim().is_empty())
                .map(|n| n.trim().to_string()),
        };
        self.store
            .put_oauth_state(self.kind, state_token, &payload, self.ttl)
            .await
    }
}

/// Provider display names are stored bounded (≤128 bytes). `String::truncate`
/// panics when the cut lands inside a multi-byte character, so step back to
/// the nearest char boundary first — provider-side names are hostile input.
fn bound_username(name: &str) -> String {
    if name.len() <= 128 {
        return name.to_string();
    }
    let mut cut = 128;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    name[..cut].to_string()
}

#[cfg(test)]
mod tests {
    use super::bound_username;

    #[test]
    fn bound_username_truncates_on_a_char_boundary() {
        // 500 CJK chars × 3 bytes: byte 128 sits mid-character.
        let name: String = "飞".repeat(500);
        let bounded = bound_username(&name);
        assert!(bounded.len() <= 128);
        assert!(bounded.is_char_boundary(bounded.len()));
        assert_eq!(bounded, "飞".repeat(128 / 3));

        // ASCII under the cap passes through untouched.
        assert_eq!(bound_username("octocat"), "octocat");
        // Exactly 128 bytes of multi-byte chars stays whole.
        let exact = "é".repeat(64);
        assert_eq!(bound_username(&exact), exact);
    }
}
