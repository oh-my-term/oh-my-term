use thiserror::Error;

pub type Result<T> = std::result::Result<T, MobileError>;

#[derive(Debug, Error)]
pub enum MobileError {
    #[error("storage: {0}")]
    Storage(String),

    #[error("identity: {0}")]
    Identity(String),

    #[error("crypto: {0}")]
    Crypto(String),

    #[error("network: {0}")]
    Network(String),

    #[error("onboarding: {0}")]
    Onboarding(String),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("web-updater: {0}")]
    WebUpdater(#[from] omta_updater::WebUpdaterError),
}

impl MobileError {
    /// String form suitable for returning to JS via Tauri commands.
    pub fn to_js(&self) -> String {
        self.to_string()
    }
}

// ─── stable identity error codes (gitea#5 B2-b, contract b2b §3) ──────────────
//
// These codes must reach the omta bridge VERBATIM: `_classifyIdentityError`
// (omta crypto.js) matches the bare code or a `code: detail` prefix. Never
// route them through `MobileError::Identity` — its `identity: ` rendering
// would break the classification (same reason the desktop registry emits
// bare strings, b2a contract §1.4).

pub const IDENTITY_KEY_NOT_FOUND: &str = "identity_key_not_found";
pub const IDENTITY_BINDING_CHANGED: &str = "identity_binding_changed";
pub const IDENTITY_CONTEXT_REQUIRED: &str = "identity_context_required";
pub const IDENTITY_KEY_CHANGED: &str = "identity_key_changed";
pub const PASSPHRASE_REQUIRED: &str = "passphrase_required";

/// `code` alone, or `code: detail` when a detail is supplied — the two forms
/// omta's prefix classifier accepts.
pub fn identity_error(code: &str, detail: &str) -> String {
    if detail.is_empty() {
        code.to_string()
    } else {
        format!("{code}: {detail}")
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
impl From<crate::storage::StorageError> for MobileError {
    fn from(e: crate::storage::StorageError) -> Self {
        MobileError::Storage(e.to_string())
    }
}
