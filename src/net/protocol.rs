//! Binary wire framing, lobby / chat / ping messages, and symmetric quorum
//! pause/resume voting state for Listen-Server multiplayer sessions.

use crate::campaign::{PlacementPin, PlayerId};
use crate::command::{CommandAck, PlayerCommand};
use crate::continuum::Era;
use crate::net::view::{FieldSnapshotDelta, PolityView, StateDelta};
use crate::summary::CampaignHistory;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub const PROTOCOL_VERSION: u32 = 1;
/// Hard cap on uncompressed frame payloads (guards against malformed frames).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Countdown (real seconds) once resume quorum is reached so nobody gets caught mid-sentence.
pub const RESUME_COUNTDOWN_SECS: f32 = 3.0;
/// Grace pause duration (real seconds) when a human participant disconnects unexpectedly.
pub const DISCONNECT_GRACE_SECS: f32 = 30.0;
/// Max chat message length (UTF-8 characters).
pub const MAX_CHAT_CHARS: usize = 500;

/// Encode any serializable protocol message with named MessagePack (`rmp-serde`)
/// + fast zlib (`flate2`). Named fields keep full compatibility with
/// `#[serde(default)]` / `#[serde(skip_serializing_if)]` across campaign structs.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, String> {
    let raw = rmp_serde::to_vec_named(msg).map_err(|e| format!("msgpack encode: {e}"))?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(format!("frame exceeds {MAX_FRAME_BYTES} byte limit ({} B)", raw.len()));
    }
    let mut out = Vec::with_capacity(4 + raw.len() / 2);
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    let mut enc = ZlibEncoder::new(out, Compression::fast());
    enc.write_all(&raw).map_err(|e| format!("zlib encode: {e}"))?;
    enc.finish().map_err(|e| format!("zlib finish: {e}"))
}

/// Decode a frame produced by [`encode_frame`], validating uncompressed length first.
pub fn decode_frame<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() < 4 {
        return Err("truncated compressed frame".into());
    }
    let declared = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if declared > MAX_FRAME_BYTES {
        return Err(format!("declared uncompressed size {declared} exceeds limit {MAX_FRAME_BYTES}"));
    }
    let mut dec = ZlibDecoder::new(&bytes[4..]).take((MAX_FRAME_BYTES + 1) as u64);
    let mut raw = Vec::with_capacity(declared.min(64 * 1024));
    dec.read_to_end(&mut raw).map_err(|e| format!("zlib decode: {e}"))?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(format!("decompressed frame exceeds {MAX_FRAME_BYTES} byte limit"));
    }
    rmp_serde::from_slice(&raw).map_err(|e| format!("msgpack decode: {e}"))
}

// ---------------------------------------------------------------------------
// Quorum pause / resume voting
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseQuorumMode {
    /// Strict majority of active human players: `floor(N / 2) + 1`.
    #[default]
    Majority,
    /// Every active human player (`N`).
    Unanimous,
}

