use std::sync::Arc;
use std::time::Instant;
use axum::{Json, http::StatusCode};
use crate::feishu::FeishuConfig;
use crate::jwt::JwtConfig;
use crate::log_ring_buffer::LogRingBuffer;
use crate::notify::Notifier;
use crate::ratelimit::RateLimiter;
use crate::remote_debug::RemoteDebugHub;
use crate::ws_relay::RelayHub;

/// What POST /auth/oauth/poll does when the poller's network differs from
/// the network that parked the grant (issue #16 W1-01, `OMT_OAUTH_POLL_NET_PIN`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum PollNetPin {
    /// Refuse the poll with 403 (default).
    #[default]
    Enforce,
    /// Deliver, but log the mismatch — for watching the false-positive rate
    /// on a deployment before enforcing.
    Log,
    /// No comparison at all.
    Off,
}

#[derive(Clone, Debug)]
pub struct InactivityConfig {
    pub enabled: bool,
    pub disable_days: u64,
    pub delete_days: u64,
    pub sweep_interval_secs: u64,
}

#[derive(Clone)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub tls: bool,
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub server_url: String,
    /// Path prefix this server is mounted under (e.g. `/omt-prod`).
    /// Either empty or starts with `/` and does not end with `/`.
    pub url_prefix: String,
    /// Whether the PUBLIC-facing origin (what a browser sees) is HTTPS.
    /// Derived from `server_url` scheme. Drives the cookie `Secure` flag.
    /// In a reverse-proxy topology, the upstream omts is HTTP plaintext but
    /// the external hop is HTTPS — so `tls=false` while `https_frontend=true`.
    pub https_frontend: bool,
    pub test_token: String,
    /// When true (default), the legacy HTML/redirect/install-script surface
    /// is available alongside the new JSON OAuth endpoints. Sub-project 1b
    /// flips this to false; sub-project 1b+1 removes the flag entirely.
    pub legacy_web_ui: bool,
    /// Max size of a single WebSocket frame (bytes). Default 1 MiB.
    pub ws_max_frame_size: usize,
    /// Max size of a complete WebSocket message (bytes). Default 4 MiB.
    pub ws_max_message_size: usize,
    /// Inactivity account cleanup (#28) — see crate::inactivity.
    pub inactivity: InactivityConfig,
}

/// Per-account login-attempt budget (4.2.32 audit F-3 slow batch): a
/// token bucket stored in MySQL (`login_budgets`) so every omts node
/// shares it and a restart does not restore drained budget. Production
/// values: capacity 5, 900s refill window (one token per ~180s).
/// DB failures fail CLOSED — there is deliberately no in-memory fallback.
#[derive(Debug, Clone, Copy)]
pub struct LoginBudgetConfig {
    pub capacity: i32,
    pub window: std::time::Duration,
}

