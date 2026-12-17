//! Online multiplayer networking, wire protocol, fog-filtered views, and
//! Listen-Server / Relay session runtimes.
//!
//! * [`protocol`]: framed binary messages (`rmp-serde` + `flate2`), lobby rules,
//!   chat/DM envelopes, and the symmetric quorum pause/resume voting machine.
//! * [`view`]: fog-filtered [`view::PolityView`], [`view::StateDelta`],
//!   [`view::FogFieldTracker`], [`view::FieldSnapshotDelta`], and
//!   [`view::UnitInterpolator`].
//! * [`transport`]: non-blocking `iroh` QUIC P2P + Relay, room-code Relay (`nf-relay`), and Direct TCP endpoints.
//! * [`host`]: authoritative Listen-Server [`host::HostSession`].
//! * [`client`]: remote peer [`client::ClientSession`].

pub mod client;
pub mod host;
pub mod protocol;
pub mod transport;
pub mod view;