impl PauseQuorumMode {
    pub fn label(self) -> &'static str {
        match self {
            PauseQuorumMode::Majority => "Majority",
            PauseQuorumMode::Unanimous => "Unanimous",
        }
    }

    pub fn needed(self, active_humans: usize) -> usize {
        let n = active_humans.max(1);
        match self {
            PauseQuorumMode::Majority => (n / 2) + 1,
            PauseQuorumMode::Unanimous => n,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseTransition {
    NoChange,
    PausedByQuorum,
    CountdownStarted,
    CountdownCancelled,
    ResumedByQuorum,
}

/// Symmetric cooperative pause/resume voting state.
///
/// - While running: players toggle a **Pause vote** (`pause_votes`). Hitting
///   quorum pauses the clock immediately and clears votes.
/// - While paused: players toggle a **Resume vote** (`resume_votes`). Hitting
///   quorum starts a short [`RESUME_COUNTDOWN_SECS`] countdown; pulling a vote
///   cancels the countdown. When the countdown expires, the clock resumes and
///   votes clear.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PauseVoteState {
    pub paused: bool,
    pub quorum_mode: PauseQuorumMode,
    pub pause_votes: Vec<PlayerId>,
    pub resume_votes: Vec<PlayerId>,
    pub resume_countdown_secs: Option<f32>,
    pub disconnect_grace_secs: Option<f32>,
    pub reason: Option<String>,
}

impl Default for PauseVoteState {
    fn default() -> Self {
        Self::new(true, PauseQuorumMode::Majority)
    }
}

impl PauseVoteState {
    pub fn new(start_paused: bool, quorum_mode: PauseQuorumMode) -> Self {
        Self {
            paused: start_paused,
            quorum_mode,
            pause_votes: Vec::new(),
            resume_votes: Vec::new(),
            resume_countdown_secs: None,
            disconnect_grace_secs: None,
            reason: None,
        }
    }

    pub fn quorum_needed(&self, active_humans: usize) -> usize {
        self.quorum_mode.needed(active_humans)
    }

    /// Current vote count in the active direction (pause votes when running, resume votes when paused).
    pub fn current_votes(&self) -> &[PlayerId] {
        if self.paused {
            &self.resume_votes
        } else {
            &self.pause_votes
        }
    }

    /// Whether `player_id` currently votes to flip the clock state.
    pub fn has_voted(&self, player_id: PlayerId) -> bool {
        self.current_votes().contains(&player_id)
    }

    /// Toggle `player_id`'s pause vote (when running) or resume vote (when paused).
    pub fn toggle_vote(&mut self, player_id: PlayerId, active_humans: &[PlayerId]) -> PauseTransition {
        if !active_humans.contains(&player_id) {
            return PauseTransition::NoChange;
        }
        let want = !self.has_voted(player_id);
        self.set_vote(player_id, want, active_humans)
    }

    /// Explicitly set `player_id`'s vote in the active direction.
    pub fn set_vote(&mut self, player_id: PlayerId, vote: bool, active_humans: &[PlayerId]) -> PauseTransition {
        if !active_humans.contains(&player_id) {
            return PauseTransition::NoChange;
        }
        let needed = self.quorum_needed(active_humans.len());
        if !self.paused {
            Self::set_member(&mut self.pause_votes, player_id, vote);
            self.pause_votes.retain(|p| active_humans.contains(p));
            if self.pause_votes.len() >= needed {
                self.paused = true;
                self.pause_votes.clear();
                self.resume_votes.clear();
                self.resume_countdown_secs = None;
                self.reason = Some("Table paused by quorum".into());
                return PauseTransition::PausedByQuorum;
            }
            PauseTransition::NoChange
        } else {
            let had_countdown = self.resume_countdown_secs.is_some();
            Self::set_member(&mut self.resume_votes, player_id, vote);
            self.resume_votes.retain(|p| active_humans.contains(p));
            if self.resume_votes.len() >= needed {
                if !had_countdown {
                    self.resume_countdown_secs = Some(RESUME_COUNTDOWN_SECS);
                    self.disconnect_grace_secs = None;
                    return PauseTransition::CountdownStarted;
                }
                PauseTransition::NoChange
            } else if had_countdown {
                self.resume_countdown_secs = None;
                PauseTransition::CountdownCancelled
            } else {
                PauseTransition::NoChange
            }
        }
    }

    /// Trigger a grace pause when a human disconnects unexpectedly.
    pub fn trigger_disconnect_grace(&mut self, player_name: &str) {
        self.paused = true;
        self.pause_votes.clear();
        self.resume_votes.clear();
        self.resume_countdown_secs = None;
        self.disconnect_grace_secs = Some(DISCONNECT_GRACE_SECS);
        self.reason = Some(format!("{player_name} disconnected — grace pause"));
    }

    /// Prune votes belonging to players who left or shifted to AI Caretaker, and
    /// re-evaluate quorum against the updated active human roster.
    pub fn prune_inactive(&mut self, active_humans: &[PlayerId]) -> PauseTransition {
        self.pause_votes.retain(|p| active_humans.contains(p));
        self.resume_votes.retain(|p| active_humans.contains(p));
        if active_humans.is_empty() {
            return PauseTransition::NoChange;
        }
        let needed = self.quorum_needed(active_humans.len());
        if !self.paused && self.pause_votes.len() >= needed {
            self.paused = true;
            self.pause_votes.clear();
            self.resume_votes.clear();
            self.resume_countdown_secs = None;
            self.reason = Some("Table paused by quorum".into());
            return PauseTransition::PausedByQuorum;
        }
        if self.paused && self.resume_countdown_secs.is_none() && self.resume_votes.len() >= needed {
            self.resume_countdown_secs = Some(RESUME_COUNTDOWN_SECS);
            return PauseTransition::CountdownStarted;
        }
        PauseTransition::NoChange
    }

    /// Advance countdown / grace timers by `dt_secs`; returns `true` when the
    /// resume countdown finishes and the clock unpauses.
    pub fn advance_timers(&mut self, dt_secs: f32) -> bool {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return false;
        }
        if let Some(g) = self.disconnect_grace_secs.as_mut() {
            *g = (*g - dt_secs).max(0.0);
            if *g <= 0.0 {
                self.disconnect_grace_secs = None;
            }
        }
        if let Some(cd) = self.resume_countdown_secs.as_mut() {
            *cd -= dt_secs;
            if *cd <= 0.0 {
                self.paused = false;
                self.pause_votes.clear();
                self.resume_votes.clear();
                self.resume_countdown_secs = None;
                self.disconnect_grace_secs = None;
                self.reason = None;
                return true;
            }
        }
        false
    }

    fn set_member(list: &mut Vec<PlayerId>, id: PlayerId, present: bool) {
        if present {
            if !list.contains(&id) {
                list.push(id);
            }
        } else {
            list.retain(|&p| p != id);
        }
    }
}