pub struct AppState {
    pub store: Arc<omts_storage::Store>,
    pub config: ServerConfig,
    pub notifier: Notifier,
    pub write_limit: RateLimiter,
    pub read_limit: RateLimiter,
    /// Per-user limiter for authenticated `/ws/device/{device_id}` upgrades
    /// (device-owned catalog listing + session create/patch/delete + attach).
    /// Kept separate from the 30/min per-IP `read_limit` so multi-client
    /// catalog refreshes behind one NAT IP cannot 429 session creation.
    pub device_ws_limit: RateLimiter,
    pub login_budget: LoginBudgetConfig,
    pub ip_login_limit: RateLimiter,
    /// issue #16 W1-03: every password-login attempt from an IP counts here,
    /// successful ones included, and no token is ever refunded.
    /// `ip_login_limit` meters failures only (a success hands its token
    /// back), so any single valid password could keep the process-wide Argon2
    /// permits busy for as long as it liked; this bounds attempts per IP
    /// regardless of outcome.
    pub ip_login_attempt_limit: RateLimiter,
    /// Process-wide Argon2 work budget (issue #210 S7): bounds CONCURRENT
    /// password verify/hash work regardless of how many IPs originate it —
    /// per-key rate limiters cannot. Calls queue up to
    /// `auth::PASSWORD_WORK_QUEUE_WAIT`, then fail closed (429).
    pub password_budget: std::sync::Arc<tokio::sync::Semaphore>,
    /// Per-IP limiter for the unauthenticated JSON OAuth init/exchange
    /// endpoints (#80 F-07 / issue #128): init creates link-state entries and
    /// exchange can drive upstream provider token attempts, so they get a
    /// dedicated bucket tighter than the generic read API.
    pub oauth_public_limit: RateLimiter,
    /// Per-IP limiter for the system-browser poll endpoint. Separate bucket
    /// from `oauth_public_limit` on purpose: the shell polls every ~1.5 s
    /// while the consent page is open, which would drain the tight
    /// init/exchange bucket in under a minute and lock OAuth sign-in (and
    /// other same-IP logins) out entirely (codex r1 P1-2).
    pub oauth_poll_limit: RateLimiter,
    /// Per-IP limiter for the public bootstrap-token endpoints
    /// (`/api/v1/devices/register`, `/api/v1/devices/setup-token/{token}`).
    /// Generous (60/min/IP) — every request validates a high-entropy one-shot
    /// bearer token inside the handler — but bounded, so a single IP cannot
    /// hammer token hashing / DB lookups without end (R12c).
    pub bootstrap_token_limit: RateLimiter,
    /// Per-IP limiter counting FAILED JWT authentications on the cookie/JWT
    /// API surface (issue #184 G3). A valid session never touches it; after
    /// the threshold the IP sees 429 instead of 401 so forged-token floods
    /// stay off the DB-backed user lookups.
    /// issue #16 W1-04: since the split below only `/auth/logout` still
    /// reads it, to bound how much work a revoked-token logout does — it
    /// never refuses a request on its account.
    pub auth_fail_limit: RateLimiter,
    /// issue #16 W1-04: per-IP meter for requests that carry no usable
    /// credential at all on the JWT API surface — no token, or one whose
    /// signature/expiry check fails (300/min). Kept apart from
    /// `auth_fail_limit` because it used to be one bucket for two unrelated
    /// things: anyone sharing an exit IP could drain it with credential-less
    /// requests and turn a logged-in user's calls into 429.
    pub auth_garbage_limit: RateLimiter,
    /// issue #16 W1-04: per-token (SHA-256) 60s cache of "signature valid,
    /// DB says revoked" outcomes, so a revoked-token flood costs one user
    /// lookup per token per TTL and never locks an IP. See
    /// `auth_reject_cache`.
    pub auth_reject_cache: crate::auth_reject_cache::AuthRejectCache,
    /// DB user lookups behind signature-valid JWTs — the work the reject
    /// cache exists to bound. Counted so tests can assert on it.
    pub jwt_user_lookups: std::sync::atomic::AtomicU64,
    pub hub: Arc<RelayHub>,
    pub derp_hub: Arc<crate::derp_server::DerpHub>,
    pub feishu: FeishuConfig,
    pub jwt: JwtConfig,
    pub crypto: Option<omt_common::crypto::CryptoService>,
    pub start_time: Instant,
    pub recent_logs: LogRingBuffer,
    pub remote_debug: Arc<RemoteDebugHub>,
    pub e2e_lease: Arc<crate::e2e_lease::E2eLeaseStore>,
    pub login_tickets: std::sync::Arc<crate::login_tickets::LoginTicketStore>,
    pub oauth_link_state: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// State nonce → provider_id, for POST /api/v1/auth/oauth/init →
    /// POST /api/v1/auth/oauth/exchange. Reuses the OAuthLinkStateStore
    /// type (identical String→String one-shot semantics) — see
    /// oauth_link_state.rs. Separate instance from the existing
    /// oauth_link_state field (different semantic key-purpose).
    pub oauth_init_state_store: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// State nonce → native-app platform tag ("desktop" or "mobile") for
    /// OAuth flows initiated from a Tauri shell. When the callback finds the
    /// state token here, it redirects to that shell's origin
    /// (`https://tauri.localhost/__auth_done` for desktop; the bundled
    /// `http://tauri.localhost/terminal.html` for mobile) carrying the JWT
    /// in the URL fragment, instead of setting a cookie. A cookie-based
    /// finish fails for native shells because the cross-site redirect chain
    /// through the OAuth provider drops SameSite cookies and the shell's
    /// `terminal.html` reads the JWT from `localStorage`, not cookies.
    pub oauth_native_app_state: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// One-shot tickets handed to an unauthenticated visitor whose OAuth
    /// identity verified but has no linked account (`link_ticket` bucket).
    pub oauth_link_ticket_state: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// Purpose-bound one-shot OAuth reauth grants for the sensitive
    /// self-service operations (#215-3): account deletion and setting a
    /// first password on an OAuth-first account. Purpose binding is the
    /// bucket kind (see [`Self::oauth_reauth_grant_store`]) so a grant
    /// minted for one operation can never confirm another.
    pub oauth_reauth_grant_set_password: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    pub oauth_reauth_grant_account_delete: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// State nonce → sealed JWT, parked by the system-browser login flow so
    /// the initiating shell can claim the result one-shot via
    /// POST /api/v1/auth/oauth/poll with its poll token. Short TTL: a result
    /// unclaimed past it is simply lost — the user starts the sign-in over.
    pub oauth_poll_grant: Arc<crate::oauth_link_state::OAuthLinkStateStore>,
    /// Per-user budget on failed sensitive-operation confirmations
    /// (password/reauth-grant/TOTP) — `handler_account::ConfirmationBudget`.
    pub account_confirm_budget: crate::confirmation::ConfirmationBudget,
    /// When true, trust `X-Real-IP` from the reverse proxy for display /
    /// log IP capture and proxy-facing IP decisions. When false, always use
    /// the TCP peer IP. Login-failure IP limiting still uses the TCP peer;
    /// see the callsites using `net::rate_limit_ip` vs `handler_auth.rs`.
    pub trust_proxy: bool,
    /// issue #16 W1-01: what POST /api/v1/auth/oauth/poll does when the
    /// poller's network differs from the network that parked the grant
    /// (`OMT_OAUTH_POLL_NET_PIN`).
    pub oauth_poll_net_pin: PollNetPin,
    /// Allow system-browser OAuth results from the old exchange-and-poll flow.
    pub oauth_allow_legacy_system_browser: bool,
    /// Parsed CIDR allowlist for `/metrics`.
    pub metrics_allow_cidrs: Vec<ipnet::IpNet>,
    /// Multi-node Phase 2 (#197): this process's node identity. Defaults to
    /// 1 (single-node deployments keep working unchanged); multi-node
    /// deployments pin it via `--node-id` — it appears in bookmarkable
    /// `/n<node_id>/` sub-paths, so it must be stable across restarts.
    pub node_id: u16,
    /// `nodes.boot_epoch` read back at registration — distinguishes this
    /// process's life from a same-node_id predecessor/successor.
    pub boot_epoch: i64,
    /// Set by the drain path (SIGTERM / admin API); written into the node
    /// heartbeat so peers stop picking this node as a migrate target.
    pub draining: std::sync::atomic::AtomicBool,
}

