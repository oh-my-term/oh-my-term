use crate::signal;

/// Winning transport backing an open `Endpoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Udp,
    Tcp,
}

impl TransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TransportKind::Udp => "udp",
            TransportKind::Tcp => "tcp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// omtn viewer side (sole transport tie-breaker).
    Controlling,
    /// omtc side.
    Answering,
}

#[derive(Debug, thiserror::Error)]
pub enum P2pError {
    #[error("p2p channel not open")]
    NotOpen,
    #[error("p2p send backlog over cap ({0} bytes)")]
    Backlogged(usize),
    #[error("p2p endpoint task gone")]
    TaskGone,
    #[error("p2p endpoint failed: {0}")]
    Failed(String),
    #[error("p2p signal: {0}")]
    Signal(#[from] signal::SignalBlobError),
    #[error("p2p io: {0}")]
    Io(#[from] std::io::Error),
}

/// Events surfaced by the driver task. `Failed` is terminal.
#[derive(Debug)]
pub enum PathEvent {
    /// The data channel opened — data path usable.
    Open,
    /// A reassembled omt frame arrived (ciphertext frame bytes).
    Frame(Vec<u8>),
    /// Path death: ICE consent, heartbeat timeout, protocol violation, connect timeout.
    Failed(String),
}
