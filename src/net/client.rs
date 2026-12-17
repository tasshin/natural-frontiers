//! Multiplayer client runtime (`ClientSession`).
//!
//! Connects to a [`super::host::HostSession`] over `iroh` QUIC P2P/relay,
//! `nf-relay`, or direct TCP, receives fog-filtered [`PolityView`] /
//! [`StateDelta`] / [`FieldSnapshotDelta`] updates, smoothly interpolates unit
//! motion, and relays local [`PlayerCommand`]s, quorum pause votes, chat, and
//! map pings.

use crate::campaign::{Campaign, PlacementPin, PlayerId};
use crate::command::{CommandAction, CommandAck, PlayerCommand};
use crate::continuum::ContinuumWorld;
use crate::gpu_sim::FieldSnapshot;
use crate::net::host::MAP_PING_TTL_SECS;
use crate::net::protocol::{
    ChatChannel, ChatMessage, ClientMsg, LobbySnapshot, MapPing, PauseVoteState, ServerMsg, SessionPhase,
    PROTOCOL_VERSION,
};
use crate::net::transport::{ClientEndpoint, ClientNetEvent};
use crate::net::view::{PolityView, UnitInterpolator};
use crate::summary::CampaignHistory;

/// Per-frame side effects reported by [`ClientSession::poll`] back to the desktop app.
#[derive(Default)]
pub struct ClientPollResult {
    pub needs_field_seed: bool,
    pub needs_field_nudge: bool,
    pub entered_playing: bool,
    pub state_updated: bool,
    pub command_results: Vec<(u32, Result<CommandAck, String>)>,
    pub toasts: Vec<(String, bool)>,
    pub new_chat_count: usize,
    pub history_received: Option<CampaignHistory>,
}

pub struct ClientSession {
    endpoint: ClientEndpoint,
    pub target_addr: String,
    pub player_name: String,
    pub my_player_id: Option<PlayerId>,
    pub reconnect_token: Option<u64>,
    pub lobby: Option<LobbySnapshot>,
    pub pause: PauseVoteState,
    pub active_speed: f32,
    pub own_placement_pin: Option<PlacementPin>,
    pub placement_ready_players: Vec<PlayerId>,
    pub placement_total: usize,
    pub view: Option<PolityView>,
    pub host_snapshot: FieldSnapshot,
    pub interpolator: UnitInterpolator,
    pub chat_log: Vec<ChatMessage>,
    pub active_pings: Vec<(MapPing, f32)>,
    pub disconnected: Option<String>,
    next_cmd_seq: u32,
    last_tick_age: f32,
}

impl ClientSession {
    pub fn connect(target_addr: &str, player_name: String, reconnect_token: Option<u64>) -> Result<Self, String> {
        let endpoint = ClientEndpoint::connect_target(target_addr)?;
        Self::from_endpoint(endpoint, target_addr.to_string(), player_name, reconnect_token)
    }

