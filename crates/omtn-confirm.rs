//! Generic native confirmation gate for sensitive omtn operations (issue #128).
//!
//! # Why this exists
//!
//! Any command the renderer can invoke, injected page JS can invoke too —
//! including "open the edit page". The only barrier a compromised renderer
//! cannot cross is a user gesture on a native-created surface whose content
//! the renderer does not control. This module is that barrier, shared by
//! omtn-desktop and omtn-android (included via `#[path = "../../omtn-confirm.rs"]`).
//!
//! Gated today:
//! - `onboarding_validate_server_url` / `storage_set(web_base_url)` — changing
//!   an already-persisted server root (`server-url-change`)
//! - `omta_update_set_config` — changing the update channel: pin rotation or
//!   first set, manifest URL move, or plain-HTTP enablement
//!   (`omta-update-channel-change`; callers reach it via `prepare_forced`
//!   after the shared judge in `omtn_shell::update_channel_confirm_required`)
//! - `export_identity_private_jwk` (omtn-android) — handing the identity
//!   private key to the renderer (`export-identity`)
//! - `agent_secret_set` / `agent_secret_remove` — storing or destroying an
//!   omt-agent credential whose spendable origins the user must see
//!   (`agent-secret-store`)
//! - `agent_fs_grant_add` / `agent_fs_grant_remove` (omtn-desktop) — exposing
//!   or withdrawing a filesystem subtree to the agent (`agent-fs-grant`)
//! - `agent_mcp_registry_add` / `agent_mcp_registry_remove` (omtn-desktop) —
//!   registering or removing a spawnable MCP server command
//!   (`agent-mcp-server`)
//!
//! # How to add a new sensitive operation (the rules)
//!
//! 1. In the mutating command, call [`ConfirmStore::prepare`] with the
//!    existing persisted value and the incoming one. `Ok(None)` means
//!    "first set / unchanged — apply directly"; `Ok(Some(token))` means a
//!    confirmation is pending and the command must NOT apply the change
//!    itself — the resolve path applies it.
//! 2. Register the apply step in the shell's `native_confirm_resolve`
//!    command, matched on the `kind` string, consuming the stored payload.
//! 3. Open the confirmation surface: desktop creates the `sensitive-confirm`
//!    window; Android navigates the main window to `native-confirm.html`
//!    (destroying the invoking — possibly compromised — page context).
//! 4. The confirmation token NEVER transits the invoking page. It exists in
//!    native memory and in the URL of the native-created confirm page only.
//! 5. Add the new `kind` to the `SENSITIVE_CONFIRM_KINDS` list below — the
//!    web reflection test (`omtn_sensitive_confirm.test.js`) fails when a
//!    gated command stops routing through this module.
//!
//! Pending confirmations are single-use, expire after [`CONFIRM_TIMEOUT_SECS`],
//! and are capped ([`MAX_PENDING`]) so a compromised page cannot balloon
//! native memory by spamming prepare.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rand_core::RngCore;

/// How long a pending confirmation stays valid.
pub const CONFIRM_TIMEOUT_SECS: u64 = 300;

/// Upper bound on simultaneously pending confirmations (spam guard).
pub const MAX_PENDING: usize = 8;

