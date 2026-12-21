//! Shared P2P data-plane driver for oh-my-term (#208).
//!
//! One crate serves both endpoints of the direct connection:
//! - **omtc-lib** embeds it for the device (answering) side — see the
//!   `p2p` module there for SIGNAL/STATE orchestration.
//! - the **omtn** driver wraps it for the viewer (controlling) side behind
//!   Tauri commands (`p2p_start` / `p2p_signal_in` / `p2p_send` /
//!   `p2p_close`) — omta owns the policy and the UI.
//!
//! Supports dual-transport Happy Eyeballs racing between:
//! - **Direct TCP** (TCP simultaneous open / hole punching + IPv6 direct +
//!   LAN/mesh passive/active, mutually authenticated & ChaCha20-Poly1305
//!   encrypted) — prioritized on cellular networks to bypass carrier UDP QoS.
//! - **WebRTC UDP DataChannel** (`str0m`, full ICE with multi-interface host
//!   candidates + STUN srflx + in-band RTT/stall health probing).
//!
//! Design record: `docs/contracts/p2p-data-plane.md`.

pub mod derp;
pub mod endpoint;
pub mod frag;
pub mod net_probe;
mod path_probe;
mod transport;
pub mod signal;
pub mod stun_client;
pub mod tailscale;
pub mod tcp_punch;

pub use endpoint::{
    Endpoint, EndpointConfig, P2pError, PathEvent, PathHandle, Role, TransportKind,
};
pub use net_probe::NetworkKind;
pub use signal::SignalBlob;