    pub fn from_endpoint(
        endpoint: ClientEndpoint,
        target_addr: String,
        player_name: String,
        reconnect_token: Option<u64>,
    ) -> Result<Self, String> {
        endpoint.send(&ClientMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            player_name: player_name.clone(),
            reconnect_token,
        })?;
        Ok(Self {
            endpoint,
            target_addr,
            player_name,
            my_player_id: None,
            reconnect_token,
            lobby: None,
            pause: PauseVoteState::default(),
            active_speed: 1.0,
            own_placement_pin: None,
            placement_ready_players: Vec::new(),
            placement_total: 0,
            view: None,
            host_snapshot: FieldSnapshot::new(),
            interpolator: UnitInterpolator::new(),
            chat_log: Vec::new(),
            active_pings: Vec::new(),
            disconnected: None,
            next_cmd_seq: 1,
            last_tick_age: 0.12,
        })
    }

    pub fn my_polity(&self) -> Option<usize> {
        if let Some(v) = &self.view {
            return v.viewer_polity;
        }
        let me = self.my_player_id?;
        self.lobby
            .as_ref()?
            .players
            .iter()
            .find(|p| p.player_id == me)
            .and_then(|p| p.claimed_polity)
    }

    pub fn phase(&self) -> SessionPhase {
        self.lobby.as_ref().map_or(SessionPhase::Lobby, |l| l.phase)
    }

    pub fn active_human_count(&self) -> usize {
        self.lobby
            .as_ref()
            .map_or(1, |l| l.players.iter().filter(|p| p.connected && !p.ai_caretaker).count().max(1))
    }

    pub fn claim_polity(&self, polity: Option<usize>) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::ClaimPolity { polity })
    }

    pub fn set_ready(&self, ready: bool) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::SetReady(ready))
    }

    pub fn submit_placement_pin(&self, lat: f32, lon: f32) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::SubmitPlacementPin { lat, lon })
    }

    pub fn set_placement_ready(&self, ready: bool) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::SetPlacementReady(ready))
    }

    pub fn send_command(&mut self, action: CommandAction) -> Result<u32, String> {
        let actor = self.my_polity().unwrap_or(0);
        let seq = self.next_cmd_seq;
        self.next_cmd_seq = self.next_cmd_seq.wrapping_add(1).max(1);
        self.endpoint.send(&ClientMsg::Command(PlayerCommand::new(actor, seq, action)))?;
        Ok(seq)
    }

    pub fn toggle_pause_vote(&self) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::TogglePauseVote)
    }

    pub fn request_speed(&self, speed: f32) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::RequestSpeed(speed))
    }

    pub fn request_history(&self) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::RequestHistory)
    }

    pub fn send_chat(&self, channel: ChatChannel, text: String) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::SendChat { channel, text })
    }

    pub fn send_map_ping(&self, channel: ChatChannel, lat: f32, lon: f32, label: String) -> Result<(), String> {
        self.endpoint.send(&ClientMsg::SendMapPing { channel, lat, lon, label })
    }

    pub fn leave(&self) {
        let _ = self.endpoint.send(&ClientMsg::Leave);
        self.endpoint.disconnect();
    }

    /// Drain incoming host messages, update `campaign`, and advance unit interpolation.
    pub fn poll(&mut self, campaign: &mut Campaign, world: &ContinuumWorld, real_dt: f32) -> ClientPollResult {
        let mut out = ClientPollResult::default();
        self.last_tick_age = (self.last_tick_age + real_dt.max(0.0)).min(0.5);

        for (_, age) in &mut self.active_pings {
            *age += real_dt.max(0.0);
        }
        self.active_pings.retain(|(_, age)| *age < MAP_PING_TTL_SECS);

        while let Some(ev) = self.endpoint.try_recv() {
            match ev {
                ClientNetEvent::Disconnected(reason) => {
                    self.disconnected = Some(reason.clone());
                    out.toasts.push((format!("Connection lost: {reason}"), false));
                }
                ClientNetEvent::Message(msg) => match msg {
                    ServerMsg::Welcome {
                        player_id,
                        reconnect_token,
                        lobby,
                        ..
                    } => {
                        self.my_player_id = Some(player_id);
                        self.reconnect_token = Some(reconnect_token);
                        self.active_speed = lobby.active_speed;
                        self.lobby = Some(lobby);
                        out.toasts.push(("Joined multiplayer table".into(), true));
                    }
                    ServerMsg::LobbyUpdate(lobby) => {
                        self.active_speed = lobby.active_speed;
                        self.lobby = Some(lobby);
                    }
                    ServerMsg::PlacementUpdate {
                        own_pin,
                        ready_players,
                        total_players,
                    } => {
                        self.own_placement_pin = own_pin;
                        self.placement_ready_players = ready_players;
                        self.placement_total = total_players;
                    }
                    ServerMsg::FullSync {
                        view,
                        field_bytes,
                        pause,
                        active_speed,
                    } => {
                        if let Ok(snap) = FieldSnapshot::from_bytes(&field_bytes) {
                            self.host_snapshot = snap;
                            out.needs_field_seed = true;
                        }
                        self.pause = pause;
                        self.active_speed = active_speed;
                        let was_playing = self.view.is_some();
                        view.apply_to_campaign(campaign, world);
                        self.interpolator.clear();
                        self.interpolator.push_targets(campaign, 0.15);
                        self.view = Some(view);
                        if !was_playing {
                            out.entered_playing = true;
                        }
                        out.state_updated = true;
                        self.last_tick_age = 0.0;
                    }
                    ServerMsg::TickDelta {
                        delta,
                        pause,
                        active_speed,
                    } => {
                        self.pause = pause;
                        self.active_speed = active_speed;
                        if let Some(view) = self.view.as_mut() {
                            delta.apply(view);
                            view.apply_to_campaign(campaign, world);
                            let interval = self.last_tick_age.clamp(0.05, 0.35);
                            self.interpolator.push_targets(campaign, interval);
                            out.state_updated = true;
                            self.last_tick_age = 0.0;
                        }
                    }
                    ServerMsg::FieldDelta(fdelta) => {
                        fdelta.apply(&mut self.host_snapshot);
                        out.needs_field_nudge = true;
                    }
                    ServerMsg::CommandResult { seq, result } => {
                        match &result {
                            Ok(ack) => out.toasts.push((ack.message.clone(), true)),
                            Err(e) => out.toasts.push((e.clone(), false)),
                        }
                        out.command_results.push((seq, result));
                    }
                    ServerMsg::PauseUpdate(pause) => {
                        self.pause = pause;
                    }
                    ServerMsg::HistoryResponse(hist) => {
                        campaign.history = hist.clone();
                        out.history_received = Some(hist);
                    }
                    ServerMsg::Chat(chat) => {
                        self.chat_log.push(chat);
                        if self.chat_log.len() > 250 {
                            let drop = self.chat_log.len() - 250;
                            self.chat_log.drain(0..drop);
                        }
                        out.new_chat_count += 1;
                    }
                    ServerMsg::Ping(ping) => {
                        self.active_pings.push((ping, 0.0));
                    }
                    ServerMsg::Error(e) => {
                        out.toasts.push((e, false));
                    }
                },
            }
        }

        if self.view.is_some() {
            self.interpolator.advance_and_apply(campaign, real_dt);
        }
        out
    }
}