/// Kinds that route through this gate. Extend when adding an operation —
/// see the module docs ("How to add a new sensitive operation").
pub const SENSITIVE_CONFIRM_KINDS: &[&str] = &[
    "local-omtc-setup",
    "server-url-change",
    "omta-update-channel-change",
    // Sources rewrite: the omtn SELF-update channel (catalog URL + pin
    // key) is its own trust root — same gate class as the omta channel
    // above (#128/#189): a source redirect or a pin (re)root, first set
    // included, never silently applicable from renderer JS.
    "omtn-update-channel-change",
    // Unified mirror switch (omta + omtn atomically in one native confirm when
    // trust weakens: pubkey rotation or HTTP downgrade; HTTPS mirror switches
    // preserving the exact pinned Ed25519 key apply without duplicate prompts).
    "mirror-update-channel-change",
    "export-identity",
    // Adopting a backup's private key replaces the trust anchor — same
    // gesture red line as the export (issue #178).
    "import-identity",
    "identity-intent-sign",
    // Issue #184 N8: regenerating the identity key destroys every existing
    // device authorization — same destructive class as the trust-anchor kinds.
    "reset-identity",
    // omt agent (agent-harness contract §5.1): storing a credential the page
    // can spend via agent_http_fetch. The confirmation must show the
    // allowed_origins — they ARE the security boundary.
    "agent-secret-store",
    // omt agent (§5.2): exposing a filesystem subtree to the agent. The
    // confirmation shows the full path + mode — the path IS the boundary.
    "agent-fs-grant",
    // omt agent (§5.3): registering a command omtn will spawn as an MCP
    // server process. The confirmation shows name + command + args; the
    // stored entry is bound to the command's sha256.
    "agent-mcp-server",
    // Issue #227 B1: registering (or clearing) a custom identity key file
    // re-roots what the app signs with — the #178 trust-anchor class. The
    // confirmation shows the file path AND the public key it must keep
    // matching; a file later swapped for a different key stops signing.
    "identity-key-path-change",
    // gitea#5 B2-a: per-device key bindings (set / clear / global default
    // switch) decide WHICH key a device signs connections with — re-rooting
    // the identity for that device, same trust-anchor class. All callers
    // reach it via prepare_forced with the full old→new binding state.
    "identity-device-binding-change",
    // Issue #18: the proxy is a profile's egress boundary. Changing it
    // decides where the session and agent secrets leave the device, so it is
    // a trust-anchor-class change, never silently applicable from page JS.
    "proxy-config-change",
    // gitea#5 B2-b (mobile): deleting a registered key destroys the key
    // material and with it every authorization it ever made — trust-anchor
    // destruction class. Not FIRST_SET: it only ever acts on an existing key.
    "identity-key-remove",
    // gitea#5 B2-b (mobile): stripping a key's passphrase protection leaves
    // the private key in plaintext on disk — a protection downgrade on an
    // existing trust anchor. Not FIRST_SET for the same reason.
    "identity-key-protection-off",
    // gitea oh-my-term#5 (SSH install channel): pinning a host key for the
    // first time (TOFU), authorizing a full remote install, and removing a
    // pinned host key. All three re-root who the shell will connect to and
    // execute as — trust-anchor class, forced-confirm callers.
    "ssh-hostkey-trust",
    "ssh-install-authorize",
    "ssh-hostkey-remove",
    // Issue #18: each new server profile introduces a new API trust anchor
    // (its own JWT / identity / TOFU space). Creating one is gated once any
    // profile — or the bootstrap flag — already exists; only the 0 → 1 first
    // run may apply without asking. Deleting drops a whole trust domain.
    "profile-create",
    "profile-delete",
    // issue #16 W5-02: the install authorization for a pubkey that is NOT
    // one of this machine's identity keys — the key grants its holder SSH
    // access to the target, so it never shares the normal kind's wording.
    "ssh-install-authorize-foreign-key",
    // gitea #19: peer-transfer decisions that bind a device identity (first
    // pairing) or let a remote peer write a file to this machine. Pairing
    // establishes a new trusted peer key; file acceptance shows the sender,
    // name and size before anything is written.
    "peer-pair-trust",
    "peer-file-accept",
    "peer-file-receive-always",
    // gitea #19 §3.3: the page picks the connection id, so the native layer
    // must show the real recipient (name + full fingerprint) alongside the
    // picked file before any bytes leave the device.
    "peer-file-send",
    "peer-pair-remove",
];