// ---------------------------------------------------------------------------
// Lobby, Chat & Map Pings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedRule {
    /// Host selects the active speed (`0.5x`, `1x`, `2x`).
    HostLocked,
    /// Table runs at the slowest speed requested by any connected human.
    LowestRequested,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LobbyRules {
    pub theater: String,
    pub era: Era,
    pub fog_enabled: bool,
    pub max_speed: f32,
    pub speed_rule: SpeedRule,
    pub pause_quorum: PauseQuorumMode,
    pub ai_backfill: bool,
}

impl Default for LobbyRules {
    fn default() -> Self {
        Self {
            theater: "Europe & Med".into(),
            era: Era::Napoleonic,
            fog_enabled: true,
            max_speed: 2.0,
            speed_rule: SpeedRule::LowestRequested,
            pause_quorum: PauseQuorumMode::Majority,
            ai_backfill: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LobbyPlayer {
    pub player_id: PlayerId,
    pub name: String,
    pub claimed_polity: Option<usize>,
    pub ready: bool,
    pub connected: bool,
    pub ai_caretaker: bool,
    pub requested_speed: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPhase {
    Lobby,
    Placement,
    Playing,
    Concluded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LobbySnapshot {
    pub phase: SessionPhase,
    pub rules: LobbyRules,
    pub players: Vec<LobbyPlayer>,
    pub active_speed: f32,
}

/// Scope for table chat and map pings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChatChannel {
    /// Public room chat visible to every participant and spectator.
    Table,
    /// Private 1-on-1 or multi-party conspiracy thread (sorted participant `PlayerId`s).
    Private(Vec<PlayerId>),
}

impl ChatChannel {
    /// Canonicalize private thread membership (sorted, deduplicated) so
    /// `{A, B}` and `{B, A}` map to the same thread.
    pub fn private_with(mut members: Vec<PlayerId>) -> Self {
        members.sort();
        members.dedup();
        ChatChannel::Private(members)
    }

    pub fn includes(&self, player_id: PlayerId) -> bool {
        match self {
            ChatChannel::Table => true,
            ChatChannel::Private(members) => members.contains(&player_id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u64,
    pub sim_day: f32,
    pub from: PlayerId,
    pub from_name: String,
    pub from_polity: Option<usize>,
    pub channel: ChatChannel,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapPing {
    pub id: u64,
    pub sim_day: f32,
    pub from: PlayerId,
    pub from_name: String,
    pub from_polity: Option<usize>,
    pub channel: ChatChannel,
    pub lat: f32,
    pub lon: f32,
    pub label: String,
}

// ---------------------------------------------------------------------------
// Top-level Wire Envelopes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello {
        protocol_version: u32,
        player_name: String,
        /// Optional reconnect token returned by an earlier `ServerMsg::Welcome`.
        reconnect_token: Option<u64>,
    },
    ClaimPolity {
        polity: Option<usize>,
    },
    SetReady(bool),
    SubmitPlacementPin {
        lat: f32,
        lon: f32,
    },
    SetPlacementReady(bool),
    Command(PlayerCommand),
    VotePause(bool),
    TogglePauseVote,
    RequestSpeed(f32),
    RequestHistory,
    SendChat {
        channel: ChatChannel,
        text: String,
    },
    SendMapPing {
        channel: ChatChannel,
        lat: f32,
        lon: f32,
        label: String,
    },
    Leave,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome {
        protocol_version: u32,
        player_id: PlayerId,
        reconnect_token: u64,
        lobby: LobbySnapshot,
    },
    LobbyUpdate(LobbySnapshot),
    /// Placement progress visible to this client (own pin coords + ready status of others only).
    PlacementUpdate {
        own_pin: Option<PlacementPin>,
        ready_players: Vec<PlayerId>,
        total_players: usize,
    },
    FullSync {
        view: PolityView,
        /// Full fog-masked `FieldSnapshot` bytes (`NFRS0002` format).
        field_bytes: Vec<u8>,
        pause: PauseVoteState,
        active_speed: f32,
    },
    TickDelta {
        delta: StateDelta,
        pause: PauseVoteState,
        active_speed: f32,
    },
    FieldDelta(FieldSnapshotDelta),
    CommandResult {
        seq: u32,
        result: Result<CommandAck, String>,
    },
    PauseUpdate(PauseVoteState),
    HistoryResponse(CampaignHistory),
    Chat(ChatMessage),
    Ping(MapPing),
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_codec_roundtrip_and_size_guard() {
        let msg = ClientMsg::SendChat {
            channel: ChatChannel::private_with(vec![PlayerId(3), PlayerId(1), PlayerId(3)]),
            text: "Meet at Gibraltar on Day 40".into(),
        };
        let bytes = encode_frame(&msg).expect("encode");
        let back: ClientMsg = decode_frame(&bytes).expect("decode");
        assert_eq!(back, msg);
        if let ClientMsg::SendChat { channel: ChatChannel::Private(m), .. } = back {
            assert_eq!(m, vec![PlayerId(1), PlayerId(3)]);
        } else {
            panic!("expected private channel");
        }

        // Crafted header declaring > MAX_FRAME_BYTES must be rejected before allocation.
        let mut bomb = (MAX_FRAME_BYTES as u32 + 1024).to_le_bytes().to_vec();
        bomb.extend_from_slice(&[0u8; 16]);
        assert!(decode_frame::<ClientMsg>(&bomb).is_err());
    }

    #[test]
    fn quorum_pause_and_inverse_resume_state_machine() {
        let roster = vec![PlayerId(1), PlayerId(2), PlayerId(3)];
        let mut state = PauseVoteState::new(false, PauseQuorumMode::Majority);
        assert_eq!(state.quorum_needed(3), 2);
        assert!(!state.paused);

        // 1/3 pause vote keeps game running.
        assert_eq!(state.toggle_vote(PlayerId(1), &roster), PauseTransition::NoChange);
        assert!(!state.paused);
        assert_eq!(state.current_votes().len(), 1);

        // 2/3 hits majority quorum -> pauses immediately and clears votes.
        assert_eq!(state.toggle_vote(PlayerId(2), &roster), PauseTransition::PausedByQuorum);
        assert!(state.paused);
        assert!(state.current_votes().is_empty());

        // Inverse: 1/3 resume vote stays paused.
        assert_eq!(state.toggle_vote(PlayerId(1), &roster), PauseTransition::NoChange);
        assert!(state.paused);
        assert!(state.resume_countdown_secs.is_none());

        // 2/3 resume votes starts 3-second countdown.
        assert_eq!(state.toggle_vote(PlayerId(3), &roster), PauseTransition::CountdownStarted);
        assert!(state.resume_countdown_secs.is_some());

        // Pulling a vote cancels countdown cleanly.
        assert_eq!(state.toggle_vote(PlayerId(3), &roster), PauseTransition::CountdownCancelled);
        assert!(state.resume_countdown_secs.is_none());
        assert!(state.paused);

        // Re-voting restarts countdown and expiring resumes.
        assert_eq!(state.toggle_vote(PlayerId(2), &roster), PauseTransition::CountdownStarted);
        assert!(!state.advance_timers(1.5));
        assert!(state.paused);
        assert!(state.advance_timers(2.0));
        assert!(!state.paused);
        assert!(state.current_votes().is_empty());

        // Unanimous mode requires all active humans, and pruning AI-caretaker drops unlocks quorum.
        let mut unan = PauseVoteState::new(false, PauseQuorumMode::Unanimous);
        assert_eq!(unan.quorum_needed(3), 3);
        assert_eq!(unan.toggle_vote(PlayerId(1), &roster), PauseTransition::NoChange);
        assert_eq!(unan.toggle_vote(PlayerId(2), &roster), PauseTransition::NoChange);
        // Player 3 shifts to AI caretaker -> remaining 2 humans both voted -> pauses cleanly.
        let reduced = vec![PlayerId(1), PlayerId(2)];
        assert_eq!(unan.prune_inactive(&reduced), PauseTransition::PausedByQuorum);
        assert!(unan.paused);
    }
}
