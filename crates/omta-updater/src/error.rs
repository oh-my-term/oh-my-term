use thiserror::Error;

#[derive(Debug, Error)]
pub enum WebUpdaterError {
    #[error("manifest parse: {0}")]
    ManifestParse(String),
    #[error("manifest signature invalid")]
    SignatureInvalid,
    #[error("manifest signature missing")]
    SignatureMissing,
    #[error("manifest signature is not valid base64")]
    SignatureBase64,
    #[error("manifest signature size: expected 64 bytes, got {0}")]
    SignatureSize(usize),
    #[error("manifest oversize: {got} > {cap}")]
    ManifestOversize { got: usize, cap: usize },
    #[error("unsupported manifest schema: expected {expected}, got {got}")]
    ManifestSchema { expected: u32, got: u32 },
    #[error("wrong manifest artifact: expected {expected}, got {got}")]
    ManifestDomain { expected: String, got: String },
    #[error("unsupported bundle format: expected {expected}, got {got}")]
    BundleFormat { expected: u32, got: u32 },
    #[error("bundle oversize: manifest.size={declared} > cap={cap}")]
    BundleOversize { declared: u64, cap: u64 },
    #[error("entry oversize: {path} = {got} > cap={cap}")]
    EntryOversize { path: String, got: u64, cap: u64 },
    #[error("bundle sha256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("downgrade rejected: manifest.version={manifest} <= current={current}")]
    Downgrade { manifest: String, current: String },
    #[error("replay rejected: manifest.built_at={manifest} <= last_seen={last_seen}")]
    Replay { manifest: i64, last_seen: i64 },
    #[error("app too old: manifest.min_app_version={required} > client={current}")]
    AppTooOld { required: String, current: String },
    #[error("omtn contract too old: manifest requires {required}, omtn provides {current}")]
    OmtnContractTooOld { required: u32, current: u32 },
    #[error("next_pubkey invalid (not 32 bytes when base64-decoded)")]
    NextPubkeyInvalid,
    #[error("next_pubkey_hash inconsistent with next_pubkey")]
    NextPubkeyHashInconsistent,
    #[error("FILES.sha256 parse: line {line}: {reason}")]
    FilesListParse { line: usize, reason: String },
    #[error("FILES.sha256 mismatch: {path} expected={expected}, got={actual}")]
    FilesListMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("FILES.sha256: file missing from archive: {0}")]
    FilesListMissing(String),
    #[error("FILES.sha256: extra file on disk not listed: {0}")]
    FilesListExtra(String),
    #[error("unsafe tar entry: {path}: {reason}")]
    UnsafeEntry { path: String, reason: String },
    #[error("state.json: {0}")]
    State(String),
    #[error("url not https: {0}")]
    InsecureUrl(String),
    #[error("unsupported URL scheme: {0}")]
    UnsupportedUrlScheme(String),
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("HTTP source URL policy does not match install input")]
    UrlPolicyMismatch,
    #[error("download exceeds hard cap: received more than {cap} bytes")]
    DownloadOversize { cap: u64 },
    #[error("download size mismatch: expected {expected}, got {actual}")]
    DownloadSizeMismatch { expected: u64, actual: u64 },
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("io: {0}")]
    Io(String),
}

impl From<std::io::Error> for WebUpdaterError {
    fn from(e: std::io::Error) -> Self {
        WebUpdaterError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, WebUpdaterError>;