/// Trust-anchor kinds where even the FIRST persisted value re-roots something
/// security-critical, so `prepare` must demand a confirmation for a first set
/// too (issue #182: first-time OTA pin install used to apply with no gate).
/// Kinds not listed here keep the previous behavior — first set applies
/// directly (e.g. server-url-change during onboarding, where the user just
/// typed the URL themselves).
///
/// `agent-secret-store` is first-set-gated because the origin binding only
/// means something if the user saw the allowed_origins before the secret
/// existed — a silently-stored first secret would be spendable against
/// origins nobody confirmed. `agent-fs-grant` and `agent-mcp-server` follow
/// the same logic: a silently-added first grant would expose a directory
/// (or register a spawnable command) nobody confirmed.
const FIRST_SET_CONFIRM_KINDS: &[&str] = &[
    "local-omtc-setup",
    // No live caller routes this kind through plain `prepare` anymore (both
    // omta_update_set_config sites use prepare_forced, #189 N2) — kept here
    // as defense in depth so the kind can never regain a silent first set.
    "omta-update-channel-change",
    // Same defense in depth for the omtn self-update channel: its only
    // caller uses prepare_forced, and a silent first pin must stay
    // impossible even if a future caller reaches for plain `prepare`.
    "omtn-update-channel-change",
    "mirror-update-channel-change",
    "agent-secret-store",
    "agent-fs-grant",
    "agent-mcp-server",
    // #227 B1: the first custom key registration re-roots the signing
    // identity exactly like a later one would — never a silent first set.
    "identity-key-path-change",
    // gitea#5 B2-a (contract §4): the FIRST binding of a device re-roots the
    // identity that device signs with, exactly like a later re-bind would.
    "identity-device-binding-change",
    // First contact (TOFU) re-roots the SSH trust anchor exactly like a
    // later pin would — never a silent first set (defense in depth: the SSH
    // callers use prepare_forced).
    "ssh-hostkey-trust",
    // issue #5 / #16 (codex round 2): an SSH install authorization decides
    // which host the shell connects to and as who — the same class as the
    // host-key pin above. The hook uses prepare_forced; listing the kinds
    // here keeps a plain `prepare` from ever applying one silently.
    "ssh-install-authorize",
    "ssh-install-authorize-foreign-key",
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConfirmField {
    pub label: String,
    pub value: String,
    /// `value` is an i18n dictionary key the confirm page should translate,
    /// not literal data. Opt-in per field — never inferred from the value's
    /// content, so user-supplied text (MCP args, env entries, ...) can never
    /// be mistaken for a key and silently rewritten.
    #[serde(
        rename = "valueIsKey",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub value_is_key: bool,
}

#[derive(Debug, Clone)]
pub struct ConfirmRequest {
    /// One of [`SENSITIVE_CONFIRM_KINDS`].
    pub kind: String,
    pub title: String,
    pub message: String,
    pub fields: Vec<ConfirmField>,
}

/// What `native_confirm_lookup` hands the confirm page. Deliberately free of
/// the payload — the page only renders, it never learns what to apply.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConfirmView {
    pub kind: String,
    pub title: String,
    pub message: String,
    pub fields: Vec<ConfirmField>,
    #[serde(rename = "canRemember", skip_serializing_if = "std::ops::Not::not")]
    pub can_remember: bool,
    #[serde(rename = "expiresInSecs")]
    pub expires_in_secs: u64,
}

struct Pending {
    request: ConfirmRequest,
    payload: serde_json::Value,
    created: Instant,
    resolved: Option<bool>,
    /// Desktop only: the gated command parks on this channel until the user
    /// decides, so its caller (omta) sees a plain Result. `Ok(false)` =
    /// declined; `Err(msg)` = approved but the apply step failed with `msg`
    /// (carried in-channel so a late apply can never strand state in a side
    /// table — codex review round 3, finding 9).
    waiter: Option<tokio::sync::oneshot::Sender<std::result::Result<bool, String>>>,
}

#[derive(Default)]
pub struct ConfirmStore {
    pendings: Mutex<HashMap<String, Pending>>,
}