impl AppState {
    /// Absolute externally-visible base URL, composed from `server_url` and
    /// `url_prefix`. This is the URL clients/browsers hit when talking to
    /// this server — use it to emit absolute URLs (registration codes,
    /// OAuth callbacks) so the prefix flows through correctly.
    pub fn base_url(&self) -> String {
        format!("{}{}", self.config.server_url, self.config.url_prefix)
    }

    /// The one-shot grant store for a reauth purpose (`set-password` /
    /// `account-delete`, #215-3). Purpose binding is the bucket kind: a
    /// grant minted via one flow cannot confirm the other.
    pub fn oauth_reauth_grant_store(
        &self,
        purpose: &str,
    ) -> &crate::oauth_link_state::OAuthLinkStateStore {
        match purpose {
            crate::confirmation::REAUTH_PURPOSE_SET_PASSWORD => {
                &self.oauth_reauth_grant_set_password
            }
            crate::confirmation::REAUTH_PURPOSE_ACCOUNT_DELETE => {
                &self.oauth_reauth_grant_account_delete
            }
            other => unreachable!("unknown reauth purpose: {other}"),
        }
    }

    /// Control-plane online determination (multi-node #197 §2): the shared
    /// registry is authoritative — row exists AND owner alive AND fresh.
    /// The local hub is consulted as a fallback so in-process transports
    /// registered without a claim (integration-test fakes) still read
    /// online; in production the two agree, because a real connect refuses
    /// to serve without a successful claim.
    pub async fn device_online(&self, device_id: &str) -> bool {
        match self.store.device_is_online(device_id).await {
            Ok(true) => true,
            _ => self.hub.is_client_connected(device_id),
        }
    }

    pub(crate) fn relay_context(&self) -> crate::ws_relay::RelayContext {
        crate::ws_relay::RelayContext {
            node_id: self.node_id,
            hub: self.hub.clone(),
            store: self.store.clone(),
        }
    }

    pub async fn wrong_node_response(
        &self,
        device_id: &str,
    ) -> Option<(StatusCode, axum::Json<serde_json::Value>)> {
        let node_id = crate::ws_relay::other_online_node(&self.store, self.node_id, device_id).await?;
        tracing::debug!("wrong node for device {device_id} (owner {node_id}): replying 421");
        Some((
            StatusCode::MISDIRECTED_REQUEST,
            Json(serde_json::json!({ "error": "wrong_node", "node_id": node_id })),
        ))
    }
}

impl AppState {
    /// Name of the session cookie on this deployment (issue #16 B1-05).
    pub(crate) fn session_cookie_name(&self) -> &'static str {
        crate::cookie::session_cookie_name(self.config.https_frontend)
    }
}
