//! Online multiplayer networking, wire protocol, and fog-filtered views.
//!
//! * [`protocol`]: framed binary messages (`postcard` + `lz4_flex`), lobby rules,
//!   chat/DM envelopes, and the symmetric quorum pause/resume voting machine.
//! * [`view`]: fog-filtered [`view::PolityView`], [`view::StateDelta`],
//!   [`view::FogFieldTracker`], [`view::FieldSnapshotDelta`], and
//!   [`view::UnitInterpolator`].

pub mod protocol;
pub mod view;