fn new_token() -> String {
    let mut bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl ConfirmStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decide whether a sensitive write needs native confirmation.
    ///
    /// Returns `Ok(None)` when the operation may apply directly (no existing
    /// value, or the incoming value is identical). Returns `Ok(Some(token))`
    /// when a confirmation is now pending: the caller must open the confirm
    /// surface and MUST NOT apply the change itself.
    pub fn prepare(
        &self,
        existing: Option<&str>,
        incoming: &str,
        request: ConfirmRequest,
        payload: serde_json::Value,
    ) -> Result<Option<String>, String> {
        if !SENSITIVE_CONFIRM_KINDS.contains(&request.kind.as_str()) {
            return Err(format!(
                "unregistered confirmation kind: {} (register it in SENSITIVE_CONFIRM_KINDS)",
                request.kind
            ));
        }
        match existing {
            Some(existing) if existing == incoming => return Ok(None),
            None if !FIRST_SET_CONFIRM_KINDS.contains(&request.kind.as_str()) => return Ok(None),
            _ => {}
        }
        Ok(Some(self.insert_pending(request, payload)?))
    }

    /// Prepare a confirmation the CALLER has already decided is required, on
    /// richer semantics than the existing/incoming shortcut in `prepare` can
    /// see (issue #189 N2: a manifest URL change or an allow_http enablement
    /// gates even when the pin is byte-identical, so `prepare`'s
    /// "unchanged → skip" shortcut must not apply). Kind registration, pending
    /// caps and single-use resolve behave exactly like `prepare`.
    /// Mobile keeps this reachable only via the legacy confirm-page resolver
    /// pairing; the dialog flow (confirm_dialog) decides without a store.
    #[allow(dead_code)]
    pub fn prepare_forced(
        &self,
        request: ConfirmRequest,
        payload: serde_json::Value,
    ) -> Result<String, String> {
        if !SENSITIVE_CONFIRM_KINDS.contains(&request.kind.as_str()) {
            return Err(format!(
                "unregistered confirmation kind: {} (register it in SENSITIVE_CONFIRM_KINDS)",
                request.kind
            ));
        }
        self.insert_pending(request, payload)
    }

    fn insert_pending(
        &self,
        request: ConfirmRequest,
        payload: serde_json::Value,
    ) -> Result<String, String> {
        let token = new_token();
        let mut pendings = self.pendings.lock().unwrap();
        pendings.retain(|_, pending| {
            pending.created.elapsed() < Duration::from_secs(CONFIRM_TIMEOUT_SECS)
                && pending.resolved.is_none()
        });
        if pendings.len() >= MAX_PENDING {
            return Err("too many pending confirmations".to_string());
        }
        pendings.insert(
            token.clone(),
            Pending {
                request,
                payload,
                created: Instant::now(),
                resolved: None,
                waiter: None,
            },
        );
        Ok(token)
    }

    /// Confirm-page rendering data. Unknown or expired tokens yield `None`.
    pub fn lookup(&self, token: &str) -> Option<ConfirmView> {
        let pendings = self.pendings.lock().unwrap();
        let pending = pendings.get(token)?;
        if pending.created.elapsed() >= Duration::from_secs(CONFIRM_TIMEOUT_SECS) {
            return None;
        }
        Some(ConfirmView {
            kind: pending.request.kind.clone(),
            title: pending.request.title.clone(),
            message: pending.request.message.clone(),
            fields: pending.request.fields.clone(),
            can_remember: pending.request.kind == "peer-file-accept" && pending.payload.get("peer_key").is_some(),
            expires_in_secs: CONFIRM_TIMEOUT_SECS,
        })
    }

    /// Desktop: park the gated command until the user decides. Must be called
    /// right after `prepare` returned a token (resolve consumes the token, so
    /// the waiter must be attached before the confirm surface opens).
    /// Mobile's reset_identity dialog flow decides in-call; kept for the
    /// desktop shell's identical store.
    #[allow(dead_code)]
    pub fn attach_waiter(
        &self,
        token: &str,
    ) -> Result<tokio::sync::oneshot::Receiver<std::result::Result<bool, String>>, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut pendings = self.pendings.lock().unwrap();
        let pending = pendings
            .get_mut(token)
            .ok_or_else(|| "unknown or expired confirmation".to_string())?;
        pending.waiter = Some(tx);
        Ok(rx)
    }

    /// Consume a pending confirmation. Returns `Ok(Some(resolved))` for a
    /// live token (single use), `Ok(None)` when the token is unknown/expired/
    /// already used. The caller applies the payload when `resolved.approved`
    /// — the gated command never does — and MUST then call
    /// [`ResolvedConfirm::report`] so a parked gated command learns the
    /// outcome. `report` is what makes apply-failures surface as failures to
    /// the invoking page instead of a phantom success.
    pub fn resolve(&self, token: &str, approve: bool) -> Result<Option<ResolvedConfirm>, String> {
        let mut pendings = self.pendings.lock().unwrap();
        let Some(pending) = pendings.get_mut(token) else {
            return Ok(None);
        };
        if pending.created.elapsed() >= Duration::from_secs(CONFIRM_TIMEOUT_SECS) {
            pendings.remove(token);
            return Ok(None);
        }
        if pending.resolved.is_some() {
            return Ok(None);
        }
        pending.resolved = Some(approve);
        let out = ResolvedConfirm {
            kind: pending.request.kind.clone(),
            payload: pending.payload.clone(),
            approved: approve,
            waiter: pending.waiter.take(),
        };
        pendings.remove(token);
        Ok(Some(out))
    }
}

/// A consumed confirmation awaiting its apply step. Call
/// [`ResolvedConfirm::report`] after applying (or failing to apply).
pub struct ResolvedConfirm {
    pub kind: String,
    pub payload: serde_json::Value,
    pub approved: bool,
    waiter: Option<tokio::sync::oneshot::Sender<std::result::Result<bool, String>>>,
}

impl ResolvedConfirm {
    /// Report the outcome to the parked gated command (desktop). `applied`
    /// must be `Err` when the apply step failed, so the caller sees the
    /// structured error instead of a phantom success. A decline ignores the
    /// payload; a send to an already-timed-out waiter simply drops.
    pub fn report(self, applied: std::result::Result<(), String>) {
        if let Some(waiter) = self.waiter {
            let outcome = if !self.approved {
                Ok(false)
            } else {
                applied.map(|_| true)
            };
            let _ = waiter.send(outcome);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: &str) -> ConfirmRequest {
        ConfirmRequest {
            kind: kind.to_string(),
            title: "Confirm".to_string(),
            message: "Apply this change?".to_string(),
            fields: vec![ConfirmField {
                label: "Server".to_string(),
                value: "https://example.test/".to_string(),
                value_is_key: false,
            }],
        }
    }

    #[test]
    fn prepare_returns_none_for_first_set_and_unchanged() {
        let store = ConfirmStore::new();
        assert_eq!(
            store.prepare(
                None,
                "https://a.test/",
                request("server-url-change"),
                serde_json::json!({})
            ),
            Ok(None)
        );
        assert_eq!(
            store.prepare(
                Some("https://a.test/"),
                "https://a.test/",
                request("server-url-change"),
                serde_json::json!({})
            ),
            Ok(None)
        );
    }

    /// Issue #182: the first persisted OTA pin re-roots the update channel
    /// exactly like a rotation — it must demand a native confirmation, while
    /// non-trust-anchor kinds keep the first-set exemption (onboarding UX).
    #[test]
    fn prepare_demands_confirmation_for_first_set_of_trust_anchor_kinds() {
        let store = ConfirmStore::new();
        let token = store
            .prepare(
                None,
                "pubkey-b64",
                request("omta-update-channel-change"),
                serde_json::json!({}),
            )
            .expect("prepare")
            .expect("first-set OTA pin must require confirmation");
        assert_ne!(token, "");
        // Unchanged pin still applies without a gate.
        assert_eq!(
            store.prepare(
                Some("pubkey-b64"),
                "pubkey-b64",
                request("omta-update-channel-change"),
                serde_json::json!({})
            ),
            Ok(None)
        );
        // Sanity: the other trust-anchor kind without the marker keeps the
        // old first-set behavior (its callers gate first sets themselves).
        assert_eq!(
            store.prepare(None, "x", request("export-identity"), serde_json::json!({})),
            Ok(None)
        );
    }

    /// Issue #189 (N2): prepare_forced is the path for callers whose
    /// gate-worthiness judgement is richer than prepare's existing/incoming
    /// comparison — a channel change with a byte-identical pin must still
    /// mint a token, and the registration check must still hold.
    #[test]
    fn prepare_forced_bypasses_the_unchanged_shortcut_but_keeps_guards() {
        let store = ConfirmStore::new();
        let token = store
            .prepare_forced(
                request("omta-update-channel-change"),
                serde_json::json!({"manifest_url": "https://b.test/m.json"}),
            )
            .expect("prepare_forced");
        assert_ne!(token, "");
        // The pending resolves single-use like any other.
        let resolved = store
            .resolve(&token, true)
            .expect("resolve")
            .expect("live token");
        assert_eq!(resolved.kind, "omta-update-channel-change");
        assert!(store.resolve(&token, true).expect("resolve").is_none());
        // Unregistered kinds are still rejected.
        assert!(store
            .prepare_forced(
                ConfirmRequest {
                    kind: "not-a-kind".to_string(),
                    title: "t".to_string(),
                    message: "m".to_string(),
                    fields: vec![],
                },
                serde_json::json!({})
            )
            .is_err());
    }

    #[test]
    fn prepare_returns_token_for_change_and_resolve_is_single_use() {
        let store = ConfirmStore::new();
        let token = store
            .prepare(
                Some("https://a.test/"),
                "https://b.test/",
                request("server-url-change"),
                serde_json::json!({"url": "https://b.test/"}),
            )
            .expect("prepare")
            .expect("confirmation required");
        assert_ne!(token, "");

        let view = store.lookup(&token).expect("lookup");
        assert_eq!(view.kind, "server-url-change");
        // The confirm page never sees the payload.
        assert!(serde_json::to_string(&view)
            .expect("serialize")
            .find("b.test/")
            .is_none());

        let resolved = store
            .resolve(&token, true)
            .expect("resolve")
            .expect("live token");
        assert_eq!(resolved.kind, "server-url-change");
        assert_eq!(
            resolved.payload,
            serde_json::json!({"url": "https://b.test/"})
        );
        assert!(resolved.approved);
        resolved.report(Ok(()));

        // Single use: second resolve reports unknown.
        assert!(store.resolve(&token, true).expect("resolve").is_none());
        assert!(store.lookup(&token).is_none());
    }

    #[test]
    fn apply_failure_reports_false_to_waiter() {
        let store = ConfirmStore::new();
        let token = store
            .prepare(
                Some("https://a.test/"),
                "https://b.test/",
                request("server-url-change"),
                serde_json::json!({}),
            )
            .expect("prepare")
            .expect("confirmation required");
        let rx = store.attach_waiter(&token).expect("attach");
        let resolved = store.resolve(&token, true).expect("resolve").expect("live");
        // The apply step failed — the parked gated command must observe the
        // structured error, in-channel.
        resolved.report(Err("identity_binding_changed".to_string()));
        assert_eq!(
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(rx)
                .unwrap(),
            Err("identity_binding_changed".to_string())
        );
    }

    #[test]
    fn declined_resolution_notifies_waiter_false() {
        let store = ConfirmStore::new();
        let token = store
            .prepare(
                Some("https://a.test/"),
                "https://b.test/",
                request("server-url-change"),
                serde_json::json!({}),
            )
            .expect("prepare")
            .expect("confirmation required");
        let rx = store.attach_waiter(&token).expect("attach");
        store
            .resolve(&token, false)
            .expect("resolve")
            .expect("live")
            .report(Ok(()));
        // The gated command observes the decline…
        assert_eq!(
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(rx)
                .unwrap(),
            Ok(false)
        );
        // …and the token is consumed: no second decision is possible.
        assert!(store.attach_waiter(&token).is_err());
    }

    #[test]
    fn expired_pending_is_rejected() {
        let store = ConfirmStore::new();
        let mut pendings = store.pendings.lock().unwrap();
        pendings.insert(
            "expired-token".to_string(),
            Pending {
                request: request("server-url-change"),
                payload: serde_json::json!({}),
                created: Instant::now() - Duration::from_secs(CONFIRM_TIMEOUT_SECS + 1),
                resolved: None,
                waiter: None,
            },
        );
        drop(pendings);
        assert!(store.lookup("expired-token").is_none());
        assert!(store
            .resolve("expired-token", true)
            .expect("resolve")
            .is_none());
    }

    #[test]
    fn prepare_caps_pending_count() {
        let store = ConfirmStore::new();
        for _ in 0..MAX_PENDING {
            store
                .prepare(
                    Some("https://a.test/"),
                    "https://b.test/",
                    request("server-url-change"),
                    serde_json::json!({}),
                )
                .expect("prepare")
                .expect("confirmation required");
        }
        let err = store
            .prepare(
                Some("https://a.test/"),
                "https://b.test/",
                request("server-url-change"),
                serde_json::json!({}),
            )
            .expect_err("must refuse beyond MAX_PENDING");
        assert!(err.contains("too many pending"), "unexpected: {err}");
    }

    /// issue #16 W5-02 / codex round 2: the SSH install authorizations decide
    /// which host the shell connects to and as who. They must never apply
    /// silently on a first set by EITHER route: the hook uses
    /// `prepare_forced`, and a plain `prepare` confirms as well because the
    /// kinds sit in the first-set table. (The first cut asserted the
    /// opposite — that the kinds are NOT in the table — while the comment
    /// claimed they never ride the exemption.)
    #[test]
    fn install_authorizations_confirm_even_on_a_first_set() {
        for kind in ["ssh-install-authorize", "ssh-install-authorize-foreign-key", "local-omtc-setup"] {
            assert!(SENSITIVE_CONFIRM_KINDS.contains(&kind), "{kind} must be registered");
            assert!(
                FIRST_SET_CONFIRM_KINDS.contains(&kind),
                "{kind} must confirm a first set too"
            );
            let store = ConfirmStore::new();
            let token = store
                .prepare(None, "", request(kind), serde_json::json!({}))
                .expect("a registered kind prepares");
            assert!(
                token.is_some(),
                "{kind}: a first set must open a confirmation, not apply"
            );
            assert!(store.prepare_forced(request(kind), serde_json::json!({})).is_ok());
        }
    }

    /// gitea#5 B2-b (contract b2b §3): the two mobile key-lifecycle kinds are
    /// registered sensitive-confirm kinds but NOT first-set kinds — they only
    /// ever act on an already-existing key, so there is no first-set arm to
    /// gate (the same reasoning the contract pins them under).
    #[test]
    fn b2b_key_lifecycle_kinds_are_sensitive_but_not_first_set() {
        for kind in ["identity-key-remove", "identity-key-protection-off"] {
            assert!(
                SENSITIVE_CONFIRM_KINDS.contains(&kind),
                "{kind} must be registered in SENSITIVE_CONFIRM_KINDS"
            );
            assert!(
                !FIRST_SET_CONFIRM_KINDS.contains(&kind),
                "{kind} has no first-set arm (remove/protection-off act on existing keys only)"
            );
            // The registration check holds for forced prepares like any kind.
            let store = ConfirmStore::new();
            assert!(store
                .prepare_forced(request(kind), serde_json::json!({}))
                .is_ok());
        }
    }
}
