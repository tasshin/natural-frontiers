//! Natural Frontiers: pausable real-time continuum campaign.
//!
//! Each frame: advance the campaign by `sim_days`, relax the GPU influence
//! fluid with a few PDE substeps, read the fields back at ~4 Hz for supply /
//! lanes / economy, and paint the globe plus 2D unit markers with egui.

mod summary_ui;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use eframe::glow;
use glam::Vec3;
use natural_frontiers::alerts::{Alert, AlertLevel, AlertSite, AlertTracker, Threat, ThreatKind};
use natural_frontiers::campaign::{
    destination, fmt_men, scenarios,
    stakes::{SUPREMACY_DAYS, SUPREMACY_RATIO, TREATY_MAX_CITIES},
    warmup_substeps, Campaign, City, ContactKind, DipState, IntelContact, NationPreview, OverlandTrunk, PeaceTerms,
    ProposalKind, PursuitTarget, ScenarioInfo, SupplyStatus, SupremacyClaim, TradeTrunk, UnitPosture, ARMY_GOLD_PER_K,
    ARMY_MUSTER_START_GOLD, CAPTURE_DAYS, CAPTURE_KM, CITY_BUILD_DAYS, FLEET_CREW_K, INTEL_FADE_DAYS,
    LEVY_RADIUS_KM, MAX_CORPS_MEN_K, MERGE_RADIUS_KM, MIN_ARMY_LEVY_K, SAILOR_RADIUS_KM, SCOUT_COST, SCOUT_MEN_K, SCOUT_UPKEEP,
    SCOUT_VISION_KM, TARGET_ARMY_LEVY_K, THEATERS, TRUNK_MIN_WEALTH, WARMUP_DT, WARMUP_SUBSTEPS,
};
use natural_frontiers::command::{AckPayload, CommandAction, CommandAck, FixedStepClock, PlayerCommand};
use natural_frontiers::continuum::{
    canal_label, great_circle_km, latlon_to_unit, ContinuumWorld, Era, VisualAtlas, MAX_POLITIES, WATER_COASTAL, WATER_LAKE, WATER_LAND,
    WATER_OPEN_OCEAN, WATER_PANAMA, WATER_SEA_ICE, WATER_SUEZ,
};
use natural_frontiers::continuum_globe::{
    Camera, CameraProjector, ContinuumGlobeRenderer, GlobePaintOptions, RibbonPath, RELIEF_LIFT,
};
use natural_frontiers::gpu_sim::{FieldCell, FieldSnapshot, GpuFieldSim, SIM_H, SIM_W};
use natural_frontiers::music::{self, MoodSignals, MusicPlayer};
use natural_frontiers::net::client::ClientSession;
use natural_frontiers::net::host::{HostSession, HOST_PLAYER_ID, MAP_PING_TTL_SECS};
use natural_frontiers::net::protocol::{
    ChatChannel, ChatMessage, LobbyRules, MapPing, PauseQuorumMode, PauseTransition, SessionPhase, SpeedRule,
};
use natural_frontiers::net::transport::{
    is_iroh_target, short_join_info, HostEndpoint, DEFAULT_DIRECT_PORT, DEFAULT_RELAY_PORT,
};
use natural_frontiers::settings::{
    Settings, MAP_FONT_MAX, MAP_FONT_MIN, MAP_FONT_PRESETS, UI_FONT_MAX, UI_FONT_MIN, UI_FONT_PRESETS, UI_SCALE_MAX, UI_SCALE_MIN,
};
use natural_frontiers::tech::{CityBuilding, ResearchFunding, RoadTier, SiteRef, TechBranch, TechId};
use natural_frontiers::telemetry::{self, SaveState, SavedCamera, SessionRecorder};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Simulated days per real second at 1x.
const DAYS_PER_SECOND: f32 = 1.5;
const SPEEDS: [f32; 4] = [1.0, 2.0, 4.0, 8.0];
const SPEEDS_OBSERVER: [f32; 5] = [1.0, 2.0, 4.0, 8.0, 16.0];
/// GPU PDE substeps allowed per frame (keeps the frame budget at 60 FPS).
const MAX_SUBSTEPS_PER_FRAME: u32 = 6;
/// Snapshot readback period (real seconds).
const READBACK_PERIOD: f32 = 0.25;
/// GPU source refresh period while units move (real seconds).
const SOURCE_PERIOD: f32 = 0.1;
/// Warmup sweeps per frame while the map unfurls after a (re)start.
const BLOOM_SUBSTEPS_PER_FRAME: u32 = 10;
/// Screen-space pick radius for markers (px).
struct OrderSite {
    name: String,
    screen: Pos2,
    land: (f32, f32),
    water: Option<(f32, f32)>,
}

const PICK_PX: f32 = 18.0;
const SITE_SNAP_PX: f32 = 24.0;
/// Write `runs/<session>/state.json` at least this often (simulated days).
const LIVE_STATE_PERIOD_DAYS: f64 = 5.0;
/// Settle sweeps after restoring the fluid from a saved `.field` sidecar.
const LOAD_SETTLE_SUBSTEPS: u32 = 20;
/// Give up waiting for a bug-report screenshot after this long (real seconds).
const REPORT_SHOT_TIMEOUT: f32 = 3.0;
/// Debug inspector GPU pixel probe period (real seconds).
const PROBE_PERIOD: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Command,
    FoundCity,
    RaiseArmy,
    BuildFleet,
    RaiseScout,
    BuildRoad,
}

impl Tool {
    fn mode_title(self) -> &'static str {
        match self {
            Tool::Command => "COMMAND",
            Tool::FoundCity => "FOUND CITY MODE",
            Tool::RaiseArmy => "RAISE ARMY MODE",
            Tool::BuildFleet => "LAUNCH FLEET MODE",
            Tool::RaiseScout => "RAISE SCOUT MODE",
            Tool::BuildRoad => "LAY CORRIDOR MODE",
        }
    }

    fn accent(self) -> Color32 {
        match self {
            Tool::Command => BRASS,
            Tool::FoundCity => Color32::from_rgb(76, 214, 132),
            Tool::RaiseArmy => Color32::from_rgb(245, 118, 72),
            Tool::BuildFleet => Color32::from_rgb(76, 198, 240),
            Tool::RaiseScout => Color32::from_rgb(138, 224, 214),
            Tool::BuildRoad => Color32::from_rgb(232, 186, 94),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Tool::Command => "Click selects; Shift-click or Shift-drag multi-selects; double-click grabs nearby units. Right-click orders or pursues; Shift-right-click forces overland. [S] split  [M] combine  [H] halt  [P] posture  [B] cities  [G] relations  [T] tech.",
            Tool::FoundCity => "Arability heatmap active — click fertile land inside your influence (>= 16%). Cities near navigable coast automatically count as Ports.",
            Tool::RaiseArmy => "Click any highlighted City (120 km) to start raising a corps continuously (2g per 1k men, pausable & cancelable). Map badges show raiseable size.",
            Tool::BuildFleet => "Click any highlighted coastal Port City (120 km). Needs 4k coastal sailors and an idle, unblockaded shipyard.",
            Tool::RaiseScout => "Click any highlighted City (120 km). 1k fast riders, wide sight (+35% on high ground); no influence, fragile if caught.",
            Tool::BuildRoad => "Click your City as origin, then a domestic, allied, or peaceful City to lay a Stone Highway or Railway (boosts overland trade, march speed & influence).",
        }
    }
}

/// Inspector / hotkey unit commands (applied after the UI borrow ends).
#[derive(Clone, Debug, PartialEq, Eq)]
enum UnitAction {
    DisbandArmy(u32),
    DisbandFleet(u32),
    DisbandScout(u32),
    /// `(into, other)`
    Merge(u32, u32),
    /// Split one or more friendly land armies in half, selecting the new detachments.
    SplitArmies(Vec<u32>),
    /// Combine two or more friendly land armies (packing nearby and rallying distant).
    CombineArmies(Vec<u32>),
    /// Halt one or more friendly units in place.
    HaltUnits(Vec<PursuitTarget>),
    /// Set standing tactical posture (`Engage` / `Hold`) for one or more armies/fleets.
    SetPosture(Vec<PursuitTarget>, UnitPosture),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    None,
    Army(u32),
    Fleet(u32),
    City(u32),
    Scout(u32),
    /// A last-seen ghost contact (by entity id).
    Contact(u32),
    /// Two or more player units selected together.
    Group(Vec<PursuitTarget>),
}

impl Selection {
    /// Single unit behind a single-unit selection, as a pursuit handle.
    fn unit(&self) -> Option<PursuitTarget> {
        match *self {
            Selection::Army(id) => Some(PursuitTarget::Army(id)),
            Selection::Fleet(id) => Some(PursuitTarget::Fleet(id)),
            Selection::Scout(id) => Some(PursuitTarget::Scout(id)),
            _ => None,
        }
    }

    /// All units in the selection (0 for sites/contacts/none, 1 for single unit, N for Group).
    fn units(&self) -> Vec<PursuitTarget> {
        match self {
            Selection::Army(id) => vec![PursuitTarget::Army(*id)],
            Selection::Fleet(id) => vec![PursuitTarget::Fleet(*id)],
            Selection::Scout(id) => vec![PursuitTarget::Scout(*id)],
            Selection::Group(v) => v.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether `target` is currently selected (either solo or inside a Group).
    fn is_unit_selected(&self, target: PursuitTarget) -> bool {
        match self {
            Selection::Army(id) => target == PursuitTarget::Army(*id),
            Selection::Fleet(id) => target == PursuitTarget::Fleet(*id),
            Selection::Scout(id) => target == PursuitTarget::Scout(*id),
            Selection::Group(v) => v.contains(&target),
            _ => false,
        }
    }

    /// Whether a single-entity `Selection` marker is currently selected.
    fn contains_single(&self, s: &Selection) -> bool {
        if let Some(u) = s.unit() {
            self.is_unit_selected(u)
        } else {
            self == s
        }
    }

    fn of_unit(t: PursuitTarget) -> Selection {
        match t {
            PursuitTarget::Army(id) => Selection::Army(id),
            PursuitTarget::Fleet(id) => Selection::Fleet(id),
            PursuitTarget::Scout(id) => Selection::Scout(id),
        }
    }

    /// Build a normalized selection from a list of player units (deduplicated).
    fn from_units(units: impl IntoIterator<Item = PursuitTarget>) -> Selection {
        let mut out: Vec<PursuitTarget> = Vec::new();
        for u in units {
            if !out.contains(&u) {
                out.push(u);
            }
        }
        match out.len() {
            0 => Selection::None,
            1 => Selection::of_unit(out[0]),
            _ => Selection::Group(out),
        }
    }

    /// Toggle a player unit in/out of the current selection (Shift-click).
    /// Non-unit or rival selections are replaced by the toggled unit.
    fn toggle_player_unit(&mut self, unit: PursuitTarget, current_owned: impl Fn(PursuitTarget) -> bool) {
        let mut cur: Vec<PursuitTarget> = self.units().into_iter().filter(|&u| current_owned(u)).collect();
        if let Some(pos) = cur.iter().position(|&u| u == unit) {
            cur.remove(pos);
        } else {
            cur.push(unit);
        }
        *self = Selection::from_units(cur);
    }

    /// Remove a single unit from a Group (or clear if solo).
    fn remove_unit(&mut self, unit: PursuitTarget) {
        let cur: Vec<PursuitTarget> = self.units().into_iter().filter(|&u| u != unit).collect();
        *self = Selection::from_units(cur);
    }

    /// Inverse of the `Debug` form stored in saves (`"Army(3)"`, `"None"`).
    fn parse(s: &str) -> Selection {
        let Some((kind, rest)) = s.split_once('(') else { return Selection::None };
        let Ok(id) = rest.trim_end_matches(')').trim().parse::<u32>() else { return Selection::None };
        match kind.trim() {
            "Army" => Selection::Army(id),
            "Fleet" => Selection::Fleet(id),
            "City" | "Port" => Selection::City(id),
            "Scout" => Selection::Scout(id),
            "Contact" => Selection::Contact(id),
            _ => Selection::None,
        }
    }
}

/// A bug report whose data files are written and whose screenshot is pending.
struct PendingReport {
    dir: PathBuf,
    display: String,
    requested_at: Instant,
    sim_day: f32,
}

/// Exact GPU field values at one raster pixel (debug inspector).
struct DebugProbe {
    px: (usize, usize),
    land: FieldCell,
    sea: FieldCell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum UnitKind {
    Army,
    Fleet,
    Scout,
}

#[derive(Clone, Copy, Debug)]
struct UnitBadge {
    unit: PursuitTarget,
    owner: usize,
    kind: UnitKind,
    id: u32,
    anchor: Pos2,
    pos: Pos2,
    fanned: bool,
    moving: bool,
    vel_km_per_day: f32,
    vel_bearing: f32,
}

impl UnitBadge {
    fn selection(&self) -> Selection {
        Selection::of_unit(self.unit)
    }
}

#[derive(Clone, Copy, Debug)]
enum SiteAttackStatus {
    Calm,
    Contested {
        attackers: usize,
        defenders: usize,
        lead_attacker: usize,
    },
    UnderSiege {
        attacker: usize,
        attackers: usize,
        progress: f32,
        rate: f32,
    },
}

struct Gpu {
    sim: GpuFieldSim,
    globe: ContinuumGlobeRenderer,
}

struct Overlays {
    sea: bool,
    lanes: bool,
    roads: bool,
    rivers: bool,
    coasts: bool,
    borders: bool,
    ref_cities: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LedgerTab {
    Diplomacy,
    Relations,
    Cities,
    Powers,
    Trade,
    Chronicle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CityFilter {
    All,
    Coastal,
    Inland,
    Idle,
    Unfortified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CitySort {
    Size,
    Name,
    Basin,
    Coastal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelGraphScope {
    Auto,
    All,
    Top16,
    FocusWeb,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuSection {
    Theater,
    Era,
    Load,
    Conclude,
    TakeCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Start,
    Lobby,
    Playing,
}

enum NetSession {
    Offline,
    Host(HostSession),
    Client(ClientSession),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MpTransportMode {
    Iroh,
    Relay,
    Direct,
}

struct MpUiState {
    panel_open: bool,
    player_name: String,
    transport: MpTransportMode,
    relay_addr: String,
    preferred_code: String,
    direct_port: String,
    join_target: String,
    pause_quorum: PauseQuorumMode,
    speed_rule: SpeedRule,
    since_net_tick: f32,
    roster_open: bool,
    chat_open: bool,
    chat_unread: usize,
    chat_draft: String,
    chat_channel: ChatChannel,
    ping_mode: bool,
    ping_label: String,
    host_save_open: bool,
    host_cached_saves: Vec<PathBuf>,
    pending_host_save: Option<(SaveState, Option<FieldSnapshot>)>,
    history_requested: bool,
}

impl Default for MpUiState {
    fn default() -> Self {
        let default_name = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "Commander".into());
        let relay_addr = std::env::var("NF_RELAY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("127.0.0.1:{DEFAULT_RELAY_PORT}"));
        Self {
            panel_open: false,
            player_name: default_name,
            transport: MpTransportMode::Iroh,
            relay_addr,
            preferred_code: String::new(),
            direct_port: DEFAULT_DIRECT_PORT.to_string(),
            join_target: String::new(),
            pause_quorum: PauseQuorumMode::Majority,
            speed_rule: SpeedRule::LowestRequested,
            since_net_tick: 0.0,
            roster_open: false,
            chat_open: false,
            chat_unread: 0,
            chat_draft: String::new(),
            chat_channel: ChatChannel::Table,
            ping_mode: false,
            ping_label: String::new(),
            host_save_open: false,
            host_cached_saves: Vec::new(),
            pending_host_save: None,
            history_requested: false,
        }
    }
}

struct StartMenuState {
    scenarios: Vec<ScenarioInfo>,
    scenario_idx: usize,
    nation_idx: usize,
    observer: bool,
    era: Era,
    load_open: bool,
    cached_saves: Vec<PathBuf>,
}

impl StartMenuState {
    fn new(era: Era) -> Self {
        Self {
            scenarios: scenarios(),
            scenario_idx: 0,
            nation_idx: 0,
            observer: false,
            era,
            load_open: false,
            cached_saves: Vec::new(),
        }
    }

    fn current_scenario(&self) -> &ScenarioInfo {
        &self.scenarios[self.scenario_idx.min(self.scenarios.len().saturating_sub(1))]
    }

    fn current_nation(&self) -> Option<&NationPreview> {
        let s = self.current_scenario();
        if s.nations.is_empty() {
            None
        } else {
            s.nations.get(self.nation_idx).or_else(|| s.nations.first())
        }
    }
}

struct HudState {
    outliner_open: bool,
    outliner_armies: bool,
    outliner_fleets: bool,
    outliner_scouts: bool,
    outliner_sites: bool,
    ledger_open: bool,
    ledger_tab: LedgerTab,
    tech_open: bool,
    road_from: Option<SiteRef>,
    ticker_open: bool,
    camera_target: Option<(f32, f32)>,
    camera_dist_target: Option<f32>,
    menu_section: Option<MenuSection>,
    settings_open: bool,
    cached_saves: Vec<PathBuf>,
    summary: summary_ui::SummaryUiState,
    /// Newest campaign alert `seq` already ingested by the HUD.
    alert_cursor: u64,
    /// Live alert toasts `(alert, age_secs)`, newest last (age freezes while paused).
    alert_toasts: Vec<(Alert, f32)>,
    /// Live threats to the player's sites (refreshed each frame).
    threats: Vec<Threat>,
    threats_collapsed: bool,
    /// Selected realm to inspect in the read-only Tech window while in Observer Mode.
    observer_tech_pid: Option<usize>,
    /// Peace terms being drafted: `(target realm, terms)`.
    treaty_draft: Option<(usize, PeaceTerms)>,
    /// Cycling index for Observer Mode's "Jump to Action" camera button.
    action_cycle: usize,
    /// Whether the Active Fronts section in the Observer Outliner is expanded.
    observer_fronts_open: bool,
    /// Mass City Upgrades screen filter & sort state.
    city_filter: CityFilter,
    city_sort: CitySort,
    /// Diplomatic Relationship Graph view state.
    rel_focus: Option<usize>,
    rel_web_layout: bool,
    rel_scope: RelGraphScope,
    rel_show_wars: bool,
    rel_show_allies: bool,
    rel_show_truces: bool,
    rel_show_tensions: bool,
    rel_show_cordial: bool,
}

impl Default for HudState {
    fn default() -> Self {
        Self {
            outliner_open: true,
            outliner_armies: true,
            outliner_fleets: true,
            outliner_scouts: true,
            outliner_sites: false,
            ledger_open: false,
            ledger_tab: LedgerTab::Powers,
            tech_open: false,
            road_from: None,
            ticker_open: true,
            camera_target: None,
            camera_dist_target: None,
            menu_section: None,
            settings_open: false,
            cached_saves: Vec::new(),
            summary: summary_ui::SummaryUiState::default(),
            alert_cursor: 0,
            alert_toasts: Vec::new(),
            threats: Vec::new(),
            threats_collapsed: false,
            observer_tech_pid: None,
            treaty_draft: None,
            action_cycle: 0,
            observer_fronts_open: true,
            city_filter: CityFilter::All,
            city_sort: CitySort::Size,
            rel_focus: None,
            rel_web_layout: false,
            rel_scope: RelGraphScope::Auto,
            rel_show_wars: true,
            rel_show_allies: true,
            rel_show_truces: true,
            rel_show_tensions: true,
            rel_show_cordial: false,
        }
    }
}

struct App {
    world: ContinuumWorld,
    gpu: Arc<Mutex<Gpu>>,
    screen: Screen,
    start_menu: StartMenuState,
    campaign: Campaign,
    snapshot: FieldSnapshot,
    /// Client-side alert & threat tracker derived for the local player's polity.
    alert_tracker: AlertTracker,
    /// Client-monotonic sequence counter for [`PlayerCommand`].
    cmd_seq: u32,
    /// Fixed-timestep accumulator decoupling `Campaign::tick` from render FPS.
    sim_clock: FixedStepClock,
    /// Active multiplayer session (`Offline`, authoritative `Host`, or remote `Client`).
    net: NetSession,
    /// Multiplayer lobby / connection UI state.
    mp: MpUiState,
    camera: Camera,
    era: Era,
    theater: String,
    player_idx: usize,
    paused: bool,
    speed: f32,
    tool: Tool,
    selection: Selection,
    /// Active Shift/Cmd+drag marquee selection rectangle `(start, current)` in screen px.
    box_select: Option<(Pos2, Pos2)>,
    /// Last primary click `(time, unit, screen_pos)` for double-click nearby selection.
    last_click: Option<(Instant, PursuitTarget, Pos2)>,
    overlays: Overlays,
    hud: HudState,
    hover: Option<(f32, f32)>,
    toast: Option<(String, bool, Instant)>,
    start: Instant,
    last_frame: Instant,
    since_readback: f32,
    since_sources: f32,
    since_ribbons: f32,
    needs_warmup: bool,
    /// Remaining warmup sweeps (the campaign clock holds until the map has bloomed).
    bloom_left: u32,
    sources_dirty: bool,
    ribbons_dirty: bool,
    roads_ribbon_dirty: bool,
    lanes_ribbon_dirty: bool,
    paths_dirty: bool,
    vision_dirty: bool,
    /// PDE substeps last frame (HUD diagnostics).
    last_substeps: u32,
    /// `NF_SCREENSHOT=out.ppm` (or `.png`): capture the window after
    /// `NF_SCREENSHOT_AFTER` seconds (default 8) and exit. `NF_SPEED` /
    /// `NF_SELECT_ARMY` preset the HUD; `NF_DEMO_SCOUT=lat,lon` (degrees)
    /// places and selects a player scout there.
    autoshot: Option<(PathBuf, f32, bool)>,
    /// Smoothed frame time (s) for the status line.
    frame_time: f32,
    /// Live session telemetry (`runs/<session>/`); `None` with `NF_NO_TELEMETRY=1`.
    recorder: Option<SessionRecorder>,
    telemetry_enabled: bool,
    /// Sim day of the last `state.json` write.
    last_state_day: f64,
    prev_paused: bool,
    prev_speed: f32,
    pending_report: Option<PendingReport>,
    /// Fluid snapshot from a loaded save, seeded into the GPU on the next frame.
    pending_seed: Option<FieldSnapshot>,
    /// F9 pixel & GPU diagnostics panel.
    debug: bool,
    probe: Option<DebugProbe>,
    since_probe: f32,
    /// Smoothed CPU time spent in `gpu_frame` (ms).
    gpu_ms: f32,
    /// `NF_AUTO_REPORT=<secs>`: trigger one F12 report automatically (smoke tests).
    auto_report: Option<(f32, bool)>,
    /// Adaptive orchestral score; `None` without assets / audio device or with `NF_MUSIC=0`.
    music: Option<MusicPlayer>,
    /// Persistent user settings (`saves/settings.json`).
    settings: Settings,
    /// Last applied typography / UI scale so theme updates fire only when changed.
    applied_ui_font_scale: f32,
    applied_ui_scale: f32,
}

/// Most alert toasts shown at once in the war room.
const MAX_ALERT_TOASTS: usize = 4;
/// Most threat-board rows listed before "+N more".
const MAX_THREAT_ROWS: usize = 6;

/// How long an alert toast stays up (real seconds).
fn alert_toast_secs(level: AlertLevel) -> f32 {
    match level {
        AlertLevel::Critical => 24.0,
        AlertLevel::Warning => 14.0,
        AlertLevel::Info => 8.0,
    }
}

fn c32(c: [f32; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (c[0].clamp(0.0, 1.0) * 255.0) as u8,
        (c[1].clamp(0.0, 1.0) * 255.0) as u8,
        (c[2].clamp(0.0, 1.0) * 255.0) as u8,
        (a.clamp(0.0, 1.0) * 255.0) as u8,
    )
}

/// Shipping-lane cargo (gold/day) mapped to a 0..1 ribbon volume (sqrt so
/// mid-sized trunks still read clearly next to the imperial arteries).
fn lane_volume(cargo_value: f32) -> f32 {
    (cargo_value.max(0.0) / 1.6).sqrt().min(1.0)
}

/// `Brest > Greenland > Newfoundland` for a trade trunk (ASCII separator: the
/// HUD font has no arrow glyph).
fn trunk_chain(c: &Campaign, t: &TradeTrunk) -> String {
    let name = |id: u32| c.cities.iter().find(|p| p.id == id).map_or("?", |p| p.name.as_str());
    std::iter::once(t.from_port_id)
        .chain(t.via_port_ids.iter().copied())
        .chain(std::iter::once(t.to_port_id))
        .map(name)
        .collect::<Vec<_>>()
        .join(" > ")
}

fn overland_trunk_chain(c: &Campaign, t: &OverlandTrunk) -> String {
    let name = |s: SiteRef| c.site_info(s).map_or_else(|| "?".to_string(), |x| x.3);
    std::iter::once(t.from)
        .chain(t.via.iter().copied())
        .chain(std::iter::once(t.to))
        .map(name)
        .collect::<Vec<_>>()
        .join(" > ")
}

/// Overland road/rail cargo (gold/day) mapped to a 0..1 ribbon volume.
fn road_volume(cargo_value: f32) -> f32 {
    (cargo_value.max(0.0) / 0.9).sqrt().min(1.0)
}

fn lighten(c: [f32; 3], t: f32) -> [f32; 3] {
    [c[0] + (1.0 - c[0]) * t, c[1] + (1.0 - c[1]) * t, c[2] + (1.0 - c[2]) * t]
}

fn fmt_latlon(lat: f32, lon: f32, decimals: usize) -> String {
    format!(
        "{:.*}°{} {:.*}°{}",
        decimals,
        lat.to_degrees().abs(),
        if lat >= 0.0 { "N" } else { "S" },
        decimals,
        lon.to_degrees().abs(),
        if lon >= 0.0 { "E" } else { "W" }
    )
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(
        ((r as u16 * a as u16 + 127) / 255) as u8,
        ((g as u16 * a as u16 + 127) / 255) as u8,
        ((b as u16 * a as u16 + 127) / 255) as u8,
        a,
    )
}

const PANEL_BG: Color32 = Color32::from_rgb(12, 16, 24);
const BAR_BG: Color32 = rgba(11, 15, 22, 244);
const CARD_BG: Color32 = rgba(13, 18, 27, 232);
const CARD_BG_SOFT: Color32 = rgba(13, 18, 27, 206);
const PILL_BG: Color32 = rgba(22, 29, 43, 225);
const BRASS: Color32 = Color32::from_rgb(212, 178, 108);
const BRASS_DIM: Color32 = rgba(186, 156, 98, 120);
const EDGE_DIM: Color32 = rgba(84, 100, 128, 115);
const TEXT_DIM: Color32 = Color32::from_rgb(146, 160, 182);
const TEXT_BODY: Color32 = Color32::from_rgb(220, 226, 236);
const TEXT_HEAD: Color32 = Color32::from_rgb(242, 232, 206);
const GOOD: Color32 = Color32::from_rgb(112, 220, 148);
const WARN: Color32 = Color32::from_rgb(248, 194, 84);
const BAD: Color32 = Color32::from_rgb(245, 112, 98);
const POSTURE_HOLD: Color32 = Color32::from_rgb(122, 204, 250);
const POSTURE_ENGAGE: Color32 = Color32::from_rgb(255, 132, 74);

fn posture_color(p: UnitPosture) -> Color32 {
    match p {
        UnitPosture::Hold => POSTURE_HOLD,
        UnitPosture::Engage => POSTURE_ENGAGE,
    }
}

/// Draw the standing-posture vector icon (`Hold`: blue heater shield, `Engage`: orange crossed swords).
/// When `medallion` is true, wraps the glyph in a dark circular pip rimmed by posture color.
fn paint_posture_icon(painter: &egui::Painter, center: Pos2, radius: f32, posture: UnitPosture, medallion: bool) {
    let col = posture_color(posture);
    if medallion {
        painter.circle_filled(center, radius + 0.9, Color32::from_rgba_unmultiplied(8, 12, 18, 215));
        painter.circle(
            center,
            radius,
            Color32::from_rgba_unmultiplied(16, 22, 32, 245),
            Stroke::new(1.25, col),
        );
    }
    let s = radius * if medallion { 0.56 } else { 0.80 };
    match posture {
        UnitPosture::Hold => {
            let shield = vec![
                center + egui::vec2(-0.88 * s, -0.92 * s),
                center + egui::vec2(0.88 * s, -0.92 * s),
                center + egui::vec2(0.88 * s, 0.05 * s),
                center + egui::vec2(0.0, 1.05 * s),
                center + egui::vec2(-0.88 * s, 0.05 * s),
            ];
            painter.add(egui::Shape::convex_polygon(
                shield,
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 225),
                Stroke::new((radius * 0.14).max(0.85), Color32::from_rgb(230, 246, 255)),
            ));
            painter.line_segment(
                [center + egui::vec2(0.0, -0.72 * s), center + egui::vec2(0.0, 0.78 * s)],
                Stroke::new((radius * 0.14).max(0.85), Color32::from_rgba_unmultiplied(14, 30, 48, 155)),
            );
        }
        UnitPosture::Engage => {
            let blade_w = (radius * 0.24).max(1.2);
            let guard_w = (radius * 0.20).max(1.05);
            let blade_col = Color32::from_rgb(255, 234, 216);
            painter.line_segment(
                [center + egui::vec2(-0.92 * s, 0.92 * s), center + egui::vec2(0.95 * s, -0.95 * s)],
                Stroke::new(blade_w, blade_col),
            );
            painter.line_segment(
                [center + egui::vec2(0.92 * s, 0.92 * s), center + egui::vec2(-0.95 * s, -0.95 * s)],
                Stroke::new(blade_w, blade_col),
            );
            painter.line_segment(
                [center + egui::vec2(-0.88 * s, 0.14 * s), center + egui::vec2(-0.14 * s, 0.88 * s)],
                Stroke::new(guard_w, col),
            );
            painter.line_segment(
                [center + egui::vec2(0.88 * s, 0.14 * s), center + egui::vec2(0.14 * s, 0.88 * s)],
                Stroke::new(guard_w, col),
            );
        }
    }
}

/// Compact clickable posture toggle pill with the matching map-badge vector icon.
fn posture_toggle_button(ui: &mut egui::Ui, posture: UnitPosture, active: bool, tip: &str) -> egui::Response {
    let col = posture_color(posture);
    let label = posture.label();
    let scale = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .map_or(1.0, |f| (f.size / 12.5).clamp(0.8, 1.8));
    let font = FontId::proportional(11.5 * scale);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, if active { Color32::WHITE } else { TEXT_BODY });
    let icon_d = 12.0;
    let pad_x = 6.0;
    let gap = 4.5;
    let height = (galley.size().y + 6.0).max(19.0);
    let size = egui::vec2(pad_x * 2.0 + icon_d + gap + galley.size().x, height);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = if active {
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 52)
        } else if hovered {
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 24)
        } else {
            Color32::from_rgba_unmultiplied(24, 32, 46, 175)
        };
        let stroke = if active {
            Stroke::new(1.2, col)
        } else if hovered {
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 150))
        } else {
            Stroke::new(1.0, EDGE_DIM)
        };
        let p = ui.painter();
        p.rect(rect, egui::Rounding::same(4.0), fill, stroke);
        let icon_center = Pos2::new(rect.left() + pad_x + icon_d * 0.5, rect.center().y);
        paint_posture_icon(p, icon_center, 5.2, posture, false);
        let text_pos = Pos2::new(rect.left() + pad_x + icon_d + gap, rect.center().y - galley.size().y * 0.5);
        p.galley(text_pos, galley, if active { Color32::WHITE } else { TEXT_BODY });
    }
    resp.on_hover_text(tip)
}

/// Inline compact posture medallion for outliner / group roster rows.
fn posture_pip_ui(ui: &mut egui::Ui, posture: UnitPosture) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_posture_icon(ui.painter(), rect.center(), 5.0, posture, true);
    }
    let tip = match posture {
        UnitPosture::Hold => "Hold posture [P]: stays on orders or holds trenches/station without auto-chasing",
        UnitPosture::Engage => "Engage posture [P]: auto-tracks visible wartime hostiles in range",
    };
    resp.on_hover_text(tip);
}

fn apply_strategy_theme(ctx: &egui::Context, settings: &Settings) {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = PANEL_BG;
    v.window_fill = CARD_BG;
    v.window_rounding = egui::Rounding::same(6.0);
    v.window_stroke = Stroke::new(1.0, BRASS_DIM);
    v.window_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 6.0),
        blur: 18.0,
        spread: 0.0,
        color: Color32::from_black_alpha(150),
    };
    v.popup_shadow = v.window_shadow;
    v.menu_rounding = egui::Rounding::same(5.0);
    v.override_text_color = Some(TEXT_BODY);

    v.widgets.noninteractive.bg_fill = CARD_BG;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, EDGE_DIM);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_BODY);
    v.widgets.noninteractive.rounding = egui::Rounding::same(4.0);

    v.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(24, 32, 46, 220);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgba_unmultiplied(22, 29, 43, 195);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(92, 108, 136, 110));
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_BODY);
    v.widgets.inactive.rounding = egui::Rounding::same(4.0);

    v.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(36, 48, 68, 240);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgba_unmultiplied(34, 44, 62, 225);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, BRASS);
    v.widgets.hovered.fg_stroke = Stroke::new(1.2, Color32::WHITE);
    v.widgets.hovered.rounding = egui::Rounding::same(4.0);

    v.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(48, 62, 86, 245);
    v.widgets.active.weak_bg_fill = Color32::from_rgba_unmultiplied(44, 56, 78, 240);
    v.widgets.active.bg_stroke = Stroke::new(1.2, BRASS);
    v.widgets.active.fg_stroke = Stroke::new(1.4, TEXT_HEAD);
    v.widgets.active.rounding = egui::Rounding::same(4.0);

    v.selection.bg_fill = Color32::from_rgba_unmultiplied(166, 136, 74, 85);
    v.selection.stroke = Stroke::new(1.1, BRASS);

    let ts = settings.text_styles();
    style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(ts.small));
    style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(ts.body));
    style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(ts.button));
    style.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(ts.heading));
    style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(ts.monospace));

    let pad_scale = (1.0 + (settings.ui_font_scale - 1.0) * 0.4).clamp(0.9, 1.3);
    style.spacing.item_spacing = egui::vec2(6.0 * pad_scale, 5.0 * pad_scale);
    style.spacing.button_padding = egui::vec2(8.0 * pad_scale, 4.0 * pad_scale);
    ctx.set_style(style);
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.set_zoom_factor(settings.ui_scale);
}

fn card_frame(bg: Color32, border: Color32, margin: egui::Margin) -> egui::Frame {
    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .rounding(egui::Rounding::same(6.0))
        .shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 4.0),
            blur: 14.0,
            spread: 0.0,
            color: Color32::from_black_alpha(120),
        })
        .inner_margin(margin)
}

fn pill_frame(border: Color32) -> egui::Frame {
    egui::Frame::none()
        .fill(PILL_BG)
        .stroke(Stroke::new(1.0, border))
        .rounding(egui::Rounding::same(4.0))
        .inner_margin(egui::Margin::symmetric(8.0, 3.0))
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        world: ContinuumWorld,
        visual: Option<VisualAtlas>,
        load: Option<PathBuf>,
    ) -> Result<Self, String> {
        let gl = cc.gl.as_ref().ok_or("eframe glow context missing")?;
        let sim = GpuFieldSim::new(gl, &world)?;
        // The 4K atlas lives on the GPU only; the CPU copy is dropped here.
        let globe = ContinuumGlobeRenderer::new(gl, &world, visual.as_ref())?;
        drop(visual);
        let era = Era::Ancient;
        let theater = THEATERS[0].to_string();
        let start_menu = StartMenuState::new(era);
        let init_cam = start_menu.current_scenario().camera;
        let mut camera = Camera::default();
        camera.lat = init_cam.0.to_radians().clamp(-1.48, 1.48);
        camera.lon = init_cam.1.to_radians();
        camera.distance = init_cam.2;
        let campaign = Campaign::new_for_player(&world, era, &theater, 0);
        let settings = Settings::load();
        apply_strategy_theme(&cc.egui_ctx, &settings);
        let mut hud = HudState::default();
        hud.outliner_open = settings.show_outliner;
        hud.ticker_open = settings.show_event_ticker;
        let overlays = Overlays {
            sea: settings.show_sea_overlay,
            lanes: settings.show_shipping_lanes,
            roads: settings.show_roads,
            rivers: settings.show_rivers,
            coasts: settings.show_coasts,
            borders: settings.show_borders,
            ref_cities: settings.show_place_names,
        };
        let music = start_music(settings.music_volume, settings.music_muted);
        let applied_ui_font_scale = settings.ui_font_scale;
        let applied_ui_scale = settings.ui_scale;
        Ok(Self {
            world,
            gpu: Arc::new(Mutex::new(Gpu { sim, globe })),
            screen: Screen::Start,
            start_menu,
            campaign,
            snapshot: FieldSnapshot::new(),
            alert_tracker: AlertTracker::new(),
            cmd_seq: 0,
            sim_clock: FixedStepClock::default(),
            net: NetSession::Offline,
            mp: MpUiState::default(),
            camera,
            era,
            theater,
            player_idx: 0,
            paused: true,
            speed: 1.0,
            tool: Tool::Command,
            selection: Selection::None,
            box_select: None,
            last_click: None,
            overlays,
            hud,
            hover: None,
            toast: None,
            start: Instant::now(),
            last_frame: Instant::now(),
            since_readback: 0.0,
            since_sources: 0.0,
            since_ribbons: 0.0,
            needs_warmup: true,
            bloom_left: 0,
            sources_dirty: true,
            ribbons_dirty: true,
            roads_ribbon_dirty: true,
            lanes_ribbon_dirty: true,
            paths_dirty: true,
            vision_dirty: true,
            last_substeps: 0,
            frame_time: 1.0 / 60.0,
            autoshot: std::env::var("NF_SCREENSHOT").ok().map(|p| {
                let after = std::env::var("NF_SCREENSHOT_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or(8.0);
                (PathBuf::from(p), after, false)
            }),
            recorder: None,
            telemetry_enabled: std::env::var("NF_NO_TELEMETRY").map_or(true, |v| v.is_empty() || v == "0"),
            last_state_day: 0.0,
            prev_paused: true,
            prev_speed: 1.0,
            pending_report: None,
            pending_seed: None,
            debug: std::env::var("NF_DEBUG").is_ok_and(|v| !v.is_empty() && v != "0"),
            probe: None,
            since_probe: 0.0,
            gpu_ms: 0.0,
            auto_report: std::env::var("NF_AUTO_REPORT").ok().and_then(|v| v.parse().ok()).map(|t| (t, false)),
            music,
            settings,
            applied_ui_font_scale,
            applied_ui_scale,
        })
        .map(|mut app: Self| {
            let force_start_screen = std::env::var("NF_START_SCREEN").is_ok_and(|v| !v.is_empty() && v != "0");
            let env_speed = std::env::var("NF_SPEED").ok().and_then(|v| v.parse::<f32>().ok());
            if let Some(s) = env_speed {
                app.speed = s;
            }
            if let Some(era) = std::env::var("NF_ERA").ok().and_then(|v| Era::ALL.into_iter().find(|e| format!("{e:?}").eq_ignore_ascii_case(&v))) {
                app.era = era;
                app.start_menu.era = era;
            }
            let env_theater = std::env::var("NF_THEATER")
                .ok()
                .and_then(|v| THEATERS.into_iter().find(|t| t.eq_ignore_ascii_case(&v)));
            if let Some(t) = env_theater {
                if let Some(idx) = app.start_menu.scenarios.iter().position(|s| s.id == t) {
                    app.start_menu.scenario_idx = idx;
                }
                app.theater = t.to_string();
            }
            let env_nation = std::env::var("NF_NATION").ok().and_then(|v| {
                let s = app.start_menu.current_scenario();
                s.nations
                    .iter()
                    .find(|n| n.name.eq_ignore_ascii_case(&v))
                    .map(|n| n.index)
            });
            if let Some(nidx) = env_nation {
                app.start_menu.nation_idx = nidx;
                app.player_idx = nidx;
            }

            let env_observer = std::env::var("NF_OBSERVER").is_ok_and(|v| !v.is_empty() && v != "0");
            if env_observer {
                app.start_menu.observer = true;
            }
            let direct_play = load.is_some()
                || (!force_start_screen
                    && (app.autoshot.is_some()
                        || app.auto_report.is_some()
                        || env_theater.is_some()
                        || env_nation.is_some()
                        || env_observer
                        || std::env::var("NF_DEMO_SUMMARY").is_ok()));

            if direct_play {
                let t = app.theater.clone();
                if env_observer {
                    app.start_observer_campaign(&t);
                    if let Some(s) = env_speed {
                        app.speed = s;
                    }
                } else {
                    let pidx = app.player_idx;
                    app.start_campaign_as(&t, pidx);
                    // Preserve headless screenshot runs that explicitly pass NF_SPEED to advance time.
                    if app.autoshot.is_some() && env_speed.is_some() {
                        app.paused = false;
                    }
                }
            } else {
                app.screen = Screen::Start;
                let s_id = app.start_menu.current_scenario().id;
                let s_cam = app.start_menu.current_scenario().camera;
                app.campaign = Campaign::new_for_player(&app.world, app.start_menu.era, s_id, app.start_menu.nation_idx);
                if env_nation.is_some() {
                    if let Some(n) = app.start_menu.current_nation() {
                        app.camera.lat = n.capital_lat_deg.to_radians().clamp(-1.48, 1.48);
                        app.camera.lon = n.capital_lon_deg.to_radians();
                        app.camera.distance = s_cam.2.min(2.05);
                    }
                } else {
                    app.camera.lat = s_cam.0.to_radians().clamp(-1.48, 1.48);
                    app.camera.lon = s_cam.1.to_radians();
                    app.camera.distance = s_cam.2;
                }
                app.needs_warmup = true;
                app.ribbons_dirty = true;
            }

            if std::env::var("NF_OPEN_TECH").is_ok() {
                app.hud.tech_open = true;
            }
            if std::env::var("NF_SELECT_ARMY").is_ok() {
                let me = app.player();
                if let Some(a) = app.campaign.armies.iter().find(|a| a.owner == me) {
                    app.selection = Selection::Army(a.id);
                }
            }
            if std::env::var("NF_SELECT_ARMIES").is_ok() {
                let me = app.player();
                let ids: Vec<PursuitTarget> = app
                    .campaign
                    .armies
                    .iter()
                    .filter(|a| a.owner == me)
                    .map(|a| PursuitTarget::Army(a.id))
                    .collect();
                app.selection = Selection::from_units(ids);
            }
            if std::env::var("NF_LEDGER").is_ok() {
                app.hud.ledger_open = true;
            }
            if std::env::var("NF_DIPLOMACY").is_ok() {
                app.hud.ledger_open = true;
                app.hud.ledger_tab = LedgerTab::Diplomacy;
            }
            if let Some((la, lo)) = std::env::var("NF_DEMO_SCOUT").ok().and_then(|v| {
                let (a, b) = v.split_once(',')?;
                Some((a.trim().parse::<f32>().ok()?.to_radians(), b.trim().parse::<f32>().ok()?.to_radians()))
            }) {
                if let Some(id) = app.campaign.place_scout(&app.world, app.player(), la, lo) {
                    app.selection = Selection::Scout(id);
                }
            }
            // `NF_DEMO_STAKES=treaty|city|claim|army`: stage a war with an occupied
            // city, a routed army and a supremacy bid, then open that panel.
            if let Ok(what) = std::env::var("NF_DEMO_STAKES") {
                app.demo_stakes(what.trim());
            }
            // `NF_CAMERA=lat,lon,dist` (degrees, distance from globe centre):
            // preset the view, e.g. for close-up screenshots.
            if let Ok(v) = std::env::var("NF_CAMERA") {
                let f: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if f.len() >= 2 {
                    app.camera.lat = f[0].to_radians().clamp(-1.48, 1.48);
                    app.camera.lon = f[1].to_radians();
                }
                if let Some(&d) = f.get(2) {
                    app.camera.distance = d.clamp(1.0 + natural_frontiers::continuum_globe::MIN_CAMERA_ALT, 3.8);
                }
            }
            if let Some(path) = load {
                if let Err(e) = app.load_from(&path) {
                    eprintln!("--load {}: {e}", path.display());
                    app.set_toast(format!("Load failed: {e}"), false);
                }
            }
            if let Ok(tab_arg) = std::env::var("NF_DEMO_SUMMARY") {
                if app.campaign.game_over.is_none() && !app.campaign.awaiting_capital {
                    app.campaign.resign();
                }
                app.hud.summary.open = true;
                app.hud.summary.auto_opened_for_game_over = true;
                app.hud.summary.tab = match tab_arg.trim().to_ascii_lowercase().as_str() {
                    "timeline" => summary_ui::SummaryTab::Timeline,
                    "military" => summary_ui::SummaryTab::Military,
                    "economy" => summary_ui::SummaryTab::Economy,
                    "tech" | "technology" => summary_ui::SummaryTab::Technology,
                    "chronicle" => summary_ui::SummaryTab::Chronicle,
                    _ => summary_ui::SummaryTab::Overview,
                };
            }
            app.prev_paused = app.paused;
            app.prev_speed = app.speed;
            app
        })
    }

    // ---- Telemetry, save / load, bug reports --------------------------------

    /// Start a fresh `runs/<stamp>_<theater>/` session (unless disabled).
    fn start_session(&mut self) {
        self.recorder = None;
        if !self.telemetry_enabled {
            return;
        }
        match SessionRecorder::start(&self.theater) {
            Ok(rec) => {
                self.recorder = Some(rec);
                let (era, theater) = (self.era, self.theater.clone());
                let nation = self.campaign.player().map(|p| p.name.clone());
                self.log_event("campaign_start", json!({ "theater": theater, "era": era, "nation": nation }));
            }
            Err(e) => {
                eprintln!("telemetry disabled: {e}");
                self.set_toast(format!("Telemetry disabled: {e}"), false);
            }
        }
        self.last_state_day = self.campaign.sim_days;
    }

    fn log_event(&mut self, kind: &str, data: serde_json::Value) {
        let day = self.campaign.sim_days as f32;
        if let Some(rec) = self.recorder.as_mut() {
            rec.log_event(day, kind, data);
        }
    }

    /// Log a player click / order / build attempt with its exact outcome.
    fn log_action(&mut self, action: &str, at: Option<(f32, f32)>, result: &Result<String, String>) {
        let (ok, msg) = match result {
            Ok(m) => (true, m.as_str()),
            Err(e) => (false, e.as_str()),
        };
        let (lat_deg, lon_deg) = at.map_or((None, None), |(a, b)| (Some(a.to_degrees()), Some(b.to_degrees())));
        let data = json!({
            "action": action,
            "ok": ok,
            "message": if ok { Some(msg) } else { None },
            "error": if ok { None } else { Some(msg) },
            "lat_deg": lat_deg,
            "lon_deg": lon_deg,
            "tool": format!("{:?}", self.tool),
            "selection": format!("{:?}", self.selection),
        });
        self.log_event("player_action", data);
    }

    fn flush_campaign_log(&mut self) {
        if let Some(rec) = self.recorder.as_mut() {
            rec.flush_campaign_log(&self.campaign);
        }
    }

    /// Everything a repro needs, frozen now.
    fn save_state(&self) -> SaveState {
        SaveState {
            version: telemetry::SAVE_VERSION,
            saved_at_unix: telemetry::unix_now(),
            theater: self.theater.clone(),
            era: self.era,
            camera: SavedCamera {
                lat_rad: self.camera.lat,
                lon_rad: self.camera.lon,
                distance: self.camera.distance,
            },
            paused: self.paused,
            speed: self.speed,
            selection: format!("{:?}", self.selection),
            hover_deg: self.hover.map(|(a, b)| (a.to_degrees(), b.to_degrees())),
            fps: 1.0 / self.frame_time.max(1e-3),
            last_substeps: self.last_substeps,
            player_slots: match &self.net {
                NetSession::Host(h) => h.player_slots(),
                _ => Vec::new(),
            },
            campaign: self.campaign.clone(),
        }
    }

    /// Atomically refresh `runs/<session>/state.json`.
    fn write_live_state(&mut self) {
        self.last_state_day = self.campaign.sim_days;
        if self.recorder.is_none() {
            return;
        }
        self.flush_campaign_log();
        let state = self.save_state();
        if let Some(Err(e)) = self.recorder.as_ref().map(|r| r.write_live_state(&state)) {
            eprintln!("live state: {e}");
            self.set_toast(format!("state.json write failed: {e}"), false);
        }
    }

    fn save_now(&mut self) {
        let path = telemetry::default_save_path(&self.theater, self.campaign.sim_days);
        let state = self.save_state();
        match telemetry::save_game(&path, &state, Some(&self.snapshot)) {
            Ok(()) => {
                self.log_event("save", json!({ "path": path.display().to_string() }));
                self.set_toast(format!("Saved: {}", path.display()), true);
            }
            Err(e) => {
                self.log_event("save_failed", json!({ "path": path.display().to_string(), "error": e }));
                self.set_toast(format!("Save failed: {e}"), false);
            }
        }
    }

    /// Load a save or bug-report `state.json` (plus `.field` sidecar) into the
    /// live window. Loads start paused so the frozen moment can be inspected.
    fn load_from(&mut self, path: &Path) -> Result<(), String> {
        let (state, snap) = telemetry::load_game(path)?;
        let mut campaign = state.campaign;
        campaign.restore_after_load(&self.world);
        self.screen = Screen::Playing;
        self.era = campaign.era;
        self.theater = state.theater;
        self.player_idx = campaign.player_id();
        self.campaign = campaign;
        self.hud.camera_target = None;
        self.hud.camera_dist_target = None;
        self.hud.menu_section = None;
        self.camera.lat = state.camera.lat_rad.clamp(-1.48, 1.48);
        self.camera.lon = state.camera.lon_rad;
        if state.camera.distance.is_finite() && state.camera.distance > 1.0 {
            self.camera.distance = state.camera.distance;
        }
        if state.speed.is_finite() && state.speed > 0.0 {
            self.speed = state.speed;
        }
        self.paused = true;
        self.prev_paused = true;
        self.sim_clock.reset();
        self.alert_tracker.reset();
        self.prev_speed = self.speed;
        self.selection = Selection::parse(&state.selection);
        self.tool = Tool::Command;
        self.hud.summary.reset_for_campaign(&self.theater);
        let seeded = snap.is_some();
        self.snapshot = snap.clone().unwrap_or_default();
        self.pending_seed = snap;
        self.needs_warmup = true;
        self.sources_dirty = true;
        self.ribbons_dirty = true;
        self.last_state_day = self.campaign.sim_days;
        if self.recorder.is_none() {
            self.start_session();
        }
        let seq = self.campaign.log_seq();
        if let Some(rec) = self.recorder.as_mut() {
            rec.flushed_log_seq = seq;
        }
        let (theater, era, day) = (self.theater.clone(), self.era, self.campaign.sim_days);
        self.log_event(
            "load",
            json!({ "path": path.display().to_string(), "theater": theater, "era": era, "day": day, "field_sidecar": seeded }),
        );
        self.set_toast(
            format!(
                "Loaded {} (day {:.0}{}) — paused, Space resumes",
                telemetry::save_label(path),
                day,
                if seeded { ", fluid restored" } else { ", re-blooming fluid" }
            ),
            true,
        );
        Ok(())
    }

    /// F12: write state / fluid / recent events / summary now, then grab the
    /// screenshot on the next frame.
    fn request_report(&mut self, ctx: &egui::Context) {
        if self.pending_report.is_some() {
            self.set_toast("A bug report is already being captured", false);
            return;
        }
        if self.recorder.is_none() {
            // An explicit report is always honoured, even with passive telemetry off.
            match SessionRecorder::start(&self.theater) {
                Ok(rec) => self.recorder = Some(rec),
                Err(e) => {
                    self.set_toast(format!("Report failed: {e}"), false);
                    return;
                }
            }
        }
        self.flush_campaign_log();
        let state = self.save_state();
        let sim_day = self.campaign.sim_days as f32;
        let extra = format!(
            "frame      {:.1} ms  |  gpu_frame cpu {:.2} ms  |  bloom_left {}",
            self.frame_time * 1000.0,
            self.gpu_ms,
            self.bloom_left
        );
        let summary = telemetry::summarize(&state, &extra);
        let Some(rec) = self.recorder.as_mut() else { return };
        let res = rec.create_report_dir(sim_day).and_then(|dir| {
            telemetry::write_report_files(&dir, &state, &self.snapshot, &rec.recent_events(), &summary).map(|_| dir)
        });
        match res {
            Ok(dir) => {
                let display = rec.display_path(&dir);
                self.pending_report = Some(PendingReport {
                    dir,
                    display,
                    requested_at: Instant::now(),
                    sim_day,
                });
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            }
            Err(e) => {
                self.log_event("bug_report_failed", json!({ "error": e }));
                self.set_toast(format!("Report failed: {e}"), false);
            }
        }
    }

    fn finish_report(&mut self, p: PendingReport, image: Option<&egui::ColorImage>) {
        let shot = image.map(|img| {
            let [w, h] = img.size;
            let mut rgb = Vec::with_capacity(w * h * 3);
            for px in &img.pixels {
                rgb.extend_from_slice(&[px.r(), px.g(), px.b()]);
            }
            let path = p.dir.join("screenshot.png");
            // PNG-encode a retina frame off the UI thread.
            std::thread::spawn(move || {
                if let Err(e) = telemetry::write_png(&path, w as u32, h as u32, &rgb) {
                    eprintln!("report screenshot: {e}");
                }
            });
            [w, h]
        });
        self.log_event(
            "bug_report",
            json!({
                "dir": p.dir.display().to_string(),
                "report_day": p.sim_day,
                "screenshot": shot.map(|[w, h]| format!("screenshot.png ({w}x{h})")),
            }),
        );
        println!("bug report: {}", p.display);
        let note = if shot.is_some() { "" } else { " (no screenshot)" };
        self.set_toast(format!("Saved report: {}{note}", p.display), true);
    }

    /// Route `egui::Event::Screenshot` to the pending bug report and / or the
    /// `NF_SCREENSHOT` autoshot (one capture can satisfy both).
    fn handle_screenshots(&mut self, ctx: &egui::Context) {
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let Some(img) = shot else {
            if self
                .pending_report
                .as_ref()
                .is_some_and(|p| p.requested_at.elapsed().as_secs_f32() > REPORT_SHOT_TIMEOUT)
            {
                let p = self.pending_report.take().unwrap();
                self.finish_report(p, None);
            }
            return;
        };
        if let Some(p) = self.pending_report.take() {
            self.finish_report(p, Some(&img));
        }
        if let Some((path, _, true)) = self.autoshot.clone() {
            let [w, h] = img.size;
            let mut rgb = Vec::with_capacity(w * h * 3);
            for px in &img.pixels {
                rgb.extend_from_slice(&[px.r(), px.g(), px.b()]);
            }
            let res = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
                telemetry::write_png(&path, w as u32, h as u32, &rgb)
            } else {
                let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                ppm.extend_from_slice(&rgb);
                std::fs::write(&path, ppm).map_err(|e| e.to_string())
            };
            match res {
                Ok(()) => println!("screenshot: {} ({w}x{h})", path.display()),
                Err(e) => eprintln!("screenshot failed: {e}"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Per-frame telemetry: tail the campaign log, note pause / speed changes,
    /// refresh `state.json` every few sim-days and on pause.
    /// Steer the adaptive score toward the player's current strategic mood.
    fn update_music(&mut self, dt: f32) {
        let Some(player) = self.music.as_mut() else { return };
        let on_map = self.screen == Screen::Playing && !self.campaign.awaiting_capital;
        let signals = if on_map { MoodSignals::from_campaign(&self.campaign) } else { MoodSignals::title() };
        let concluded = self.campaign.outcome.is_some() || self.campaign.game_over.is_some();
        player.update(music::classify(&signals), dt, on_map && self.paused && !concluded);
    }

    /// Re-apply egui typography and viewport scale whenever settings change.
    fn sync_theme_if_needed(&mut self, ctx: &egui::Context) {
        if (self.settings.ui_font_scale - self.applied_ui_font_scale).abs() > 1e-4
            || (self.settings.ui_scale - self.applied_ui_scale).abs() > 1e-4
        {
            apply_strategy_theme(ctx, &self.settings);
            self.applied_ui_font_scale = self.settings.ui_font_scale;
            self.applied_ui_scale = self.settings.ui_scale;
        }
    }

    fn persist_settings(&self) {
        if let Err(e) = self.settings.save() {
            eprintln!("settings: save failed ({e})");
        }
    }

    fn sync_audio_from_settings(&self) {
        if let Some(player) = self.music.as_ref() {
            player.set_volume(self.settings.music_volume);
            player.set_muted(self.settings.music_muted);
        }
    }

    fn apply_all_settings(&mut self, ctx: &egui::Context) {
        self.settings.sanitize();
        self.sync_theme_if_needed(ctx);
        self.sync_audio_from_settings();
        let ribbons_changed = self.overlays.lanes != self.settings.show_shipping_lanes
            || self.overlays.roads != self.settings.show_roads;
        self.overlays.sea = self.settings.show_sea_overlay;
        self.overlays.lanes = self.settings.show_shipping_lanes;
        self.overlays.roads = self.settings.show_roads;
        self.overlays.rivers = self.settings.show_rivers;
        self.overlays.coasts = self.settings.show_coasts;
        self.overlays.borders = self.settings.show_borders;
        self.overlays.ref_cities = self.settings.show_place_names;
        self.hud.outliner_open = self.settings.show_outliner;
        self.hud.ticker_open = self.settings.show_event_ticker;
        if ribbons_changed {
            self.ribbons_dirty = true;
        }
        self.persist_settings();
    }

    /// Top-bar music control: click for volume, mute and the current mood.
    fn music_menu(&mut self, ui: &mut egui::Ui) {
        let Some(player) = self.music.as_ref() else { return };
        let muted = player.muted();
        let icon = if muted || player.volume() <= 0.001 { "🔇" } else { "🔊" };
        let mut updated: Option<(f32, bool)> = None;
        let mut open_settings = false;
        ui.menu_button(RichText::new(icon).color(if muted { TEXT_DIM } else { TEXT_HEAD }), |ui| {
            ui.set_min_width((190.0 * self.settings.ui_font_scale.max(1.0)).min(280.0));
            ui.label(RichText::new("Music").strong().color(BRASS));
            let mut vol = player.volume();
            let mut mute = muted;
            let mut changed = ui.add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false).text("Volume")).changed();
            changed |= ui.checkbox(&mut mute, "Mute").changed();
            if changed {
                player.set_volume(vol);
                player.set_muted(mute);
                updated = Some((vol, mute));
            }
            ui.separator();
            let cue = player.now_playing().unwrap_or_else(|| "—".into());
            ui.label(RichText::new(format!("Mood: {}  ·  {cue}", player.mood().label())).small().color(TEXT_DIM));
            ui.add_space(2.0);
            if ui.small_button("Audio & Display Settings...").clicked() {
                open_settings = true;
                ui.close_menu();
            }
        })
        .response
        .on_hover_text("Music volume & mute");
        if let Some((vol, mute)) = updated {
            self.settings.music_volume = vol;
            self.settings.music_muted = mute;
            self.persist_settings();
        }
        if open_settings {
            self.hud.settings_open = true;
        }
    }

    fn telemetry_frame(&mut self) {
        self.flush_campaign_log();
        if self.speed != self.prev_speed {
            let (from, to) = (self.prev_speed, self.speed);
            self.prev_speed = self.speed;
            self.log_event("speed", json!({ "from": from, "to": to }));
        }
        if self.paused != self.prev_paused {
            self.prev_paused = self.paused;
            let paused = self.paused;
            self.log_event("pause", json!({ "paused": paused }));
            if paused {
                self.write_live_state();
            }
        }
        if self.campaign.sim_days - self.last_state_day >= LIVE_STATE_PERIOD_DAYS {
            self.write_live_state();
        }
    }

    /// Opt-in automated screenshot (see `autoshot`); the capture itself is
    /// written by [`App::handle_screenshots`]. Waits for a pending bug report so
    /// the window never closes before the report's own capture lands.
    fn autoshot(&mut self, ctx: &egui::Context) {
        let Some((path, after, requested)) = self.autoshot.clone() else { return };
        if !requested && self.pending_report.is_none() && self.start.elapsed().as_secs_f32() >= after {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            self.autoshot = Some((path, after, true));
        }
    }

    fn player(&self) -> usize {
        self.campaign.player_id()
    }

    fn is_observer(&self) -> bool {
        self.campaign.is_observer()
    }

    /// Build a [`PlayerCommand`] for the local player and execute it via [`Campaign::apply_command`].
    fn dispatch_command(&mut self, action: CommandAction) -> Result<CommandAck, String> {
        self.dispatch_command_as(self.player(), action)
    }

    /// Build a [`PlayerCommand`] for `actor` and execute it via [`Campaign::apply_command`],
    /// or dispatch it over the network when connected as a multiplayer client.
    fn dispatch_command_as(&mut self, actor: usize, action: CommandAction) -> Result<CommandAck, String> {
        if let NetSession::Client(cl) = &mut self.net {
            let seq = cl.send_command(action)?;
            return Ok(CommandAck {
                seq,
                message: "Order sent...".into(),
                payload: AckPayload::None,
            });
        }
        self.cmd_seq = self.cmd_seq.wrapping_add(1);
        let cmd = PlayerCommand::new(actor, self.cmd_seq, action.clone());
        let res = self.campaign.apply_command(&self.world, &self.snapshot, cmd);
        if res.is_ok() {
            if let CommandAction::DeclareWar { target } = action {
                self.alert_tracker.note_war(target);
            }
        }
        res
    }

    fn is_mp(&self) -> bool {
        !matches!(self.net, NetSession::Offline)
    }

    fn is_net_client(&self) -> bool {
        matches!(self.net, NetSession::Client(_))
    }

    fn toggle_pause_or_vote(&mut self) {
        match &mut self.net {
            NetSession::Offline => {
                self.paused = !self.paused;
            }
            NetSession::Host(h) => {
                let tr = h.local_toggle_pause();
                self.paused = h.pause.paused;
                match tr {
                    PauseTransition::PausedByQuorum => self.set_toast("Table paused by quorum", true),
                    PauseTransition::CountdownStarted => self.set_toast("Resume quorum reached — resuming in 3s...", true),
                    PauseTransition::CountdownCancelled => self.set_toast("Resume countdown cancelled", false),
                    _ => {}
                }
            }
            NetSession::Client(cl) => {
                if let Err(e) = cl.toggle_pause_vote() {
                    self.set_toast(format!("Vote failed: {e}"), false);
                }
            }
        }
    }

    fn request_speed_or_set(&mut self, speed: f32) {
        match &mut self.net {
            NetSession::Offline => {
                self.speed = speed;
                self.paused = false;
            }
            NetSession::Host(h) => {
                h.local_request_speed(speed);
                self.speed = h.lobby.active_speed;
            }
            NetSession::Client(cl) => {
                if let Err(e) = cl.request_speed(speed) {
                    self.set_toast(format!("Speed request failed: {e}"), false);
                }
            }
        }
    }

    fn host_multiplayer_table(&mut self) {
        self.mp.pending_host_save = None;
        self.host_multiplayer_table_inner(None);
    }

    fn host_multiplayer_table_from_save(&mut self, path: &Path) {
        match telemetry::load_game(path) {
            Ok((mut state, snap)) => {
                state.campaign.restore_after_load(&self.world);
                let saved_slots = state.player_slots.clone();
                let theater = state.theater.clone();
                let era = state.era;
                let fog = state.campaign.fog_enabled;
                self.mp.pending_host_save = Some((state, snap));
                self.host_multiplayer_table_inner(Some((theater, era, fog, saved_slots)));
            }
            Err(e) => self.set_toast(format!("Load for host failed: {e}"), false),
        }
    }

    fn host_multiplayer_table_inner(&mut self, saved: Option<(String, Era, bool, Vec<(usize, String)>)>) {
        let ep_res = match self.mp.transport {
            MpTransportMode::Iroh => HostEndpoint::bind_iroh(),
            MpTransportMode::Relay => {
                let pref = self.mp.preferred_code.trim();
                let pref_opt = (!pref.is_empty()).then(|| pref.to_string());
                HostEndpoint::connect_relay(self.mp.relay_addr.trim(), pref_opt)
            }
            MpTransportMode::Direct => {
                let port = self.mp.direct_port.trim().parse::<u16>().unwrap_or(DEFAULT_DIRECT_PORT);
                HostEndpoint::bind_direct(&format!("0.0.0.0:{port}"))
            }
        };
        let endpoint = match ep_res {
            Ok(ep) => ep,
            Err(e) => {
                self.mp.pending_host_save = None;
                self.set_toast(format!("Host failed: {e}"), false);
                return;
            }
        };
        let (theater, era, fog, saved_slots, is_custom) = match saved {
            Some((t, e, f, slots)) => (t, e, f, slots, false),
            None => (
                self.start_menu.current_scenario().id.to_string(),
                self.start_menu.era,
                true,
                Vec::new(),
                self.start_menu.current_scenario().is_custom,
            ),
        };
        let rules = LobbyRules {
            theater,
            era,
            fog_enabled: fog,
            max_speed: 2.0,
            speed_rule: self.mp.speed_rule,
            pause_quorum: self.mp.pause_quorum,
            ai_backfill: true,
        };
        let mut host = HostSession::new(endpoint, self.mp.player_name.clone(), rules, saved_slots);
        if !is_custom && host.local_polity().is_none() {
            let _ = host.local_claim_polity(Some(self.start_menu.nation_idx));
        }
        let info_short = short_join_info(host.join_info());
        self.net = NetSession::Host(host);
        self.screen = Screen::Lobby;
        self.paused = true;
        self.prev_paused = true;
        self.mp.since_net_tick = 0.0;
        self.mp.chat_unread = 0;
        self.mp.chat_channel = ChatChannel::Table;
        self.mp.ping_mode = false;
        self.set_toast(format!("Hosting table: {info_short}"), true);
    }

    fn join_multiplayer_table(&mut self) {
        let raw = self.mp.join_target.trim();
        if raw.is_empty() {
            self.set_toast("Enter an iroh ticket, Room Code, or host:port first", false);
            return;
        }
        let target = if is_iroh_target(raw) || raw.starts_with("relay://") || raw.contains(':') {
            raw.to_string()
        } else {
            format!("relay://{}/{}", self.mp.relay_addr.trim(), raw.to_ascii_uppercase())
        };
        let target_short = short_join_info(&target);
        match ClientSession::connect(&target, self.mp.player_name.clone(), None) {
            Ok(cl) => {
                self.net = NetSession::Client(cl);
                self.screen = Screen::Lobby;
                self.paused = true;
                self.prev_paused = true;
                self.set_toast(format!("Connecting to {target_short}..."), true);
            }
            Err(e) => {
                self.set_toast(format!("Join failed: {e}"), false);
            }
        }
    }

    fn leave_multiplayer_table(&mut self) {
        match std::mem::replace(&mut self.net, NetSession::Offline) {
            NetSession::Offline => {}
            NetSession::Host(_) => {
                self.set_toast("Closed hosted multiplayer table", true);
            }
            NetSession::Client(cl) => {
                cl.leave();
                self.set_toast("Left multiplayer table", true);
            }
        }
        self.mp.roster_open = false;
        self.mp.chat_open = false;
        self.mp.chat_unread = 0;
        self.mp.ping_mode = false;
        self.mp.pending_host_save = None;
        self.mp.history_requested = false;
        self.open_start_screen();
    }

    fn selected_owner(&self) -> Option<usize> {
        match &self.selection {
            Selection::Army(id) => self.campaign.army(*id).map(|a| a.owner),
            Selection::Fleet(id) => self.campaign.fleet(*id).map(|f| f.owner),
            Selection::Scout(id) => self.campaign.scout(*id).map(|s| s.owner),
            Selection::City(id) => self.campaign.city(*id).map(|c| c.owner),
            Selection::Contact(id) => self.campaign.ghost_contacts().find(|g| g.entity_id == *id).map(|g| g.owner),
            Selection::Group(_) | Selection::None => None,
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>, ok: bool) {
        self.toast = Some((msg.into(), ok, Instant::now()));
    }

    fn start_campaign(&mut self, theater: &str) {
        self.start_campaign_as(theater, 0);
    }

    fn start_observer_campaign(&mut self, theater: &str) {
        self.screen = Screen::Playing;
        self.theater = theater.to_string();
        self.campaign = Campaign::new_observer(&self.world, self.era, theater);
        self.player_idx = 0;
        self.speed = 2.0;
        self.paused = self.campaign.awaiting_capital;
        self.prev_paused = self.paused;
        self.sim_clock.reset();
        self.alert_tracker.reset();
        self.prev_speed = self.speed;
        self.selection = Selection::None;
        self.box_select = None;
        self.tool = Tool::Command;
        self.hud.summary.reset_for_campaign(theater);
        self.hud.road_from = None;
        self.hud.ledger_open = false;
        self.hud.tech_open = false;
        self.hud.menu_section = None;
        self.hud.camera_target = None;
        self.hud.camera_dist_target = None;
        self.hud.observer_tech_pid = None;
        self.hud.treaty_draft = None;
        self.hud.action_cycle = 0;
        self.hud.alert_toasts.clear();
        self.hud.threats.clear();
        self.alert_tracker.reset();
        self.needs_warmup = true;
        self.sources_dirty = true;
        self.ribbons_dirty = true;
        let cam = natural_frontiers::campaign::scenario_info(theater).camera;
        self.camera.lat = cam.0.to_radians().clamp(-1.48, 1.48);
        self.camera.lon = cam.1.to_radians();
        self.camera.distance = cam.2;
        if self.campaign.awaiting_capital {
            self.set_toast("Custom Start (Observer) — click any land on Earth to seed AI realms", true);
        } else {
            self.set_toast(format!("{theater} — Observer Mode (all AI), running at 2x"), true);
        }
        self.start_session();
    }

    fn enter_observer_mode(&mut self) {
        if self.is_observer() {
            return;
        }
        self.campaign.set_observer();
        self.tool = Tool::Command;
        self.hud.road_from = None;
        self.hud.alert_toasts.clear();
        self.hud.threats.clear();
        self.alert_tracker.reset();
        self.hud.menu_section = None;
        self.hud.observer_tech_pid = None;
        self.hud.treaty_draft = None;
        self.selection = Selection::None;
        self.box_select = None;
        self.ribbons_dirty = true;
        self.log_event("observer_mode_entered", json!({ "day": self.campaign.sim_days }));
        self.set_toast("Observer Mode enabled — AI now commands all realms", true);
    }

    fn take_command_of(&mut self, pid: usize) {
        if !self.campaign.polities.get(pid).is_some_and(|p| p.alive) {
            return;
        }
        self.campaign.set_player(pid);
        self.player_idx = pid;
        self.tool = Tool::Command;
        self.selection = Selection::None;
        self.box_select = None;
        self.hud.road_from = None;
        self.hud.menu_section = None;
        self.speed = self.speed.min(8.0);
        self.paused = true;
        self.prev_paused = true;
        self.ribbons_dirty = true;
        if let Some(cap) = self.campaign.cities.iter().find(|c| c.owner == pid && c.is_capital) {
            self.focus_on_with_dist(cap.lat, cap.lon, 1.85);
        }
        let name = self.campaign.polity_name(pid).to_string();
        self.log_event("take_command", json!({ "polity": pid, "name": name }));
        self.set_toast(format!("Now commanding {name} — paused, Space or ▶ resumes"), true);
    }

    fn start_campaign_as(&mut self, theater: &str, player_idx: usize) {
        self.screen = Screen::Playing;
        self.theater = theater.to_string();
        self.campaign = Campaign::new_for_player(&self.world, self.era, theater, player_idx);
        self.player_idx = self.campaign.player_id();
        self.paused = true;
        self.prev_paused = true;
        self.sim_clock.reset();
        self.alert_tracker.reset();
        self.selection = Selection::None;
        self.box_select = None;
        self.tool = Tool::Command;
        self.hud.summary.reset_for_campaign(theater);
        self.hud.road_from = None;
        self.hud.ledger_open = false;
        self.hud.tech_open = false;
        self.hud.menu_section = None;
        self.hud.camera_target = None;
        self.hud.camera_dist_target = None;
        self.needs_warmup = true;
        self.sources_dirty = true;
        self.ribbons_dirty = true;
        let me = self.player();
        if let Some(cap) = self.campaign.cities.iter().find(|c| c.owner == me && c.is_capital) {
            self.camera.lat = cap.lat.clamp(-1.2, 1.2);
            self.camera.lon = cap.lon;
            self.camera.distance = 1.85;
        } else {
            let cam = natural_frontiers::campaign::scenario_info(theater).camera;
            self.camera.lat = cam.0.to_radians().clamp(-1.48, 1.48);
            self.camera.lon = cam.1.to_radians();
            self.camera.distance = cam.2;
        }
        if self.campaign.awaiting_capital {
            self.set_toast("Custom Start — click any land on Earth to found your capital", true);
        } else {
            let nation = self.campaign.player().map_or("your realm", |p| p.name.as_str());
            self.set_toast(format!("{theater} ({nation}) — paused, Space or ▶ resumes"), true);
        }
        // A restart is a new session folder (the old one keeps its final events).
        self.start_session();
    }

    fn open_start_screen(&mut self) {
        self.screen = Screen::Start;
        self.paused = true;
        self.prev_paused = true;
        self.sim_clock.reset();
        self.alert_tracker.reset();
        self.selection = Selection::None;
        self.box_select = None;
        self.tool = Tool::Command;
        self.hud.ledger_open = false;
        self.hud.tech_open = false;
        self.hud.summary.open = false;
        self.hud.menu_section = None;
        self.hud.road_from = None;
        self.start_menu.era = self.era;
        self.start_menu.observer = self.campaign.is_observer();
        self.start_menu.load_open = false;
        if let Some(idx) = self.start_menu.scenarios.iter().position(|s| s.id == self.theater) {
            self.start_menu.scenario_idx = idx;
        }
        let max_n = self.start_menu.current_scenario().nations.len();
        self.start_menu.nation_idx = if max_n == 0 { 0 } else { self.player_idx.min(max_n - 1) };
        self.rebuild_start_preview(true);
    }

    fn select_start_scenario(&mut self, idx: usize) {
        if idx >= self.start_menu.scenarios.len() {
            return;
        }
        if self.start_menu.scenario_idx == idx {
            return;
        }
        self.start_menu.scenario_idx = idx;
        self.start_menu.nation_idx = 0;
        self.rebuild_start_preview(true);
    }

    fn select_start_era(&mut self, era: Era) {
        if self.start_menu.era == era {
            return;
        }
        self.start_menu.era = era;
        self.era = era;
        self.rebuild_start_preview(false);
    }

    fn select_start_nation(&mut self, nation_idx: usize) {
        let Some(n) = self.start_menu.current_scenario().nations.get(nation_idx).cloned() else {
            return;
        };
        self.start_menu.observer = false;
        self.start_menu.nation_idx = nation_idx;
        self.campaign.set_player(nation_idx);
        let target_dist = self.start_menu.current_scenario().camera.2.min(2.05);
        self.focus_on_with_dist(n.capital_lat_deg.to_radians(), n.capital_lon_deg.to_radians(), target_dist);
    }

    fn rebuild_start_preview(&mut self, focus_overview: bool) {
        let info = self.start_menu.current_scenario().clone();
        let era = self.start_menu.era;
        self.era = era;
        self.campaign = Campaign::new_for_player(&self.world, era, info.id, self.start_menu.nation_idx);
        self.needs_warmup = true;
        self.sources_dirty = true;
        self.ribbons_dirty = true;
        if focus_overview {
            let (lat, lon, dist) = info.camera;
            self.focus_on_with_dist(lat.to_radians(), lon.to_radians(), dist);
        }
    }

    fn begin_selected_campaign(&mut self) {
        let info = self.start_menu.current_scenario().clone();
        self.era = self.start_menu.era;
        if self.start_menu.observer {
            self.start_observer_campaign(info.id);
        } else {
            let pidx = if info.is_custom { 0 } else { self.start_menu.nation_idx };
            self.start_campaign_as(info.id, pidx);
        }
    }

    fn set_era(&mut self, era: Era) {
        if era == self.era {
            return;
        }
        let from = self.era;
        self.era = era;
        self.campaign.set_era(&self.world, era);
        self.log_event("era_change", json!({ "from": from, "to": era }));
        self.sources_dirty = true;
        self.ribbons_dirty = true;
        self.set_toast(format!("Era: {}", era.label()), true);
    }

    // ---- GPU pipeline -----------------------------------------------------

    fn gpu_frame(&mut self, gl: &glow::Context, real_dt: f32) {
        // 0. Poll multiplayer runtime (host or client) before GPU work.
        let mut client_seed_field = false;
        let mut client_nudge_field = false;
        let mut net_toasts: Vec<(String, bool)> = Vec::new();
        match &mut self.net {
            NetSession::Offline => {}
            NetSession::Host(h) => {
                let res = h.poll(&mut self.campaign, &self.world, &self.snapshot, real_dt);
                if res.sources_dirty {
                    self.sources_dirty = true;
                }
                if res.ribbons_dirty {
                    self.ribbons_dirty = true;
                }
                if res.entered_playing {
                    self.screen = Screen::Playing;
                    self.needs_warmup = true;
                    if let Some(pid) = h.local_polity() {
                        self.player_idx = pid;
                    }
                }
                if h.lobby.phase == SessionPhase::Playing {
                    self.paused = h.pause.paused;
                    self.speed = h.lobby.active_speed;
                }
                if res.new_chat_count > 0 && !self.mp.chat_open {
                    self.mp.chat_unread += res.new_chat_count;
                }
                net_toasts.extend(res.toasts);
            }
            NetSession::Client(cl) => {
                let res = cl.poll(&mut self.campaign, &self.world, real_dt);
                if res.new_chat_count > 0 && !self.mp.chat_open {
                    self.mp.chat_unread += res.new_chat_count;
                }
                if self.hud.summary.open && !self.mp.history_requested && self.campaign.history.samples.is_empty() {
                    if cl.request_history().is_ok() {
                        self.mp.history_requested = true;
                    }
                } else if !self.hud.summary.open {
                    self.mp.history_requested = false;
                }
                if res.needs_field_seed {
                    client_seed_field = true;
                    self.snapshot = cl.host_snapshot.clone();
                }
                if res.needs_field_nudge {
                    client_nudge_field = true;
                    self.snapshot = cl.host_snapshot.clone();
                }
                if res.state_updated {
                    self.sources_dirty = true;
                    self.ribbons_dirty = true;
                    self.vision_dirty = true;
                    self.lanes_ribbon_dirty = true;
                    self.roads_ribbon_dirty = true;
                    self.era = self.campaign.era;
                }
                if res.entered_playing {
                    self.screen = Screen::Playing;
                    self.selection = Selection::None;
                    self.alert_tracker.reset();
                    if let Some(pid) = cl.my_polity() {
                        self.player_idx = pid;
                        if let Some(cap) = self.campaign.cities.iter().find(|c| c.owner == pid && c.is_capital) {
                            self.camera.lat = cap.lat.clamp(-1.2, 1.2);
                            self.camera.lon = cap.lon;
                            self.camera.distance = 1.85;
                        }
                    }
                } else if cl.phase() == SessionPhase::Placement && self.screen == Screen::Lobby {
                    self.screen = Screen::Playing;
                    self.campaign.awaiting_capital = true;
                }
                if cl.phase() == SessionPhase::Playing {
                    self.paused = cl.pause.paused;
                    self.speed = cl.active_speed;
                    if let Some(pid) = cl.my_polity() {
                        self.player_idx = pid;
                    }
                }
                net_toasts.extend(res.toasts);
            }
        }
        for (msg, ok) in net_toasts {
            self.set_toast(msg, ok);
        }

        if self.campaign.lanes_dirty && !self.is_net_client() {
            self.campaign.rebuild_lanes(&self.world);
            self.lanes_ribbon_dirty = true;
        }
        let gpu_arc = Arc::clone(&self.gpu);
        let mut gpu = gpu_arc.lock().unwrap();
        if self.campaign.roads_dirty {
            self.campaign.roads_dirty = false;
            let rects = self.campaign.road_dirty_rects.take();
            gpu.sim.set_infra_rects(gl, &self.campaign.road_grid, rects.as_deref());
            self.roads_ribbon_dirty = true;
        }
        if client_seed_field {
            let (land, sea) = self.campaign.build_gpu_sources();
            gpu.sim.reset(gl);
            gpu.sim.set_infra(gl, &self.campaign.road_grid);
            gpu.sim.set_sources(gl, &land, &sea);
            if gpu.sim.seed_from_snapshot(gl, &self.snapshot).is_ok() {
                let params = self.campaign.gpu_sim_params(WARMUP_DT);
                gpu.sim.seed_burst(gl, &params, LOAD_SETTLE_SUBSTEPS);
            }
            self.sources_dirty = false;
            self.vision_dirty = true;
            self.ribbons_dirty = true;
            self.needs_warmup = false;
            self.bloom_left = 0;
        } else if client_nudge_field {
            let _ = gpu.sim.nudge_from_snapshot(gl, &self.snapshot, 0.22, 0.06);
        }
        if self.needs_warmup {
            self.needs_warmup = false;
            let (land, sea) = self.campaign.build_gpu_sources();
            gpu.sim.reset(gl);
            gpu.sim.set_infra(gl, &self.campaign.road_grid);
            self.campaign.road_dirty_rects = None;
            gpu.sim.set_sources(gl, &land, &sea);
            self.bloom_left = 0;
            // A loaded save restores its fluid directly, then settles briefly.
            let seeded = match self.pending_seed.take() {
                Some(snap) => match gpu.sim.seed_from_snapshot(gl, &snap) {
                    Ok(()) => {
                        let params = self.campaign.gpu_sim_params(WARMUP_DT);
                        gpu.sim.seed_burst(gl, &params, LOAD_SETTLE_SUBSTEPS);
                        true
                    }
                    Err(e) => {
                        eprintln!("fluid seed failed, re-blooming: {e}");
                        false
                    }
                },
                None => false,
            };
            if !seeded && !land.is_empty() {
                let params = self.campaign.gpu_sim_params(WARMUP_DT);
                gpu.sim.seed_burst(gl, &params, WARMUP_SUBSTEPS);
                self.bloom_left = warmup_substeps(self.campaign.era).saturating_sub(WARMUP_SUBSTEPS);
            }
            gpu.sim.readback_snapshot(gl, &mut self.snapshot);
            self.campaign.on_snapshot(&self.snapshot);
            self.since_readback = 0.0;
            self.sources_dirty = false;
            self.ribbons_dirty = true;
            self.vision_dirty = true;
        } else if self.bloom_left > 0 {
            let n = self.bloom_left.min(BLOOM_SUBSTEPS_PER_FRAME);
            let params = self.campaign.gpu_sim_params(WARMUP_DT);
            gpu.sim.seed_burst(gl, &params, n);
            self.bloom_left -= n;
            self.since_readback += real_dt;
            if self.bloom_left == 0 {
                gpu.sim.readback_snapshot(gl, &mut self.snapshot);
                self.campaign.on_snapshot(&self.snapshot);
                self.since_readback = 0.0;
                self.vision_dirty = true;
                self.lanes_ribbon_dirty = true;
                self.roads_ribbon_dirty = true;
            } else {
                if gpu.sim.poll_readback(gl, &mut self.snapshot) {
                    self.campaign.on_snapshot(&self.snapshot);
                    self.vision_dirty = true;
                }
                if self.since_readback >= READBACK_PERIOD {
                    gpu.sim.enqueue_readback(gl);
                    self.since_readback = 0.0;
                }
            }
        }

        let running = self.screen == Screen::Playing
            && !self.paused
            && self.bloom_left == 0
            && !self.campaign.awaiting_capital
            && self.campaign.game_over.is_none();
        self.last_substeps = 0;
        if self.is_net_client() {
            // Remote client: never run Campaign::tick locally; run visual-only 1440x720 PDE
            // on known cities, roads, and fog-visible units for sharp river tendrils.
            if running {
                self.since_sources += real_dt;
                if self.sources_dirty || self.since_sources >= SOURCE_PERIOD {
                    let (land, sea) = self.campaign.build_gpu_sources();
                    gpu.sim.set_sources(gl, &land, &sea);
                    self.since_sources = 0.0;
                    self.sources_dirty = false;
                }
                let frame_days = real_dt * DAYS_PER_SECOND * self.speed;
                if frame_days > 0.0 {
                    let max_dt = self.campaign.max_gpu_substep_days();
                    let n = ((frame_days / max_dt).ceil() as u32).clamp(1, MAX_SUBSTEPS_PER_FRAME);
                    let dt = (frame_days / n as f32).min(0.25);
                    let params = self.campaign.gpu_sim_params(dt);
                    gpu.sim.step(gl, &params, n);
                    self.last_substeps = n;
                }
                self.since_ribbons += real_dt;
                if self.since_ribbons >= 0.1 {
                    self.since_ribbons = 0.0;
                    self.paths_dirty = true;
                }
            }
        } else if running {
            // Collect any completed async PBO readback before stepping the campaign (zero GPU stall).
            let mut got_fresh_snapshot = false;
            if gpu.sim.poll_readback(gl, &mut self.snapshot) {
                got_fresh_snapshot = true;
                self.campaign.on_snapshot(&self.snapshot);
                self.vision_dirty = true;
                self.lanes_ribbon_dirty = true;
                if !self.campaign.roads.is_empty() {
                    self.roads_ribbon_dirty = true;
                }
            }
            let frame_sim_days = real_dt * DAYS_PER_SECOND * self.speed;
            let ticks = self.sim_clock.consume(frame_sim_days);
            let step_days = self.sim_clock.step_days();
            let mut executed = 0u32;
            for _ in 0..ticks {
                self.campaign.tick(step_days, &self.world, &self.snapshot);
                executed += 1;
                if self.campaign.game_over.is_some() {
                    self.sim_clock.reset_remainder();
                    break;
                }
            }
            let stepped_days = executed as f32 * step_days;
            if executed > 0 {
                self.vision_dirty = true;
                self.era = self.campaign.era;
            }
            if self.campaign.roads_dirty {
                self.campaign.roads_dirty = false;
                let rects = self.campaign.road_dirty_rects.take();
                gpu.sim.set_infra_rects(gl, &self.campaign.road_grid, rects.as_deref());
                self.roads_ribbon_dirty = true;
            }
            self.since_sources += real_dt;
            if self.sources_dirty || self.since_sources >= SOURCE_PERIOD {
                let (land, sea) = self.campaign.build_gpu_sources();
                gpu.sim.set_sources(gl, &land, &sea);
                self.since_sources = 0.0;
                self.sources_dirty = false;
            }
            if stepped_days > 0.0 {
                let max_dt = self.campaign.max_gpu_substep_days();
                let n = ((stepped_days / max_dt).ceil() as u32).clamp(1, MAX_SUBSTEPS_PER_FRAME);
                let dt = (stepped_days / n as f32).min(0.25);
                let params = self.campaign.gpu_sim_params(dt);
                gpu.sim.step(gl, &params, n);
                self.last_substeps = n;
            }
            self.since_readback += real_dt;
            self.since_ribbons += real_dt;
            if self.since_readback >= READBACK_PERIOD {
                gpu.sim.enqueue_readback(gl);
                self.since_readback = 0.0;
            }
            if self.since_ribbons >= 0.1 {
                self.since_ribbons = 0.0;
                self.paths_dirty = true;
                if self.campaign.has_growing_roads() {
                    self.roads_ribbon_dirty = true;
                }
            }
            if let NetSession::Host(h) = &mut self.net {
                self.mp.since_net_tick += real_dt;
                if self.mp.since_net_tick >= 0.10 || got_fresh_snapshot {
                    self.mp.since_net_tick = 0.0;
                    h.broadcast_tick(&self.campaign, &self.snapshot, got_fresh_snapshot);
                }
            }
        } else {
            self.sim_clock.reset_remainder();
            if self.sources_dirty {
                // Paused edits (new city / port / army) show up immediately.
                let (land, sea) = self.campaign.build_gpu_sources();
                gpu.sim.set_sources(gl, &land, &sea);
                self.sources_dirty = false;
                self.campaign.refresh_vision();
                self.vision_dirty = true;
            }
            if let NetSession::Host(h) = &mut self.net {
                self.mp.since_net_tick += real_dt;
                if self.mp.since_net_tick >= 0.25 {
                    self.mp.since_net_tick = 0.0;
                    h.broadcast_tick(&self.campaign, &self.snapshot, false);
                }
            }
        }
        // Upload live vision mask only when vision changed.
        if self.vision_dirty && self.campaign.fog_active() {
            self.vision_dirty = false;
            gpu.globe.update_vision(gl, &self.campaign.vision);
        }

        // F9 inspector: exact fp32 field values under the cursor, a few times a second.
        self.since_probe += real_dt;
        if !self.debug {
            self.probe = None;
        } else if self.since_probe >= PROBE_PERIOD {
            self.since_probe = 0.0;
            self.probe = self.hover.map(|(lat, lon)| {
                let (x, y) = self.world.latlon_to_px(lat, lon);
                let (land, sea) = gpu.sim.read_pixel(gl, x, y);
                DebugProbe { px: (x, y), land, sea }
            });
        }

        if self.ribbons_dirty {
            self.ribbons_dirty = false;
            self.roads_ribbon_dirty = true;
            self.lanes_ribbon_dirty = true;
            self.paths_dirty = true;
        }
        if self.roads_ribbon_dirty || self.lanes_ribbon_dirty || self.paths_dirty {
            if matches!(self.screen, Screen::Start | Screen::Lobby) {
                if self.roads_ribbon_dirty {
                    gpu.globe.update_roads(gl, &[]);
                    self.roads_ribbon_dirty = false;
                }
                if self.lanes_ribbon_dirty {
                    gpu.globe.update_shipping_lanes(gl, &[]);
                    self.lanes_ribbon_dirty = false;
                }
                if self.paths_dirty {
                    gpu.globe.update_unit_paths(gl, &[]);
                    self.paths_dirty = false;
                }
            } else {
                if self.roads_ribbon_dirty {
                    self.roads_ribbon_dirty = false;
                    let roads: Vec<RibbonPath> = if self.overlays.roads { self.road_ribbons() } else { Vec::new() };
                    gpu.globe.update_roads(gl, &roads);
                }
                if self.lanes_ribbon_dirty {
                    self.lanes_ribbon_dirty = false;
                    let lanes: Vec<RibbonPath> = if self.overlays.lanes { self.lane_ribbons() } else { Vec::new() };
                    gpu.globe.update_shipping_lanes(gl, &lanes);
                }
                if self.paths_dirty {
                    self.paths_dirty = false;
                    let paths = self.unit_paths();
                    gpu.globe.update_unit_paths(gl, &paths);
                }
            }
        }
    }

    /// Overland road & railway ribbons for the globe renderer, scaled crisply by overland cargo.
    /// Unfinished corridors render their laid prefix at full tier style and their remaining
    /// planned route ahead of the growing railhead as a faint surveyed trace (or underlying Road).
    fn road_ribbons(&self) -> Vec<RibbonPath> {
        let mut out = Vec::new();
        let tier_style = |tier: RoadTier, vol: f32, h: f32| match tier {
            RoadTier::Road => (
                [
                    0.78 + 0.18 * vol,
                    0.66 + 0.18 * vol,
                    0.44 + 0.12 * vol,
                    0.86 + 0.12 * vol,
                ],
                0.05 + 0.40 * h,
                0.64 + 0.68 * vol,
            ),
            RoadTier::Rail => (
                [
                    0.78 + 0.18 * vol,
                    0.80 + 0.17 * vol,
                    0.82 + 0.16 * vol,
                    0.92 + 0.08 * vol,
                ],
                0.55 + 0.45 * h,
                0.86 + 0.74 * vol,
            ),
        };
        for r in &self.campaign.roads {
            if r.waypoints.len() < 2 {
                continue;
            }
            let vol = road_volume(r.cargo_value);
            let h = r.throughput.clamp(0.0, 1.0);
            if r.is_complete() {
                let pts: Vec<Vec3> = r.waypoints.iter().map(|&(la, lo)| latlon_to_unit(la, lo)).collect();
                let (col, thr, w) = tier_style(r.tier, vol, h);
                out.push(RibbonPath {
                    points: pts,
                    color: col,
                    throughput: thr,
                    at_sea: false,
                    width_scale: w,
                });
            } else {
                let (built, planned) = r.split_at_frac(r.built_frac);
                if built.len() >= 2 {
                    let pts: Vec<Vec3> = built.iter().map(|&(la, lo)| latlon_to_unit(la, lo)).collect();
                    let (col, thr, w) = tier_style(r.tier, vol, h);
                    out.push(RibbonPath {
                        points: pts,
                        color: col,
                        throughput: thr,
                        at_sea: false,
                        width_scale: w,
                    });
                }
                if planned.len() >= 2 {
                    let pts: Vec<Vec3> = planned.iter().map(|&(la, lo)| latlon_to_unit(la, lo)).collect();
                    if let Some(base) = r.base_tier {
                        let (mut col, thr, w) = tier_style(base, vol, h);
                        if r.build_stalled {
                            col = [0.85, 0.45, 0.36, 0.72];
                        }
                        out.push(RibbonPath {
                            points: pts,
                            color: col,
                            throughput: thr,
                            at_sea: false,
                            width_scale: w,
                        });
                    } else {
                        let col = if r.build_stalled {
                            [0.86, 0.36, 0.30, 0.32]
                        } else {
                            [0.88, 0.74, 0.42, 0.34]
                        };
                        out.push(RibbonPath {
                            points: pts,
                            color: col,
                            throughput: 0.15,
                            at_sea: false,
                            width_scale: 0.46,
                        });
                    }
                }
            }
        }
        out
    }

    /// Shipping-lane ribbons. Under fog a rival lane only shows along the
    /// stretches inside the player's live vision.
    fn lane_ribbons(&self) -> Vec<RibbonPath> {
        let c = &self.campaign;
        let me = self.player();
        let fog = c.fog_active();
        let mut out = Vec::new();
        for l in &c.lanes {
            // Idle feeders draw thin and subtle; trunk arteries bold and bright.
            let vol = lane_volume(l.cargo_value);
            let is_allied_lane = l.partner_owner.is_some();
            let col = if is_allied_lane {
                [0.92, 0.80, 0.42]
            } else {
                lighten(c.polities[l.owner].color, 0.25 + 0.25 * vol)
            };
            let ribbon = |pts: Vec<Vec3>| RibbonPath {
                width_scale: 0.55 + 1.30 * vol,
                ..RibbonPath::new(pts, [col[0], col[1], col[2], 0.55 + 0.42 * vol], l.throughput, true)
            };
            let ours = l.owner == me || l.partner_owner == Some(me) || c.are_allied(me, l.owner);
            if !fog || ours {
                out.push(ribbon(l.waypoints.iter().map(|&(a, b)| latlon_to_unit(a, b)).collect()));
                continue;
            }
            let mut run: Vec<Vec3> = Vec::new();
            for &(la, lo) in &l.samples {
                if c.is_visible_to_player(la, lo) {
                    run.push(latlon_to_unit(la, lo));
                } else {
                    if run.len() >= 2 {
                        out.push(ribbon(std::mem::take(&mut run)));
                    }
                    run.clear();
                }
            }
            if run.len() >= 2 {
                out.push(ribbon(run));
            }
        }
        out
    }

    /// Route ribbons: the selected unit brightly, other player units subtly.
    /// In Observer Mode, shows the selected unit brightly and either the selected
    /// realm's marching forces or subtle global movements.
    fn unit_paths(&self) -> Vec<RibbonPath> {
        let obs = self.is_observer();
        let human = self.campaign.live_player();
        let focus_realm = if obs { self.selected_owner() } else { None };
        let show_bg = |owner: usize| -> Option<f32> {
            if obs {
                if let Some(fr) = focus_realm {
                    (owner == fr).then_some(0.42)
                } else {
                    Some(0.24)
                }
            } else {
                (human == Some(owner)).then_some(0.38)
            }
        };
        let mut out = Vec::new();
        for a in &self.campaign.armies {
            let selected = self.selection.is_unit_selected(PursuitTarget::Army(a.id));
            let Some(alpha) = (if selected { Some(1.0) } else { show_bg(a.owner) }) else {
                continue;
            };
            if a.waypoints.is_empty() {
                continue;
            }
            let base = lighten(self.campaign.polities[a.owner].color, 0.45);
            let color = [base[0], base[1], base[2], alpha];
            // Split into land / sea legs (each leg shares its boundary point).
            let mut leg: Vec<Vec3> = vec![latlon_to_unit(a.lat, a.lon)];
            let mut leg_sea = a.waypoints[0].2;
            for &(la, lo, sea) in &a.waypoints {
                let p = latlon_to_unit(la, lo);
                leg.push(p);
                if sea != leg_sea {
                    out.push(RibbonPath::new(std::mem::replace(&mut leg, vec![p]), color, 1.0, leg_sea));
                    leg_sea = sea;
                }
            }
            out.push(RibbonPath::new(leg, color, 1.0, leg_sea));
        }
        for f in &self.campaign.fleets {
            let selected = self.selection.is_unit_selected(PursuitTarget::Fleet(f.id));
            let Some(alpha) = (if selected { Some(1.0) } else { show_bg(f.owner) }) else {
                continue;
            };
            if f.waypoints.is_empty() {
                continue;
            }
            let base = lighten(self.campaign.polities[f.owner].color, 0.55);
            let mut pts = vec![latlon_to_unit(f.lat, f.lon)];
            pts.extend(f.waypoints.iter().map(|&(a, b)| latlon_to_unit(a, b)));
            out.push(RibbonPath::new(pts, [base[0], base[1], base[2], alpha], 1.0, true));
        }
        for s in &self.campaign.scouts {
            let selected = self.selection.is_unit_selected(PursuitTarget::Scout(s.id));
            let bg = if obs {
                focus_realm.filter(|&fr| fr == s.owner).map(|_| 0.30)
            } else {
                (human == Some(s.owner)).then_some(0.32)
            };
            let Some(alpha) = (if selected { Some(0.95) } else { bg }) else {
                continue;
            };
            if s.waypoints.is_empty() {
                continue;
            }
            let base = lighten([0.55, 0.95, 0.92], 0.2);
            let color = [base[0], base[1], base[2], alpha];
            let mut leg: Vec<Vec3> = vec![latlon_to_unit(s.lat, s.lon)];
            let mut leg_sea = s.waypoints[0].2;
            for &(la, lo, sea) in &s.waypoints {
                let p = latlon_to_unit(la, lo);
                leg.push(p);
                if sea != leg_sea {
                    out.push(RibbonPath::new(std::mem::replace(&mut leg, vec![p]), color, 1.0, leg_sea));
                    leg_sea = sea;
                }
            }
            out.push(RibbonPath::new(leg, color, 1.0, leg_sea));
        }
        out
    }

    // ---- Input --------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        // Global settings & font-size shortcuts work on both the Start Screen and in-game.
        let mut toggle_settings = false;
        let mut font_delta: f32 = 0.0;
        let mut font_reset = false;
        ctx.input(|i| {
            let cmd = i.modifiers.command || i.modifiers.ctrl;
            if cmd && i.key_pressed(egui::Key::Comma) {
                toggle_settings = true;
            }
            if cmd && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals)) {
                font_delta = 0.05;
            } else if cmd && i.key_pressed(egui::Key::Minus) {
                font_delta = -0.05;
            } else if cmd && i.key_pressed(egui::Key::Num0) {
                font_reset = true;
            }
        });
        if toggle_settings {
            self.hud.settings_open = !self.hud.settings_open;
        }
        if font_reset {
            if (self.settings.ui_font_scale - 1.0).abs() > 1e-4 {
                self.settings.ui_font_scale = 1.0;
                self.sync_theme_if_needed(ctx);
                self.persist_settings();
                self.set_toast("UI font size reset to 100%", true);
            }
        } else if font_delta.abs() > 1e-4 && self.settings.step_ui_font(font_delta) {
            self.sync_theme_if_needed(ctx);
            self.persist_settings();
            self.set_toast(format!("UI font size: {:.0}%", self.settings.ui_font_scale * 100.0), true);
        }

        if self.screen == Screen::Lobby {
            return;
        }
        if self.screen == Screen::Start {
            let mut begin = false;
            let mut step_nation: i32 = 0;
            let mut close_settings = false;
            ctx.input(|i| {
                if i.key_pressed(egui::Key::Escape) && self.hud.settings_open {
                    close_settings = true;
                }
                if i.key_pressed(egui::Key::F9) {
                    self.debug = !self.debug;
                }
                if !self.hud.settings_open {
                    if i.key_pressed(egui::Key::Enter) {
                        begin = true;
                    }
                    if i.key_pressed(egui::Key::ArrowDown) {
                        step_nation = 1;
                    } else if i.key_pressed(egui::Key::ArrowUp) {
                        step_nation = -1;
                    }
                }
            });
            if close_settings {
                self.hud.settings_open = false;
            }
            if step_nation != 0 {
                let count = self.start_menu.current_scenario().nations.len();
                if count > 0 {
                    let next = (self.start_menu.nation_idx as i32 + step_nation).rem_euclid(count as i32) as usize;
                    self.select_start_nation(next);
                }
            }
            if begin {
                self.begin_selected_campaign();
            }
            return;
        }
        let mut deselect = false;
        let mut report = false;
        let mut disband = false;
        let mut split = false;
        let mut combine = false;
        let mut halt = false;
        let mut toggle_posture = false;
        let mut toggle_pause = false;
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Space) {
                toggle_pause = true;
            }
            if i.key_pressed(egui::Key::F9) {
                self.debug = !self.debug;
            }
            if i.key_pressed(egui::Key::L) {
                self.hud.ledger_open = !self.hud.ledger_open;
            }
            if i.key_pressed(egui::Key::D) {
                if self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Diplomacy {
                    self.hud.ledger_open = false;
                } else {
                    self.hud.ledger_open = true;
                    self.hud.ledger_tab = LedgerTab::Diplomacy;
                }
            }
            if i.key_pressed(egui::Key::G) {
                if self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Relations {
                    self.hud.ledger_open = false;
                } else {
                    self.hud.ledger_open = true;
                    self.hud.ledger_tab = LedgerTab::Relations;
                }
            }
            if !self.is_observer() && i.key_pressed(egui::Key::B) {
                if self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Cities {
                    self.hud.ledger_open = false;
                } else {
                    self.hud.ledger_open = true;
                    self.hud.ledger_tab = LedgerTab::Cities;
                }
            }
            if i.key_pressed(egui::Key::O) {
                self.hud.outliner_open = !self.hud.outliner_open;
                self.settings.show_outliner = self.hud.outliner_open;
                self.persist_settings();
            }
            if i.key_pressed(egui::Key::T) {
                self.hud.tech_open = !self.hud.tech_open;
            }
            report = i.key_pressed(egui::Key::F12);
            if self.is_observer() {
                for (k, spd) in [
                    (egui::Key::Num1, 1.0),
                    (egui::Key::Num2, 2.0),
                    (egui::Key::Num3, 4.0),
                    (egui::Key::Num4, 8.0),
                    (egui::Key::Num5, 16.0),
                ] {
                    if i.key_pressed(k) {
                        self.speed = spd;
                        self.paused = false;
                    }
                }
            } else {
                for (k, t) in [
                    (egui::Key::Num1, Tool::Command),
                    (egui::Key::Num2, Tool::FoundCity),
                    (egui::Key::Num3, Tool::RaiseArmy),
                    (egui::Key::Num4, Tool::BuildFleet),
                    (egui::Key::Num5, Tool::RaiseScout),
                    (egui::Key::Num6, Tool::BuildRoad),
                ] {
                    if i.key_pressed(k) {
                        self.tool = t;
                        if t != Tool::BuildRoad {
                            self.hud.road_from = None;
                        }
                    }
                }
                disband = i.key_pressed(egui::Key::X);
                split = i.key_pressed(egui::Key::S);
                combine = i.key_pressed(egui::Key::M);
                halt = i.key_pressed(egui::Key::H);
                toggle_posture = i.key_pressed(egui::Key::P);
            }
            deselect = i.key_pressed(egui::Key::Escape);
        });
        if disband {
            match self.selection {
                Selection::Army(id) => self.apply_unit_action(UnitAction::DisbandArmy(id)),
                Selection::Fleet(id) => self.apply_unit_action(UnitAction::DisbandFleet(id)),
                Selection::Scout(id) => self.apply_unit_action(UnitAction::DisbandScout(id)),
                Selection::Group(_) => self.set_toast("Disband one unit at a time (select a single unit first)", false),
                _ => {}
            }
        }
        if split {
            let me = self.player();
            let army_ids: Vec<u32> = self
                .selection
                .units()
                .into_iter()
                .filter_map(|u| match u {
                    PursuitTarget::Army(id) if self.campaign.army(id).is_some_and(|a| a.owner == me) => Some(id),
                    _ => None,
                })
                .collect();
            if !army_ids.is_empty() {
                self.apply_unit_action(UnitAction::SplitArmies(army_ids));
            }
        }
        if combine {
            let me = self.player();
            let army_ids: Vec<u32> = self
                .selection
                .units()
                .into_iter()
                .filter_map(|u| match u {
                    PursuitTarget::Army(id) if self.campaign.army(id).is_some_and(|a| a.owner == me) => Some(id),
                    _ => None,
                })
                .collect();
            if army_ids.len() >= 2 {
                self.apply_unit_action(UnitAction::CombineArmies(army_ids));
            } else if let [id] = army_ids.as_slice() {
                if let Some(&other) = self.campaign.merge_candidates(*id).first() {
                    self.apply_unit_action(UnitAction::Merge(*id, other));
                } else {
                    self.set_toast("No friendly army within 110 km to merge (Shift-select two armies to rally & combine)", false);
                }
            }
        }
        if halt {
            let me = self.player();
            let mine: Vec<PursuitTarget> = self
                .selection
                .units()
                .into_iter()
                .filter(|&u| self.campaign.target_info(u).is_some_and(|i| i.0 == me))
                .collect();
            if !mine.is_empty() {
                self.apply_unit_action(UnitAction::HaltUnits(mine));
            }
        }
        if toggle_posture {
            let me = self.player();
            let mine: Vec<PursuitTarget> = self
                .selection
                .units()
                .into_iter()
                .filter(|&u| {
                    matches!(u, PursuitTarget::Army(_) | PursuitTarget::Fleet(_))
                        && self.campaign.target_info(u).is_some_and(|i| i.0 == me)
                })
                .collect();
            if !mine.is_empty() {
                let any_engage = mine
                    .iter()
                    .any(|&u| self.campaign.unit_posture(u) == Some(UnitPosture::Engage));
                let next = if any_engage { UnitPosture::Hold } else { UnitPosture::Engage };
                self.apply_unit_action(UnitAction::SetPosture(mine, next));
            }
        }
        if toggle_pause {
            self.toggle_pause_or_vote();
        }
        if deselect {
            if self.hud.settings_open {
                self.hud.settings_open = false;
            } else if self.hud.summary.open {
                self.hud.summary.open = false;
            } else if self.hud.tech_open {
                self.hud.tech_open = false;
            } else if self.hud.ledger_open {
                self.hud.ledger_open = false;
            } else if self.hud.road_from.is_some() {
                self.hud.road_from = None;
            } else {
                self.tool = Tool::Command;
                self.selection = Selection::None;
                self.box_select = None;
                self.ribbons_dirty = true;
            }
        }
        if report {
            self.request_report(ctx);
        }
    }

    fn surface_point(&self, lat: f32, lon: f32, lift: f32) -> Vec3 {
        let e = self.world.elev_at(lat, lon).clamp(0.0, 6500.0);
        latlon_to_unit(lat, lon) * (1.0 + RELIEF_LIFT * e / 6500.0 + lift)
    }

    #[inline]
    fn screen_with(&self, proj: &CameraProjector, lat: f32, lon: f32) -> Option<Pos2> {
        proj.project(self.surface_point(lat, lon, 0.004))
    }

    fn screen(&self, lat: f32, lon: f32, rect: Rect) -> Option<Pos2> {
        self.camera.project_to_screen(self.surface_point(lat, lon, 0.004), rect)
    }

    fn site_attack_status(
        &self,
        owner: usize,
        lat: f32,
        lon: f32,
        siege: f32,
        siege_by: Option<usize>,
    ) -> SiteAttackStatus {
        // Fast zero-alloc early exit for the 99% of sites that are calm.
        let max_dlat = (CAPTURE_KM / 111.2).to_radians() + 0.01;
        let has_attacker = self.campaign.armies.iter().any(|a| {
            !a.embarked
                && (a.lat - lat).abs() <= max_dlat
                && self.campaign.are_at_war(owner, a.owner)
                && great_circle_km(lat, lon, a.lat, a.lon) < CAPTURE_KM
        });
        if !has_attacker && siege <= 0.05 {
            return SiteAttackStatus::Calm;
        }
        let all_attackers: Vec<(usize, f32)> = self
            .campaign
            .armies
            .iter()
            .filter(|a| !a.embarked && (a.lat - lat).abs() <= max_dlat && self.campaign.are_at_war(owner, a.owner) && great_circle_km(lat, lon, a.lat, a.lon) < CAPTURE_KM)
            .map(|a| (a.owner, a.men_k))
            .collect();
        let all_defenders: Vec<usize> = self
            .campaign
            .armies
            .iter()
            .filter(|a| !a.embarked && (a.lat - lat).abs() <= max_dlat && self.campaign.is_friendly(owner, a.owner) && great_circle_km(lat, lon, a.lat, a.lon) < CAPTURE_KM)
            .map(|a| a.owner)
            .collect();
        let mut active_attackers: Vec<(usize, f32)> = all_attackers
            .iter()
            .copied()
            .filter(|&(att_owner, _)| !all_defenders.iter().any(|&def_owner| self.campaign.are_at_war(att_owner, def_owner)))
            .collect();
        let blocking_defenders = all_defenders
            .iter()
            .filter(|&&def_owner| all_attackers.iter().any(|&(att_owner, _)| self.campaign.are_at_war(att_owner, def_owner)))
            .count();

        if !all_attackers.is_empty() && active_attackers.is_empty() && blocking_defenders > 0 {
            let mut sorted = all_attackers;
            sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
            return SiteAttackStatus::Contested {
                attackers: sorted.len(),
                defenders: blocking_defenders,
                lead_attacker: sorted[0].0,
            };
        }
        if !active_attackers.is_empty() || siege > 0.05 {
            active_attackers.sort_by(|a, b| b.1.total_cmp(&a.1));
            let attacker = siege_by.or_else(|| active_attackers.first().map(|a| a.0)).unwrap_or(0);
            let field = self.snapshot.sample_land(lat, lon);
            let rate = if active_attackers.is_empty() {
                0.0
            } else if field[attacker.min(MAX_POLITIES - 1)] > field[owner.min(MAX_POLITIES - 1)] {
                3.0
            } else {
                1.0
            };
            return SiteAttackStatus::UnderSiege {
                attacker,
                attackers: active_attackers.len(),
                progress: siege,
                rate,
            };
        }
        SiteAttackStatus::Calm
    }

    /// Deterministically fan out stacked stationary units (and co-moving stacks
    /// of the same realm) while keeping moving units pinned to their true screen
    /// anchors so passing other ships/armies never visually slows or drags them.
    fn layout_units(&self, rect: Rect) -> Vec<UnitBadge> {
        let human = self.campaign.live_player();
        let c = &self.campaign;
        // Military fog: rival units only show while inside live vision.
        let seen = |owner: usize, lat: f32, lon: f32| human == Some(owner) || c.is_visible_to_player(lat, lon);
        let units = c
            .armies
            .iter()
            .map(|a| {
                (
                    PursuitTarget::Army(a.id),
                    UnitKind::Army,
                    a.id,
                    a.owner,
                    a.lat,
                    a.lon,
                    !a.waypoints.is_empty() && a.landing_penalty_days <= 0.0,
                    a.vel_km_per_day,
                    a.vel_bearing,
                )
            })
            .chain(c.fleets.iter().map(|f| {
                (
                    PursuitTarget::Fleet(f.id),
                    UnitKind::Fleet,
                    f.id,
                    f.owner,
                    f.lat,
                    f.lon,
                    !f.waypoints.is_empty(),
                    f.vel_km_per_day,
                    f.vel_bearing,
                )
            }))
            .chain(c.scouts.iter().map(|s| {
                (
                    PursuitTarget::Scout(s.id),
                    UnitKind::Scout,
                    s.id,
                    s.owner,
                    s.lat,
                    s.lon,
                    !s.waypoints.is_empty(),
                    s.vel_km_per_day,
                    s.vel_bearing,
                )
            }));
        let proj = self.camera.projector(rect);
        let mut badges: Vec<UnitBadge> = Vec::new();
        for (unit, kind, id, owner, lat, lon, moving, vel_km_per_day, vel_bearing) in units {
            if !seen(owner, lat, lon) {
                continue;
            }
            if let Some(sp) = self.screen_with(&proj, lat, lon) {
                badges.push(UnitBadge {
                    unit,
                    owner,
                    kind,
                    id,
                    anchor: sp,
                    pos: sp,
                    fanned: false,
                    moving,
                    vel_km_per_day,
                    vel_bearing,
                });
            }
        }

        let mut sites: Vec<Pos2> = Vec::new();
        for ci in &self.campaign.cities {
            if let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) {
                sites.push(sp);
            }
        }

        layout_unit_badges(&mut badges, &sites, human.unwrap_or(usize::MAX));
        badges
    }

    fn snap_order_site(&self, pos: Pos2, rect: Rect) -> Option<OrderSite> {
        let mut best: Option<(f32, OrderSite)> = None;
        for ci in &self.campaign.cities {
            if let Some(sp) = self.screen(ci.lat, ci.lon, rect) {
                let d = sp.distance(pos);
                if d <= SITE_SNAP_PX && best.as_ref().map_or(true, |b| d < b.0) {
                    best = Some((
                        d,
                        OrderSite {
                            name: ci.name.clone(),
                            screen: sp,
                            land: (ci.lat, ci.lon),
                            water: ci.water_pos(),
                        },
                    ));
                }
            }
        }
        best.map(|(_, s)| s)
    }

    fn hits_at(&self, pos: Pos2, rect: Rect, badges: &[UnitBadge]) -> Vec<(f32, Selection)> {
        let mut hits: Vec<(f32, Selection)> = Vec::new();
        for b in badges {
            let d = b.pos.distance(pos);
            if d <= PICK_PX {
                hits.push((d, b.selection()));
            }
        }
        for c in &self.campaign.cities {
            if let Some(sp) = self.screen(c.lat, c.lon, rect) {
                let d = sp.distance(pos);
                if d <= PICK_PX {
                    hits.push((d, Selection::City(c.id)));
                }
            }
        }
        for g in self.campaign.ghost_contacts() {
            if let Some(sp) = self.screen(g.lat, g.lon, rect) {
                let d = sp.distance(pos);
                if d <= PICK_PX {
                    // Ghosts rank behind live markers at the same spot.
                    hits.push((d + 4.0, Selection::Contact(g.entity_id)));
                }
            }
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        hits
    }

    fn pick(&self, pos: Pos2, rect: Rect) -> Selection {
        let badges = self.layout_units(rect);
        let hits = self.hits_at(pos, rect, &badges);
        if hits.is_empty() {
            return Selection::None;
        }
        if hits.len() > 1 {
            if let Some(cur) = hits.iter().position(|(_, s)| *s == self.selection) {
                return hits[(cur + 1) % hits.len()].1.clone();
            }
        }
        hits[0].1.clone()
    }

    fn finish_box_select(&mut self, box_rect: Rect, badges: &[UnitBadge]) {
        if self.is_observer() {
            return;
        }
        let me = self.player();
        let units: Vec<PursuitTarget> = badges
            .iter()
            .filter(|b| b.owner == me && (box_rect.contains(b.pos) || box_rect.contains(b.anchor)))
            .map(|b| b.unit)
            .collect();
        self.selection = Selection::from_units(units.clone());
        self.ribbons_dirty = true;
        let msg = summarize_unit_counts(&units);
        let r = Ok(if units.is_empty() { "None".to_string() } else { format!("Selected {msg}") });
        self.log_action("box_select", self.hover, &r);
        if !units.is_empty() {
            self.set_toast(format!("Selected {msg}"), true);
        }
    }

    fn primary_click(&mut self, pos: Pos2, rect: Rect, shift: bool) {
        let obs = self.is_observer();
        let me = self.player();
        if self.campaign.awaiting_capital {
            if let Some((lat, lon)) = self.hover {
                if self.is_mp() {
                    let res = match &mut self.net {
                        NetSession::Host(h) => h
                            .local_submit_pin(&mut self.campaign, &self.world, lat, lon)
                            .map(|_| "Capital pin placed — click Ready when set".to_string()),
                        NetSession::Client(cl) => cl
                            .submit_placement_pin(lat, lon)
                            .map(|_| "Capital pin sent — click Ready when set".to_string()),
                        NetSession::Offline => unreachable!(),
                    };
                    match res {
                        Ok(m) => self.set_toast(m, true),
                        Err(e) => self.set_toast(e, false),
                    }
                    return;
                }
                let r = self
                    .dispatch_command(CommandAction::FoundCustomCapital { lat, lon })
                    .map(|ack| ack.message);
                self.log_action("found_capital", Some((lat, lon)), &r);
                match r {
                    Ok(_) => {
                        self.paused = !obs;
                        self.prev_paused = self.paused;
                        self.needs_warmup = true;
                        self.ribbons_dirty = true;
                        if obs {
                            self.set_toast("AI realms seeded — watching battle unfold", true);
                        } else {
                            self.set_toast("Capital founded — paused, press Space or ▶ to begin", true);
                        }
                    }
                    Err(e) => self.set_toast(e, false),
                }
            }
            return;
        }
        if obs {
            self.selection = self.pick(pos, rect);
            self.ribbons_dirty = true;
            return;
        }
        if self.tool == Tool::Command {
            let badges = self.layout_units(rect);
            let hits = self.hits_at(pos, rect, &badges);
            if shift {
                // Shift-click toggles a friendly unit in/out of the current selection.
                if let Some(unit) = hits
                    .iter()
                    .filter_map(|(_, s)| s.unit())
                    .find(|&u| self.campaign.target_info(u).is_some_and(|i| i.0 == me))
                {
                    let c = &self.campaign;
                    self.selection.toggle_player_unit(unit, |u| c.target_info(u).is_some_and(|i| i.0 == me));
                    self.ribbons_dirty = true;
                    let r = Ok(format!("{:?}", self.selection));
                    self.log_action("select", self.hover, &r);
                    return;
                }
            } else {
                // Double-clicking a friendly unit grabs all nearby friendly units of the same kind on screen.
                if let Some(unit) = hits
                    .iter()
                    .filter_map(|(_, s)| s.unit())
                    .find(|&u| self.campaign.target_info(u).is_some_and(|i| i.0 == me))
                {
                    let now = Instant::now();
                    let is_dbl = self.last_click.is_some_and(|(t, prev_u, prev_pos)| {
                        prev_u == unit && now.duration_since(t).as_secs_f32() <= 0.38 && prev_pos.distance(pos) <= 14.0
                    });
                    if is_dbl {
                        self.last_click = None;
                        if let Some((_, la, lo, _, _)) = self.campaign.target_info(unit) {
                            let kind = unit_kind_of(unit);
                            let nearby: Vec<PursuitTarget> = badges
                                .iter()
                                .filter(|b| b.owner == me && b.kind == kind)
                                .filter(|b| {
                                    self.campaign
                                        .target_info(b.unit)
                                        .is_some_and(|(_, ula, ulo, _, _)| great_circle_km(la, lo, ula, ulo) <= 800.0)
                                })
                                .map(|b| b.unit)
                                .collect();
                            self.selection = Selection::from_units(nearby.clone());
                            self.ribbons_dirty = true;
                            let msg = summarize_unit_counts(&nearby);
                            let r = Ok(format!("Selected {msg}"));
                            self.log_action("select_nearby", self.hover, &r);
                            if nearby.len() > 1 {
                                self.set_toast(format!("Selected {msg} nearby"), true);
                            }
                            return;
                        }
                    } else {
                        self.last_click = Some((now, unit, pos));
                    }
                } else {
                    self.last_click = None;
                }
            }
            self.selection = self.pick(pos, rect);
            self.ribbons_dirty = true;
            let r = Ok(format!("{:?}", self.selection));
            self.log_action("select", self.hover, &r);
            return;
        }
        let Some((lat, lon)) = self.hover else { return };
        let r = match self.tool {
            Tool::FoundCity => self
                .dispatch_command(CommandAction::FoundCity { lat, lon })
                .map(|ack| {
                    if let AckPayload::CityFounded { city_id, .. } = ack.payload {
                        self.selection = Selection::City(city_id);
                    }
                    ack.message
                }),
            Tool::RaiseArmy => self
                .dispatch_command(CommandAction::RaiseArmy { lat, lon })
                .map(|ack| {
                    if let AckPayload::ArmyRaised { army_id } = ack.payload {
                        self.selection = Selection::Army(army_id);
                    }
                    ack.message
                }),
            Tool::BuildFleet => self
                .dispatch_command(CommandAction::BuildFleet { lat, lon })
                .map(|ack| {
                    if let AckPayload::FleetBuilt { fleet_id } = ack.payload {
                        self.selection = Selection::Fleet(fleet_id);
                    }
                    ack.message
                }),
            Tool::RaiseScout => self
                .dispatch_command(CommandAction::RaiseScout { lat, lon })
                .map(|ack| {
                    if let AckPayload::ScoutRaised { scout_id } = ack.payload {
                        self.selection = Selection::Scout(scout_id);
                    }
                    ack.message
                }),
            Tool::BuildRoad => {
                let Some(tier) = self.campaign.polity_effects(me).max_road_tier else {
                    self.set_toast("Research Imperial Highways [T] to build Roads", false);
                    return;
                };
                let mut best: Option<(f32, SiteRef, String)> = None;
                let eligible = |owner: usize| -> bool {
                    if self.hud.road_from.is_none() {
                        owner == me
                    } else {
                        !self.campaign.are_at_war(me, owner)
                    }
                };
                for ci in &self.campaign.cities {
                    if eligible(ci.owner) {
                        let d = great_circle_km(lat, lon, ci.lat, ci.lon);
                        if d <= 120.0 && best.as_ref().map_or(true, |b| d < b.0) {
                            best = Some((d, SiteRef::City(ci.id), ci.name.clone()));
                        }
                    }
                }
                let Some((_, clicked, cname)) = best else {
                    let msg = if self.hud.road_from.is_none() {
                        "Click one of your own Cities to start a Road/Rail"
                    } else {
                        "Click a domestic, allied, or peaceful City to connect"
                    };
                    self.set_toast(msg, false);
                    return;
                };
                if let Some(from) = self.hud.road_from {
                    if from == clicked {
                        self.hud.road_from = None;
                        self.set_toast("Road origin cleared", true);
                        return;
                    }
                    let res = self
                        .dispatch_command(CommandAction::BuildRoad { from, to: clicked, tier })
                        .map(|ack| ack.message);
                    self.log_action("build_road", Some((lat, lon)), &res);
                    match res {
                        Ok(msg) => {
                            self.hud.road_from = Some(clicked);
                            self.ribbons_dirty = true;
                            self.set_toast(msg, true);
                        }
                        Err(e) => self.set_toast(e, false),
                    }
                    return;
                } else {
                    self.hud.road_from = Some(clicked);
                    self.set_toast(format!("{} origin: {cname} — click a destination City", tier.label()), true);
                    return;
                }
            }
            Tool::Command => return,
        };
        let action = match self.tool {
            Tool::FoundCity => "found_city",
            Tool::RaiseArmy => "raise_army",
            Tool::BuildFleet => "build_fleet",
            Tool::RaiseScout => "raise_scout",
            Tool::BuildRoad => "build_road",
            Tool::Command => "command",
        };
        self.log_action(action, Some((lat, lon)), &r);
        match r {
            Ok(msg) => {
                self.sources_dirty = true;
                self.ribbons_dirty = true;
                self.set_toast(msg, true);
            }
            Err(e) => self.set_toast(e, false),
        }
    }

    fn secondary_click(&mut self, click_pos: Option<Pos2>, rect: Rect, overland: bool) {
        if self.is_observer() {
            return;
        }
        let Some((lat, lon)) = self.hover else { return };
        let me = self.player();
        let all_units = self.selection.units();
        let own_units: Vec<PursuitTarget> = all_units
            .iter()
            .copied()
            .filter(|&u| self.campaign.target_info(u).is_some_and(|i| i.0 == me))
            .collect();
        if own_units.is_empty() {
            let err = if !all_units.is_empty() {
                "That unit is not yours to command".to_string()
            } else {
                "Select one or more of your Armies, Fleets or Scouts first (tool [1])".to_string()
            };
            let r: Result<String, String> = Err(err.clone());
            self.log_action("order", Some((lat, lon)), &r);
            self.set_toast(err, false);
            return;
        }
        // Right-clicking a visible rival unit with ours selected: all compatible selected units pursue it.
        if let Some(pos) = click_pos {
            let badges = self.layout_units(rect);
            let quarry = self
                .hits_at(pos, rect, &badges)
                .into_iter()
                .filter_map(|(_, sel)| sel.unit())
                .find(|t| self.campaign.target_info(*t).is_some_and(|i| i.0 != me));
            if let Some(target) = quarry {
                let mut ok_units: Vec<PursuitTarget> = Vec::new();
                let mut first_ok: Option<String> = None;
                let mut first_err: Option<String> = None;
                for &unit in &own_units {
                    let res = self
                        .dispatch_command(CommandAction::OrderPursue { unit, target, overland })
                        .map(|ack| ack.message);
                    match res {
                        Ok(m) => {
                            ok_units.push(unit);
                            if first_ok.is_none() {
                                first_ok = Some(m);
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                let r = if !ok_units.is_empty() {
                    if own_units.len() == 1 {
                        Ok(first_ok.unwrap())
                    } else {
                        let qname = self.campaign.target_info(target).map_or("target", |i| i.3);
                        let via = if overland && ok_units.iter().any(|u| !matches!(u, PursuitTarget::Fleet(_))) {
                            " overland"
                        } else {
                            ""
                        };
                        Ok(format!("{} pursue {qname}{via}", summarize_unit_counts(&ok_units)))
                    }
                } else {
                    Err(first_err.unwrap_or_else(|| "Cannot pursue target".to_string()))
                };
                self.log_action(if overland { "pursue_overland" } else { "pursue" }, Some((lat, lon)), &r);
                match r {
                    Ok(m) => {
                        self.ribbons_dirty = true;
                        self.set_toast(m, true);
                    }
                    Err(e) => self.set_toast(e, false),
                }
                return;
            }
        }
        // Right-clicking on or near a City or Port snaps movement orders straight into its center.
        let snapped_site = click_pos.and_then(|pos| self.snap_order_site(pos, rect));
        let land_goal = snapped_site.as_ref().map_or((lat, lon), |s| s.land);
        let sea_goal = snapped_site.as_ref().and_then(|s| s.water).unwrap_or((lat, lon));
        let site_label = snapped_site.as_ref().map(|s| s.name.as_str());

        // Single-unit move keeps the exact classic message; group move issues orders to every selected unit.
        if own_units.len() == 1 {
            let unit = own_units[0];
            let (log_ll, r) = match unit {
                PursuitTarget::Army(id) => {
                    let t = Instant::now();
                    let ord = self.dispatch_command(CommandAction::OrderArmy {
                        army_id: id,
                        lat: land_goal.0,
                        lon: land_goal.1,
                        overland,
                    });
                    let res = ord.map(|_| {
                        let a = self.campaign.army(id).unwrap();
                        let sea = a.waypoints.iter().any(|w| w.2);
                        let dest = site_label.map_or_else(String::new, |s| format!(" to {s}"));
                        let verb = if overland {
                            "marches overland"
                        } else if sea {
                            "embarks for an amphibious landing"
                        } else {
                            "marches"
                        };
                        format!("{} {}{} (route {:.0} ms)", a.name, verb, dest, t.elapsed().as_secs_f32() * 1000.0)
                    });
                    (land_goal, res)
                }
                PursuitTarget::Fleet(id) => {
                    let res = self
                        .dispatch_command(CommandAction::OrderFleet {
                            fleet_id: id,
                            lat: sea_goal.0,
                            lon: sea_goal.1,
                        })
                        .map(|_| {
                            let f = self.campaign.fleet(id).unwrap();
                            if let Some(site) = snapped_site.as_ref().filter(|s| s.water.is_some()) {
                                format!("{} sails to {}", f.name, site.name)
                            } else {
                                format!("{} sets sail", f.name)
                            }
                        });
                    (sea_goal, res)
                }
                PursuitTarget::Scout(id) => {
                    let ord = self.dispatch_command(CommandAction::OrderScout {
                        scout_id: id,
                        lat: land_goal.0,
                        lon: land_goal.1,
                        overland,
                    });
                    let res = ord.map(|_| {
                        let s = self.campaign.scout(id).unwrap();
                        let sea = s.waypoints.iter().any(|w| w.2);
                        let dest = site_label.map_or_else(String::new, |n| format!(" to {n}"));
                        let verb = if overland {
                            "ride overland"
                        } else if sea {
                            "take to the boats"
                        } else {
                            "ride out"
                        };
                        format!("{} {}{}", s.name, verb, dest)
                    });
                    (land_goal, res)
                }
            };
            let action = match unit {
                PursuitTarget::Army(_) if overland => "order_army_overland",
                PursuitTarget::Army(_) => "order_army",
                PursuitTarget::Fleet(_) => "order_fleet",
                PursuitTarget::Scout(_) if overland => "order_scout_overland",
                PursuitTarget::Scout(_) => "order_scout",
            };
            self.log_action(action, Some(log_ll), &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
            return;
        }

        // Multi-unit order.
        let mut moved: Vec<PursuitTarget> = Vec::new();
        let mut failed = 0usize;
        let mut first_err: Option<String> = None;
        for &unit in &own_units {
            let cmd = match unit {
                PursuitTarget::Army(id) => CommandAction::OrderArmy {
                    army_id: id,
                    lat: land_goal.0,
                    lon: land_goal.1,
                    overland,
                },
                PursuitTarget::Fleet(id) => CommandAction::OrderFleet {
                    fleet_id: id,
                    lat: sea_goal.0,
                    lon: sea_goal.1,
                },
                PursuitTarget::Scout(id) => CommandAction::OrderScout {
                    scout_id: id,
                    lat: land_goal.0,
                    lon: land_goal.1,
                    overland,
                },
            };
            match self.dispatch_command(cmd) {
                Ok(_) => moved.push(unit),
                Err(e) => {
                    failed += 1;
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        let r = if !moved.is_empty() {
            let dest = site_label.map_or_else(String::new, |s| format!(" to {s}"));
            let via = if overland && moved.iter().any(|u| !matches!(u, PursuitTarget::Fleet(_))) {
                " overland"
            } else {
                ""
            };
            let mut msg = format!("{} ordered{via}{dest}", summarize_unit_counts(&moved));
            if failed > 0 {
                msg.push_str(&format!(" ({failed} could not reach)"));
            }
            Ok(msg)
        } else {
            Err(first_err.unwrap_or_else(|| "No route for selected units".to_string()))
        };
        self.log_action(if overland { "order_group_overland" } else { "order_group" }, Some(land_goal), &r);
        match r {
            Ok(m) => {
                self.ribbons_dirty = true;
                self.set_toast(m, true);
            }
            Err(e) => self.set_toast(e, false),
        }
    }

    /// Disband / decommission / merge, logged to `events.jsonl`.
    fn apply_unit_action(&mut self, act: UnitAction) {
        if self.is_observer() {
            return;
        }
        let (action, at, r) = match act {
            UnitAction::DisbandArmy(id) => {
                let at = self.campaign.army(id).map(|a| (a.lat, a.lon));
                let r = self
                    .dispatch_command(CommandAction::DisbandArmy { army_id: id })
                    .map(|ack| ack.message);
                ("disband_army", at, r)
            }
            UnitAction::DisbandFleet(id) => {
                let at = self.campaign.fleet(id).map(|f| (f.lat, f.lon));
                let r = self
                    .dispatch_command(CommandAction::DisbandFleet { fleet_id: id })
                    .map(|ack| ack.message);
                ("disband_fleet", at, r)
            }
            UnitAction::DisbandScout(id) => {
                let at = self.campaign.scout(id).map(|s| (s.lat, s.lon));
                let r = self
                    .dispatch_command(CommandAction::DisbandScout { scout_id: id })
                    .map(|ack| ack.message);
                ("disband_scout", at, r)
            }
            UnitAction::Merge(into, other) => {
                let at = self.campaign.army(into).map(|a| (a.lat, a.lon));
                let r = self
                    .dispatch_command(CommandAction::MergeArmy { into, other })
                    .map(|ack| ack.message);
                ("merge_army", at, r)
            }
            UnitAction::SplitArmies(ref ids) => {
                let at = ids.first().and_then(|&id| self.campaign.army(id)).map(|a| (a.lat, a.lon));
                let mut created: Vec<PursuitTarget> = Vec::new();
                let mut first_msg: Option<String> = None;
                let mut first_err: Option<String> = None;
                for &id in ids {
                    match self.dispatch_command(CommandAction::SplitArmy { army_id: id, frac: 0.5 }) {
                        Ok(ack) => {
                            if let AckPayload::ArmySplit { new_army_id } = ack.payload {
                                created.push(PursuitTarget::Army(new_army_id));
                            }
                            if first_msg.is_none() {
                                first_msg = Some(ack.message);
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                let r = if !created.is_empty() {
                    self.selection = Selection::from_units(created.clone());
                    if created.len() == 1 {
                        Ok(first_msg.unwrap())
                    } else {
                        Ok(format!("Split {} armies — {} new detachments selected", created.len(), created.len()))
                    }
                } else {
                    Err(first_err.unwrap_or_else(|| "Cannot split selected army".to_string()))
                };
                ("split_army", at, r)
            }
            UnitAction::CombineArmies(ref ids) => {
                let at = ids.first().and_then(|&id| self.campaign.army(id)).map(|a| (a.lat, a.lon));
                let r = self
                    .dispatch_command(CommandAction::CombineArmies { army_ids: ids.clone() })
                    .map(|ack| {
                        if let AckPayload::ArmiesCombined { survivors, .. } = ack.payload {
                            self.selection = Selection::from_units(survivors.into_iter().map(PursuitTarget::Army));
                        }
                        ack.message
                    });
                ("combine_armies", at, r)
            }
            UnitAction::HaltUnits(ref units) => {
                let at = units.first().and_then(|&u| self.campaign.target_info(u)).map(|i| (i.1, i.2));
                let mut halted = 0usize;
                for &u in units {
                    if let Ok(ack) = self.dispatch_command(CommandAction::HaltUnit { unit: u }) {
                        if matches!(ack.payload, AckPayload::Changed(true)) {
                            halted += 1;
                        }
                    }
                }
                let r = if halted > 0 {
                    Ok(format!("Halted {halted} {}", if halted == 1 { "unit" } else { "units" }))
                } else {
                    Ok("Already holding position".to_string())
                };
                ("halt_units", at, r)
            }
            UnitAction::SetPosture(ref units, posture) => {
                let at = units.first().and_then(|&u| self.campaign.target_info(u)).map(|i| (i.1, i.2));
                let mut changed = 0usize;
                let mut eligible = 0usize;
                for &u in units {
                    if let Ok(ack) = self.dispatch_command(CommandAction::SetUnitPosture { unit: u, posture }) {
                        eligible += 1;
                        if matches!(ack.payload, AckPayload::Changed(true)) {
                            changed += 1;
                        }
                    }
                }
                let lbl = posture.label();
                let r = if changed > 0 {
                    Ok(format!(
                        "{changed} {} set to {lbl} posture",
                        if changed == 1 { "unit" } else { "units" }
                    ))
                } else if eligible > 0 {
                    Ok(format!("Already in {lbl} posture"))
                } else {
                    Err("Select an Army or Fleet to change posture".to_string())
                };
                ("set_posture", at, r)
            }
        };
        self.log_action(action, at, &r);
        match r {
            Ok(m) => {
                if matches!(act, UnitAction::DisbandArmy(_) | UnitAction::DisbandFleet(_) | UnitAction::DisbandScout(_)) {
                    self.selection = Selection::None;
                }
                self.sources_dirty = true;
                self.ribbons_dirty = true;
                self.set_toast(m, true);
            }
            Err(e) => self.set_toast(e, false),
        }
    }

    // ---- Camera focus -------------------------------------------------------

    fn focus_on(&mut self, lat: f32, lon: f32) {
        self.hud.camera_target = Some((lat.clamp(-1.45, 1.45), lon));
    }

    fn focus_on_with_dist(&mut self, lat: f32, lon: f32, dist: f32) {
        self.hud.camera_target = Some((lat.clamp(-1.45, 1.45), lon));
        self.hud.camera_dist_target = Some(dist.clamp(1.0 + natural_frontiers::continuum_globe::MIN_CAMERA_ALT, 3.8));
    }

    fn step_camera_focus(&mut self, dt: f32) {
        let k = 1.0 - (-8.5 * dt).exp();
        if let Some((tlat, tlon)) = self.hud.camera_target {
            let dlat = tlat - self.camera.lat;
            let mut dlon = tlon - self.camera.lon;
            if dlon > std::f32::consts::PI {
                dlon -= std::f32::consts::TAU;
            } else if dlon < -std::f32::consts::PI {
                dlon += std::f32::consts::TAU;
            }
            if dlat.abs() < 0.002 && dlon.abs() < 0.002 {
                self.camera.lat = tlat;
                self.camera.lon = tlon;
                self.hud.camera_target = None;
            } else {
                self.camera.lat = (self.camera.lat + dlat * k).clamp(-1.48, 1.48);
                self.camera.lon += dlon * k;
                if self.camera.lon > std::f32::consts::PI {
                    self.camera.lon -= std::f32::consts::TAU;
                } else if self.camera.lon < -std::f32::consts::PI {
                    self.camera.lon += std::f32::consts::TAU;
                }
            }
        }
        if let Some(tdist) = self.hud.camera_dist_target {
            let dd = tdist - self.camera.distance;
            if dd.abs() < 0.004 {
                self.camera.distance = tdist;
                self.hud.camera_dist_target = None;
            } else {
                self.camera.distance += dd * k;
            }
        }
    }

    // ---- UI -----------------------------------------------------------------

    fn top_bar(&mut self, ctx: &egui::Context) {
        let mut do_save = false;
        let mut do_report = false;
        let mut do_resign = false;
        let mut open_scenarios = false;
        let mut restart_same = false;
        let mut load_path: Option<PathBuf> = None;
        let mut start_theater: Option<&'static str> = None;
        let mut next_era: Option<Era> = None;
        let mut focus_site: Option<(f32, f32, Option<Selection>)> = None;
        let mut do_enter_observer = false;
        let mut do_take_command: Option<usize> = None;

        let obs = self.is_observer();
        let me = self.player();
        // Precompute crisp strategic alerts for the player (skipped in Observer Mode).
        let mut sieges: Vec<(f32, f32, Selection, String)> = Vec::new();
        let mut pending_props: Vec<(String, ProposalKind)> = Vec::new();
        let mut choked_lanes: Vec<(f32, f32, f32)> = Vec::new();
        let (mut armies_n, mut fleets_n, mut scouts_n) = (0usize, 0usize, 0usize);
        if !obs {
            for ci in self.campaign.cities.iter().filter(|c| c.owner == me) {
                if !matches!(
                    self.site_attack_status(ci.owner, ci.lat, ci.lon, ci.siege, ci.siege_by),
                    SiteAttackStatus::Calm
                ) {
                    sieges.push((ci.lat, ci.lon, Selection::City(ci.id), ci.name.clone()));
                }
            }
            pending_props = self
                .campaign
                .proposals
                .iter()
                .filter(|p| p.to == me)
                .map(|p| (self.campaign.polity_name(p.from).to_string(), p.kind))
                .collect();
            choked_lanes = self
                .campaign
                .lanes
                .iter()
                .filter(|l| (l.owner == me || l.partner_owner == Some(me)) && l.throughput < 0.60)
                .filter_map(|l| l.min_security_pos.map(|(la, lo)| (la, lo, l.throughput)))
                .collect();
            armies_n = self.campaign.armies.iter().filter(|a| a.owner == me).count();
            fleets_n = self.campaign.fleets.iter().filter(|f| f.owner == me).count();
            scouts_n = self.campaign.scouts.iter().filter(|s| s.owner == me).count();
        }
        // Precompute world stats & live action spots for Observer Mode.
        let mut obs_wars: Vec<(usize, usize)> = Vec::new();
        let mut obs_hotspots: Vec<(f32, f32, Option<Selection>, String)> = Vec::new();
        let mut obs_leader: Option<(usize, usize)> = None;
        let mut obs_alive = 0usize;
        let obs_total = self.campaign.polities.len();
        if obs {
            let n = obs_total;
            let mut city_counts = vec![0usize; n];
            for ci in &self.campaign.cities {
                if let Some(cnt) = city_counts.get_mut(ci.owner) {
                    *cnt += 1;
                }
                if ci.siege > 0.0 && ci.siege_by.is_some() {
                    obs_hotspots.push((ci.lat, ci.lon, Some(Selection::City(ci.id)), format!("Siege of {}", ci.name)));
                }
            }
            let mut recent_pulses: Vec<&natural_frontiers::campaign::BattlePulse> =
                self.campaign.pulses.iter().collect();
            recent_pulses.sort_by(|a, b| a.age.total_cmp(&b.age));
            for bp in recent_pulses.into_iter().take(12) {
                let kind = if bp.is_naval { "Naval battle" } else { "Field battle" };
                obs_hotspots.push((bp.lat, bp.lon, None, kind.to_string()));
            }
            for i in 0..n {
                if self.campaign.polities[i].alive {
                    obs_alive += 1;
                    for j in (i + 1)..n {
                        if self.campaign.polities[j].alive && self.campaign.are_at_war(i, j) {
                            obs_wars.push((i, j));
                        }
                    }
                }
            }
            obs_leader = (0..n)
                .filter(|&i| self.campaign.polities[i].alive)
                .max_by(|&a, &b| {
                    city_counts[a]
                        .cmp(&city_counts[b])
                        .then_with(|| self.campaign.polities[a].land_mass.total_cmp(&self.campaign.polities[b].land_mass))
                })
                .map(|pid| (pid, city_counts[pid]));
            if obs_hotspots.is_empty() {
                for &(a, b) in obs_wars.iter().take(8) {
                    if let Some(cap) = self.campaign.cities.iter().find(|c| c.owner == a && c.is_capital) {
                        obs_hotspots.push((
                            cap.lat,
                            cap.lon,
                            Some(Selection::City(cap.id)),
                            format!("{} vs {}", self.campaign.polity_name(a), self.campaign.polity_name(b)),
                        ));
                    }
                }
            }
        }

        let top_h = (42.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).max(38.0);
        egui::TopBottomPanel::top("top")
            .exact_height(top_h)
            .frame(
                egui::Frame::none()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.0, BRASS_DIM))
                    .inner_margin(egui::Margin::symmetric(12.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // Left: Observer header OR Realm crest + economy & manpower pills.
                    if obs {
                        pill_frame(BRASS).show(ui, |ui| {
                            ui.label(RichText::new("OBSERVER").small().strong().color(BRASS));
                        });
                        ui.label(
                            RichText::new(&self.theater)
                                .strong()
                                .size(self.settings.ui_pt(14.5))
                                .color(TEXT_HEAD),
                        );
                        let top_era = self
                            .campaign
                            .polities
                            .iter()
                            .enumerate()
                            .filter(|(_, p)| p.alive)
                            .map(|(i, _)| self.campaign.polity_era(i))
                            .max_by_key(|e| e.index())
                            .unwrap_or(self.era);
                        let era_short = match top_era {
                            Era::Ancient => "Ancient",
                            Era::Napoleonic => "Napoleonic",
                            Era::Rail => "Rail Age",
                            Era::Modern => "Modern",
                        };
                        ui.label(RichText::new(era_short).small().color(BRASS));
                        ui.add_space(4.0);

                        if obs_total > 0 {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("{obs_alive}/{obs_total} Powers"))
                                            .small()
                                            .monospace()
                                            .color(TEXT_HEAD),
                                    )
                                    .fill(PILL_BG)
                                    .stroke(Stroke::new(1.0, EDGE_DIM)),
                                )
                                .on_hover_text("Living AI realms — click to open Great Powers [L]")
                                .clicked()
                            {
                                self.hud.ledger_open = true;
                                self.hud.ledger_tab = LedgerTab::Powers;
                            }

                            let war_n = obs_wars.len();
                            let war_col = if war_n > 0 { Color32::from_rgb(255, 165, 130) } else { TEXT_DIM };
                            let war_stroke = if war_n > 0 { BAD } else { EDGE_DIM };
                            let war_btn = ui.add(
                                egui::Button::new(
                                    RichText::new(format!("{war_n} War{}", if war_n == 1 { "" } else { "s" }))
                                        .small()
                                        .strong()
                                        .color(war_col),
                                )
                                .fill(if war_n > 0 {
                                    Color32::from_rgba_unmultiplied(110, 32, 32, 180)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(1.0, war_stroke)),
                            );
                            if war_btn.clicked() {
                                self.hud.ledger_open = true;
                                self.hud.ledger_tab = LedgerTab::Diplomacy;
                            }
                            war_btn.on_hover_ui(|ui| {
                                ui.label(RichText::new("ACTIVE WARS  [D]").small().strong().color(BRASS));
                                if obs_wars.is_empty() {
                                    ui.label(RichText::new("All realms are currently at peace.").small().color(TEXT_DIM));
                                } else {
                                    for &(a, b) in obs_wars.iter().take(10) {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} vs {}",
                                                self.campaign.polity_name(a),
                                                self.campaign.polity_name(b)
                                            ))
                                            .small()
                                            .color(TEXT_BODY),
                                        );
                                    }
                                    if obs_wars.len() > 10 {
                                        ui.label(RichText::new(format!("…and {} more", obs_wars.len() - 10)).small().color(TEXT_DIM));
                                    }
                                }
                            });

                            if let Some((lid, lcities)) = obs_leader {
                                let lp = &self.campaign.polities[lid];
                                let lcol = c32(lighten(lp.color, 0.35), 1.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(format!("#1 {} ({lcities}c)", lp.name))
                                                .small()
                                                .strong()
                                                .color(lcol),
                                        )
                                        .fill(PILL_BG)
                                        .stroke(Stroke::new(1.0, c32(lp.color, 0.65))),
                                    )
                                    .on_hover_text("Current leading power — click to pan to capital")
                                    .clicked()
                                {
                                    if let Some(cap) = self.campaign.cities.iter().find(|c| c.owner == lid && c.is_capital) {
                                        focus_site = Some((cap.lat, cap.lon, Some(Selection::City(cap.id))));
                                    }
                                }
                            }

                            let has_action = !obs_hotspots.is_empty();
                            let act_btn = ui.add_enabled(
                                has_action,
                                egui::Button::new(
                                    RichText::new("Next Front")
                                        .small()
                                        .strong()
                                        .color(if has_action { TEXT_HEAD } else { TEXT_DIM }),
                                )
                                .fill(if has_action {
                                    Color32::from_rgba_unmultiplied(146, 114, 48, 155)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(1.0, if has_action { BRASS } else { EDGE_DIM })),
                            );
                            if act_btn
                                .on_hover_text("Cycle camera through live sieges, battles, and active fronts")
                                .on_disabled_hover_text("No active battles or sieges yet")
                                .clicked()
                            {
                                let idx = self.hud.action_cycle % obs_hotspots.len();
                                self.hud.action_cycle = self.hud.action_cycle.wrapping_add(1);
                                let (la, lo, ref sel, ref label) = obs_hotspots[idx];
                                focus_site = Some((la, lo, sel.clone()));
                                self.set_toast(label.clone(), true);
                            }

                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Tech")
                                            .small()
                                            .strong()
                                            .color(Color32::from_rgb(172, 224, 255)),
                                    )
                                    .fill(if self.hud.tech_open {
                                        Color32::from_rgba_unmultiplied(46, 86, 126, 225)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if self.hud.tech_open { BRASS } else { EDGE_DIM })),
                                )
                                .on_hover_text("Inspect any realm's technology tree [T]")
                                .clicked()
                            {
                                self.hud.tech_open = !self.hud.tech_open;
                            }
                        }
                    } else if let Some(p) = self.campaign.player() {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter().rect_filled(r, 3.0, c32(p.color, 1.0));
                        ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, BRASS));
                        ui.label(RichText::new(&p.name).strong().size(self.settings.ui_pt(15.0)).color(TEXT_HEAD));
                        let my_era = self.campaign.polity_era(me);
                        let era_short = match my_era {
                            Era::Ancient => "Ancient",
                            Era::Napoleonic => "Napoleonic",
                            Era::Rail => "Rail Age",
                            Era::Modern => "Modern",
                        };
                        ui.label(RichText::new(era_short).small().color(BRASS));
                        ui.add_space(4.0);

                        // Treasury pill (full breakdown on hover).
                        let net_col = if p.net_income >= 0.0 { GOOD } else { BAD };
                        let treas_border = if p.net_income < 0.0 { BAD } else { EDGE_DIM };
                        pill_frame(treas_border)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.label(
                                        RichText::new(format!("{:.0}g", p.treasury))
                                            .strong()
                                            .monospace()
                                            .color(Color32::from_rgb(245, 214, 120)),
                                    );
                                    ui.label(
                                        RichText::new(format!("{:+.2}/d", p.net_income))
                                            .small()
                                            .monospace()
                                            .color(net_col),
                                    );
                                });
                            })
                            .response
                            .on_hover_ui(|ui| {
                                ui.label(RichText::new("TREASURY & BUDGET").small().strong().color(BRASS));
                                ui.label(RichText::new(format!("Harvest:  +{:.2}/day", p.harvest_income)).small().color(GOOD));
                                ui.label(RichText::new(format!("Trade:    +{:.2}/day", p.trade_income)).small().color(GOOD));
                                let taxes = p.gross_income - p.harvest_income - p.trade_income;
                                ui.label(RichText::new(format!("Taxes:    +{taxes:.2}/day")).small().color(GOOD));
                                ui.label(RichText::new(format!("Upkeep:   -{:.2}/day", p.upkeep)).small().color(BAD));
                                if p.admin_cost > 0.005 {
                                    ui.label(
                                        RichText::new(format!("Governing: -{:.2}/day (grows with income)", p.admin_cost))
                                            .small()
                                            .color(BAD),
                                    );
                                }
                                if p.graft > 0.005 {
                                    ui.label(
                                        RichText::new(format!("Graft:    -{:.2}/day (idle gold leaks away: spend it)", p.graft))
                                            .small()
                                            .color(WARN),
                                    );
                                }
                                ui.separator();
                                ui.label(RichText::new(format!("Net:      {:+.2}/day", p.net_income)).small().strong().color(net_col));
                                ui.label(
                                    RichText::new(format!("Territory: {:.0}k km² land  •  {:.0}k km² sea", p.land_mass, p.sea_mass))
                                        .small()
                                        .color(TEXT_DIM),
                                );
                            });

                        // Manpower pill (full levy breakdown on hover).
                        let health = p.manpower_health();
                        let hcol = health_color(health);
                        pill_frame(EDGE_DIM)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.label(RichText::new("Levies").small().color(TEXT_DIM));
                                    ui.label(RichText::new(fmt_men(p.manpower_avail_k)).strong().monospace().color(hcol));
                                    ui.label(RichText::new(format!("({:.0}%)", health * 100.0)).small().color(TEXT_DIM));
                                });
                            })
                            .response
                            .on_hover_ui(|ui| {
                                ui.label(RichText::new("MANPOWER & LEVIES").small().strong().color(BRASS));
                                ui.label(
                                    RichText::new(format!(
                                        "Available: {} / {} ({:.0}%)",
                                        fmt_men(p.manpower_avail_k),
                                        fmt_men(p.manpower_max_k),
                                        health * 100.0
                                    ))
                                    .small()
                                    .color(hcol),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Under arms: {}  •  Sailors: {}  •  War dead: {}",
                                        fmt_men(p.soldiers_in_arms_k),
                                        fmt_men(p.sailors_at_sea_k),
                                        fmt_men(p.casualties_k)
                                    ))
                                    .small(),
                                );
                                let labor_loss = 0.65 * (1.0 - health);
                                if labor_loss > 0.02 {
                                    ui.label(
                                        RichText::new(format!("Harvest labor −{:.0}% (fields short of hands)", labor_loss * 100.0))
                                            .small()
                                            .color(WARN),
                                    );
                                }
                            });

                        // Forces pill (toggles outliner).
                        let forces_txt = format!("{armies_n}A  {fleets_n}F  {scouts_n}S");
                        if ui
                            .add(
                                egui::Button::new(RichText::new(forces_txt).small().monospace().color(TEXT_HEAD))
                                    .fill(if self.hud.outliner_open {
                                        Color32::from_rgba_unmultiplied(44, 56, 78, 225)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if self.hud.outliner_open { BRASS_DIM } else { EDGE_DIM })),
                            )
                            .on_hover_text("Toggle Forces Outliner (O)")
                            .clicked()
                        {
                            self.hud.outliner_open = !self.hud.outliner_open;
                            self.settings.show_outliner = self.hud.outliner_open;
                            self.persist_settings();
                        }

                        // Research pill (toggles Tech Tree [T]).
                        let (r_base, r_uni, r_fund) = self.campaign.polity_research_rate(me);
                        let r_tot = r_base + r_uni + r_fund;
                        let tech_lbl = match p.tech.active {
                            Some(t) => {
                                let pct = (p.tech.progress_rp / t.cost_rp() * 100.0).clamp(0.0, 100.0);
                                format!("Tech: {} ({pct:.0}%)", t.label())
                            }
                            None => format!("Tech: {}/{}", p.tech.unlocked.len(), TechId::ALL.len()),
                        };
                        let tech_btn = ui.add(
                            egui::Button::new(RichText::new(tech_lbl).small().strong().color(Color32::from_rgb(172, 224, 255)))
                                .fill(if self.hud.tech_open {
                                    Color32::from_rgba_unmultiplied(46, 86, 126, 225)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(1.0, if self.hud.tech_open { BRASS } else { EDGE_DIM })),
                        );
                        if tech_btn.clicked() {
                            self.hud.tech_open = !self.hud.tech_open;
                        }
                        tech_btn.on_hover_ui(|ui| {
                            ui.label(RichText::new("TECHNOLOGY & RESEARCH  [T]").small().strong().color(BRASS));
                            ui.label(
                                RichText::new(format!(
                                    "Output: +{r_tot:.1} RP/day  (Capital +{r_base:.1} • Universities +{:.1} • Patronage +{r_fund:.1})",
                                    r_uni.max(0.0) + 0.0
                                ))
                                .small(),
                            );
                            if let Some(t) = p.tech.active {
                                let left = (t.cost_rp() - p.tech.progress_rp).max(0.0);
                                let days = if r_tot > 1e-3 { left / r_tot } else { 999.0 };
                                ui.label(
                                    RichText::new(format!(
                                        "Active: {} ({:.0}/{:.0} RP, ~{:.0}d left)",
                                        t.label(),
                                        p.tech.progress_rp,
                                        t.cost_rp(),
                                        days.ceil()
                                    ))
                                    .small()
                                    .color(GOOD),
                                );
                                ui.label(RichText::new(t.summary()).small().color(TEXT_DIM));
                            }
                            let eff = p.tech.effects();
                            ui.separator();
                            ui.label(
                                RichText::new(format!(
                                    "Order cooldown: {:.1}d  •  LoS: {:.0}%  •  Sea reach: {:.0} km",
                                    eff.order_cooldown_days,
                                    eff.vision_mult * 100.0,
                                    eff.shipping_max_km
                                ))
                                .small()
                                .color(TEXT_DIM),
                            );
                        });
                    } else {
                        ui.label(RichText::new("NATURAL FRONTIERS").strong().size(self.settings.ui_pt(15.0)).color(TEXT_HEAD));
                    }

                    // Center-left: Active strategic alerts (only visible when urgent!).
                    if !sieges.is_empty() {
                        let pulse = 0.5 + 0.5 * (self.start.elapsed().as_secs_f32() * 5.0).sin();
                        let bg = Color32::from_rgba_unmultiplied(150, 32, 32, (180.0 + 55.0 * pulse) as u8);
                        let label = if sieges.len() == 1 {
                            format!("! Siege: {}", sieges[0].3)
                        } else {
                            format!("! {} Sieges", sieges.len())
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(label).small().strong().color(Color32::WHITE))
                                    .fill(bg)
                                    .stroke(Stroke::new(1.0, BAD)),
                            )
                            .on_hover_text("Click to jump camera to besieged site")
                            .clicked()
                        {
                            let s = &sieges[0];
                            focus_site = Some((s.0, s.1, Some(s.2.clone())));
                        }
                    }
                    if !pending_props.is_empty() {
                        let has_demand = pending_props.iter().any(|(_, k)| matches!(k, ProposalKind::SubsidyDemand(_)));
                        let label = if pending_props.len() == 1 {
                            let (ref from, kind) = pending_props[0];
                            match kind {
                                ProposalKind::Alliance => format!("Dispatch: {from} offers Alliance"),
                                ProposalKind::Peace => format!("Dispatch: {from} offers Peace"),
                                ProposalKind::Coalition(h) => {
                                    format!("Dispatch: {from} Coalition vs {}", self.campaign.polity_name(h))
                                }
                                ProposalKind::SubsidyDemand(gold) => {
                                    format!("! Dispatch: {from} demands {gold}g")
                                }
                            }
                        } else if has_demand {
                            format!("! {} Diplomatic Dispatches", pending_props.len())
                        } else {
                            format!("{} Diplomatic Dispatches", pending_props.len())
                        };
                        let (fill, stroke, txt_col) = if has_demand {
                            (
                                Color32::from_rgba_unmultiplied(116, 76, 20, 230),
                                WARN,
                                Color32::from_rgb(255, 232, 168),
                            )
                        } else {
                            (
                                Color32::from_rgba_unmultiplied(54, 96, 72, 225),
                                GOOD,
                                TEXT_HEAD,
                            )
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(label).small().strong().color(txt_col))
                                    .fill(fill)
                                    .stroke(Stroke::new(1.0, stroke)),
                            )
                            .on_hover_text("Open Diplomacy [D] to respond")
                            .clicked()
                        {
                            self.hud.ledger_open = true;
                            self.hud.ledger_tab = LedgerTab::Diplomacy;
                        }
                    }
                    if !choked_lanes.is_empty() {
                        let label = format!("! {} Lane{} Choked", choked_lanes.len(), if choked_lanes.len() == 1 { "" } else { "s" });
                        if ui
                            .add(
                                egui::Button::new(RichText::new(label).small().strong().color(Color32::from_rgb(255, 228, 160)))
                                    .fill(Color32::from_rgba_unmultiplied(110, 74, 18, 210))
                                    .stroke(Stroke::new(1.0, WARN)),
                            )
                            .on_hover_text("Click to jump camera to worst blockaded shipping lane")
                            .clicked()
                        {
                            if let Some(&(la, lo, _)) = choked_lanes.iter().min_by(|a, b| a.2.total_cmp(&b.2)) {
                                focus_site = Some((la, lo, None));
                            }
                        }
                    }
                    if self.campaign.game_over.is_some() {
                        let active = self.hud.summary.open;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Campaign Summary")
                                        .small()
                                        .strong()
                                        .color(if active { Color32::from_rgb(16, 18, 24) } else { TEXT_HEAD }),
                                )
                                .fill(if active {
                                    BRASS
                                } else {
                                    Color32::from_rgba_unmultiplied(150, 122, 62, 165)
                                })
                                .stroke(Stroke::new(1.1, BRASS)),
                            )
                            .on_hover_text("Open the Age-of-Empires-style campaign summary & timeline")
                            .clicked()
                        {
                            self.hud.summary.open = !self.hud.summary.open;
                        }
                    }

                    // Right: Clock, Speed, Ledger, and Campaign Menu.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Campaign & System menu (cleans all dev/setup controls out of the HUD).
                        // Nested sections expand inline on click rather than hover-submenus, because
                        // egui 0.28 opens submenus to the right and clamps them back over a right-edge menu.
                        let menu_resp = ui.menu_button(RichText::new("Menu").strong().color(TEXT_HEAD), |ui| {
                            ui.set_width((270.0 * self.settings.ui_font_scale.max(1.0)).min(380.0));
                            ui.label(RichText::new("CAMPAIGN").small().strong().color(BRASS));

                            if ui
                                .button(RichText::new("Scenario & Nation Select...").strong().color(TEXT_HEAD))
                                .on_hover_text("Return to the Start Screen to pick any scenario, epoch, and playable nation")
                                .clicked()
                            {
                                open_scenarios = true;
                                ui.close_menu();
                            }

                            let theater_open = self.hud.menu_section == Some(MenuSection::Theater);
                            let theater_lbl = format!("{} Theater: {}", if theater_open { "v" } else { ">" }, self.theater);
                            if ui.button(theater_lbl).clicked() {
                                self.hud.menu_section = if theater_open { None } else { Some(MenuSection::Theater) };
                            }
                            if self.hud.menu_section == Some(MenuSection::Theater) {
                                ui.indent("menu_theater_list", |ui| {
                                    for t in THEATERS {
                                        if ui.selectable_label(self.theater == t, t).clicked() {
                                            start_theater = Some(t);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }

                            let era_open = self.hud.menu_section == Some(MenuSection::Era);
                            let era_lbl = format!("{} Start Epoch: {}", if era_open { "v" } else { ">" }, self.era.label());
                            if ui.button(era_lbl).clicked() {
                                self.hud.menu_section = if era_open { None } else { Some(MenuSection::Era) };
                            }
                            if self.hud.menu_section == Some(MenuSection::Era) {
                                ui.indent("menu_era_list", |ui| {
                                    for era in Era::ALL {
                                        if ui.selectable_label(self.era == era, era.label()).clicked() {
                                            next_era = Some(era);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }

                            if ui.button("Restart Campaign").clicked() {
                                restart_same = true;
                                ui.close_menu();
                            }
                            if !self.campaign.awaiting_capital && !self.campaign.polities.is_empty() {
                                if obs {
                                    let tc_open = self.hud.menu_section == Some(MenuSection::TakeCommand);
                                    let tc_lbl = format!("{} Take Command of Realm...", if tc_open { "v" } else { ">" });
                                    if ui.button(RichText::new(tc_lbl).color(GOOD)).clicked() {
                                        self.hud.menu_section = if tc_open { None } else { Some(MenuSection::TakeCommand) };
                                    }
                                    if self.hud.menu_section == Some(MenuSection::TakeCommand) {
                                        ui.indent("menu_take_command_list", |ui| {
                                            egui::ScrollArea::vertical()
                                                .id_source("menu_tc_scroll")
                                                .max_height(210.0)
                                                .auto_shrink([false, true])
                                                .show(ui, |ui| {
                                                    for (i, p) in self.campaign.polities.iter().enumerate() {
                                                        if !p.alive {
                                                            continue;
                                                        }
                                                        let col = c32(lighten(p.color, 0.35), 1.0);
                                                        if ui.selectable_label(false, RichText::new(&p.name).small().color(col)).clicked() {
                                                            do_take_command = Some(i);
                                                            ui.close_menu();
                                                        }
                                                    }
                                                });
                                        });
                                    }
                                } else if self.campaign.game_over.is_none() {
                                    if ui
                                        .button(RichText::new("Switch to Observer Mode (AI Takeover)").color(BRASS))
                                        .on_hover_text("Hand control of your realm to the AI and watch the campaign unfold")
                                        .clicked()
                                    {
                                        do_enter_observer = true;
                                        ui.close_menu();
                                    }
                                }
                            }
                            if self.campaign.game_over.is_some() {
                                if ui.button(RichText::new("View Campaign Summary").strong().color(BRASS)).clicked() {
                                    self.hud.summary.open = true;
                                    ui.close_menu();
                                }
                            } else if !self.campaign.awaiting_capital {
                                let conclude_open = self.hud.menu_section == Some(MenuSection::Conclude);
                                let conclude_lbl = format!(
                                    "{} Conclude Campaign (Summary)",
                                    if conclude_open { "v" } else { ">" }
                                );
                                if ui.button(RichText::new(conclude_lbl).color(WARN)).clicked() {
                                    self.hud.menu_section = if conclude_open { None } else { Some(MenuSection::Conclude) };
                                }
                                if self.hud.menu_section == Some(MenuSection::Conclude) {
                                    ui.indent("menu_conclude_confirm", |ui| {
                                        ui.label(
                                            RichText::new("End this campaign now and open the final summary & timeline?")
                                                .small()
                                                .color(TEXT_DIM),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui
                                                .button(RichText::new("Conclude & View Summary").small().strong().color(WARN))
                                                .clicked()
                                            {
                                                do_resign = true;
                                                ui.close_menu();
                                            }
                                            if ui.button(RichText::new("Cancel").small()).clicked() {
                                                self.hud.menu_section = None;
                                            }
                                        });
                                    });
                                }
                            }
                            ui.separator();
                            if ui.button("Save Game").on_hover_text("Save campaign + fluid to saves/").clicked() {
                                do_save = true;
                                ui.close_menu();
                            }

                            let load_open = self.hud.menu_section == Some(MenuSection::Load);
                            let load_lbl = format!("{} Load Game", if load_open { "v" } else { ">" });
                            if ui.button(load_lbl).clicked() {
                                if load_open {
                                    self.hud.menu_section = None;
                                } else {
                                    self.hud.cached_saves = telemetry::list_saves();
                                    self.hud.menu_section = Some(MenuSection::Load);
                                }
                            }
                            if self.hud.menu_section == Some(MenuSection::Load) {
                                ui.indent("menu_load_list", |ui| {
                                    if self.hud.cached_saves.is_empty() {
                                        ui.label(RichText::new("No saves or reports yet").small().color(TEXT_DIM));
                                    } else {
                                        egui::ScrollArea::vertical()
                                            .id_source("menu_load_scroll")
                                            .max_height(220.0)
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                for p in self.hud.cached_saves.iter().take(30) {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(RichText::new(telemetry::save_label(p)).small())
                                                                .truncate(),
                                                        )
                                                        .on_hover_text(p.display().to_string())
                                                        .clicked()
                                                    {
                                                        load_path = Some(p.clone());
                                                        ui.close_menu();
                                                    }
                                                }
                                            });
                                    }
                                });
                            }

                            ui.separator();
                            let settings_shortcut = if cfg!(target_os = "macos") { "Cmd+," } else { "Ctrl+," };
                            if ui
                                .button(RichText::new(format!("Settings...  [{settings_shortcut}]")).strong().color(TEXT_HEAD))
                                .on_hover_text("Adjust font sizes, UI scale, audio, and map defaults")
                                .clicked()
                            {
                                self.hud.settings_open = true;
                                ui.close_menu();
                            }
                            if ui.button("Save Report Bundle  [F12]").clicked() {
                                do_report = true;
                                ui.close_menu();
                            }
                            if ui.selectable_label(self.debug, "Debug Inspector  [F9]").clicked() {
                                self.debug = !self.debug;
                                ui.close_menu();
                            }
                        });
                        if menu_resp.inner.is_none() {
                            self.hud.menu_section = None;
                        }
                        self.music_menu(ui);

                        // Imperial Ledger, Cities (Mass Upgrades), Relations Graph & Diplomacy toggles.
                        let ledger_active = self.hud.ledger_open
                            && !matches!(self.hud.ledger_tab, LedgerTab::Diplomacy | LedgerTab::Relations | LedgerTab::Cities);
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Ledger").color(if ledger_active { TEXT_HEAD } else { TEXT_BODY }))
                                    .fill(if ledger_active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if ledger_active { BRASS } else { EDGE_DIM })),
                            )
                            .on_hover_text("Great Powers, Trade Trunks & Chronicle (L)")
                            .clicked()
                        {
                            if ledger_active {
                                self.hud.ledger_open = false;
                            } else {
                                self.hud.ledger_open = true;
                                if matches!(self.hud.ledger_tab, LedgerTab::Diplomacy | LedgerTab::Relations | LedgerTab::Cities) {
                                    self.hud.ledger_tab = LedgerTab::Powers;
                                }
                            }
                        }
                        if !obs {
                            let cities_active = self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Cities;
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Cities").color(if cities_active { TEXT_HEAD } else { TEXT_BODY }))
                                        .fill(if cities_active {
                                            Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                        } else {
                                            PILL_BG
                                        })
                                        .stroke(Stroke::new(1.0, if cities_active { BRASS } else { EDGE_DIM })),
                                )
                                .on_hover_text("Mass City Upgrades & Build Queues (B)")
                                .clicked()
                            {
                                if cities_active {
                                    self.hud.ledger_open = false;
                                } else {
                                    self.hud.ledger_open = true;
                                    self.hud.ledger_tab = LedgerTab::Cities;
                                }
                            }
                        }
                        let rel_active = self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Relations;
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Relations").color(if rel_active { TEXT_HEAD } else { TEXT_BODY }))
                                    .fill(if rel_active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if rel_active { BRASS } else { EDGE_DIM })),
                            )
                            .on_hover_text("Diplomatic Relationship Graph between Nations (G)")
                            .clicked()
                        {
                            if rel_active {
                                self.hud.ledger_open = false;
                            } else {
                                self.hud.ledger_open = true;
                                self.hud.ledger_tab = LedgerTab::Relations;
                            }
                        }
                        let dip_active = self.hud.ledger_open && self.hud.ledger_tab == LedgerTab::Diplomacy;
                        let dip_lbl = if obs {
                            if obs_wars.is_empty() {
                                "Wars & Pacts".to_string()
                            } else {
                                format!("Wars ({})", obs_wars.len())
                            }
                        } else if pending_props.is_empty() {
                            "Diplomacy".to_string()
                        } else {
                            format!("Diplomacy ({})", pending_props.len())
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(dip_lbl).color(if dip_active || !pending_props.is_empty() {
                                    TEXT_HEAD
                                } else {
                                    TEXT_BODY
                                }))
                                .fill(if dip_active {
                                    Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                } else if !pending_props.is_empty() {
                                    Color32::from_rgba_unmultiplied(54, 96, 72, 210)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(
                                    1.0,
                                    if dip_active {
                                        BRASS
                                    } else if !pending_props.is_empty() {
                                        GOOD
                                    } else {
                                        EDGE_DIM
                                    },
                                )),
                            )
                            .on_hover_text(if obs {
                                "Active Wars, Alliances & Border Flashpoints (D)"
                            } else {
                                "War, Peace, Alliances & Coalitions (D)"
                            })
                            .clicked()
                        {
                            if dip_active {
                                self.hud.ledger_open = false;
                            } else {
                                self.hud.ledger_open = true;
                                self.hud.ledger_tab = LedgerTab::Diplomacy;
                            }
                        }

                        ui.separator();

                        // Speed buttons & Pause + Day counter (rendered right-to-left).
                        let mp_active = self.is_mp();
                        let speeds: &[f32] = if mp_active {
                            &[0.5, 1.0, 2.0]
                        } else if obs {
                            &SPEEDS_OBSERVER
                        } else {
                            &SPEEDS
                        };
                        let mut req_speed: Option<f32> = None;
                        let mut toggle_pause_btn = false;
                        for &s in speeds.iter().rev() {
                            let active = !self.paused && (self.speed - s).abs() < 0.01;
                            let lbl = if (s - 0.5).abs() < 0.01 {
                                "0.5x".to_string()
                            } else {
                                format!("{s:.0}x")
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lbl)
                                            .small()
                                            .monospace()
                                            .color(if active { TEXT_HEAD } else { TEXT_DIM }),
                                    )
                                    .fill(if active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                )
                                .clicked()
                            {
                                req_speed = Some(s);
                            }
                        }
                        let (pause_lbl, pause_tip, pause_voted) = match &self.net {
                            NetSession::Offline => (
                                if self.paused { "▶".to_string() } else { "⏸".to_string() },
                                "Pause / Resume (Space)".to_string(),
                                false,
                            ),
                            NetSession::Host(h) => {
                                let n = h.active_human_ids().len().max(1);
                                let q = h.pause.quorum_needed(n);
                                let v = h.pause.current_votes().len();
                                let voted = h.pause.has_voted(HOST_PLAYER_ID);
                                let lbl = if let Some(cd) = h.pause.resume_countdown_secs {
                                    format!("▶ {:.0}s", cd.ceil().max(1.0))
                                } else if h.pause.paused {
                                    format!("▶ {v}/{q}")
                                } else if v > 0 {
                                    format!("⏸ {v}/{q}")
                                } else {
                                    "⏸".to_string()
                                };
                                (lbl, "Vote Pause / Resume (Space) — quorum required".to_string(), voted)
                            }
                            NetSession::Client(cl) => {
                                let n = cl.active_human_count();
                                let q = cl.pause.quorum_needed(n);
                                let v = cl.pause.current_votes().len();
                                let voted = cl.my_player_id.is_some_and(|id| cl.pause.has_voted(id));
                                let lbl = if let Some(cd) = cl.pause.resume_countdown_secs {
                                    format!("▶ {:.0}s", cd.ceil().max(1.0))
                                } else if cl.pause.paused {
                                    format!("▶ {v}/{q}")
                                } else if v > 0 {
                                    format!("⏸ {v}/{q}")
                                } else {
                                    "⏸".to_string()
                                };
                                (lbl, "Vote Pause / Resume (Space) — quorum required".to_string(), voted)
                            }
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(pause_lbl)
                                        .strong()
                                        .color(if pause_voted {
                                            GOOD
                                        } else if self.paused {
                                            WARN
                                        } else {
                                            TEXT_HEAD
                                        }),
                                )
                                .fill(if pause_voted {
                                    Color32::from_rgba_unmultiplied(44, 92, 62, 210)
                                } else if self.paused {
                                    Color32::from_rgba_unmultiplied(110, 78, 20, 190)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(
                                    1.0,
                                    if pause_voted {
                                        GOOD
                                    } else if self.paused {
                                        WARN
                                    } else {
                                        BRASS_DIM
                                    },
                                )),
                            )
                            .on_hover_text(pause_tip)
                            .clicked()
                        {
                            toggle_pause_btn = true;
                        }
                        if mp_active {
                            let chat_active = self.mp.chat_open;
                            let unread = self.mp.chat_unread;
                            let chat_lbl = if unread > 0 {
                                format!("Chat ({unread})")
                            } else {
                                "Chat".to_string()
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(chat_lbl)
                                            .small()
                                            .strong()
                                            .color(if chat_active || unread > 0 { TEXT_HEAD } else { TEXT_BODY }),
                                    )
                                    .fill(if chat_active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                    } else if unread > 0 {
                                        Color32::from_rgba_unmultiplied(44, 92, 62, 200)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if chat_active {
                                            BRASS
                                        } else if unread > 0 {
                                            GOOD
                                        } else {
                                            EDGE_DIM
                                        },
                                    )),
                                )
                                .on_hover_text("Table Chat, Private Backroom DMs & Map Pings")
                                .clicked()
                            {
                                self.mp.chat_open = !self.mp.chat_open;
                                if self.mp.chat_open {
                                    self.mp.chat_unread = 0;
                                }
                            }
                            let count = match &self.net {
                                NetSession::Host(h) => h.lobby.players.len(),
                                NetSession::Client(cl) => cl.lobby.as_ref().map_or(1, |l| l.players.len()),
                                NetSession::Offline => 1,
                            };
                            let active = self.mp.roster_open;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("Table ({count})"))
                                            .small()
                                            .strong()
                                            .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                    )
                                    .fill(if active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                )
                                .on_hover_text("View connected players, pause votes & AI Caretaker")
                                .clicked()
                            {
                                self.mp.roster_open = !self.mp.roster_open;
                            }
                        }
                        let day_txt = if self.paused && !self.campaign.awaiting_capital {
                            format!("PAUSED · Day {:.0}", self.campaign.sim_days)
                        } else {
                            format!("Day {:.0}", self.campaign.sim_days)
                        };
                        ui.label(
                            RichText::new(day_txt)
                                .strong()
                                .monospace()
                                .size(self.settings.ui_pt(13.5))
                                .color(if self.paused { WARN } else { TEXT_HEAD }),
                        );
                        if let Some(s) = req_speed {
                            self.request_speed_or_set(s);
                        }
                        if toggle_pause_btn {
                            self.toggle_pause_or_vote();
                        }
                    });
                });
            });

        if open_scenarios {
            self.open_start_screen();
            return;
        }
        if restart_same {
            let t = self.theater.clone();
            if obs {
                self.start_observer_campaign(&t);
            } else {
                let pidx = self.player_idx;
                self.start_campaign_as(&t, pidx);
            }
        } else if let Some(t) = start_theater {
            if obs {
                self.start_observer_campaign(t);
            } else {
                self.start_campaign(t);
            }
        }
        if do_enter_observer {
            self.enter_observer_mode();
        }
        if let Some(pid) = do_take_command {
            self.take_command_of(pid);
        }
        if let Some(era) = next_era {
            self.set_era(era);
        }
        if let Some((la, lo, sel)) = focus_site {
            self.focus_on(la, lo);
            if let Some(s) = sel {
                self.selection = s;
                self.ribbons_dirty = true;
            }
        }
        if do_save {
            self.save_now();
        }
        if do_resign {
            let _ = self.dispatch_command(CommandAction::Resign);
            self.paused = true;
            self.hud.summary.open = true;
            self.hud.summary.auto_opened_for_game_over = true;
            self.hud.ledger_open = false;
            self.hud.tech_open = false;
            self.log_event("campaign_resigned", json!({ "day": self.campaign.sim_days }));
        }
        if do_report {
            self.request_report(ctx);
        }
        if let Some(p) = load_path {
            if let Err(e) = self.load_from(&p) {
                self.log_event("load_failed", json!({ "path": p.display().to_string(), "error": e }));
                self.set_toast(format!("Load failed: {e}"), false);
            }
        }
    }

    // ---- F9 debug inspector ---------------------------------------------------

    fn debug_panel(&self, ctx: &egui::Context) {
        if !self.debug {
            return;
        }
        let ui_s = self.settings.ui_font_scale;
        let mono = |s: String| RichText::new(s).monospace().size(11.0 * ui_s);
        let bot_off = (54.0 * (1.0 + (ui_s - 1.0) * 0.45)).max(50.0);
        egui::Area::new(egui::Id::new("debug_inspector"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -bot_off])
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(Color32::from_rgba_unmultiplied(8, 12, 20, 232))
                    .show(ui, |ui| {
                        ui.set_max_width((340.0 * ui_s.max(1.0)).min(480.0));
                        ui.label(RichText::new("DEBUG INSPECTOR (F9)").small().strong().color(TEXT_HEAD));
                        let w = &self.world;
                        let c = &self.campaign;
                        match self.hover {
                            Some((lat, lon)) => {
                                let (x, y) = w.latlon_to_px(lat, lon);
                                let i = w.idx(x, y);
                                let wc = w.water_class[i];
                                ui.label(mono(format!("px ({x}, {y}) of {SIM_W}x{SIM_H}  {}", fmt_latlon(lat, lon, 2))));
                                ui.label(mono(format!("water_class {wc} {}", water_class_name(wc))));
                                ui.label(mono(format!(
                                    "land_comp {}  sea_comp {}",
                                    w.land_component(x, y, self.era),
                                    w.sea_component(x, y, self.era)
                                )));
                                ui.label(mono(format!(
                                    "elev_m {:.0}  rugged {:.2}  arab {:.2}",
                                    w.elev_m[i],
                                    w.ruggedness[i] as f32 / 255.0,
                                    w.arability[i] as f32 / 255.0
                                )));
                                let [fx, fy] = w.river_flow[i];
                                ui.label(mono(format!(
                                    "land_cond {:.2}  river_rank {}  flow ({fx}, {fy})",
                                    w.land_cond[i] as f32 / 255.0,
                                    w.river_rank[i]
                                )));
                                ui.label(mono(format!(
                                    "manpower_health {:.1}%  (snap cell {})",
                                    c.manpower_health_at(lat, lon) * 100.0,
                                    natural_frontiers::campaign::snap_cell_of(lat, lon)
                                )));
                                let (land, sea, src) = match &self.probe {
                                    Some(p) if p.px == (x, y) => (p.land, p.sea, "gpu px fp32"),
                                    _ => (self.snapshot.sample_land(lat, lon), self.snapshot.sample_sea(lat, lon), "snapshot 240x120"),
                                };
                                ui.label(RichText::new(format!("FIELDS ({src})")).small().color(TEXT_DIM));
                                let mut any = false;
                                for (kind, vals) in [("land", land), ("sea ", sea)] {
                                    for (pid, v) in vals.iter() {
                                        if v > 0.0005 {
                                            any = true;
                                            let col = c.polities.get(pid).map_or(TEXT_DIM, |p| c32(lighten(p.color, 0.35), 1.0));
                                            ui.label(mono(format!("{kind} P{pid} {:<14} {v:.3}", truncate(c.polity_name(pid), 14))).color(col));
                                        }
                                    }
                                }
                                if !any {
                                    ui.label(mono("(no polity fields here)".into()).color(TEXT_DIM));
                                }
                            }
                            None => {
                                ui.label(mono("hover the globe for pixel data".into()).color(TEXT_DIM));
                            }
                        }
                        ui.separator();
                        ui.label(mono(format!(
                            "FPS {:.0}  frame {:.1} ms  gpu_frame {:.2} ms",
                            1.0 / self.frame_time.max(1e-3),
                            self.frame_time * 1000.0,
                            self.gpu_ms
                        )));
                        let (ls, ss) = self.gpu.lock().map_or((0, 0), |g| g.sim.source_counts());
                        ui.label(mono(format!(
                            "PDE substeps/frame {}  sources L{ls} S{ss}  bloom {}",
                            self.last_substeps, self.bloom_left
                        )));
                        ui.label(mono(format!(
                            "cities {} ({} ports) lanes {} armies {} fleets {} scouts {}",
                            c.cities.len(),
                            c.cities.iter().filter(|x| x.is_port()).count(),
                            c.lanes.len(),
                            c.armies.len(),
                            c.fleets.len(),
                            c.scouts.len()
                        )));
                        ui.label(mono(format!(
                            "fog {}  vision {:.2} here  intel {} ({} ghosts)",
                            if c.fog_active() { "on" } else { "off" },
                            self.hover.map_or(1.0, |(la, lo)| c.vision_at(la, lo)),
                            c.intel.len(),
                            c.ghost_contacts().count()
                        )));
                        let session = self.recorder.as_ref().map_or_else(
                            || "telemetry off (NF_NO_TELEMETRY)".to_string(),
                            |r| format!("runs/latest -> {}", r.name()),
                        );
                        ui.label(mono(session).color(TEXT_DIM));
                    });
            });
    }

    // ---- Floating Strategy HUD Panels --------------------------------------

    /// Bottom-left context-sensitive Inspector Card (visible only when something is selected).
    fn inspector_card(&mut self, ctx: &egui::Context) {
        if self.selection == Selection::None {
            return;
        }
        let me = self.player();
        let accent = match &self.selection {
            Selection::Army(id) => self.campaign.army(*id).map(|a| self.campaign.polities[a.owner].color),
            Selection::Fleet(id) => self.campaign.fleet(*id).map(|f| self.campaign.polities[f.owner].color),
            Selection::Scout(id) => self.campaign.scout(*id).map(|s| self.campaign.polities[s.owner].color),
            Selection::City(id) => self
                .campaign
                .cities
                .iter()
                .find(|c| c.id == *id)
                .map(|c| self.campaign.polities[c.owner].color),
            Selection::Contact(id) => self
                .campaign
                .ghost_contacts()
                .find(|g| g.entity_id == *id)
                .map(|g| self.campaign.polities[g.owner].color),
            Selection::Group(_) => self.campaign.polities.get(me).map(|p| p.color),
            Selection::None => None,
        };
        let border = accent.map_or(BRASS_DIM, |c| c32(lighten(c, 0.25), 0.72));
        let mut close = false;
        egui::Area::new(egui::Id::new("inspector_card"))
            .anchor(Align2::LEFT_BOTTOM, [14.0, -14.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(CARD_BG, border, egui::Margin::same(12.0)).show(ui, |ui| {
                    let screen = ctx.screen_rect();
                    let w = (310.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).clamp(290.0, (screen.width() * 0.36).max(290.0));
                    ui.set_width(w);
                    ui.set_max_height((screen.height() * 0.54).clamp(320.0, 520.0));
                    egui::ScrollArea::vertical().id_source("inspector_scroll").auto_shrink([false, true]).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let kind_tag = match &self.selection {
                                Selection::Army(id) => {
                                    if self.campaign.army(*id).is_some_and(|a| a.is_mustering()) {
                                        "MUSTERING ARMY"
                                    } else {
                                        "FIELD ARMY"
                                    }
                                }
                                Selection::Fleet(_) => "NAVAL SQUADRON",
                                Selection::Scout(_) => "RECONNAISSANCE",
                                Selection::City(id) => {
                                    if self.campaign.city(*id).is_some_and(|c| c.is_port()) {
                                        "COASTAL PORT CITY"
                                    } else {
                                        "CITY"
                                    }
                                }
                                Selection::Contact(_) => "INTEL REPORT",
                                Selection::Group(_) => "TASK FORCE",
                                Selection::None => "",
                            };
                            ui.label(RichText::new(kind_tag).small().strong().color(BRASS));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("x").on_hover_text("Deselect (Esc)").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.add_space(2.0);
                        self.inspector_section(ui);
                    });
                });
            });
        if close {
            self.selection = Selection::None;
            self.ribbons_dirty = true;
        }
    }

    /// Bottom-center floating Command & Build Dock (6 tools with hotkey badges)
    /// plus a prominent top-center Mode Banner whenever a placement/action mode is active.
    fn command_dock(&mut self, ctx: &egui::Context) {
        if self.campaign.awaiting_capital || self.is_observer() {
            return;
        }
        let me = self.player();
        let treasury = self.campaign.player().map_or(0.0, |p| p.treasury);
        let armies = self.campaign.armies.iter().filter(|a| a.owner == me).count();
        let fleets = self.campaign.fleets.iter().filter(|f| f.owner == me).count();
        let scouts = self.campaign.scouts.iter().filter(|s| s.owner == me).count();

        // Prominent top-center Mode Banner so the active mode is unmistakable (plus Arability legend in Found City mode).
        if self.tool != Tool::Command {
            let accent = self.tool.accent();
            let top_off = (42.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).max(38.0) + 10.0;
            let mut exit_mode = false;
            egui::Area::new(egui::Id::new("active_mode_banner"))
                .anchor(Align2::CENTER_TOP, [0.0, top_off])
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let bg = Color32::from_rgba_unmultiplied(12, 16, 24, 236);
                    card_frame(bg, accent, egui::Margin::symmetric(14.0, 7.0)).show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.horizontal(|ui| {
                                // Colored mode chip
                                egui::Frame::none()
                                    .fill(Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44))
                                    .stroke(Stroke::new(1.2, accent))
                                    .rounding(egui::Rounding::same(4.0))
                                    .inner_margin(egui::Margin::symmetric(8.0, 2.0))
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(self.tool.mode_title()).small().strong().color(accent));
                                    });
                                ui.add_space(4.0);
                                ui.label(RichText::new(self.tool.hint()).small().color(TEXT_HEAD));
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Exit [Esc]").small().strong().color(TEXT_HEAD))
                                            .fill(PILL_BG)
                                            .stroke(Stroke::new(1.0, accent)),
                                    )
                                    .clicked()
                                {
                                    exit_mode = true;
                                }
                            });
                            if self.tool == Tool::FoundCity {
                                ui.add_space(3.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Arability:").small().strong().color(TEXT_DIM));
                                    for (lbl, rgb) in [
                                        ("Barren", Color32::from_rgb(95, 65, 52)),
                                        ("Marginal", Color32::from_rgb(194, 108, 46)),
                                        ("Fair", Color32::from_rgb(235, 199, 62)),
                                        ("Fertile", Color32::from_rgb(87, 199, 72)),
                                        ("Prime", Color32::from_rgb(36, 240, 138)),
                                    ] {
                                        let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                                        ui.painter().rect_filled(r, 2.0, rgb);
                                        ui.painter().rect_stroke(r, 2.0, Stroke::new(0.8, Color32::from_black_alpha(180)));
                                        ui.label(RichText::new(lbl).small().color(TEXT_BODY));
                                    }
                                    ui.label(
                                        RichText::new("  •  Bright outline = your ≥16% influence  •  Near coast = auto Port")
                                            .small()
                                            .color(Color32::from_rgb(185, 232, 200)),
                                    );
                                });
                            }
                        });
                    });
                });
            if exit_mode {
                self.tool = Tool::Command;
                self.hud.road_from = None;
            }
        }

        egui::Area::new(egui::Id::new("command_dock"))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -14.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let dock_border = if self.tool == Tool::Command { BRASS_DIM } else { self.tool.accent() };
                card_frame(BAR_BG, dock_border, egui::Margin::symmetric(8.0, 6.0)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let road_tier = self.campaign.polity_effects(me).max_road_tier;
                        let road_name = match road_tier {
                            Some(RoadTier::Rail) => "Rail",
                            _ => "Road",
                        };
                        let specs = [
                            (Tool::Command, "1", "Command", None, None, true),
                            (Tool::FoundCity, "2", "City / Port", Some(self.campaign.city_price(me)), None, true),
                            (Tool::RaiseArmy, "3", "Army", Some(ARMY_MUSTER_START_GOLD), Some(armies), true),
                            (Tool::BuildFleet, "4", "Fleet", Some(self.campaign.fleet_price(me)), Some(fleets), true),
                            (Tool::RaiseScout, "5", "Scout", Some(SCOUT_COST), Some(scouts), true),
                            (Tool::BuildRoad, "6", road_name, None, None, road_tier.is_some()),
                        ];
                        for (tool, key, name, cost, count, unlocked) in specs {
                            let active = self.tool == tool;
                            let accent = tool.accent();
                            let afford = unlocked && cost.map_or(true, |c| treasury >= c);
                            let mut lbl = format!("[{key}] {name}");
                            if tool == Tool::RaiseArmy {
                                lbl.push_str(&format!("  {ARMY_GOLD_PER_K:.0}g/k"));
                            } else if let Some(c) = cost {
                                lbl.push_str(&format!("  {c:.0}g"));
                            }
                            if let Some(n) = count {
                                lbl.push_str(&format!(" ({n})"));
                            }
                            let text_col = if active {
                                Color32::WHITE
                            } else if !afford {
                                TEXT_DIM
                            } else {
                                TEXT_BODY
                            };
                            let fill = if active {
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 115)
                            } else {
                                PILL_BG
                            };
                            let stroke = Stroke::new(if active { 1.8 } else { 1.0 }, if active { accent } else { EDGE_DIM });
                            let tip = if unlocked {
                                tool.hint()
                            } else {
                                "Research Imperial Highways [T] to build city-to-city Roads & Railways."
                            };
                            let resp = ui
                                .add_enabled(
                                    unlocked,
                                    egui::Button::new(RichText::new(lbl).small().strong().color(text_col)).fill(fill).stroke(stroke),
                                )
                                .on_hover_text(tip)
                                .on_disabled_hover_text(tip);
                            if resp.clicked() {
                                self.tool = tool;
                                if tool != Tool::BuildRoad {
                                    self.hud.road_from = None;
                                }
                            }
                        }
                    });
                });
            });
    }

    /// Top-right collapsible Grand-Strategy Outliner: Armies, Fleets, Scouts & Cities
    /// (or World Standings & Active Fronts in Observer Mode).
    /// Click selects & pans camera; Shift-click toggles friendly units in multi-select.
    fn outliner_panel(&mut self, ctx: &egui::Context) {
        if self.campaign.awaiting_capital {
            return;
        }
        let obs = self.is_observer();
        let top_off = (42.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).max(38.0) + 10.0;
        if !self.hud.outliner_open {
            egui::Area::new(egui::Id::new("outliner_collapsed"))
                .anchor(Align2::RIGHT_TOP, [-14.0, top_off])
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    card_frame(CARD_BG_SOFT, BRASS_DIM, egui::Margin::symmetric(8.0, 4.0)).show(ui, |ui| {
                        let lbl = if obs { "< Standings [O]" } else { "< Outliner [O]" };
                        if ui
                            .selectable_label(false, RichText::new(lbl).small().strong().color(TEXT_HEAD))
                            .clicked()
                        {
                            self.hud.outliner_open = true;
                            self.settings.show_outliner = true;
                            self.persist_settings();
                        }
                    });
                });
            return;
        }
        if obs {
            let mut focus_pick: Option<(f32, f32, Selection)> = None;
            egui::Area::new(egui::Id::new("outliner_panel"))
                .anchor(Align2::RIGHT_TOP, [-14.0, top_off])
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    card_frame(CARD_BG_SOFT, BRASS_DIM, egui::Margin::same(10.0)).show(ui, |ui| {
                        let screen = ctx.screen_rect();
                        let w = (268.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).clamp(248.0, (screen.width() * 0.34).max(248.0));
                        ui.set_width(w);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("WORLD STANDINGS").small().strong().color(BRASS));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("—").on_hover_text("Collapse Standings (O)").clicked() {
                                    self.hud.outliner_open = false;
                                    self.settings.show_outliner = false;
                                    self.persist_settings();
                                }
                            });
                        });
                        ui.separator();
                        let sel_owner = self.selected_owner();
                        let c = &self.campaign;
                        let n = c.polities.len();
                        let mut city_cnt = vec![0usize; n];
                        let mut men_tot = vec![0.0f32; n];
                        let mut active_sieges: Vec<(f32, f32, Selection, String, usize)> = Vec::new();
                        for ci in &c.cities {
                            if let Some(x) = city_cnt.get_mut(ci.owner) {
                                *x += 1;
                            }
                            if let Some(att) = ci.siege_by.filter(|_| ci.siege > 0.0) {
                                active_sieges.push((ci.lat, ci.lon, Selection::City(ci.id), ci.name.clone(), att));
                            }
                        }
                        for a in &c.armies {
                            if let Some(x) = men_tot.get_mut(a.owner) {
                                *x += a.men_k;
                            }
                        }
                        let mut order: Vec<usize> = (0..n).collect();
                        order.sort_by(|&a, &b| {
                            c.polities[b]
                                .alive
                                .cmp(&c.polities[a].alive)
                                .then_with(|| city_cnt[b].cmp(&city_cnt[a]))
                                .then_with(|| c.polities[b].land_mass.total_cmp(&c.polities[a].land_mass))
                        });

                        let siege_rows = if active_sieges.is_empty() {
                            0
                        } else if self.hud.observer_fronts_open {
                            active_sieges.len().min(6) + 2
                        } else {
                            2
                        };
                        let want_h = ((order.len() + siege_rows) as f32 * 22.0 * self.settings.ui_font_scale).clamp(120.0, 440.0);
                        egui::ScrollArea::vertical()
                            .id_source("obs_outliner_scroll")
                            .min_scrolled_height(want_h)
                            .max_height(460.0)
                            .show(ui, |ui| {
                            if !active_sieges.is_empty() {
                                let hdr = format!(
                                    "{} Active Sieges ({})",
                                    if self.hud.observer_fronts_open { "v" } else { ">" },
                                    active_sieges.len()
                                );
                                if ui.selectable_label(false, RichText::new(hdr).small().strong().color(BAD)).clicked() {
                                    self.hud.observer_fronts_open = !self.hud.observer_fronts_open;
                                }
                                if self.hud.observer_fronts_open {
                                    for (la, lo, sel, name, att) in active_sieges.into_iter().take(6) {
                                        let aname = c.polity_name(att);
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(format!("! {} (by {})", truncate(&name, 13), truncate(aname, 11)))
                                                    .small()
                                                    .color(Color32::from_rgb(255, 178, 156)),
                                            )
                                            .clicked()
                                        {
                                            focus_pick = Some((la, lo, sel));
                                        }
                                    }
                                }
                                ui.add_space(4.0);
                            }

                            for (rank, pid) in order.into_iter().enumerate() {
                                let p = &c.polities[pid];
                                let at_war = p.alive && (0..n).any(|j| j != pid && c.polities[j].alive && c.are_at_war(pid, j));
                                let col = if p.alive {
                                    c32(lighten(p.color, 0.32), 1.0)
                                } else {
                                    TEXT_DIM
                                };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{:>2}.", rank + 1))
                                            .small()
                                            .monospace()
                                            .color(if rank == 0 && p.alive { BRASS } else { TEXT_DIM }),
                                    );
                                    let (sw, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                                    ui.painter().rect_filled(sw, 2.0, c32(p.color, if p.alive { 1.0 } else { 0.35 }));
                                    let mut lbl = truncate(&p.name, 14);
                                    if !p.alive {
                                        lbl = format!("† {lbl}");
                                    }
                                    if ui.selectable_label(sel_owner == Some(pid), RichText::new(lbl).small().color(col)).clicked() {
                                        if let Some(cap) = c.cities.iter().find(|ci| ci.owner == pid && ci.is_capital).or_else(|| c.cities.iter().find(|ci| ci.owner == pid)) {
                                            focus_pick = Some((cap.lat, cap.lon, Selection::City(cap.id)));
                                        }
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if p.alive {
                                            if at_war {
                                                ui.label(RichText::new("WAR").small().strong().color(BAD));
                                            }
                                            ui.label(
                                                RichText::new(fmt_men(men_tot[pid]))
                                                    .small()
                                                    .monospace()
                                                    .color(TEXT_DIM),
                                            );
                                            ui.label(
                                                RichText::new(format!("{}c", city_cnt[pid]))
                                                    .small()
                                                    .monospace()
                                                    .color(TEXT_HEAD),
                                            );
                                        } else {
                                            ui.label(RichText::new("fallen").small().color(TEXT_DIM));
                                        }
                                    });
                                });
                            }
                        });
                    });
                });
            if let Some((la, lo, sel)) = focus_pick {
                self.selection = sel;
                self.focus_on(la, lo);
                self.ribbons_dirty = true;
            }
            return;
        }
        let me = self.player();
        let shift = ctx.input(|i| i.modifiers.shift);
        let mut focus_pick: Option<(f32, f32, Selection, bool)> = None;

        egui::Area::new(egui::Id::new("outliner_panel"))
            .anchor(Align2::RIGHT_TOP, [-14.0, top_off])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(CARD_BG_SOFT, BRASS_DIM, egui::Margin::same(10.0)).show(ui, |ui| {
                    let screen = ctx.screen_rect();
                    let w = (256.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).clamp(240.0, (screen.width() * 0.32).max(240.0));
                    ui.set_width(w);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("FORCES & REALM").small().strong().color(BRASS));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("—").on_hover_text("Collapse Outliner (O)").clicked() {
                                self.hud.outliner_open = false;
                                self.settings.show_outliner = false;
                                self.persist_settings();
                            }
                        });
                    });
                    ui.separator();
                    let c = &self.campaign;
                    let armies: Vec<_> = c.armies.iter().filter(|a| a.owner == me).collect();
                    let fleets: Vec<_> = c.fleets.iter().filter(|f| f.owner == me).collect();
                    let scouts: Vec<_> = c.scouts.iter().filter(|s| s.owner == me).collect();
                    let cities: Vec<_> = c.cities.iter().filter(|ci| ci.owner == me).collect();
                    let coastal_cnt = cities.iter().filter(|ci| ci.is_port()).count();

                    egui::ScrollArea::vertical().id_source("outliner_scroll").max_height(420.0).show(ui, |ui| {
                        // Armies section
                        let arm_hdr = format!("{} Armies ({})", if self.hud.outliner_armies { "v" } else { ">" }, armies.len());
                        if ui.selectable_label(false, RichText::new(arm_hdr).small().strong().color(TEXT_HEAD)).clicked() {
                            self.hud.outliner_armies = !self.hud.outliner_armies;
                        }
                        if self.hud.outliner_armies {
                            for a in &armies {
                                let sel = Selection::Army(a.id);
                                let active = self.selection.is_unit_selected(PursuitTarget::Army(a.id));
                                let (tag, col) = if let Some(m) = a.muster {
                                    if m.paused {
                                        ("PAUSED", TEXT_DIM)
                                    } else if m.stalled {
                                        ("STALL", BAD)
                                    } else {
                                        ("RAISE", WARN)
                                    }
                                } else if a.is_routing() {
                                    ("ROUT", BAD)
                                } else if a.in_combat {
                                    ("FIGHT", BAD)
                                } else if a.merge_into.is_some() {
                                    ("MERGE", Color32::from_rgb(130, 225, 220))
                                } else if a.pursue.is_some() {
                                    ("CHASE", Color32::from_rgb(255, 160, 95))
                                } else if a.embarked {
                                    ("SEA", Color32::from_rgb(120, 185, 245))
                                } else if !a.waypoints.is_empty() {
                                    ("MARCH", c32(a.supply.color(), 1.0))
                                } else if a.entrenchment >= 0.25 {
                                    ("DUG", Color32::from_rgb(218, 188, 118))
                                } else {
                                    ("IDLE", c32(a.supply.color(), 0.85))
                                };
                                ui.horizontal(|ui| {
                                    if ui
                                        .selectable_label(active, RichText::new(truncate(&a.name, 16)).small().color(if active { Color32::WHITE } else { TEXT_BODY }))
                                        .clicked()
                                    {
                                        focus_pick = Some((a.lat, a.lon, sel, true));
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        posture_pip_ui(ui, a.posture);
                                        ui.label(RichText::new(tag).small().strong().color(col));
                                        let men_lbl = if let Some(m) = a.muster {
                                            format!("{}/{}", fmt_men(a.men_k), fmt_men(m.target_men_k))
                                        } else {
                                            fmt_men(a.men_k)
                                        };
                                        ui.label(RichText::new(men_lbl).small().monospace().color(TEXT_HEAD));
                                    });
                                });
                            }
                        }

                        // Fleets section
                        ui.add_space(3.0);
                        let flt_hdr = format!("{} Fleets ({})", if self.hud.outliner_fleets { "v" } else { ">" }, fleets.len());
                        if ui.selectable_label(false, RichText::new(flt_hdr).small().strong().color(TEXT_HEAD)).clicked() {
                            self.hud.outliner_fleets = !self.hud.outliner_fleets;
                        }
                        if self.hud.outliner_fleets {
                            for f in &fleets {
                                let sel = Selection::Fleet(f.id);
                                let active = self.selection.is_unit_selected(PursuitTarget::Fleet(f.id));
                                let (tag, col) = if f.in_combat {
                                    ("FIGHT", BAD)
                                } else if f.pursue.is_some() {
                                    ("CHASE", Color32::from_rgb(255, 160, 95))
                                } else if !f.waypoints.is_empty() {
                                    ("SAIL", c32(f.supply.color(), 1.0))
                                } else {
                                    ("STN", c32(f.supply.color(), 0.85))
                                };
                                ui.horizontal(|ui| {
                                    if ui
                                        .selectable_label(active, RichText::new(truncate(&f.name, 16)).small().color(if active { Color32::WHITE } else { TEXT_BODY }))
                                        .clicked()
                                    {
                                        focus_pick = Some((f.lat, f.lon, sel, true));
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        posture_pip_ui(ui, f.posture);
                                        ui.label(RichText::new(tag).small().strong().color(col));
                                        ui.label(RichText::new(format!("{:.0}%", f.strength)).small().monospace().color(TEXT_HEAD));
                                    });
                                });
                            }
                        }

                        // Scouts section
                        if !scouts.is_empty() {
                            ui.add_space(3.0);
                            let sc_hdr = format!("{} Scouts ({})", if self.hud.outliner_scouts { "v" } else { ">" }, scouts.len());
                            if ui.selectable_label(false, RichText::new(sc_hdr).small().strong().color(TEXT_HEAD)).clicked() {
                                self.hud.outliner_scouts = !self.hud.outliner_scouts;
                            }
                            if self.hud.outliner_scouts {
                                for s in &scouts {
                                    let sel = Selection::Scout(s.id);
                                    let active = self.selection.is_unit_selected(PursuitTarget::Scout(s.id));
                                    let (tag, col) = if s.harried {
                                        ("HARRIED", BAD)
                                    } else if s.pursue.is_some() {
                                        ("SHADOW", Color32::from_rgb(160, 235, 228))
                                    } else if !s.waypoints.is_empty() {
                                        ("RIDE", Color32::from_rgb(160, 235, 228))
                                    } else {
                                        ("WATCH", TEXT_DIM)
                                    };
                                    ui.horizontal(|ui| {
                                        if ui
                                            .selectable_label(active, RichText::new(truncate(&s.name, 15)).small().color(if active { Color32::WHITE } else { TEXT_BODY }))
                                            .clicked()
                                        {
                                            focus_pick = Some((s.lat, s.lon, sel, true));
                                        }
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(RichText::new(tag).small().strong().color(col));
                                        });
                                    });
                                }
                            }
                        }

                        // Cities section (coastal ports marked with `⚓`)
                        ui.add_space(3.0);
                        let site_hdr = format!(
                            "{} Cities ({} · {} ports)",
                            if self.hud.outliner_sites { "v" } else { ">" },
                            cities.len(),
                            coastal_cnt
                        );
                        if ui.selectable_label(false, RichText::new(site_hdr).small().strong().color(TEXT_HEAD)).clicked() {
                            self.hud.outliner_sites = !self.hud.outliner_sites;
                        }
                        if self.hud.outliner_sites {
                            for ci in &cities {
                                let sel = Selection::City(ci.id);
                                let active = self.selection == sel;
                                let prefix = match (ci.is_capital, ci.is_port()) {
                                    (true, true) => "★⚓ ",
                                    (true, false) => "★ ",
                                    (false, true) => "⚓ ",
                                    (false, false) => "",
                                };
                                let tag = format!("{prefix}{}", ci.name);
                                let name_col = if active {
                                    Color32::WHITE
                                } else if ci.is_port() {
                                    Color32::from_rgb(188, 222, 248)
                                } else {
                                    TEXT_BODY
                                };
                                ui.horizontal(|ui| {
                                    if ui
                                        .selectable_label(active, RichText::new(truncate(&tag, 18)).small().color(name_col))
                                        .clicked()
                                    {
                                        focus_pick = Some((ci.lat, ci.lon, sel, false));
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ci.siege > 0.0 {
                                            ui.label(RichText::new("SIEGE").small().strong().color(BAD));
                                        } else if ci.harbour.as_ref().is_some_and(|h| h.blockade > 0.35) {
                                            ui.label(RichText::new("BLOCK").small().strong().color(WARN));
                                        } else if !ci.building_queue.is_empty() {
                                            ui.label(
                                                RichText::new(format!("+{}", ci.building_queue.len() + 1))
                                                    .small()
                                                    .monospace()
                                                    .color(BRASS),
                                            );
                                        }
                                    });
                                });
                            }
                        }
                    });
                });
            });

        if let Some((la, lo, sel, is_unit)) = focus_pick {
            if shift && is_unit {
                if let Some(u) = sel.unit() {
                    let c = &self.campaign;
                    self.selection.toggle_player_unit(u, |x| c.target_info(x).is_some_and(|i| i.0 == me));
                }
            } else {
                self.selection = sel;
                self.focus_on(la, lo);
            }
            self.ribbons_dirty = true;
        }
    }

    // ---- Danger alerts ------------------------------------------------------

    /// Tail new campaign alerts into HUD toasts, auto-pausing on emergencies,
    /// and refresh the live threat board.
    fn ingest_alerts(&mut self, real_dt: f32) {
        if self.is_observer() || self.campaign.awaiting_capital {
            self.hud.threats.clear();
            return;
        }
        let me = self.player();
        self.alert_tracker.update(&self.campaign, &self.snapshot, me);
        let seq = self.alert_tracker.seq();
        if seq < self.hud.alert_cursor {
            // New / loaded campaign: the feed restarted.
            self.hud.alert_cursor = 0;
            self.hud.alert_toasts.clear();
        }
        if seq > self.hud.alert_cursor {
            let cursor = self.hud.alert_cursor;
            let fresh: Vec<Alert> = self.alert_tracker.alerts.iter().filter(|a| a.seq > cursor).cloned().collect();
            self.hud.alert_cursor = seq;
            let mut pause_for: Option<Alert> = None;
            for a in fresh {
                let wants_pause = (a.kind.is_emergency() && self.settings.pause_on_siege)
                    || (a.kind.is_invasion() && self.settings.pause_on_invasion);
                if wants_pause && pause_for.as_ref().map_or(true, |p| a.level() > p.level()) {
                    pause_for = Some(a.clone());
                }
                self.hud.alert_toasts.push((a, 0.0));
            }
            let excess = self.hud.alert_toasts.len().saturating_sub(MAX_ALERT_TOASTS);
            self.hud.alert_toasts.drain(0..excess);
            if let Some(a) = pause_for {
                if !self.paused && self.campaign.game_over.is_none() {
                    self.paused = true;
                    self.log_event(
                        "alert_autopause",
                        json!({ "day": self.campaign.sim_days, "kind": format!("{:?}", a.kind), "text": a.text }),
                    );
                }
            }
        }
        // Age toasts only while time runs, so a pause gives time to read them.
        if !self.paused {
            for (_, age) in &mut self.hud.alert_toasts {
                *age += real_dt;
            }
        }
        self.hud.alert_toasts.retain(|(a, age)| *age < alert_toast_secs(a.level()));
        self.hud.threats = AlertTracker::threats(&self.campaign, &self.snapshot, me);
    }

    fn alert_selection(site: Option<AlertSite>) -> Option<Selection> {
        match site? {
            AlertSite::City(id) => Some(Selection::City(id)),
            AlertSite::Army(id) => Some(Selection::Army(id)),
        }
    }

    /// Top-left war room: live threat board + recent danger toasts. Click to jump.
    fn war_room(&mut self, ctx: &egui::Context) {
        if self.debug || self.campaign.awaiting_capital || self.is_observer() {
            return;
        }
        let show_board = self.settings.show_threat_board && !self.hud.threats.is_empty();
        if !show_board && self.hud.alert_toasts.is_empty() {
            return;
        }
        let ui_s = self.settings.ui_font_scale;
        let top_off = (42.0 * (1.0 + (ui_s - 1.0) * 0.55)).max(38.0) + 10.0;
        let w = (300.0 * (1.0 + (ui_s - 1.0) * 0.5)).clamp(280.0, 440.0);
        let pulse = 0.5 + 0.5 * (self.start.elapsed().as_secs_f32() * 5.0).sin();
        let mut jump: Option<(f32, f32, Option<Selection>)> = None;
        let mut dismiss: Option<u64> = None;
        let mut toggle_collapse = false;
        let c = &self.campaign;
        let realm_col = |p: usize| c.polities.get(p).map_or(TEXT_DIM, |p| c32(lighten(p.color, 0.45), 1.0));
        egui::Area::new(egui::Id::new("war_room"))
            .anchor(Align2::LEFT_TOP, [14.0, top_off])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_max_width(w);
                ui.spacing_mut().item_spacing.y = 4.0;
                if show_board {
                    let threats = &self.hud.threats;
                    let sieges = threats.iter().filter(|t| matches!(t.kind, ThreatKind::Siege { .. })).count();
                    let edge = if sieges > 0 {
                        Color32::from_rgba_unmultiplied(245, 112, 98, (140.0 + 115.0 * pulse) as u8)
                    } else {
                        WARN
                    };
                    card_frame(CARD_BG, edge, egui::Margin::symmetric(10.0, 6.0)).show(ui, |ui| {
                        ui.set_width(w);
                        ui.horizontal(|ui| {
                            let head = match (sieges, threats.len() - sieges) {
                                (0, n) => format!("⚠ {n} SITE{} THREATENED", if n == 1 { "" } else { "S" }),
                                (s, 0) => format!("⚠ {s} UNDER SIEGE"),
                                (s, n) => format!("⚠ {s} UNDER SIEGE · {n} THREATENED"),
                            };
                            ui.label(RichText::new(head).small().strong().color(if sieges > 0 { BAD } else { WARN }));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let lbl = if self.hud.threats_collapsed { "▸" } else { "▾" };
                                if ui.small_button(lbl).on_hover_text("Collapse / expand threat board").clicked() {
                                    toggle_collapse = true;
                                }
                            });
                        });
                        if self.hud.threats_collapsed {
                            return;
                        }
                        for t in threats.iter().take(MAX_THREAT_ROWS) {
                            let (tag, tag_col) = match t.kind {
                                ThreatKind::Siege { .. } => ("SIEGE", BAD),
                                ThreatKind::Approach { .. } => ("MARCH", WARN),
                            };
                            let name = if t.is_capital { format!("★ {}", t.name) } else { t.name.clone() };
                            let enemy = c.polity_name(t.enemy);
                            let force = if t.armies > 1 {
                                format!("{}×, {:.0}k", t.armies, t.men_k)
                            } else {
                                format!("{:.0}k", t.men_k)
                            };
                            let detail = match t.kind {
                                ThreatKind::Siege { progress, eta_days } => match eta_days {
                                    Some(e) => format!("{:.0}% · falls in ~{e:.1}d", progress * 100.0),
                                    None => format!("{:.0}% · stalled", progress * 100.0),
                                },
                                ThreatKind::Approach { dist_km, eta_days } => match eta_days {
                                    Some(e) => format!("{dist_km:.0} km · ~{e:.0}d out"),
                                    None => format!("{dist_km:.0} km"),
                                },
                            };
                            let resp = ui
                                .horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.label(RichText::new(tag).small().strong().color(tag_col));
                                    ui.label(RichText::new(name).small().strong().color(TEXT_HEAD));
                                    ui.label(RichText::new(format!("{enemy} {force}")).small().color(realm_col(t.enemy)));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(detail).small().monospace().color(TEXT_BODY));
                                    });
                                })
                                .response;
                            if let ThreatKind::Siege { progress, .. } = t.kind {
                                ui.add(
                                    egui::ProgressBar::new(progress)
                                        .desired_height(4.0)
                                        .fill(Color32::from_rgb(200, 70, 60)),
                                );
                            }
                            let resp = resp.interact(egui::Sense::click()).on_hover_text("Click to jump to this site");
                            if resp.clicked() {
                                let sel = Self::alert_selection(Some(t.site));
                                jump = Some((t.lat, t.lon, sel));
                            }
                        }
                        if threats.len() > MAX_THREAT_ROWS {
                            ui.label(
                                RichText::new(format!("+{} more", threats.len() - MAX_THREAT_ROWS)).small().color(TEXT_DIM),
                            );
                        }
                    });
                }
                // Recent alert toasts, newest first.
                for (a, age) in self.hud.alert_toasts.iter().rev() {
                    let age = *age;
                    let life = alert_toast_secs(a.level());
                    let fade = ((life - age) / 1.0).clamp(0.0, 1.0);
                    let col = match a.level() {
                        AlertLevel::Critical => BAD,
                        AlertLevel::Warning => WARN,
                        AlertLevel::Info => GOOD,
                    };
                    let fresh = age < 2.5 && a.level() == AlertLevel::Critical;
                    let edge_a = if fresh { 120.0 + 135.0 * pulse } else { 150.0 } * fade;
                    let edge = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), edge_a as u8);
                    let bg = Color32::from_rgba_unmultiplied(13, 18, 27, (226.0 * fade) as u8);
                    card_frame(bg, edge, egui::Margin::symmetric(10.0, 5.0)).show(ui, |ui| {
                        ui.set_width(w);
                        ui.multiply_opacity(fade);
                        let resp = ui
                            .horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(RichText::new(a.kind.tag()).small().strong().color(col));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("d{:.0}  {}", a.day, a.text)).small().color(TEXT_BODY),
                                    )
                                    .wrap(),
                                );
                            })
                            .response;
                        let resp = resp.interact(egui::Sense::click());
                        let resp = if a.at.is_some() { resp.on_hover_text("Click to jump · right-click to dismiss") } else { resp };
                        if resp.clicked() {
                            if let Some((la, lo)) = a.at {
                                jump = Some((la, lo, Self::alert_selection(a.site)));
                            }
                            dismiss = Some(a.seq);
                        } else if resp.secondary_clicked() {
                            dismiss = Some(a.seq);
                        }
                    });
                }
            });
        if toggle_collapse {
            self.hud.threats_collapsed = !self.hud.threats_collapsed;
        }
        if let Some(seq) = dismiss {
            self.hud.alert_toasts.retain(|(a, _)| a.seq != seq);
        }
        if let Some((la, lo, sel)) = jump {
            self.focus_on(la, lo);
            if let Some(s) = sel {
                // Lost sites are still selectable (they show the new owner).
                self.selection = s;
                self.ribbons_dirty = true;
            }
        }
    }

    /// Pulsing rings on the globe around the player's threatened sites.
    fn paint_threat_rings(&self, painter: &egui::Painter, rect: Rect) {
        if self.hud.threats.is_empty() || self.campaign.awaiting_capital {
            return;
        }
        let t = self.start.elapsed().as_secs_f32();
        for th in &self.hud.threats {
            let Some(p) = self.screen(th.lat, th.lon, rect) else { continue };
            let (col, speed) = match th.kind {
                ThreatKind::Siege { .. } => (BAD, 1.6),
                ThreatKind::Approach { .. } => (WARN, 0.9),
            };
            for k in 0..2 {
                let phase = (t * speed + k as f32 * 0.5).fract();
                let r = 10.0 + 26.0 * phase;
                let a = ((1.0 - phase) * 220.0) as u8;
                painter.circle_stroke(p, r, Stroke::new(2.0, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), a)));
            }
        }
    }

    /// Bottom-right compact Chronicle Ticker (last 4 events above Map Layers).
    fn event_ticker(&mut self, ctx: &egui::Context) {
        if self.debug || !self.hud.ticker_open || self.campaign.log.is_empty() {
            return;
        }
        let bot_off = (52.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.45)).max(48.0);
        egui::Area::new(egui::Id::new("event_ticker"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -bot_off])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(CARD_BG_SOFT, EDGE_DIM, egui::Margin::symmetric(10.0, 6.0)).show(ui, |ui| {
                    let w = (320.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.5)).clamp(300.0, 460.0);
                    ui.set_max_width(w);
                    let c = &self.campaign;
                    for e in c.log.iter().rev().take(4).collect::<Vec<_>>().into_iter().rev() {
                        let col = e
                            .polity
                            .and_then(|p| c.polities.get(p))
                            .map_or(TEXT_DIM, |p| c32(lighten(p.color, 0.45), 0.95));
                        ui.label(RichText::new(format!("d{:<4.0} {}", e.day, e.text)).small().color(col));
                    }
                });
            });
    }

    /// Bottom-right compact Map Layers switcher (replaces old top-bar checkbox clutter).
    fn map_layers_bar(&mut self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::new("map_layers_bar"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -14.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(BAR_BG, EDGE_DIM, egui::Margin::symmetric(8.0, 4.0)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let pill = |ui: &mut egui::Ui, on: bool, text: &str, tip: &str| -> bool {
                            ui.add(
                                egui::Button::new(RichText::new(text).small().color(if on { TEXT_HEAD } else { TEXT_DIM }))
                                    .fill(if on {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 105)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if on { BRASS_DIM } else { EDGE_DIM })),
                            )
                            .on_hover_text(tip)
                            .clicked()
                        };
                        let (fog_lbl, fog_tip) = if self.is_observer() {
                            (
                                "AI Fog",
                                "Toggle AI Military Fog of War (spectator always sees the full map; toggling this controls whether AI realms scout or see everything)",
                            )
                        } else {
                            ("Fog", "Toggle Military Fog of War")
                        };
                        if pill(ui, self.campaign.fog_enabled, fog_lbl, fog_tip) {
                            let fog = !self.campaign.fog_enabled;
                            self.campaign.fog_enabled = fog;
                            self.campaign.refresh_vision();
                            self.ribbons_dirty = true;
                            self.log_event("fog_toggle", json!({ "fog_enabled": fog }));
                        }
                        let mut prefs_changed = false;
                        if pill(ui, self.overlays.sea, "Sea", "Toggle Sea Control overlay") {
                            self.overlays.sea = !self.overlays.sea;
                            self.settings.show_sea_overlay = self.overlays.sea;
                            prefs_changed = true;
                        }
                        if pill(ui, self.overlays.lanes, "Lanes", "Toggle Shipping Lanes") {
                            self.overlays.lanes = !self.overlays.lanes;
                            self.settings.show_shipping_lanes = self.overlays.lanes;
                            self.ribbons_dirty = true;
                            prefs_changed = true;
                        }
                        if pill(ui, self.overlays.roads, "Roads", "Toggle Stone Highways & Railways") {
                            self.overlays.roads = !self.overlays.roads;
                            self.settings.show_roads = self.overlays.roads;
                            self.ribbons_dirty = true;
                            prefs_changed = true;
                        }
                        if pill(ui, self.overlays.ref_cities, "Names", "Toggle World Place Names") {
                            self.overlays.ref_cities = !self.overlays.ref_cities;
                            self.settings.show_place_names = self.overlays.ref_cities;
                            prefs_changed = true;
                        }
                        ui.menu_button(RichText::new("Map").small().color(TEXT_DIM), |ui| {
                            if ui.checkbox(&mut self.overlays.rivers, "Rivers").changed() {
                                self.settings.show_rivers = self.overlays.rivers;
                                prefs_changed = true;
                            }
                            if ui.checkbox(&mut self.overlays.coasts, "Coastlines").changed() {
                                self.settings.show_coasts = self.overlays.coasts;
                                prefs_changed = true;
                            }
                            if ui.checkbox(&mut self.overlays.borders, "Reference Borders").changed() {
                                self.settings.show_borders = self.overlays.borders;
                                prefs_changed = true;
                            }
                        });
                        if pill(ui, self.hud.ticker_open, "Log", "Toggle recent event ticker") {
                            self.hud.ticker_open = !self.hud.ticker_open;
                            self.settings.show_event_ticker = self.hud.ticker_open;
                            prefs_changed = true;
                        }
                        if prefs_changed {
                            self.persist_settings();
                        }
                    });
                });
            });
    }

    /// Floating Settings modal (`Cmd+,` / `Ctrl+,`, Menu -> Settings, or Start Screen).
    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.hud.settings_open {
            return;
        }
        let mut open = self.hud.settings_open;
        let screen = ctx.screen_rect();
        let ui_s = self.settings.ui_font_scale;
        let avail_w = (screen.width() - 48.0).max(340.0);
        let avail_h = (screen.height() - 72.0).max(280.0);
        let win_w = (540.0 * (1.0 + (ui_s - 1.0) * 0.45)).clamp(340.0, avail_w.min(680.0));
        let max_scroll_h = (avail_h - 92.0).max(200.0);

        let mut draft = self.settings.clone();
        let mut changed = false;
        let mut close_clicked = false;
        let music_info = self
            .music
            .as_ref()
            .map(|p| (p.mood().label().to_string(), p.now_playing().unwrap_or_else(|| "—".into())));

        egui::Window::new(RichText::new("SETTINGS").strong().color(TEXT_HEAD))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .min_width(win_w)
            .max_width(win_w)
            .max_height(avail_h)
            .anchor(Align2::CENTER_CENTER, [0.0, -8.0])
            .frame(card_frame(CARD_BG, BRASS, egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                ui.set_width(win_w);
                ui.spacing_mut().slider_width = (win_w * 0.40).clamp(160.0, 260.0);
                egui::ScrollArea::vertical()
                    .id_source("settings_modal_scroll")
                    .max_height(max_scroll_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // ---- 1. Typography & Display ----
                        ui.label(RichText::new("TYPOGRAPHY & DISPLAY").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        card_frame(
                            Color32::from_rgba_unmultiplied(15, 20, 30, 220),
                            EDGE_DIM,
                            egui::Margin::same(10.0),
                        )
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(200.0));

                            // UI Font Size presets + slider
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("UI Font Size").strong().color(TEXT_HEAD));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.0}%", draft.ui_font_scale * 100.0))
                                            .monospace()
                                            .strong()
                                            .color(BRASS),
                                    );
                                });
                            });
                            ui.horizontal_wrapped(|ui| {
                                for &(lbl, preset) in UI_FONT_PRESETS {
                                    let active = (draft.ui_font_scale - preset).abs() < 0.015;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(format!("{lbl} ({:.0}%)", preset * 100.0))
                                                    .small()
                                                    .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                        )
                                        .clicked()
                                    {
                                        draft.ui_font_scale = preset;
                                        changed = true;
                                    }
                                }
                            });
                            let mut ui_pct = (draft.ui_font_scale * 100.0).round();
                            let ui_slider = ui.add(
                                egui::Slider::new(&mut ui_pct, (UI_FONT_MIN * 100.0)..=(UI_FONT_MAX * 100.0))
                                    .step_by(5.0)
                                    .suffix("%")
                                    .text("HUD, menus & modals"),
                            );
                            if ui_slider.changed() {
                                draft.ui_font_scale = (ui_pct / 100.0).clamp(UI_FONT_MIN, UI_FONT_MAX);
                                changed = true;
                            }

                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(6.0);

                            // Map Label Size presets + slider
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Map Label Size").strong().color(TEXT_HEAD));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.0}%", draft.map_font_scale * 100.0))
                                            .monospace()
                                            .strong()
                                            .color(BRASS),
                                    );
                                });
                            });
                            ui.horizontal_wrapped(|ui| {
                                for &(lbl, preset) in MAP_FONT_PRESETS {
                                    let active = (draft.map_font_scale - preset).abs() < 0.015;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(format!("{lbl} ({:.0}%)", preset * 100.0))
                                                    .small()
                                                    .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                        )
                                        .clicked()
                                    {
                                        draft.map_font_scale = preset;
                                        changed = true;
                                    }
                                }
                            });
                            let mut map_pct = (draft.map_font_scale * 100.0).round();
                            let map_slider = ui.add(
                                egui::Slider::new(&mut map_pct, (MAP_FONT_MIN * 100.0)..=(MAP_FONT_MAX * 100.0))
                                    .step_by(5.0)
                                    .suffix("%")
                                    .text("Cities, ports, places & badges"),
                            );
                            if map_slider.changed() {
                                draft.map_font_scale = (map_pct / 100.0).clamp(MAP_FONT_MIN, MAP_FONT_MAX);
                                changed = true;
                            }

                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(6.0);

                            // Overall UI Scale (egui zoom factor)
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Overall UI Scale").strong().color(TEXT_HEAD));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.0}%", draft.ui_scale * 100.0))
                                            .monospace()
                                            .strong()
                                            .color(BRASS),
                                    );
                                });
                            });
                            let mut zoom_pct = (draft.ui_scale * 100.0).round();
                            let zoom_slider = ui
                                .add(
                                    egui::Slider::new(&mut zoom_pct, (UI_SCALE_MIN * 100.0)..=(UI_SCALE_MAX * 100.0))
                                        .step_by(5.0)
                                        .suffix("%")
                                        .text("Scales panels & controls (HiDPI)"),
                                )
                                .on_hover_text("Scales all interface chrome together; keep at 100% to resize text alone.");
                            if zoom_slider.changed() {
                                draft.ui_scale = (zoom_pct / 100.0).clamp(UI_SCALE_MIN, UI_SCALE_MAX);
                                changed = true;
                            }

                            // Live typography preview
                            ui.add_space(8.0);
                            egui::Frame::none()
                                .fill(Color32::from_rgba_unmultiplied(10, 14, 22, 235))
                                .stroke(Stroke::new(1.0, BRASS_DIM))
                                .rounding(egui::Rounding::same(5.0))
                                .inner_margin(egui::Margin::symmetric(10.0, 7.0))
                                .show(ui, |ui| {
                                    ui.set_width((ui.available_width() - 2.0).max(160.0));
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("PREVIEW").small().strong().color(BRASS));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            let mod_key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
                                            ui.label(
                                                RichText::new(format!("{mod_key} +/- adjust · {mod_key}+0 reset"))
                                                    .small()
                                                    .color(TEXT_DIM),
                                            );
                                        });
                                    });
                                    ui.label(
                                        RichText::new("Kingdom of France  ·  Day 412")
                                            .size(draft.ui_pt(15.0))
                                            .strong()
                                            .color(TEXT_HEAD),
                                    );
                                    ui.label(
                                        RichText::new("Body copy: Supply flows outward along rivers, roads, and sea lanes.")
                                            .color(TEXT_BODY),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new("Small label · +42.8g/d").small().color(TEXT_DIM));
                                        ui.label(RichText::new("128k levies").monospace().color(GOOD));
                                        // Sample map city pill rendered at map_font_scale
                                        let sample_font = FontId::proportional(draft.map_pt(11.0));
                                        let galley = ui
                                            .painter()
                                            .layout_no_wrap("★ Paris (Map Label)".to_string(), sample_font, TEXT_HEAD);
                                        let pad = egui::vec2(6.0, 2.5);
                                        let (pill_rect, _) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::hover());
                                        ui.painter().rect(
                                            pill_rect,
                                            egui::Rounding::same(4.0),
                                            Color32::from_rgba_unmultiplied(18, 24, 36, 235),
                                            Stroke::new(1.0, BRASS),
                                        );
                                        ui.painter().galley(pill_rect.min + pad, galley, TEXT_HEAD);
                                    });
                                });
                        });

                        // ---- 2. Audio ----
                        ui.add_space(10.0);
                        ui.label(RichText::new("AUDIO").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        card_frame(
                            Color32::from_rgba_unmultiplied(15, 20, 30, 220),
                            EDGE_DIM,
                            egui::Margin::same(10.0),
                        )
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(200.0));
                            let mut vol_pct = (draft.music_volume * 100.0).round();
                            if ui
                                .add(
                                    egui::Slider::new(&mut vol_pct, 0.0..=100.0)
                                        .step_by(1.0)
                                        .suffix("%")
                                        .text("Music Volume"),
                                )
                                .changed()
                            {
                                draft.music_volume = (vol_pct / 100.0).clamp(0.0, 1.0);
                                changed = true;
                            }
                            if ui.checkbox(&mut draft.music_muted, "Mute Music").changed() {
                                changed = true;
                            }
                            if let Some((mood, cue)) = &music_info {
                                ui.label(RichText::new(format!("Score: {mood}  ·  {cue}")).small().color(TEXT_DIM));
                            } else {
                                ui.label(
                                    RichText::new("Music playback inactive (missing audio device or NF_MUSIC=0)")
                                        .small()
                                        .color(TEXT_DIM),
                                );
                            }
                        });

                        // ---- 3. Map & HUD ----
                        ui.add_space(10.0);
                        ui.label(RichText::new("MAP OVERLAYS & HUD").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        card_frame(
                            Color32::from_rgba_unmultiplied(15, 20, 30, 220),
                            EDGE_DIM,
                            egui::Margin::same(10.0),
                        )
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(200.0));
                            egui::Grid::new("settings_map_hud_grid")
                                .num_columns(2)
                                .spacing([20.0, 5.0])
                                .show(ui, |ui| {
                                    changed |= ui.checkbox(&mut draft.show_sea_overlay, "Sea Control Overlay").changed();
                                    changed |= ui.checkbox(&mut draft.show_shipping_lanes, "Shipping Lanes").changed();
                                    ui.end_row();
                                    changed |= ui.checkbox(&mut draft.show_roads, "Roads & Railways").changed();
                                    changed |= ui.checkbox(&mut draft.show_rivers, "Rivers").changed();
                                    ui.end_row();
                                    changed |= ui.checkbox(&mut draft.show_coasts, "Coastlines").changed();
                                    changed |= ui.checkbox(&mut draft.show_borders, "Reference Borders").changed();
                                    ui.end_row();
                                    changed |= ui.checkbox(&mut draft.show_place_names, "World Place Names").changed();
                                    changed |= ui.checkbox(&mut draft.show_outliner, "Forces Outliner [O]").changed();
                                    ui.end_row();
                                    changed |= ui.checkbox(&mut draft.show_event_ticker, "Event Log Ticker").changed();
                                    changed |= ui.checkbox(&mut draft.show_threat_board, "Threat Board").changed();
                                    ui.end_row();
                                });
                        });

                        // ---- 4. Alerts ----
                        ui.add_space(10.0);
                        ui.label(RichText::new("DANGER ALERTS").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        card_frame(
                            Color32::from_rgba_unmultiplied(15, 20, 30, 220),
                            EDGE_DIM,
                            egui::Margin::same(10.0),
                        )
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(200.0));
                            changed |= ui
                                .checkbox(&mut draft.pause_on_siege, "Pause when a siege begins, a city falls, or war is declared on you")
                                .changed();
                            changed |= ui
                                .checkbox(&mut draft.pause_on_invasion, "Pause when an enemy army marches on your cities")
                                .changed();
                        });
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Reset Fonts")
                        .on_hover_text("Reset UI Font Size, Map Label Size, and UI Scale to 100%")
                        .clicked()
                    {
                        draft.reset_typography();
                        changed = true;
                    }
                    if ui
                        .button("Reset All Defaults")
                        .on_hover_text("Restore all settings to factory defaults")
                        .clicked()
                    {
                        draft = Settings::default();
                        changed = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Close  [Esc]").strong().color(TEXT_HEAD))
                                    .fill(Color32::from_rgba_unmultiplied(150, 122, 62, 120))
                                    .stroke(Stroke::new(1.1, BRASS)),
                            )
                            .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });
            });

        if changed {
            self.settings = draft;
            self.apply_all_settings(ctx);
        }
        self.hud.settings_open = open && !close_clicked;
    }

    /// Floating Imperial Ledger modal window (`L`): Powers, Trade & Lanes, and full Chronicle.
    fn ledger_window(&mut self, ctx: &egui::Context) {
        if !self.hud.ledger_open {
            return;
        }
        let mut open = self.hud.ledger_open;
        let mut focus_capital: Option<(f32, f32)> = None;
        enum DipCmd {
            DeclareWar(usize),
            ProposeAlliance(usize),
            OfferPeace(usize),
            DraftTreaty(usize),
            BreakAlliance(usize),
            SendSubsidy(usize),
            AcceptProp(u32),
            DeclineProp(u32),
            ClearTarget,
        }
        enum CityCmd {
            Build(u32, CityBuilding),
            MassBuild(CityBuilding, Vec<u32>),
            CancelActive(u32),
            CancelQueued(u32, usize),
        }
        let mut dip_cmd: Option<DipCmd> = None;
        let mut city_cmd: Option<CityCmd> = None;
        let mut select_city: Option<u32> = None;
        let mut take_cmd_pid: Option<usize> = None;
        let obs = self.is_observer();
        let me = self.player();
        if obs && self.hud.ledger_tab == LedgerTab::Cities {
            self.hud.ledger_tab = LedgerTab::Powers;
        }
        let screen = ctx.screen_rect();
        let win_w = (screen.width() - 64.0).clamp(620.0, 960.0);
        let win_h = (screen.height() - 120.0).clamp(400.0, 620.0);
        egui::Window::new(RichText::new("IMPERIAL LEDGER & DIPLOMACY").strong().color(TEXT_HEAD))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .order(egui::Order::Foreground)
            .default_size([win_w, win_h])
            .min_size([620.0, 380.0])
            .anchor(Align2::CENTER_CENTER, [0.0, -8.0])
            .frame(card_frame(CARD_BG, BRASS, egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut tabs: Vec<(LedgerTab, &str)> = vec![
                        (LedgerTab::Diplomacy, if obs { "Wars & Pacts" } else { "Diplomacy" }),
                        (LedgerTab::Relations, "Relations Graph [G]"),
                    ];
                    if !obs {
                        tabs.push((LedgerTab::Cities, "Cities & Upgrades [B]"));
                    }
                    tabs.extend([
                        (LedgerTab::Powers, "Great Powers"),
                        (LedgerTab::Trade, "Trade & Lanes"),
                        (LedgerTab::Chronicle, "Chronicle"),
                    ]);
                    for (tab, lbl) in tabs {
                        let active = self.hud.ledger_tab == tab;
                        if ui
                            .add(
                                egui::Button::new(RichText::new(lbl).strong().color(if active { TEXT_HEAD } else { TEXT_DIM }))
                                    .fill(if active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 120)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                            )
                            .clicked()
                        {
                            self.hud.ledger_tab = tab;
                        }
                    }
                });
                ui.separator();
                let use_outer_scroll = !matches!(self.hud.ledger_tab, LedgerTab::Relations | LedgerTab::Cities);
                let mut render_body = |ui: &mut egui::Ui| {
                    match self.hud.ledger_tab {
                        LedgerTab::Diplomacy if obs => {
                            let c = &self.campaign;
                            let n = c.polities.len();
                            let mut wars: Vec<(usize, usize, f64)> = Vec::new();
                            let mut alliances: Vec<(usize, usize, f64)> = Vec::new();
                            let mut flashpoints: Vec<(usize, usize, f32, f32)> = Vec::new();
                            for i in 0..n {
                                if !c.polities[i].alive {
                                    continue;
                                }
                                for j in (i + 1)..n {
                                    if !c.polities[j].alive {
                                        continue;
                                    }
                                    match c.dip_state(i, j) {
                                        DipState::War => {
                                            let since = c.relations.get(i).and_then(|r| r.get(j)).map_or(0.0, |r| r.changed_day);
                                            wars.push((i, j, (c.sim_days - since).max(0.0)));
                                        }
                                        DipState::Alliance => {
                                            let since = c.relations.get(i).and_then(|r| r.get(j)).map_or(0.0, |r| r.changed_day);
                                            alliances.push((i, j, (c.sim_days - since).max(0.0)));
                                        }
                                        DipState::Peace => {
                                            let fr = c.border_friction(i, j);
                                            if fr >= 8.0 {
                                                flashpoints.push((i, j, fr, c.opinion(i, j)));
                                            }
                                        }
                                    }
                                }
                            }
                            wars.sort_by(|a, b| b.2.total_cmp(&a.2));
                            flashpoints.sort_by(|a, b| b.2.total_cmp(&a.2));

                            ui.label(RichText::new(format!("ACTIVE WARS ({})", wars.len())).small().strong().color(BAD));
                            if wars.is_empty() {
                                ui.label(RichText::new("No active wars — realms are building strength or observing truces.").small().color(TEXT_DIM));
                            } else {
                                for (a, b, dur) in &wars {
                                    let pa = &c.polities[*a];
                                    let pb = &c.polities[*b];
                                    ui.horizontal(|ui| {
                                        if ui
                                            .selectable_label(false, RichText::new(&pa.name).strong().color(c32(lighten(pa.color, 0.3), 1.0)))
                                            .clicked()
                                        {
                                            if let Some(cap) = c.cities.iter().find(|ci| ci.owner == *a && ci.is_capital) {
                                                focus_capital = Some((cap.lat, cap.lon));
                                            }
                                        }
                                        ui.label(RichText::new("vs").small().strong().color(BAD));
                                        if ui
                                            .selectable_label(false, RichText::new(&pb.name).strong().color(c32(lighten(pb.color, 0.3), 1.0)))
                                            .clicked()
                                        {
                                            if let Some(cap) = c.cities.iter().find(|ci| ci.owner == *b && ci.is_capital) {
                                                focus_capital = Some((cap.lat, cap.lon));
                                            }
                                        }
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(RichText::new(format!("{dur:.0}d")).small().monospace().color(TEXT_DIM));
                                        });
                                    });
                                }
                            }

                            ui.add_space(8.0);
                            ui.label(RichText::new(format!("ALLIANCES ({})", alliances.len())).small().strong().color(GOOD));
                            if alliances.is_empty() {
                                ui.label(RichText::new("No active alliances.").small().color(TEXT_DIM));
                            } else {
                                for (a, b, dur) in &alliances {
                                    let pa = &c.polities[*a];
                                    let pb = &c.polities[*b];
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&pa.name).strong().color(c32(lighten(pa.color, 0.3), 1.0)));
                                        ui.label(RichText::new("+").small().strong().color(GOOD));
                                        ui.label(RichText::new(&pb.name).strong().color(c32(lighten(pb.color, 0.3), 1.0)));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(RichText::new(format!("{dur:.0}d")).small().monospace().color(TEXT_DIM));
                                        });
                                    });
                                }
                            }

                            if !flashpoints.is_empty() {
                                ui.add_space(8.0);
                                ui.label(RichText::new("BORDER FLASHPOINTS").small().strong().color(WARN));
                                for (a, b, fr, op) in flashpoints.into_iter().take(10) {
                                    let pa = &c.polities[a];
                                    let pb = &c.polities[b];
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&pa.name).small().color(c32(lighten(pa.color, 0.3), 1.0)));
                                        ui.label(RichText::new("—").small().color(TEXT_DIM));
                                        ui.label(RichText::new(&pb.name).small().color(c32(lighten(pb.color, 0.3), 1.0)));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(format!("friction {fr:.0}  •  opinion {op:+.0}"))
                                                    .small()
                                                    .monospace()
                                                    .color(if fr > 28.0 { WARN } else { TEXT_DIM }),
                                            );
                                        });
                                    });
                                }
                            }
                        }
                        LedgerTab::Diplomacy => {
                            let c = &self.campaign;
                            // Incoming diplomatic dispatches addressed to the player.
                            let incoming: Vec<_> = c.proposals.iter().filter(|p| p.to == me).cloned().collect();
                            if !incoming.is_empty() {
                                ui.label(RichText::new("INCOMING DISPATCHES").small().strong().color(GOOD));
                                for prop in incoming {
                                    let from_name = c.polity_name(prop.from);
                                    let is_demand = matches!(prop.kind, ProposalKind::SubsidyDemand(_));
                                    let title = match prop.kind {
                                        ProposalKind::Alliance => format!("{from_name} proposes an Alliance"),
                                        ProposalKind::Peace => format!("{from_name} offers a Peace Treaty"),
                                        ProposalKind::Coalition(h) => {
                                            format!("{from_name} invites you to a Grand Coalition against {}", c.polity_name(h))
                                        }
                                        ProposalKind::SubsidyDemand(gold) => {
                                            format!("{from_name} demands {gold}g in alliance subsidies")
                                        }
                                    };
                                    let border = if is_demand { WARN } else { GOOD };
                                    card_frame(PILL_BG, border, egui::Margin::symmetric(10.0, 6.0)).show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.label(RichText::new(title).strong().color(if is_demand {
                                                    Color32::from_rgb(255, 232, 168)
                                                } else {
                                                    TEXT_HEAD
                                                }));
                                                let left = (prop.expires_day - c.sim_days).max(0.0);
                                                let tail = if is_demand {
                                                    format!("{left:.0}d left (unanswered breaks pact)")
                                                } else {
                                                    format!("{left:.0}d left")
                                                };
                                                ui.label(
                                                    RichText::new(format!("{}  •  {tail}", prop.reason))
                                                        .small()
                                                        .color(TEXT_DIM),
                                                );
                                            });
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                match prop.kind {
                                                    ProposalKind::SubsidyDemand(gold) => {
                                                        if ui
                                                            .button(RichText::new("Refuse (Break Pact)").small().color(BAD))
                                                            .on_hover_text("Refuse the demand and dissolve the alliance (45d truce)")
                                                            .clicked()
                                                        {
                                                            dip_cmd = Some(DipCmd::DeclineProp(prop.id));
                                                        }
                                                        let can_pay = c.polities[me].treasury >= gold as f32;
                                                        let pay_btn = ui.add_enabled(
                                                            can_pay,
                                                            egui::Button::new(
                                                                RichText::new(format!("Pay {gold}g"))
                                                                    .small()
                                                                    .strong()
                                                                    .color(if can_pay { Color32::WHITE } else { TEXT_DIM }),
                                                            )
                                                            .fill(if can_pay {
                                                                Color32::from_rgba_unmultiplied(128, 86, 24, 235)
                                                            } else {
                                                                PILL_BG
                                                            })
                                                            .stroke(Stroke::new(1.0, if can_pay { WARN } else { EDGE_DIM })),
                                                        );
                                                        if pay_btn.clicked() {
                                                            dip_cmd = Some(DipCmd::AcceptProp(prop.id));
                                                        }
                                                        pay_btn
                                                            .on_hover_text("Pay subsidy (+25 opinion, 90d pact reassurance)")
                                                            .on_disabled_hover_text(format!(
                                                                "Need {gold}g in treasury (have {:.0}g)",
                                                                c.polities[me].treasury
                                                            ));
                                                    }
                                                    _ => {
                                                        if ui.button(RichText::new("Decline").small().color(TEXT_DIM)).clicked() {
                                                            dip_cmd = Some(DipCmd::DeclineProp(prop.id));
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(RichText::new("Accept").small().strong().color(Color32::WHITE))
                                                                    .fill(Color32::from_rgba_unmultiplied(44, 118, 72, 230))
                                                                    .stroke(Stroke::new(1.0, GOOD)),
                                                            )
                                                            .clicked()
                                                        {
                                                            dip_cmd = Some(DipCmd::AcceptProp(prop.id));
                                                        }
                                                    }
                                                }
                                            });
                                        });
                                    });
                                }
                                ui.add_space(6.0);
                            }

                            // Foreign realms relations table.
                            egui::Grid::new("dip_relations")
                                .num_columns(5)
                                .spacing([12.0, 6.0])
                                .striped(true)
                                .show(ui, |ui| {
                                    for h in ["Realm", "Status", "Opinion", "Friction", "Actions"] {
                                        ui.label(RichText::new(h).small().strong().color(BRASS));
                                    }
                                    ui.end_row();
                                    let my_cap = c
                                        .cities
                                        .iter()
                                        .find(|ci| ci.owner == me && ci.is_capital)
                                        .or_else(|| c.cities.iter().find(|ci| ci.owner == me))
                                        .map(|ci| (ci.lat, ci.lon));
                                    let mut foreign: Vec<usize> = (0..c.polities.len())
                                        .filter(|&i| i != me && c.polities[i].alive)
                                        .collect();
                                    foreign.sort_by(|&a, &b| {
                                        let tier = |pid: usize| match c.dip_state(me, pid) {
                                            DipState::War => 0u8,
                                            DipState::Alliance => 1u8,
                                            DipState::Peace => 2u8,
                                        };
                                        let dist = |pid: usize| -> f32 {
                                            let Some((mla, mlo)) = my_cap else { return 0.0 };
                                            c.cities
                                                .iter()
                                                .find(|ci| ci.owner == pid && ci.is_capital)
                                                .or_else(|| c.cities.iter().find(|ci| ci.owner == pid))
                                                .map_or(f32::INFINITY, |ci| great_circle_km(mla, mlo, ci.lat, ci.lon))
                                        };
                                        tier(a)
                                            .cmp(&tier(b))
                                            .then_with(|| c.border_friction(me, b).total_cmp(&c.border_friction(me, a)))
                                            .then_with(|| dist(a).total_cmp(&dist(b)))
                                    });
                                    for i in foreign {
                                        let p = &c.polities[i];
                                        let col = c32(lighten(p.color, 0.25), 1.0);
                                        if ui
                                            .selectable_label(false, RichText::new(&p.name).strong().color(col))
                                            .on_hover_text("Click to pan to capital")
                                            .clicked()
                                        {
                                            if let Some(cap) = c.cities.iter().find(|ci| ci.owner == i && ci.is_capital) {
                                                focus_capital = Some((cap.lat, cap.lon));
                                            }
                                        }
                                        let st = c.dip_state(me, i);
                                        let truce = c.truce_remaining(me, i);
                                        let endgame_warn = if st == DipState::Alliance {
                                            c.endgame_break_reason(i, me)
                                        } else {
                                            None
                                        };
                                        let strain_warn = if st == DipState::Alliance && endgame_warn.is_none() {
                                            c.alliance_strain_reason(i, me)
                                        } else {
                                            None
                                        };
                                        let (st_txt, st_col, st_tip) = match st {
                                            DipState::War => ("AT WAR".to_string(), BAD, None),
                                            DipState::Alliance if endgame_warn.is_some() => (
                                                "ALLIED !".to_string(),
                                                BAD,
                                                endgame_warn.map(|r| format!("Imminent pact collapse — {r}")),
                                            ),
                                            DipState::Alliance if strain_warn.is_some() => (
                                                "STRAINED".to_string(),
                                                WARN,
                                                strain_warn.map(|r| format!("{r} — send subsidies or expect a concession demand")),
                                            ),
                                            DipState::Alliance => ("ALLIED".to_string(), GOOD, None),
                                            DipState::Peace if truce > 0.5 => (format!("TRUCE {:.0}d", truce.ceil()), WARN, None),
                                            DipState::Peace => ("PEACE".to_string(), TEXT_DIM, None),
                                        };
                                        let st_lbl = ui.label(RichText::new(st_txt).small().strong().color(st_col));
                                        if let Some(tip) = st_tip {
                                            st_lbl.on_hover_text(tip);
                                        }

                                        let bd = c.opinion_breakdown(me, i);
                                        let op_col = if bd.total >= 15.0 {
                                            GOOD
                                        } else if bd.total <= -15.0 {
                                            BAD
                                        } else {
                                            TEXT_BODY
                                        };
                                        ui.label(RichText::new(format!("{:+.0}", bd.total)).monospace().color(op_col))
                                            .on_hover_ui(|ui| {
                                                ui.label(RichText::new("OPINION DRIVERS").small().strong().color(BRASS));
                                                ui.label(RichText::new(format!("Base:             {:+.0}", bd.base)).small().monospace());
                                                ui.label(
                                                    RichText::new(format!("Border friction:  {:+.0}", bd.friction_pen))
                                                        .small()
                                                        .monospace()
                                                        .color(if bd.friction_pen < -10.0 { WARN } else { TEXT_BODY }),
                                                );
                                                if bd.shared_enemies > 0.0 {
                                                    ui.label(
                                                        RichText::new(format!("Shared enemies:   {:+.0}", bd.shared_enemies))
                                                            .small()
                                                            .monospace()
                                                            .color(GOOD),
                                                    );
                                                }
                                                if bd.hegemon_mod.abs() > 0.5 {
                                                    let lbl = if bd.hegemon_mod > 0.0 { "Hegemon solidarity" } else { "Hegemon threat" };
                                                    ui.label(
                                                        RichText::new(format!("{lbl}: {:+.0}", bd.hegemon_mod))
                                                            .small()
                                                            .monospace()
                                                            .color(if bd.hegemon_mod > 0.0 { GOOD } else { BAD }),
                                                    );
                                                }
                                                if bd.state_mod.abs() > 0.5 {
                                                    ui.label(RichText::new(format!("Current state:    {:+.0}", bd.state_mod)).small().monospace());
                                                }
                                                if bd.goodwill_mod.abs() > 0.5 {
                                                    let lbl = if bd.goodwill_mod > 0.0 {
                                                        "Subsidies / pact: "
                                                    } else {
                                                        "Broken pact:      "
                                                    };
                                                    ui.label(
                                                        RichText::new(format!("{lbl}{:+.0}", bd.goodwill_mod))
                                                            .small()
                                                            .monospace()
                                                            .color(if bd.goodwill_mod > 0.0 { GOOD } else { BAD }),
                                                    );
                                                }
                                                if bd.trespass_mod < -0.5 {
                                                    let lbl = if c.trespass_grievance(i, me) >= c.trespass_grievance(me, i) {
                                                        "Our troops on their soil: "
                                                    } else {
                                                        "Their troops on our soil: "
                                                    };
                                                    ui.label(
                                                        RichText::new(format!("{lbl}{:+.0}", bd.trespass_mod))
                                                            .small()
                                                            .monospace()
                                                            .color(BAD),
                                                    );
                                                }
                                            });

                                        let fr = c.border_friction(me, i);
                                        let fr_col = if fr > 30.0 {
                                            BAD
                                        } else if fr > 12.0 {
                                            WARN
                                        } else {
                                            TEXT_DIM
                                        };
                                        ui.label(RichText::new(format!("{fr:.0}")).small().monospace().color(fr_col))
                                            .on_hover_text("Geographic border friction from overlapping land & sea fluid influence");

                                        ui.horizontal(|ui| {
                                            match st {
                                                DipState::Peace => {
                                                    let (will_ally, ally_why) = c.will_accept_alliance(me, i);
                                                    let ally_btn = ui.add_enabled(
                                                        will_ally,
                                                        egui::Button::new(RichText::new("Alliance").small().color(if will_ally { GOOD } else { TEXT_DIM })),
                                                    );
                                                    if ally_btn.clicked() {
                                                        dip_cmd = Some(DipCmd::ProposeAlliance(i));
                                                    }
                                                    ally_btn.on_hover_text(&ally_why).on_disabled_hover_text(&ally_why);

                                                    let sub_res = c.can_send_subsidy(me, i);
                                                    let sub_amt = c.proactive_subsidy_gold(me, i);
                                                    let sub_btn = ui.add_enabled(
                                                        sub_res.is_ok(),
                                                        egui::Button::new(RichText::new(format!("Subsidize {sub_amt}g")).small().color(if sub_res.is_ok() {
                                                            Color32::from_rgb(245, 214, 120)
                                                        } else {
                                                            TEXT_DIM
                                                        })),
                                                    );
                                                    if sub_btn.clicked() {
                                                        dip_cmd = Some(DipCmd::SendSubsidy(i));
                                                    }
                                                    match sub_res {
                                                        Ok(a) => {
                                                            sub_btn.on_hover_text(format!(
                                                                "Send {a}g to court {} (+15 opinion, 30d cooldown)",
                                                                p.name
                                                            ));
                                                        }
                                                        Err(why) => {
                                                            sub_btn.on_disabled_hover_text(why);
                                                        }
                                                    }

                                                    let war_ok = c.can_declare_war(me, i);
                                                    let war_btn = ui.add_enabled(
                                                        war_ok.is_ok(),
                                                        egui::Button::new(RichText::new("Declare War").small().color(if war_ok.is_ok() { BAD } else { TEXT_DIM })),
                                                    );
                                                    if war_btn.clicked() {
                                                        dip_cmd = Some(DipCmd::DeclareWar(i));
                                                    }
                                                    if let Err(why) = war_ok {
                                                        war_btn.on_disabled_hover_text(why);
                                                    } else {
                                                        war_btn.on_hover_text("Open hostilities (triggers allies' calls to arms)");
                                                    }
                                                }
                                                DipState::War => {
                                                    let (will_peace, peace_why) = if c.is_human_controlled(i) {
                                                        (true, "Send a white peace offer".to_string())
                                                    } else {
                                                        c.will_accept_peace(me, i)
                                                    };
                                                    if ui
                                                        .button(RichText::new("Terms…").small().color(TEXT_HEAD))
                                                        .on_hover_text(format!("Demand or offer cities and gold (war score {:+.0})", c.war_score(me, i)))
                                                        .clicked()
                                                    {
                                                        dip_cmd = Some(DipCmd::DraftTreaty(i));
                                                    }
                                                    let pbtn = ui.add_enabled(
                                                        will_peace,
                                                        egui::Button::new(RichText::new("White Peace").small().color(if will_peace { TEXT_HEAD } else { TEXT_DIM })),
                                                    );
                                                    if pbtn.clicked() {
                                                        dip_cmd = Some(DipCmd::OfferPeace(i));
                                                    }
                                                    pbtn.on_hover_text(&peace_why).on_disabled_hover_text(&peace_why);
                                                }
                                                DipState::Alliance => {
                                                    let sub_res = c.can_send_subsidy(me, i);
                                                    let sub_amt = c.proactive_subsidy_gold(me, i);
                                                    let sub_btn = ui.add_enabled(
                                                        sub_res.is_ok(),
                                                        egui::Button::new(RichText::new(format!("Subsidize {sub_amt}g")).small().color(if sub_res.is_ok() {
                                                            Color32::from_rgb(245, 214, 120)
                                                        } else {
                                                            TEXT_DIM
                                                        })),
                                                    );
                                                    if sub_btn.clicked() {
                                                        dip_cmd = Some(DipCmd::SendSubsidy(i));
                                                    }
                                                    match sub_res {
                                                        Ok(a) => {
                                                            sub_btn.on_hover_text(format!(
                                                                "Send {a}g to prop up {} (+15 opinion, 45d pact reassurance)",
                                                                p.name
                                                            ));
                                                        }
                                                        Err(why) => {
                                                            sub_btn.on_disabled_hover_text(why);
                                                        }
                                                    }
                                                    if ui
                                                        .button(RichText::new("Break Alliance").small().color(WARN))
                                                        .on_hover_text("Dissolve alliance (45d truce before war)")
                                                        .clicked()
                                                    {
                                                        dip_cmd = Some(DipCmd::BreakAlliance(i));
                                                    }
                                                }
                                            }
                                        });
                                        ui.end_row();
                                    }
                                });

                            // Allied War Target coordination status.
                            let allies = c.allies_of(me);
                            if !allies.is_empty() {
                                ui.add_space(8.0);
                                ui.separator();
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("ALLIED WAR TARGET:").small().strong().color(BRASS));
                                    if let Some(wt) = c.war_target_of(me) {
                                        ui.label(RichText::new(&wt.label).small().strong().color(TEXT_HEAD));
                                        if ui.small_button("Pan").clicked() {
                                            focus_capital = Some((wt.lat, wt.lon));
                                        }
                                        if ui.small_button("Clear").clicked() {
                                            dip_cmd = Some(DipCmd::ClearTarget);
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new("None — select a hostile City and click 'Mark Allied Target'")
                                                .small()
                                                .color(TEXT_DIM),
                                        );
                                    }
                                });
                            }
                        }
                        LedgerTab::Powers => {
                            {
                                let c = &self.campaign;
                                let shares = c.polity_power_shares();
                                let lead = shares.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1));
                                if let Some((who, share)) = lead {
                                    ui.label(
                                        RichText::new(format!(
                                            "Supremacy: hold {:.0}% of world power, {SUPREMACY_RATIO:.2}x the runner-up, for {SUPREMACY_DAYS:.0} days to win.  Leader: {} ({:.0}%)",
                                            c.supremacy_bar() * 100.0,
                                            c.polity_name(who),
                                            share * 100.0
                                        ))
                                        .small()
                                        .color(BRASS),
                                    );
                                    ui.add_space(4.0);
                                }
                            }
                            let c = &self.campaign;
                            let mut order: Vec<usize> = (0..c.polities.len()).collect();
                            order.sort_by(|&a, &b| c.polities[b].land_mass.total_cmp(&c.polities[a].land_mass));
                            egui::Grid::new("ledger_powers")
                                .num_columns(if obs { 10 } else { 9 })
                                .spacing([12.0, 5.0])
                                .striped(true)
                                .show(ui, |ui| {
                                    for h in ["Realm", "Epoch", "Tech", "Land", "Sea", "Cities", "Ports", "Gold", "Net/d"] {
                                        ui.label(RichText::new(h).small().strong().color(BRASS));
                                    }
                                    if obs {
                                        ui.label(RichText::new("").small());
                                    }
                                    ui.end_row();
                                    for i in order {
                                        let p = &c.polities[i];
                                        let col = if p.alive { c32(lighten(p.color, 0.25), 1.0) } else { TEXT_DIM };
                                        let mut n = p.name.clone();
                                        if p.is_player {
                                            n.push_str(" (you)");
                                        }
                                        if !p.alive {
                                            n = format!("† {n}");
                                        }
                                        let clicked = ui
                                            .selectable_label(false, RichText::new(n).strong().color(col))
                                            .on_hover_text("Click to pan to capital")
                                            .clicked();
                                        if clicked {
                                            if let Some(cap) = c.cities.iter().find(|ci| ci.owner == i && ci.is_capital) {
                                                focus_capital = Some((cap.lat, cap.lon));
                                            }
                                        }
                                        let ep = match c.polity_era(i) {
                                            Era::Ancient => "Ancient",
                                            Era::Napoleonic => "Napoleonic",
                                            Era::Rail => "Rail",
                                            Era::Modern => "Modern",
                                        };
                                        ui.label(RichText::new(ep).small().color(BRASS));
                                        ui.label(RichText::new(format!("{}/{}", p.tech.unlocked.len(), TechId::ALL.len())).small().monospace());
                                        ui.label(RichText::new(format!("{:.0}k", p.land_mass)).monospace());
                                        ui.label(RichText::new(format!("{:.0}k", p.sea_mass)).monospace());
                                        ui.label(RichText::new(format!("{}", c.cities.iter().filter(|x| x.owner == i).count())).monospace());
                                        ui.label(RichText::new(format!("{}", c.cities.iter().filter(|x| x.owner == i && x.is_port()).count())).monospace());
                                        ui.label(RichText::new(format!("{:.0}g", p.treasury)).monospace().color(Color32::from_rgb(245, 214, 120)));
                                        let ncol = if p.net_income >= 0.0 { GOOD } else { BAD };
                                        ui.label(RichText::new(format!("{:+.2}", p.net_income)).monospace().color(ncol));
                                        if obs {
                                            if p.alive {
                                                if ui
                                                    .small_button("Command")
                                                    .on_hover_text(format!("Jump in and take command of {}", p.name))
                                                    .clicked()
                                                {
                                                    take_cmd_pid = Some(i);
                                                }
                                            } else {
                                                ui.label("");
                                            }
                                        }
                                        ui.end_row();
                                    }
                                });
                        }
                        LedgerTab::Trade => {
                            self.lanes_section(ui);
                        }
                        LedgerTab::Cities => {
                            let c = &self.campaign;
                            let treasury = c.polities[me].treasury;
                            let net = c.polities[me].net_income;
                            let my_cities: Vec<&City> = c.cities.iter().filter(|ci| ci.owner == me).collect();
                            let total_cities = my_cities.len();
                            let coastal_cities = my_cities.iter().filter(|ci| ci.is_port()).count();
                            let active_builds = my_cities.iter().filter(|ci| ci.building_in_progress.is_some()).count();
                            let queued_builds: usize = my_cities.iter().map(|ci| ci.building_queue.len()).sum();

                            // Top summary & filter/sort controls.
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("Treasury {:.0}g", treasury))
                                        .strong()
                                        .monospace()
                                        .color(Color32::from_rgb(245, 214, 120)),
                                );
                                ui.label(
                                    RichText::new(format!("({net:+.2}/d)"))
                                        .small()
                                        .monospace()
                                        .color(if net >= 0.0 { GOOD } else { BAD }),
                                );
                                ui.label(RichText::new("•").color(TEXT_DIM));
                                ui.label(
                                    RichText::new(format!(
                                        "{total_cities} cities ({coastal_cities} coastal)  •  {active_builds} building, {queued_builds} queued"
                                    ))
                                    .small()
                                    .color(TEXT_BODY),
                                );
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Filter:").small().strong().color(BRASS));
                                for (f, lbl) in [
                                    (CityFilter::All, "All"),
                                    (CityFilter::Coastal, "Coastal"),
                                    (CityFilter::Inland, "Inland"),
                                    (CityFilter::Idle, "Idle"),
                                    (CityFilter::Unfortified, "Unfortified"),
                                ] {
                                    let active = self.hud.city_filter == f;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(lbl).small().color(if active { TEXT_HEAD } else { TEXT_DIM }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                        )
                                        .clicked()
                                    {
                                        self.hud.city_filter = f;
                                    }
                                }
                                ui.add_space(10.0);
                                ui.label(RichText::new("Sort:").small().strong().color(BRASS));
                                for (s, lbl) in [
                                    (CitySort::Size, "Size"),
                                    (CitySort::Basin, "Basin"),
                                    (CitySort::Name, "Name"),
                                    (CitySort::Coastal, "Coastal"),
                                ] {
                                    let active = self.hud.city_sort == s;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(lbl).small().color(if active { TEXT_HEAD } else { TEXT_DIM }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(64, 96, 138, 130)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if active { Color32::from_rgb(130, 195, 240) } else { EDGE_DIM })),
                                        )
                                        .clicked()
                                    {
                                        self.hud.city_sort = s;
                                    }
                                }
                            });

                            let mut filtered: Vec<&City> = my_cities
                                .into_iter()
                                .filter(|ci| match self.hud.city_filter {
                                    CityFilter::All => true,
                                    CityFilter::Coastal => ci.is_port(),
                                    CityFilter::Inland => !ci.is_port(),
                                    CityFilter::Idle => ci.building_in_progress.is_none() && ci.building_queue.is_empty(),
                                    CityFilter::Unfortified => !ci.has_or_queued(CityBuilding::Fortress),
                                })
                                .collect();
                            match self.hud.city_sort {
                                CitySort::Size => filtered.sort_by(|a, b| {
                                    b.is_capital
                                        .cmp(&a.is_capital)
                                        .then_with(|| b.size.total_cmp(&a.size))
                                        .then_with(|| a.name.cmp(&b.name))
                                }),
                                CitySort::Basin => filtered.sort_by(|a, b| {
                                    b.basin_wealth
                                        .total_cmp(&a.basin_wealth)
                                        .then_with(|| b.size.total_cmp(&a.size))
                                }),
                                CitySort::Name => filtered.sort_by(|a, b| a.name.cmp(&b.name)),
                                CitySort::Coastal => filtered.sort_by(|a, b| {
                                    b.is_port()
                                        .cmp(&a.is_port())
                                        .then_with(|| b.size.total_cmp(&a.size))
                                        .then_with(|| a.name.cmp(&b.name))
                                }),
                            }

                            // Mass-Upgrade action strip for currently filtered cities.
                            ui.add_space(6.0);
                            card_frame(
                                Color32::from_rgba_unmultiplied(15, 22, 34, 225),
                                EDGE_DIM,
                                egui::Margin::symmetric(10.0, 7.0),
                            )
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!("MASS BUILD / QUEUE ({} shown):", filtered.len()))
                                            .small()
                                            .strong()
                                            .color(BRASS),
                                    );
                                    for b in CityBuilding::ALL {
                                        let tech_ok = b.required_tech().map_or(true, |t| c.polities[me].tech.has(t));
                                        let price = c.upgrade_price(me, b);
                                        let extra_slots = c.polity_effects(me).extra_slots;
                                        let eligible: Vec<u32> = if tech_ok {
                                            filtered
                                                .iter()
                                                .filter(|ci| {
                                                    !ci.has_or_queued(b)
                                                        && (!b.requires_port() || ci.is_port())
                                                        && ci.size >= b.min_city_size()
                                                        && b.requires_building().map_or(true, |req| ci.has_or_queued(req))
                                                        && (!b.takes_slot() || ci.has_free_slot(extra_slots))
                                                        && !ci.is_restless()
                                                })
                                                .map(|ci| ci.id)
                                                .collect()
                                        } else {
                                            Vec::new()
                                        };
                                        let afford = if price > 0.0 {
                                            ((treasury / price).floor().max(0.0) as usize).min(eligible.len())
                                        } else {
                                            eligible.len()
                                        };
                                        let batch_cost = afford as f32 * price;
                                        let is_harbour = b.requires_port();
                                        let tag = if is_harbour {
                                            format!("⚓{}", b.short_tag())
                                        } else {
                                            b.short_tag().to_string()
                                        };
                                        let btn_lbl = if !tech_ok {
                                            format!("{tag} 🔒")
                                        } else if eligible.is_empty() {
                                            format!("{tag} ✓")
                                        } else if afford > 0 {
                                            format!("{tag} ×{afford} ({batch_cost:.0}g)")
                                        } else {
                                            format!("{tag} 0/{}", eligible.len())
                                        };
                                        let enabled = tech_ok && afford > 0;
                                        let accent = if is_harbour {
                                            Color32::from_rgb(122, 214, 242)
                                        } else {
                                            BRASS
                                        };
                                        let fill = if enabled {
                                            if is_harbour {
                                                Color32::from_rgba_unmultiplied(24, 64, 84, 210)
                                            } else {
                                                Color32::from_rgba_unmultiplied(88, 72, 34, 200)
                                            }
                                        } else {
                                            PILL_BG
                                        };
                                        let resp = ui.add_enabled(
                                            enabled,
                                            egui::Button::new(
                                                RichText::new(btn_lbl)
                                                    .small()
                                                    .strong()
                                                    .color(if enabled { TEXT_HEAD } else { TEXT_DIM }),
                                            )
                                            .fill(fill)
                                            .stroke(Stroke::new(1.0, if enabled { accent } else { EDGE_DIM })),
                                        );
                                        if resp.clicked() {
                                            city_cmd = Some(CityCmd::MassBuild(b, eligible.iter().copied().take(afford).collect()));
                                        }
                                        if enabled {
                                            resp.on_hover_text(format!(
                                                "{} ({:.0}g, {:.0}d each)\n{}\nClick to start/queue in {afford} cities ({batch_cost:.0}g total)",
                                                b.label(),
                                                price,
                                                b.build_days(),
                                                b.summary(),
                                            ));
                                        } else {
                                            let why = if let Some(req) = b.required_tech().filter(|_| !tech_ok) {
                                                format!("Requires {} technology", req.label())
                                            } else if eligible.is_empty() {
                                                format!("No shown city can take a {} (built, too small, restless or no free slot)", b.label())
                                            } else {
                                                format!(
                                                    "Need {:.0}g per {} (treasury {:.0}g)",
                                                    price,
                                                    b.label(),
                                                    treasury
                                                )
                                            };
                                            resp.on_disabled_hover_text(format!("{}\n{}", b.summary(), why));
                                        }
                                    }
                                });
                            });

                            ui.add_space(6.0);
                            if filtered.is_empty() {
                                ui.label(RichText::new("No cities match the current filter.").color(TEXT_DIM));
                            } else {
                                egui::ScrollArea::both()
                                    .id_source("mass_cities_matrix")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        egui::Grid::new("mass_city_upgrades_grid")
                                            .num_columns(3 + CityBuilding::ALL.len())
                                            .spacing([6.0, 5.0])
                                            .striped(true)
                                            .show(ui, |ui| {
                                                ui.label(RichText::new("City").small().strong().color(BRASS));
                                                ui.label(RichText::new("Size").small().strong().color(BRASS));
                                                ui.label(RichText::new("Active / Queue").small().strong().color(BRASS));
                                                for b in CityBuilding::ALL {
                                                    let hdr_col = if b.requires_port() {
                                                        Color32::from_rgb(122, 214, 242)
                                                    } else {
                                                        BRASS
                                                    };
                                                    let hdr = if b.requires_port() {
                                                        format!("⚓{}", b.short_tag())
                                                    } else {
                                                        b.short_tag().to_string()
                                                    };
                                                    ui.label(RichText::new(hdr).small().strong().color(hdr_col))
                                                        .on_hover_text(format!(
                                                            "{} — {:.0}g, {:.0}d\n{}",
                                                            b.label(),
                                                            c.upgrade_price(me, b),
                                                            b.build_days(),
                                                            b.summary()
                                                        ));
                                                }
                                                ui.end_row();

                                                for ci in filtered {
                                                    let mut cname = String::new();
                                                    if ci.is_capital {
                                                        cname.push_str("★ ");
                                                    }
                                                    if ci.is_port() {
                                                        cname.push_str("⚓ ");
                                                    }
                                                    cname.push_str(&ci.name);
                                                    let name_col = if ci.is_port() {
                                                        Color32::from_rgb(176, 232, 248)
                                                    } else {
                                                        TEXT_HEAD
                                                    };
                                                    if ui
                                                        .selectable_label(false, RichText::new(cname).small().strong().color(name_col))
                                                        .on_hover_text("Click to pan & select this city on the globe")
                                                        .clicked()
                                                    {
                                                        focus_capital = Some((ci.lat, ci.lon));
                                                        select_city = Some(ci.id);
                                                    }

                                                    let tier = ci.tier_label();
                                                    let levy_k = c
                                                        .city_raiseable_army_k(&self.snapshot, me, ci.id)
                                                        .map_or(0.0, |x| x.0);
                                                    ui.label(RichText::new(format!("{:.2}", ci.size)).small().monospace().color(TEXT_BODY))
                                                        .on_hover_text(format!(
                                                            "{tier}  •  Basin wealth {:.2}  •  Raiseable army ~{levy_k:.0}k",
                                                            ci.basin_wealth
                                                        ));

                                                    let status_txt = if let Some(proj) = &ci.building_in_progress {
                                                        let pct = (proj.progress() * 100.0).round() as i32;
                                                        if ci.building_queue.is_empty() {
                                                            format!("{} {pct}%", proj.item.short_tag())
                                                        } else {
                                                            format!("{} {pct}% +{}q", proj.item.short_tag(), ci.building_queue.len())
                                                        }
                                                    } else {
                                                        "Idle".to_string()
                                                    };
                                                    let status_col = if ci.building_in_progress.is_some() {
                                                        Color32::from_rgb(245, 214, 120)
                                                    } else {
                                                        TEXT_DIM
                                                    };
                                                    ui.label(RichText::new(status_txt).small().monospace().color(status_col));

                                                    for b in CityBuilding::ALL {
                                                        if ci.has_building(b) {
                                                            ui.label(RichText::new("✓").small().strong().color(GOOD))
                                                                .on_hover_text(format!("{} built in {}", b.label(), ci.name));
                                                        } else if let Some(proj) =
                                                            ci.building_in_progress.as_ref().filter(|p| p.item == b)
                                                        {
                                                            let pct = (proj.progress() * 100.0).round() as i32;
                                                            let btn = ui.add(
                                                                egui::Button::new(
                                                                    RichText::new(format!("{pct}%")).small().monospace().color(Color32::from_rgb(255, 224, 130)),
                                                                )
                                                                .fill(Color32::from_rgba_unmultiplied(115, 86, 26, 170))
                                                                .stroke(Stroke::new(1.0, WARN)),
                                                            );
                                                            if btn
                                                                .on_hover_text(format!(
                                                                    "Building {} ({:.0}/{:.0}d) — click to cancel (50% remaining refund)",
                                                                    b.label(),
                                                                    (proj.total_days - proj.remaining_days).max(0.0),
                                                                    proj.total_days
                                                                ))
                                                                .clicked()
                                                            {
                                                                city_cmd = Some(CityCmd::CancelActive(ci.id));
                                                            }
                                                        } else if let Some(qidx) =
                                                            ci.building_queue.iter().position(|&q| q == b)
                                                        {
                                                            let btn = ui.add(
                                                                egui::Button::new(
                                                                    RichText::new(format!("#{}", qidx + 1))
                                                                        .small()
                                                                        .monospace()
                                                                        .color(Color32::from_rgb(168, 226, 252)),
                                                                )
                                                                .fill(Color32::from_rgba_unmultiplied(28, 66, 94, 175))
                                                                .stroke(Stroke::new(1.0, Color32::from_rgb(102, 188, 232))),
                                                            );
                                                            if btn
                                                                .on_hover_text(format!(
                                                                    "{} queued (#{}) — click to remove from queue (100% refund)",
                                                                    b.label(),
                                                                    qidx + 1
                                                                ))
                                                                .clicked()
                                                            {
                                                                city_cmd = Some(CityCmd::CancelQueued(ci.id, qidx));
                                                            }
                                                        } else if b.requires_port() && !ci.is_port() {
                                                            ui.label(RichText::new("·").small().color(Color32::from_rgb(72, 82, 96)))
                                                                .on_hover_text("Inland city — harbour works require coastline");
                                                        } else {
                                                            let can = c.can_build_city_upgrade(me, ci.id, b);
                                                            let busy = ci.building_in_progress.is_some();
                                                            let lbl = if busy {
                                                                format!("+Q {:.0}", c.upgrade_price(me, b))
                                                            } else {
                                                                format!("{:.0}g", c.upgrade_price(me, b))
                                                            };
                                                            let btn = ui.add_enabled(
                                                                can.is_ok(),
                                                                egui::Button::new(
                                                                    RichText::new(if can.is_ok() { lbl } else { "—".to_string() })
                                                                        .small()
                                                                        .monospace()
                                                                        .color(if can.is_ok() { TEXT_HEAD } else { TEXT_DIM }),
                                                                )
                                                                .fill(if can.is_ok() {
                                                                    Color32::from_rgba_unmultiplied(32, 46, 66, 210)
                                                                } else {
                                                                    Color32::from_rgba_unmultiplied(20, 24, 32, 120)
                                                                })
                                                                .stroke(Stroke::new(
                                                                    1.0,
                                                                    if can.is_ok() {
                                                                        if busy { Color32::from_rgb(106, 174, 218) } else { BRASS_DIM }
                                                                    } else {
                                                                        EDGE_DIM
                                                                    },
                                                                )),
                                                            );
                                                            if btn.clicked() {
                                                                city_cmd = Some(CityCmd::Build(ci.id, b));
                                                            }
                                                            match can {
                                                                Ok(_) => {
                                                                    let verb = if busy { "Queue" } else { "Build" };
                                                                    btn.on_hover_text(format!(
                                                                        "{verb} {} in {} ({:.0}g, {:.0}d)\n{}",
                                                                        b.label(),
                                                                        ci.name,
                                                                        c.upgrade_price(me, b),
                                                                        b.build_days(),
                                                                        b.summary()
                                                                    ));
                                                                }
                                                                Err(why) => {
                                                                    btn.on_disabled_hover_text(format!("{}\n{why}", b.label()));
                                                                }
                                                            }
                                                        }
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    });
                            }
                        }
                        LedgerTab::Relations => {
                            let c = &self.campaign;
                            let n = c.polities.len();
                            let alive_all: Vec<usize> = (0..n).filter(|&i| c.polities[i].alive).collect();

                            // Keep focused polity valid.
                            if self.hud.rel_focus.is_some_and(|f| f >= n || !c.polities[f].alive) {
                                self.hud.rel_focus = None;
                            }
                            let default_focus = if !obs && c.polities.get(me).is_some_and(|p| p.alive) {
                                Some(me)
                            } else {
                                alive_all
                                    .iter()
                                    .copied()
                                    .max_by(|&a, &b| c.polities[a].land_mass.total_cmp(&c.polities[b].land_mass))
                            };
                            let inspected = self.hud.rel_focus.or(default_focus);

                            // Controls row: layout, scope, edge layer toggles.
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Layout:").small().strong().color(BRASS));
                                for (web, lbl) in [(false, "Geo Ring"), (true, "Force Web")] {
                                    let active = self.hud.rel_web_layout == web;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(lbl).small().color(if active { TEXT_HEAD } else { TEXT_DIM }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                                        )
                                        .clicked()
                                    {
                                        self.hud.rel_web_layout = web;
                                    }
                                }
                                ui.add_space(6.0);
                                ui.label(RichText::new("Scope:").small().strong().color(BRASS));
                                for (sc, lbl) in [
                                    (RelGraphScope::Auto, "Auto"),
                                    (RelGraphScope::All, "All"),
                                    (RelGraphScope::Top16, "Top 16"),
                                    (RelGraphScope::FocusWeb, "Focus Web"),
                                ] {
                                    let active = self.hud.rel_scope == sc;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(lbl).small().color(if active { TEXT_HEAD } else { TEXT_DIM }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(54, 88, 128, 135)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(
                                                1.0,
                                                if active { Color32::from_rgb(132, 198, 245) } else { EDGE_DIM },
                                            )),
                                        )
                                        .clicked()
                                    {
                                        self.hud.rel_scope = sc;
                                    }
                                }
                                ui.add_space(6.0);
                                ui.checkbox(&mut self.hud.rel_show_wars, RichText::new("Wars").small().color(BAD));
                                ui.checkbox(&mut self.hud.rel_show_allies, RichText::new("Allies").small().color(GOOD));
                                ui.checkbox(&mut self.hud.rel_show_truces, RichText::new("Truces").small().color(WARN));
                                ui.checkbox(
                                    &mut self.hud.rel_show_tensions,
                                    RichText::new("Tensions").small().color(Color32::from_rgb(235, 138, 68)),
                                );
                                ui.checkbox(
                                    &mut self.hud.rel_show_cordial,
                                    RichText::new("Cordial").small().color(Color32::from_rgb(112, 188, 232)),
                                );
                            });
                            ui.add_space(4.0);

                            // Determine visible node subset according to RelGraphScope.
                            let effective_scope = match self.hud.rel_scope {
                                RelGraphScope::Auto if alive_all.len() <= 18 => RelGraphScope::All,
                                RelGraphScope::Auto => RelGraphScope::Top16,
                                other => other,
                            };
                            let mut visible: Vec<usize> = match effective_scope {
                                RelGraphScope::All | RelGraphScope::Auto => alive_all.clone(),
                                RelGraphScope::Top16 => {
                                    let mut ranked = alive_all.clone();
                                    ranked.sort_by(|&a, &b| {
                                        let pa = c.polities[a].land_mass + c.polities[a].sea_mass * 0.45;
                                        let pb = c.polities[b].land_mass + c.polities[b].sea_mass * 0.45;
                                        pb.total_cmp(&pa)
                                    });
                                    let mut out: Vec<usize> = ranked.into_iter().take(16).collect();
                                    for must in [(!obs).then_some(me), self.hud.rel_focus].into_iter().flatten() {
                                        if c.polities.get(must).is_some_and(|p| p.alive) && !out.contains(&must) {
                                            out.push(must);
                                        }
                                    }
                                    out
                                }
                                RelGraphScope::FocusWeb => {
                                    let anchor = inspected.unwrap_or(0);
                                    let mut out = vec![anchor];
                                    let mut peers: Vec<(usize, f32)> = alive_all
                                        .iter()
                                        .copied()
                                        .filter(|&i| i != anchor)
                                        .filter_map(|i| {
                                            let st = c.dip_state(anchor, i);
                                            let tr = c.truce_remaining(anchor, i);
                                            let fr = c.border_friction(anchor, i);
                                            let op = c.opinion(anchor, i);
                                            let score = match st {
                                                DipState::War => 1000.0 + fr,
                                                DipState::Alliance => 800.0 + op,
                                                DipState::Peace if tr > 0.5 => 500.0 + tr as f32,
                                                DipState::Peace if fr >= 6.0 || op.abs() >= 12.0 => fr * 4.0 + op.abs(),
                                                _ => return None,
                                            };
                                            Some((i, score))
                                        })
                                        .collect();
                                    peers.sort_by(|a, b| b.1.total_cmp(&a.1));
                                    out.extend(peers.into_iter().take(17).map(|(i, _)| i));
                                    out
                                }
                            };

                            // Capital geo anchor per polity for intuitive angular ordering.
                            let cap_geo = |pid: usize| -> (f32, f32) {
                                c.cities
                                    .iter()
                                    .find(|ci| ci.owner == pid && ci.is_capital)
                                    .or_else(|| c.cities.iter().find(|ci| ci.owner == pid))
                                    .map_or((0.0, 0.0), |ci| (ci.lat, ci.lon))
                            };
                            let (avg_lat, avg_lon) = if visible.is_empty() {
                                (0.0, 0.0)
                            } else {
                                let (sl, so) = visible.iter().fold((0.0f32, 0.0f32), |(al, ao), &pid| {
                                    let (la, lo) = cap_geo(pid);
                                    (al + la, ao + lo)
                                });
                                (sl / visible.len() as f32, so / visible.len() as f32)
                            };
                            visible.sort_by(|&a, &b| {
                                let (la, lo) = cap_geo(a);
                                let (lb, lob) = cap_geo(b);
                                let aa = (la - avg_lat).atan2(lo - avg_lon);
                                let ab = (lb - avg_lat).atan2(lob - avg_lon);
                                aa.total_cmp(&ab)
                            });

                            #[derive(Clone, Copy, PartialEq, Eq)]
                            enum EdgeKind {
                                War,
                                Alliance,
                                Truce,
                                Tension,
                                Cordial,
                            }
                            struct GraphEdge {
                                u: usize, // index into visible
                                v: usize,
                                a: usize, // polity id
                                b: usize,
                                kind: EdgeKind,
                                opinion: f32,
                                friction: f32,
                                truce: f64,
                                days_in_state: f64,
                            }

                            let mut edges: Vec<GraphEdge> = Vec::new();
                            let mut war_cnt = 0usize;
                            let mut ally_cnt = 0usize;
                            for u in 0..visible.len() {
                                for v in (u + 1)..visible.len() {
                                    let a = visible[u];
                                    let b = visible[v];
                                    let st = c.dip_state(a, b);
                                    let truce = c.truce_remaining(a, b);
                                    let friction = c.border_friction(a, b);
                                    let opinion = c.opinion(a, b);
                                    let since = c.relations.get(a).and_then(|r| r.get(b)).map_or(0.0, |r| r.changed_day);
                                    let days_in_state = (c.sim_days - since).max(0.0);
                                    let kind = match st {
                                        DipState::War => {
                                            war_cnt += 1;
                                            if !self.hud.rel_show_wars { continue; }
                                            EdgeKind::War
                                        }
                                        DipState::Alliance => {
                                            ally_cnt += 1;
                                            if !self.hud.rel_show_allies { continue; }
                                            EdgeKind::Alliance
                                        }
                                        DipState::Peace if truce > 0.5 => {
                                            if !self.hud.rel_show_truces { continue; }
                                            EdgeKind::Truce
                                        }
                                        DipState::Peace if friction >= 10.0 || opinion <= -15.0 => {
                                            if !self.hud.rel_show_tensions { continue; }
                                            EdgeKind::Tension
                                        }
                                        DipState::Peace if opinion >= 15.0 => {
                                            if !self.hud.rel_show_cordial { continue; }
                                            EdgeKind::Cordial
                                        }
                                        DipState::Peace => continue,
                                    };
                                    edges.push(GraphEdge {
                                        u,
                                        v,
                                        a,
                                        b,
                                        kind,
                                        opinion,
                                        friction,
                                        truce,
                                        days_in_state,
                                    });
                                }
                            }

                            // Split area: Graph canvas on left, Focused Nation sidebar on right.
                            let avail = ui.available_size();
                            let side_w = 248.0_f32.min((avail.x * 0.34).max(210.0));
                            let canvas_w = (avail.x - side_w - 10.0).max(280.0);
                            let canvas_h = (avail.y - 6.0).max(280.0);

                            ui.horizontal_top(|ui| {
                                // Left: interactive graph canvas.
                                let (canvas_rect, resp) =
                                    ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::click());
                                let p = ui.painter_at(canvas_rect);
                                p.rect_filled(canvas_rect, 6.0, Color32::from_rgba_unmultiplied(10, 15, 24, 240));
                                p.rect_stroke(canvas_rect, 6.0, Stroke::new(1.0, EDGE_DIM));

                                // Compute node positions & radii.
                                let total_power: f32 = visible
                                    .iter()
                                    .map(|&pid| (c.polities[pid].land_mass + c.polities[pid].sea_mass * 0.45).max(1.0))
                                    .sum::<f32>()
                                    .max(1.0);
                                let radii: Vec<f32> = visible
                                    .iter()
                                    .map(|&pid| {
                                        let pw = (c.polities[pid].land_mass + c.polities[pid].sea_mass * 0.45).max(1.0);
                                        let share = (pw / total_power).clamp(0.0, 1.0);
                                        (10.0 + 24.0 * share.sqrt()).clamp(10.5, 22.0)
                                    })
                                    .collect();

                                let pad_x = 58.0;
                                let pad_top = 34.0;
                                let pad_bot = 40.0;
                                let center = Pos2::new(
                                    canvas_rect.center().x,
                                    canvas_rect.top() + pad_top + (canvas_rect.height() - pad_top - pad_bot) * 0.5,
                                );
                                let rx = ((canvas_rect.width() - pad_x * 2.0) * 0.5).max(60.0);
                                let ry = ((canvas_rect.height() - pad_top - pad_bot) * 0.5).max(60.0);

                                let mut pos: Vec<Pos2> = if visible.len() == 1 {
                                    vec![center]
                                } else {
                                    (0..visible.len())
                                        .map(|k| {
                                            let ang = std::f32::consts::TAU * (k as f32 / visible.len() as f32)
                                                - std::f32::consts::FRAC_PI_2;
                                            Pos2::new(center.x + rx * ang.cos(), center.y + ry * ang.sin())
                                        })
                                        .collect()
                                };

                                if self.hud.rel_web_layout && visible.len() > 2 {
                                    // Deterministic spring-force relaxation starting from the geographic ring.
                                    let area = (rx * 2.0) * (ry * 2.0);
                                    let k_ideal = (area / visible.len() as f32).sqrt().clamp(52.0, 150.0);
                                    let mut pts: Vec<Vec2> = pos.iter().map(|pt| *pt - center).collect();
                                    for iter in 0..48 {
                                        let step = (1.0 - iter as f32 / 52.0) * 14.0 + 1.5;
                                        let mut disp = vec![Vec2::ZERO; pts.len()];
                                        for i in 0..pts.len() {
                                            for j in (i + 1)..pts.len() {
                                                let d = pts[i] - pts[j];
                                                let dist = d.length().max(4.0);
                                                let dir = d / dist;
                                                let rep = (k_ideal * k_ideal) / dist;
                                                disp[i] += dir * rep * 0.55;
                                                disp[j] -= dir * rep * 0.55;
                                            }
                                            // Gentle gravity toward center.
                                            disp[i] -= pts[i] * 0.08;
                                        }
                                        for e in &edges {
                                            let d = pts[e.v] - pts[e.u];
                                            let dist = d.length().max(4.0);
                                            let dir = d / dist;
                                            let weight = match e.kind {
                                                EdgeKind::War => 1.35,
                                                EdgeKind::Alliance => 1.25,
                                                EdgeKind::Truce => 0.75,
                                                EdgeKind::Tension => 0.45,
                                                EdgeKind::Cordial => 0.35,
                                            };
                                            let attr = (dist * dist / k_ideal) * weight * 0.32;
                                            disp[e.u] += dir * attr;
                                            disp[e.v] -= dir * attr;
                                        }
                                        for i in 0..pts.len() {
                                            let len = disp[i].length();
                                            if len > 1e-3 {
                                                pts[i] += disp[i] / len * len.min(step);
                                            }
                                            pts[i].x = pts[i].x.clamp(-rx, rx);
                                            pts[i].y = pts[i].y.clamp(-ry, ry);
                                        }
                                    }
                                    // Normalize spread cleanly into the canvas box.
                                    let (mut min_x, mut max_x, mut min_y, mut max_y) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                                    for pt in &pts {
                                        min_x = min_x.min(pt.x);
                                        max_x = max_x.max(pt.x);
                                        min_y = min_y.min(pt.y);
                                        max_y = max_y.max(pt.y);
                                    }
                                    let sx = ((max_x - min_x) * 0.5).max(1.0);
                                    let sy = ((max_y - min_y) * 0.5).max(1.0);
                                    let mx = (min_x + max_x) * 0.5;
                                    let my = (min_y + max_y) * 0.5;
                                    let scale = (rx / sx).min(ry / sy).clamp(0.6, 1.15);
                                    for (i, pt) in pts.iter().enumerate() {
                                        pos[i] = Pos2::new(
                                            (center.x + (pt.x - mx) * scale).clamp(canvas_rect.left() + pad_x, canvas_rect.right() - pad_x),
                                            (center.y + (pt.y - my) * scale).clamp(canvas_rect.top() + pad_top, canvas_rect.bottom() - pad_bot),
                                        );
                                    }
                                }

                                // Hit test pointer against nodes (priority) and curved edges.
                                let ptr = resp.hover_pos();
                                let mut hovered_node: Option<usize> = None;
                                if let Some(mp) = ptr {
                                    let mut best_d = f32::INFINITY;
                                    for (idx, &pt) in pos.iter().enumerate() {
                                        let d = pt.distance(mp);
                                        if d <= radii[idx] + 6.0 && d < best_d {
                                            best_d = d;
                                            hovered_node = Some(idx);
                                        }
                                    }
                                }

                                let quad_pts = |p0: Pos2, p1: Pos2| -> Vec<Pos2> {
                                    let mid = Pos2::new((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
                                    let to_c = center - mid;
                                    let ctrl = if to_c.length() > 4.0 {
                                        mid + to_c * 0.18
                                    } else {
                                        let perp = Vec2::new(-(p1.y - p0.y), p1.x - p0.x).normalized();
                                        mid + perp * 22.0
                                    };
                                    let steps = 14usize;
                                    (0..=steps)
                                        .map(|s| {
                                            let t = s as f32 / steps as f32;
                                            let u = 1.0 - t;
                                            Pos2::new(
                                                u * u * p0.x + 2.0 * u * t * ctrl.x + t * t * p1.x,
                                                u * u * p0.y + 2.0 * u * t * ctrl.y + t * t * p1.y,
                                            )
                                        })
                                        .collect()
                                };

                                let mut hovered_edge: Option<usize> = None;
                                if hovered_node.is_none() {
                                    if let Some(mp) = ptr {
                                        let mut best_d = 9.0f32;
                                        for (ei, e) in edges.iter().enumerate() {
                                            let pts = quad_pts(pos[e.u], pos[e.v]);
                                            for seg in pts.windows(2) {
                                                let ab = seg[1] - seg[0];
                                                let ab_len2 = ab.length_sq().max(1e-4);
                                                let t = ((mp - seg[0]).dot(ab) / ab_len2).clamp(0.0, 1.0);
                                                let proj = seg[0] + ab * t;
                                                let d = proj.distance(mp);
                                                if d < best_d {
                                                    best_d = d;
                                                    hovered_edge = Some(ei);
                                                }
                                            }
                                        }
                                    }
                                }

                                // Handle click / double-click on graph nodes or background.
                                if resp.double_clicked() {
                                    if let Some(ni) = hovered_node {
                                        let pid = visible[ni];
                                        let (la, lo) = cap_geo(pid);
                                        focus_capital = Some((la, lo));
                                    }
                                } else if resp.clicked() {
                                    if let Some(ni) = hovered_node {
                                        let pid = visible[ni];
                                        self.hud.rel_focus = if self.hud.rel_focus == Some(pid) { None } else { Some(pid) };
                                    } else {
                                        self.hud.rel_focus = None;
                                    }
                                }

                                let focus_pid = self.hud.rel_focus;
                                let hover_pid = hovered_node.map(|ni| visible[ni]);
                                let spotlight_pid = hover_pid.or(focus_pid);

                                // Draw edges (secondary first, Wars & Alliances on top).
                                let mut draw_order: Vec<usize> = (0..edges.len()).collect();
                                draw_order.sort_by_key(|&ei| match edges[ei].kind {
                                    EdgeKind::Cordial => 0,
                                    EdgeKind::Tension => 1,
                                    EdgeKind::Truce => 2,
                                    EdgeKind::Alliance => 3,
                                    EdgeKind::War => 4,
                                });
                                for ei in draw_order {
                                    let e = &edges[ei];
                                    let connected = spotlight_pid.map_or(true, |sp| e.a == sp || e.b == sp);
                                    let is_hov = hovered_edge == Some(ei);
                                    let alpha = if is_hov {
                                        1.0
                                    } else if connected {
                                        0.86
                                    } else {
                                        0.14
                                    };
                                    let (base_col, base_w, dashed) = match e.kind {
                                        EdgeKind::War => (Color32::from_rgb(236, 78, 72), 2.6, false),
                                        EdgeKind::Alliance => (Color32::from_rgb(76, 214, 152), 2.4, false),
                                        EdgeKind::Truce => (Color32::from_rgb(238, 192, 86), 1.8, true),
                                        EdgeKind::Tension => (Color32::from_rgb(235, 138, 68), 1.5, true),
                                        EdgeKind::Cordial => (Color32::from_rgb(104, 178, 224), 1.3, false),
                                    };
                                    let col = base_col.gamma_multiply(alpha);
                                    let width = if is_hov {
                                        base_w + 1.6
                                    } else if spotlight_pid.is_some() && connected {
                                        base_w + 0.7
                                    } else {
                                        base_w
                                    };
                                    let pts = quad_pts(pos[e.u], pos[e.v]);
                                    if matches!(e.kind, EdgeKind::War | EdgeKind::Alliance) && (connected || is_hov) {
                                        p.add(egui::Shape::line(
                                            pts.clone(),
                                            Stroke::new(width + 3.0, base_col.gamma_multiply(0.18)),
                                        ));
                                    }
                                    if dashed {
                                        for (si, seg) in pts.windows(2).enumerate() {
                                            if si % 2 == 0 {
                                                p.line_segment([seg[0], seg[1]], Stroke::new(width, col));
                                            }
                                        }
                                    } else {
                                        p.add(egui::Shape::line(pts, Stroke::new(width, col)));
                                    }
                                }

                                // Draw nodes.
                                for (idx, &pid) in visible.iter().enumerate() {
                                    let pt = pos[idx];
                                    let r = radii[idx];
                                    let pol = &c.polities[pid];
                                    let is_player = !obs && pid == me;
                                    let is_focused = focus_pid == Some(pid);
                                    let is_hovered = hovered_node == Some(idx);
                                    let connected = spotlight_pid.map_or(true, |sp| {
                                        sp == pid || edges.iter().any(|e| (e.a == sp && e.b == pid) || (e.b == sp && e.a == pid))
                                    });
                                    let fade = if connected || is_hovered || is_focused { 1.0 } else { 0.38 };

                                    if is_focused || is_hovered {
                                        p.circle_stroke(
                                            pt,
                                            r + 5.0,
                                            Stroke::new(2.0, Color32::from_rgb(255, 226, 132).gamma_multiply(0.9)),
                                        );
                                    }
                                    if is_player {
                                        p.circle_stroke(pt, r + 2.6, Stroke::new(1.8, BRASS));
                                    }
                                    let fill = c32(pol.color, 0.94 * fade);
                                    let rim = c32(lighten(pol.color, 0.55), 0.95 * fade);
                                    p.circle_filled(pt, r, fill);
                                    p.circle_stroke(pt, r, Stroke::new(1.6, rim));

                                    // Short tag inside node + full name below.
                                    let abbr: String = pol
                                        .name
                                        .split_whitespace()
                                        .take(2)
                                        .filter_map(|w| w.chars().next())
                                        .collect::<String>()
                                        .to_uppercase();
                                    let abbr = if abbr.len() < 2 {
                                        pol.name.chars().take(2).collect::<String>().to_uppercase()
                                    } else {
                                        abbr
                                    };
                                    p.text(
                                        pt,
                                        Align2::CENTER_CENTER,
                                        abbr,
                                        egui::FontId::proportional((r * 0.72).clamp(8.5, 12.5)),
                                        Color32::WHITE.gamma_multiply(fade),
                                    );
                                    let label_col = if is_focused || is_hovered || is_player {
                                        TEXT_HEAD
                                    } else {
                                        TEXT_BODY.gamma_multiply(fade)
                                    };
                                    let lbl_pos = Pos2::new(pt.x, pt.y + r + 8.0);
                                    p.text(
                                        lbl_pos,
                                        Align2::CENTER_CENTER,
                                        &pol.name,
                                        egui::FontId::proportional(10.5),
                                        label_col,
                                    );
                                }

                                // Top-left graph status pill & bottom legend strip.
                                p.text(
                                    Pos2::new(canvas_rect.left() + 10.0, canvas_rect.top() + 12.0),
                                    Align2::LEFT_CENTER,
                                    format!(
                                        "{} realms  •  {} wars  •  {} alliances   (click node to focus, double-click to pan)",
                                        visible.len(),
                                        war_cnt,
                                        ally_cnt
                                    ),
                                    egui::FontId::proportional(10.5),
                                    TEXT_DIM,
                                );

                                // Hover tooltip for hovered node or edge.
                                if let Some(ni) = hovered_node {
                                    let pid = visible[ni];
                                    let pol = &c.polities[pid];
                                    let n_cities = c.cities.iter().filter(|ci| ci.owner == pid).count();
                                    let n_ports = c.cities.iter().filter(|ci| ci.owner == pid && ci.is_port()).count();
                                    let w_cnt = alive_all.iter().filter(|&&o| o != pid && c.dip_state(pid, o) == DipState::War).count();
                                    let a_cnt = alive_all.iter().filter(|&&o| o != pid && c.dip_state(pid, o) == DipState::Alliance).count();
                                    resp.on_hover_ui_at_pointer(|ui| {
                                        ui.label(
                                            RichText::new(&pol.name)
                                                .strong()
                                                .color(c32(lighten(pol.color, 0.35), 1.0)),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{}  •  {n_cities} cities ({n_ports} coastal)  •  {:.0}g",
                                                c.polity_era(pid).label(),
                                                pol.treasury
                                            ))
                                            .small(),
                                        );
                                        ui.label(
                                            RichText::new(format!("Wars: {w_cnt}  •  Alliances: {a_cnt}"))
                                                .small()
                                                .color(TEXT_DIM),
                                        );
                                        if !obs && pid != me {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Opinion w/ you: {:+.0}  •  Friction: {:.0}",
                                                    c.opinion(me, pid),
                                                    c.border_friction(me, pid)
                                                ))
                                                .small()
                                                .color(TEXT_BODY),
                                            );
                                        }
                                        ui.label(RichText::new("Click to spotlight  •  Double-click to pan").small().color(TEXT_DIM));
                                    });
                                } else if let Some(ei) = hovered_edge {
                                    let e = &edges[ei];
                                    let na = c.polity_name(e.a);
                                    let nb = c.polity_name(e.b);
                                    let (st_lbl, st_col) = match e.kind {
                                        EdgeKind::War => (format!("AT WAR ({:.0}d)", e.days_in_state), BAD),
                                        EdgeKind::Alliance => (format!("ALLIED ({:.0}d)", e.days_in_state), GOOD),
                                        EdgeKind::Truce => (format!("TRUCE ({:.0}d left)", e.truce.ceil()), WARN),
                                        EdgeKind::Tension => ("BORDER TENSION".to_string(), Color32::from_rgb(235, 138, 68)),
                                        EdgeKind::Cordial => ("CORDIAL PEACE".to_string(), Color32::from_rgb(104, 178, 224)),
                                    };
                                    resp.on_hover_ui_at_pointer(|ui| {
                                        ui.label(RichText::new(format!("{na}  ↔  {nb}")).strong().color(TEXT_HEAD));
                                        ui.label(RichText::new(st_lbl).small().strong().color(st_col));
                                        ui.label(
                                            RichText::new(format!(
                                                "Opinion: {:+.0}  •  Border friction: {:.0}",
                                                e.opinion, e.friction
                                            ))
                                            .small()
                                            .monospace(),
                                        );
                                    });
                                }

                                // Right: Focused Nation Inspector sidebar.
                                ui.add_space(6.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(side_w, canvas_h),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        card_frame(
                                            Color32::from_rgba_unmultiplied(15, 20, 30, 232),
                                            EDGE_DIM,
                                            egui::Margin::same(10.0),
                                        )
                                        .show(ui, |ui| {
                                            ui.set_width((side_w - 22.0).max(180.0));
                                            ui.set_min_height((canvas_h - 22.0).max(240.0));
                                            if let Some(fid) = inspected {
                                                let fp = &c.polities[fid];
                                                let fcol = c32(lighten(fp.color, 0.35), 1.0);
                                                ui.horizontal(|ui| {
                                                    ui.label(RichText::new(&fp.name).strong().color(fcol));
                                                    if !obs && fid == me {
                                                        ui.label(RichText::new("(you)").small().color(BRASS));
                                                    }
                                                });
                                                let nc = c.cities.iter().filter(|ci| ci.owner == fid).count();
                                                let np = c.cities.iter().filter(|ci| ci.owner == fid && ci.is_port()).count();
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{}  •  {nc} cities ({np} coastal)",
                                                        c.polity_era(fid).label()
                                                    ))
                                                    .small()
                                                    .color(TEXT_DIM),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Land {:.0}k  •  Sea {:.0}k  •  {:.0}g",
                                                        fp.land_mass, fp.sea_mass, fp.treasury
                                                    ))
                                                    .small()
                                                    .monospace()
                                                    .color(TEXT_BODY),
                                                );
                                                ui.horizontal(|ui| {
                                                    if ui.small_button("Pan to Capital").clicked() {
                                                        focus_capital = Some(cap_geo(fid));
                                                    }
                                                    if self.hud.rel_focus.is_some() && ui.small_button("Clear Focus").clicked() {
                                                        self.hud.rel_focus = None;
                                                    }
                                                });

                                                // Direct player diplomatic actions if inspecting a foreign nation.
                                                if !obs && fid != me {
                                                    ui.add_space(4.0);
                                                    ui.separator();
                                                    let st = c.dip_state(me, fid);
                                                    let op = c.opinion(me, fid);
                                                    let fr = c.border_friction(me, fid);
                                                    ui.label(
                                                        RichText::new(format!("With you: opinion {op:+.0}  •  friction {fr:.0}"))
                                                            .small()
                                                            .color(if op >= 15.0 { GOOD } else if op <= -15.0 { BAD } else { TEXT_BODY }),
                                                    );
                                                    ui.horizontal_wrapped(|ui| {
                                                        match st {
                                                            DipState::Peace => {
                                                                let (will_ally, ally_why) = c.will_accept_alliance(me, fid);
                                                                let ab = ui.add_enabled(
                                                                    will_ally,
                                                                    egui::Button::new(RichText::new("Alliance").small().color(if will_ally { GOOD } else { TEXT_DIM })),
                                                                );
                                                                if ab.clicked() {
                                                                    dip_cmd = Some(DipCmd::ProposeAlliance(fid));
                                                                }
                                                                ab.on_hover_text(&ally_why).on_disabled_hover_text(&ally_why);

                                                                let sub_res = c.can_send_subsidy(me, fid);
                                                                let sub_amt = c.proactive_subsidy_gold(me, fid);
                                                                let sb = ui.add_enabled(
                                                                    sub_res.is_ok(),
                                                                    egui::Button::new(RichText::new(format!("Subsidize {sub_amt}g")).small()),
                                                                );
                                                                if sb.clicked() {
                                                                    dip_cmd = Some(DipCmd::SendSubsidy(fid));
                                                                }
                                                                if let Err(why) = sub_res {
                                                                    sb.on_disabled_hover_text(why);
                                                                }

                                                                let war_ok = c.can_declare_war(me, fid);
                                                                let wb = ui.add_enabled(
                                                                    war_ok.is_ok(),
                                                                    egui::Button::new(RichText::new("Declare War").small().color(if war_ok.is_ok() { BAD } else { TEXT_DIM })),
                                                                );
                                                                if wb.clicked() {
                                                                    dip_cmd = Some(DipCmd::DeclareWar(fid));
                                                                }
                                                                if let Err(why) = war_ok {
                                                                    wb.on_disabled_hover_text(why);
                                                                }
                                                            }
                                                            DipState::War => {
                                                                let (will_peace, peace_why) = if c.is_human_controlled(fid) {
                                                                    (true, "Send a white peace offer".to_string())
                                                                } else {
                                                                    c.will_accept_peace(me, fid)
                                                                };
                                                                if ui
                                                                    .button(RichText::new("Terms…").small().color(TEXT_HEAD))
                                                                    .on_hover_text(format!("Demand or offer cities and gold (war score {:+.0})", c.war_score(me, fid)))
                                                                    .clicked()
                                                                {
                                                                    dip_cmd = Some(DipCmd::DraftTreaty(fid));
                                                                }
                                                                let pb = ui.add_enabled(
                                                                    will_peace,
                                                                    egui::Button::new(RichText::new("White Peace").small().color(if will_peace { TEXT_HEAD } else { TEXT_DIM })),
                                                                );
                                                                if pb.clicked() {
                                                                    dip_cmd = Some(DipCmd::OfferPeace(fid));
                                                                }
                                                                pb.on_hover_text(&peace_why).on_disabled_hover_text(&peace_why);
                                                            }
                                                            DipState::Alliance => {
                                                                let sub_res = c.can_send_subsidy(me, fid);
                                                                let sub_amt = c.proactive_subsidy_gold(me, fid);
                                                                let sb = ui.add_enabled(
                                                                    sub_res.is_ok(),
                                                                    egui::Button::new(RichText::new(format!("Subsidize {sub_amt}g")).small()),
                                                                );
                                                                if sb.clicked() {
                                                                    dip_cmd = Some(DipCmd::SendSubsidy(fid));
                                                                }
                                                                if let Err(why) = sub_res {
                                                                    sb.on_disabled_hover_text(why);
                                                                }
                                                                if ui.button(RichText::new("Break Alliance").small().color(WARN)).clicked() {
                                                                    dip_cmd = Some(DipCmd::BreakAlliance(fid));
                                                                }
                                                            }
                                                        }
                                                    });
                                                }

                                                ui.add_space(4.0);
                                                ui.separator();
                                                egui::ScrollArea::vertical()
                                                    .id_source("rel_focus_list")
                                                    .auto_shrink([false, false])
                                                    .show(ui, |ui| {
                                                        let mut wars = Vec::new();
                                                        let mut allies = Vec::new();
                                                        let mut truces = Vec::new();
                                                        let mut tensions = Vec::new();
                                                        let mut cordial = Vec::new();
                                                        for &o in &alive_all {
                                                            if o == fid {
                                                                continue;
                                                            }
                                                            match c.dip_state(fid, o) {
                                                                DipState::War => wars.push(o),
                                                                DipState::Alliance => allies.push(o),
                                                                DipState::Peace => {
                                                                    let tr = c.truce_remaining(fid, o);
                                                                    let fr = c.border_friction(fid, o);
                                                                    let op = c.opinion(fid, o);
                                                                    if tr > 0.5 {
                                                                        truces.push((o, tr));
                                                                    } else if fr >= 10.0 || op <= -15.0 {
                                                                        tensions.push((o, fr, op));
                                                                    } else if op >= 15.0 {
                                                                        cordial.push((o, op));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        tensions.sort_by(|a, b| b.1.total_cmp(&a.1));
                                                        cordial.sort_by(|a, b| b.1.total_cmp(&a.1));

                                                        let mut pick_focus: Option<usize> = None;
                                                        if !wars.is_empty() {
                                                            ui.label(RichText::new(format!("AT WAR ({})", wars.len())).small().strong().color(BAD));
                                                            for o in wars {
                                                                if ui.selectable_label(false, RichText::new(c.polity_name(o)).small().color(BAD)).clicked() {
                                                                    pick_focus = Some(o);
                                                                }
                                                            }
                                                            ui.add_space(4.0);
                                                        }
                                                        if !allies.is_empty() {
                                                            ui.label(RichText::new(format!("ALLIED ({})", allies.len())).small().strong().color(GOOD));
                                                            for o in allies {
                                                                if ui.selectable_label(false, RichText::new(c.polity_name(o)).small().color(GOOD)).clicked() {
                                                                    pick_focus = Some(o);
                                                                }
                                                            }
                                                            ui.add_space(4.0);
                                                        }
                                                        if !truces.is_empty() {
                                                            ui.label(RichText::new("TRUCES").small().strong().color(WARN));
                                                            for (o, tr) in truces {
                                                                if ui.selectable_label(false, RichText::new(format!("{} ({:.0}d)", c.polity_name(o), tr.ceil())).small().color(WARN)).clicked() {
                                                                    pick_focus = Some(o);
                                                                }
                                                            }
                                                            ui.add_space(4.0);
                                                        }
                                                        if !tensions.is_empty() {
                                                            ui.label(RichText::new("TENSIONS").small().strong().color(Color32::from_rgb(235, 138, 68)));
                                                            for (o, fr, op) in tensions.into_iter().take(6) {
                                                                if ui
                                                                    .selectable_label(
                                                                        false,
                                                                        RichText::new(format!("{}  (fr {fr:.0}, {op:+.0})", c.polity_name(o)))
                                                                            .small()
                                                                            .color(Color32::from_rgb(235, 168, 112)),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    pick_focus = Some(o);
                                                                }
                                                            }
                                                            ui.add_space(4.0);
                                                        }
                                                        if !cordial.is_empty() {
                                                            ui.label(RichText::new("CORDIAL").small().strong().color(Color32::from_rgb(104, 178, 224)));
                                                            for (o, op) in cordial.into_iter().take(6) {
                                                                if ui
                                                                    .selectable_label(
                                                                        false,
                                                                        RichText::new(format!("{}  ({op:+.0})", c.polity_name(o)))
                                                                            .small()
                                                                            .color(Color32::from_rgb(142, 206, 240)),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    pick_focus = Some(o);
                                                                }
                                                            }
                                                        }
                                                        if let Some(pf) = pick_focus {
                                                            self.hud.rel_focus = Some(pf);
                                                        }
                                                    });
                                            } else {
                                                ui.label(RichText::new("No active realms.").small().color(TEXT_DIM));
                                            }
                                        });
                                    },
                                );
                            });
                        }
                        LedgerTab::Chronicle => {
                            let c = &self.campaign;
                            if c.log.is_empty() {
                                ui.label(RichText::new("No events recorded yet.").color(TEXT_DIM));
                            }
                            for e in c.log.iter().rev() {
                                let col = e
                                    .polity
                                    .and_then(|p| c.polities.get(p))
                                    .map_or(TEXT_DIM, |p| c32(lighten(p.color, 0.45), 0.95));
                                ui.label(RichText::new(format!("Day {:<4.0}  {}", e.day, e.text)).small().color(col));
                            }
                        }
                    }
                };
                if use_outer_scroll {
                    egui::ScrollArea::vertical().id_source("ledger_body").auto_shrink([false, false]).show(ui, |ui| {
                        render_body(ui);
                    });
                } else {
                    render_body(ui);
                }
            });
        self.hud.ledger_open = open;
        if let Some((la, lo)) = focus_capital {
            self.focus_on(la, lo);
        }
        if let Some(cid) = select_city {
            self.selection = Selection::City(cid);
        }
        if let Some(pid) = take_cmd_pid {
            self.hud.ledger_open = false;
            self.take_command_of(pid);
            return;
        }
        if let Some(cmd) = city_cmd {
            match cmd {
                CityCmd::Build(cid, b) => {
                    let r = self
                        .dispatch_command_as(me, CommandAction::BuildCityUpgrade { city_id: cid, building: b })
                        .map(|ack| ack.message);
                    self.log_action("build_city_upgrade", None, &r);
                    match r {
                        Ok(m) => self.set_toast(m, true),
                        Err(e) => self.set_toast(e, false),
                    }
                }
                CityCmd::MassBuild(b, cids) => {
                    let price = self.campaign.upgrade_price(me, b);
                    let mut ok = 0usize;
                    let mut spent = 0.0f32;
                    for cid in cids {
                        if self
                            .dispatch_command_as(me, CommandAction::BuildCityUpgrade { city_id: cid, building: b })
                            .is_ok()
                        {
                            ok += 1;
                            spent += price;
                        }
                    }
                    if ok > 0 {
                        let msg = format!("Ordered {} in {} cit{} ({:.0}g)", b.label(), ok, if ok == 1 { "y" } else { "ies" }, spent);
                        self.log_action("mass_city_upgrade", None, &Ok(msg.clone()));
                        self.set_toast(msg, true);
                    } else {
                        self.set_toast(format!("No eligible cities could start {}", b.label()), false);
                    }
                }
                CityCmd::CancelActive(cid) => {
                    let r = self
                        .dispatch_command_as(me, CommandAction::CancelCityUpgrade { city_id: cid })
                        .map(|ack| ack.message);
                    self.log_action("cancel_city_upgrade", None, &r);
                    match r {
                        Ok(m) => self.set_toast(m, true),
                        Err(e) => self.set_toast(e, false),
                    }
                }
                CityCmd::CancelQueued(cid, qidx) => {
                    let r = self
                        .dispatch_command_as(
                            me,
                            CommandAction::CancelQueuedCityUpgrade {
                                city_id: cid,
                                queue_idx: qidx,
                            },
                        )
                        .map(|ack| ack.message);
                    self.log_action("cancel_queued_city_upgrade", None, &r);
                    match r {
                        Ok(m) => self.set_toast(m, true),
                        Err(e) => self.set_toast(e, false),
                    }
                }
            }
        }
        if let Some(DipCmd::DraftTreaty(target)) = dip_cmd {
            self.hud.treaty_draft = Some((target, self.campaign.suggest_peace_terms(me, target)));
            return;
        }
        if let Some(cmd) = dip_cmd {
            let action = match cmd {
                DipCmd::DraftTreaty(_) => return,
                DipCmd::DeclareWar(target) => CommandAction::DeclareWar { target },
                DipCmd::ProposeAlliance(target) => CommandAction::ProposeAlliance { target },
                DipCmd::OfferPeace(target) => CommandAction::OfferPeace { target },
                DipCmd::BreakAlliance(target) => CommandAction::BreakAlliance { target },
                DipCmd::SendSubsidy(target) => CommandAction::SendSubsidy { target },
                DipCmd::AcceptProp(proposal_id) => CommandAction::AcceptProposal { proposal_id },
                DipCmd::DeclineProp(proposal_id) => CommandAction::DeclineProposal { proposal_id },
                DipCmd::ClearTarget => CommandAction::ClearWarTarget,
            };
            let r = self.dispatch_command_as(me, action).map(|ack| ack.message);
            self.log_action("diplomacy", None, &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
    }

    /// Floating Technology Tree modal window (`T`): 6 branches x 3 tiers of 2 steps + treasury patronage.
    fn tech_window(&mut self, ctx: &egui::Context) {
        if !self.hud.tech_open {
            return;
        }
        let obs = self.is_observer();
        let view_pid = if obs {
            let valid = self
                .hud
                .observer_tech_pid
                .filter(|&pid| self.campaign.polities.get(pid).is_some_and(|p| p.alive));
            valid
                .or_else(|| self.selected_owner().filter(|&pid| self.campaign.polities.get(pid).is_some_and(|p| p.alive)))
                .or_else(|| {
                    (0..self.campaign.polities.len())
                        .filter(|&i| self.campaign.polities[i].alive)
                        .max_by(|&a, &b| self.campaign.polities[a].land_mass.total_cmp(&self.campaign.polities[b].land_mass))
                })
                .unwrap_or(0)
        } else {
            self.player()
        };
        let mut open = self.hud.tech_open;
        let mut pick_tech: Option<TechId> = None;
        let mut pick_funding: Option<ResearchFunding> = None;
        let mut pick_obs_pid: Option<usize> = None;

        let avail_w = (ctx.screen_rect().width() - 48.0).max(360.0);
        let avail_h = (ctx.screen_rect().height() - 120.0).max(300.0);
        let max_w = avail_w.clamp(620.0_f32.min(avail_w), (845.0 * self.settings.ui_font_scale.max(1.0)).min(avail_w));
        let max_h = avail_h.clamp(380.0_f32.min(avail_h), (645.0 * self.settings.ui_font_scale.max(1.0)).min(avail_h));
        let branch_col_w = (114.0 * self.settings.ui_font_scale.max(1.0)).min(165.0);
        let card_w = ((max_w - branch_col_w - 64.0) / 3.0).clamp(150.0, 260.0);

        let title = if obs {
            format!("TECHNOLOGY INSPECTOR — {}  [T]", self.campaign.polity_name(view_pid))
        } else {
            "TECHNOLOGY & EPOCH EVOLUTION  [T]".to_string()
        };
        egui::Window::new(RichText::new(title).strong().color(TEXT_HEAD))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .fixed_size([max_w, max_h])
            .anchor(Align2::CENTER_CENTER, [0.0, -6.0])
            .frame(card_frame(CARD_BG, BRASS, egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                if obs {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Inspect Realm:").small().strong().color(BRASS));
                        egui::ComboBox::from_id_source("obs_tech_realm")
                            .selected_text(self.campaign.polity_name(view_pid))
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for (i, p) in self.campaign.polities.iter().enumerate() {
                                    if !p.alive {
                                        continue;
                                    }
                                    let lbl = format!("{} ({}/{})", p.name, p.tech.unlocked.len(), TechId::ALL.len());
                                    if ui.selectable_label(i == view_pid, lbl).clicked() {
                                        pick_obs_pid = Some(i);
                                    }
                                }
                            });
                        ui.label(RichText::new("(read-only in Observer Mode)").small().color(TEXT_DIM));
                    });
                    ui.add_space(4.0);
                }
                let Some(p) = self.campaign.polities.get(view_pid) else { return };
                let (r_base, r_uni, r_fund) = self.campaign.polity_research_rate(view_pid);
                let r_tot = r_base + r_uni + r_fund;
                let cur_era = p.tech.derived_era();
                let eff = p.tech.effects();

                // Row 1: Epoch & Research output.
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Epoch: {}", cur_era.label())).strong().size(self.settings.ui_pt(14.0)).color(BRASS));
                    ui.label(
                        RichText::new(format!(
                            "•  +{r_tot:.1} RP/day   (Capital +{r_base:.1}  •  Universities +{:.1}  •  Patronage +{r_fund:.1})",
                            r_uni.max(0.0) + 0.0
                        ))
                        .small()
                        .color(TEXT_HEAD),
                    );
                });
                ui.add_space(3.0);

                // Row 2: Treasury Patronage selector (interactive for human, read-only in Observer Mode).
                if obs {
                    ui.label(
                        RichText::new(format!(
                            "Research Patronage: {} (+{:.1} RP/d)",
                            p.tech.funding.label(),
                            p.tech.funding.bonus_rp_per_day()
                        ))
                        .small()
                        .color(TEXT_BODY),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Research Patronage:").small().strong().color(BRASS));
                        for f in ResearchFunding::ALL {
                            let active = p.tech.funding == f;
                            let lbl = if f == ResearchFunding::None {
                                "None (0g/d)".to_string()
                            } else {
                                format!("{} (+{:.1} RP/d)", f.label(), f.bonus_rp_per_day())
                            };
                            let btn = ui.add(
                                egui::Button::new(RichText::new(lbl).small().color(if active { TEXT_HEAD } else { TEXT_DIM }))
                                    .fill(if active {
                                        Color32::from_rgba_unmultiplied(150, 122, 62, 135)
                                    } else {
                                        PILL_BG
                                    })
                                    .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                            );
                            if btn
                                .on_hover_text("Convert surplus treasury into daily Research Points (pauses automatically if broke)")
                                .clicked()
                            {
                                pick_funding = Some(f);
                            }
                        }
                    });
                }
                ui.add_space(2.0);
                let road_spd = eff.army_speed_km_per_day * eff.road_profile.road_mult;
                let march_str = if eff.road_profile.can_use_rail {
                    let rail_spd = eff.army_speed_km_per_day * eff.road_profile.rail_mult;
                    format!("{:.0} ({road_spd:.0} road / {rail_spd:.0} rail) km/d", eff.army_speed_km_per_day)
                } else {
                    format!("{:.0} ({road_spd:.0} road) km/d", eff.army_speed_km_per_day)
                };
                ui.label(
                    RichText::new(format!(
                        "Order Cooldown: {:.1}d (scouts {:.1}d)  •  LoS: {:.0}%  •  March: {march_str}  •  Fleet: {:.0} km/d  •  Sea Reach: {:.0} km  •  Firepower: {:.0}%",
                        eff.order_cooldown_days,
                        eff.scout_order_cooldown_days,
                        eff.vision_mult * 100.0,
                        eff.fleet_speed_km_per_day,
                        eff.shipping_max_km,
                        eff.army_combat_mult * 100.0,
                    ))
                    .small()
                    .color(TEXT_DIM),
                );
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Column headers.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_sized([branch_col_w, 16.0], egui::Label::new(RichText::new("BRANCH").small().strong().color(BRASS)));
                    for hdr in ["TIER I  (Classical / Gunpowder)", "TIER II  (Railway / Industrial)", "TIER III  (Modern)"] {
                        ui.add_sized([card_w + 16.0, 16.0], egui::Label::new(RichText::new(hdr).small().strong().color(BRASS)));
                    }
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .id_source("tech_tree_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for branch in TechBranch::ALL {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                // Left column: Branch label.
                                ui.allocate_ui_with_layout(
                                    egui::vec2(branch_col_w, 176.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_width(branch_col_w);
                                        ui.add(egui::Label::new(RichText::new(branch.label()).strong().color(TEXT_HEAD)).wrap());
                                    },
                                );
                                // One column per tier, its two steps stacked.
                                for tier in TechId::by_branch(branch).chunks(2) {
                                    ui.vertical(|ui| {
                                    for &tech in tier {
                                    let unlocked = p.tech.has(tech);
                                    let active = p.tech.active == Some(tech);
                                    let avail = p.tech.can_research(tech);
                                    let (bg, border, title_col) = if unlocked {
                                        (
                                            Color32::from_rgba_unmultiplied(24, 58, 44, 230),
                                            GOOD,
                                            Color32::from_rgb(185, 245, 200),
                                        )
                                    } else if active {
                                        (
                                            Color32::from_rgba_unmultiplied(36, 54, 84, 240),
                                            BRASS,
                                            Color32::WHITE,
                                        )
                                    } else if avail {
                                        (PILL_BG, BRASS_DIM, TEXT_HEAD)
                                    } else {
                                        (Color32::from_rgba_unmultiplied(18, 22, 30, 195), EDGE_DIM, TEXT_DIM)
                                    };
                                    card_frame(bg, border, egui::Margin::same(7.0)).show(ui, |ui| {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(card_w, 72.0),
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.set_width(card_w);
                                                ui.set_min_height(72.0);
                                                ui.horizontal(|ui| {
                                                    let prefix = if unlocked { "✓ " } else if active { "> " } else { "" };
                                                    ui.label(RichText::new(format!("{prefix}{}", tech.label())).small().strong().color(title_col));
                                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                        if !unlocked {
                                                            ui.label(
                                                                RichText::new(format!("{:.0} RP", tech.cost_rp()))
                                                                    .small()
                                                                    .monospace()
                                                                    .color(TEXT_DIM),
                                                            );
                                                        }
                                                    });
                                                });
                                                ui.add_space(2.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(tech.summary())
                                                            .small()
                                                            .color(if unlocked || active { TEXT_BODY } else { TEXT_DIM }),
                                                    )
                                                    .wrap(),
                                                );
                                                ui.add_space(4.0);
                                                if active {
                                                    let frac = (p.tech.progress_rp / tech.cost_rp()).clamp(0.0, 1.0);
                                                    let left = (tech.cost_rp() - p.tech.progress_rp).max(0.0);
                                                    let days = if r_tot > 1e-3 { left / r_tot } else { 999.0 };
                                                    ui.add(
                                                        egui::ProgressBar::new(frac)
                                                            .desired_width(card_w)
                                                            .desired_height(6.0)
                                                            .fill(Color32::from_rgb(100, 195, 245)),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!("{:.0}%  •  ~{:.0}d left", frac * 100.0, days.ceil()))
                                                            .small()
                                                            .color(Color32::from_rgb(172, 224, 255)),
                                                    );
                                                } else if avail {
                                                    if obs {
                                                        ui.label(RichText::new("Available").small().color(TEXT_DIM));
                                                    } else if ui.small_button("Research").clicked() {
                                                        pick_tech = Some(tech);
                                                    }
                                                } else if !unlocked {
                                                    if let Some(pre) = tech.prereq() {
                                                        ui.label(
                                                            RichText::new(format!("Requires {}", pre.label()))
                                                                .small()
                                                                .color(TEXT_DIM),
                                                        );
                                                    }
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    }
                                    });
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
            });
        self.hud.tech_open = open;
        if let Some(pid) = pick_obs_pid {
            self.hud.observer_tech_pid = Some(pid);
        }
        if !obs {
            if let Some(funding) = pick_funding {
                match self.dispatch_command_as(view_pid, CommandAction::SetResearchFunding { funding }) {
                    Ok(ack) => self.set_toast(ack.message, true),
                    Err(e) => self.set_toast(e, false),
                }
            }
            if let Some(tech) = pick_tech {
                let r = self
                    .dispatch_command_as(view_pid, CommandAction::SetActiveTech { tech })
                    .map(|ack| ack.message);
                self.log_action("research_tech", None, &r);
                match r {
                    Ok(m) => self.set_toast(m, true),
                    Err(e) => self.set_toast(e, false),
                }
            }
        }
    }

    /// Peace-terms editor opened from a War row's "Terms…" button.
    fn treaty_window(&mut self, ctx: &egui::Context) {
        let Some((target, mut terms)) = self.hud.treaty_draft.take() else { return };
        let me = self.player();
        let c = &self.campaign;
        if self.is_observer() || !c.are_at_war(me, target) {
            return;
        }
        // Drop anything that changed hands while the draft was open.
        let still = |id: &u32, owner: usize| c.city(*id).is_some_and(|x| x.owner == owner && !x.is_capital);
        terms.take_cities.retain(|id| still(id, target));
        terms.give_cities.retain(|id| still(id, me));
        let (mut open, mut send, mut suggest) = (true, false, false);
        let name = c.polity_name(target).to_string();
        egui::Window::new(RichText::new(format!("PEACE TERMS — {name}")).strong().color(TEXT_HEAD))
            .id(egui::Id::new("treaty_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .default_width(520.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(card_frame(CARD_BG, BRASS, egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                let score = c.war_score(me, target);
                ui.label(
                    RichText::new(format!("War score {score:+.0}"))
                        .strong()
                        .color(if score >= 0.0 { GOOD } else { BAD }),
                )
                .on_hover_text("Won by taking cities, routing armies and inflicting losses (−100 to +100)");
                ui.label(
                    RichText::new("The number beside each city is what it costs in war score")
                        .small()
                        .color(TEXT_DIM),
                );
                ui.add_space(6.0);
                ui.columns(2, |cols| {
                    let sides = [
                        ("YOU TAKE", target, &mut terms.take_cities, &mut terms.take_gold),
                        ("YOU GIVE", me, &mut terms.give_cities, &mut terms.give_gold),
                    ];
                    for (ui, (hdr, owner, picked, gold)) in cols.iter_mut().zip(sides) {
                        ui.label(RichText::new(hdr).small().strong().color(BRASS));
                        let most = c.polities[owner].treasury.max(0.0) as u32;
                        *gold = (*gold).min(most);
                        ui.add(egui::Slider::new(gold, 0..=most).step_by(5.0).suffix("g"));
                        egui::ScrollArea::vertical()
                            .id_source(("treaty_cities", hdr))
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for x in c.cities.iter().filter(|x| x.owner == owner && !x.is_under_construction()) {
                                    let mut on = picked.contains(&x.id);
                                    let can = !x.is_capital && (on || picked.len() < TREATY_MAX_CITIES);
                                    let label = format!("{} ({}, {:.0})", x.name, x.tier_label(), c.city_treaty_value(x.id));
                                    let resp = ui.add_enabled(can, egui::Checkbox::new(&mut on, RichText::new(label).small()));
                                    let resp = resp.on_disabled_hover_text(if x.is_capital {
                                        "Capitals cannot be ceded".to_string()
                                    } else {
                                        format!("At most {TREATY_MAX_CITIES} cities each way")
                                    });
                                    if resp.changed() {
                                        if on {
                                            picked.push(x.id);
                                        } else {
                                            picked.retain(|&id| id != x.id);
                                        }
                                    }
                                }
                            });
                    }
                });
                ui.add_space(6.0);
                let (will, why) = if c.is_human_controlled(target) {
                    match c.check_peace_terms(me, target, &terms) {
                        Ok(()) => (true, format!("{name} will be asked to sign")),
                        Err(e) => (false, e),
                    }
                } else {
                    c.will_accept_terms(me, target, &terms)
                };
                ui.label(RichText::new(c.peace_terms_text(me, target, &terms)).small().color(TEXT_BODY));
                ui.label(RichText::new(&why).small().strong().color(if will { GOOD } else { WARN }));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    send = ui
                        .add_enabled(will, egui::Button::new(RichText::new("Send treaty").strong()))
                        .on_disabled_hover_text(&why)
                        .clicked();
                    suggest = ui.button("Suggest terms").on_hover_text("Fill in terms this war could support").clicked();
                });
            });
        if suggest {
            terms = c.suggest_peace_terms(me, target);
        }
        if send {
            let r = self
                .dispatch_command_as(me, CommandAction::OfferTreaty { target, terms: terms.clone() })
                .map(|ack| ack.message);
            self.log_action("diplomacy", None, &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.sources_dirty = true;
                    self.set_toast(m, true);
                    return;
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if open {
            self.hud.treaty_draft = Some((target, terms));
        }
    }

    /// Staging for `NF_DEMO_STAKES` captures.
    fn demo_stakes(&mut self, what: &str) {
        let me = self.player();
        let Some(foe) = (0..self.campaign.polities.len()).find(|&p| p != me && self.campaign.cities.iter().any(|c| c.owner == p)) else {
            return;
        };
        let _ = self.campaign.declare_war(me, foe);
        let c = &mut self.campaign;
        if let Some(x) = c.cities.iter_mut().find(|x| x.owner == foe && !x.is_capital) {
            x.owner = me;
            x.unrest = 0.8;
            self.selection = Selection::City(x.id);
        }
        if let Some(a) = c.armies.iter_mut().find(|a| a.owner == me) {
            a.morale = 0.2;
            if what == "army" {
                self.selection = Selection::Army(a.id);
            }
        }
        c.supremacy = Some(SupremacyClaim {
            polity: if what == "claim" { me } else { foe },
            started_day: c.sim_days,
            progress_days: 90.0,
        });
        if what == "treaty" {
            self.hud.treaty_draft = Some((foe, self.campaign.suggest_peace_terms(me, foe)));
        }
    }

    /// Countdown shown to everyone while a realm bids for supremacy.
    fn supremacy_banner(&self, ctx: &egui::Context) {
        let c = &self.campaign;
        let Some(claim) = c.supremacy else { return };
        if c.game_over.is_some() || claim.polity >= c.polities.len() {
            return;
        }
        let mine = !self.is_observer() && claim.polity == self.player();
        let share = c.polity_power_shares().get(claim.polity).copied().unwrap_or(0.0) * 100.0;
        let bar = c.supremacy_bar() * 100.0;
        let y = (42.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).max(38.0) + 12.0;
        egui::Area::new(egui::Id::new("supremacy_banner"))
            .anchor(Align2::CENTER_TOP, [0.0, y])
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let col = if mine { BRASS } else { BAD };
                card_frame(CARD_BG, col, egui::Margin::symmetric(14.0, 6.0)).show(ui, |ui| {
                    let days = claim.days_left().ceil();
                    let head = if mine {
                        format!("SUPREMACY — hold on for {days:.0} more days")
                    } else {
                        format!("SUPREMACY — {} wins in {days:.0} days", c.polity_name(claim.polity))
                    };
                    ui.label(RichText::new(head).strong().color(TEXT_HEAD));
                    ui.add(
                        egui::ProgressBar::new(claim.progress_days / SUPREMACY_DAYS)
                            .desired_width(260.0)
                            .desired_height(6.0)
                            .fill(col),
                    );
                    ui.label(
                        RichText::new(format!("{share:.0}% of world power (claim needs {bar:.0}%)"))
                            .small()
                            .color(TEXT_DIM),
                    );
                })
                .response
                .on_hover_text("Take its cities or destroy its armies to push it below the mark; the countdown then runs backwards.");
            });
    }

    /// Top-center styled banner for Custom Start or Victory/Defeat (with Restart action).
    fn campaign_banners(&mut self, ctx: &egui::Context) {
        if self.campaign.awaiting_capital {
            let banner_y = (42.0 * (1.0 + (self.settings.ui_font_scale - 1.0) * 0.55)).max(38.0) + 16.0;
            if self.is_mp() {
                let (has_pin, is_ready, ready_n, total_n) = match &self.net {
                    NetSession::Host(_) => {
                        let pin = self.campaign.placement.pins.iter().find(|p| p.player_id == HOST_PLAYER_ID);
                        let has = pin.is_some_and(|p| p.lat.is_finite() && p.lon.is_finite());
                        let rdy = pin.is_some_and(|p| p.ready);
                        let rn = self.campaign.placement.pins.iter().filter(|p| p.ready).count();
                        (has, rdy, rn, self.campaign.placement.pins.len().max(1))
                    }
                    NetSession::Client(cl) => {
                        let has = cl
                            .own_placement_pin
                            .as_ref()
                            .is_some_and(|p| p.lat.is_finite() && p.lon.is_finite());
                        let rdy = cl.own_placement_pin.as_ref().is_some_and(|p| p.ready);
                        (has, rdy, cl.placement_ready_players.len(), cl.placement_total.max(1))
                    }
                    NetSession::Offline => unreachable!(),
                };
                let mut toggle_ready: Option<bool> = None;
                egui::Area::new(egui::Id::new("mp_placement_banner"))
                    .anchor(Align2::CENTER_TOP, [0.0, banner_y])
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(CARD_BG)
                            .stroke(Stroke::new(1.2, BRASS))
                            .rounding(6.0)
                            .inner_margin(egui::Margin::symmetric(16.0, 9.0))
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(format!("BLIND CAPITAL PLACEMENT · Ready {ready_n}/{total_n}"))
                                            .strong()
                                            .color(BRASS),
                                    );
                                    ui.label(
                                        RichText::new(if has_pin {
                                            "Pin placed secretly! Click elsewhere to move it, or click Ready to reveal together."
                                        } else {
                                            "Click any land on Earth to place your secret starting capital pin."
                                        })
                                        .small()
                                        .color(TEXT_BODY),
                                    );
                                    ui.add_space(4.0);
                                    let btn_lbl = if is_ready { "Unready" } else { "Lock Pin & Ready" };
                                    if ui
                                        .add_enabled(
                                            has_pin,
                                            egui::Button::new(RichText::new(btn_lbl).small().strong().color(TEXT_HEAD))
                                                .fill(if is_ready {
                                                    Color32::from_rgba_unmultiplied(44, 92, 62, 210)
                                                } else {
                                                    Color32::from_rgba_unmultiplied(148, 118, 56, 155)
                                                })
                                                .stroke(Stroke::new(1.0, if is_ready { GOOD } else { BRASS })),
                                        )
                                        .clicked()
                                    {
                                        toggle_ready = Some(!is_ready);
                                    }
                                });
                            });
                    });
                if let Some(next_rdy) = toggle_ready {
                    let res = match &mut self.net {
                        NetSession::Host(h) => {
                            let r = h.local_set_placement_ready(&mut self.campaign, &self.world, &self.snapshot, next_rdy);
                            if matches!(r, Ok(true)) {
                                self.needs_warmup = true;
                                self.ribbons_dirty = true;
                                if let Some(pid) = h.local_polity() {
                                    self.player_idx = pid;
                                }
                            }
                            r.map(|_| ())
                        }
                        NetSession::Client(cl) => cl.set_placement_ready(next_rdy),
                        NetSession::Offline => Ok(()),
                    };
                    if let Err(e) = res {
                        self.set_toast(e, false);
                    }
                }
                return;
            }
            let (hdr, body) = if self.is_observer() {
                (
                    "CUSTOM START (OBSERVER)",
                    "Click any land on Earth to seed 6 regional AI powers around that spot.",
                )
            } else {
                (
                    "CUSTOM START",
                    "Click any land on Earth to found your capital. Rival realms will rise around it.",
                )
            };
            egui::Area::new(egui::Id::new("custom_start_banner"))
                .anchor(Align2::CENTER_TOP, [0.0, banner_y])
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    card_frame(CARD_BG, BRASS, egui::Margin::symmetric(18.0, 10.0)).show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(hdr).strong().color(BRASS));
                            ui.label(RichText::new(body).color(TEXT_HEAD));
                        });
                    });
                });
        }
        if self.campaign.game_over.is_some() {
            if !self.hud.summary.auto_opened_for_game_over {
                self.hud.summary.auto_opened_for_game_over = true;
                self.hud.summary.open = true;
                self.hud.ledger_open = false;
                self.hud.tech_open = false;
                self.paused = true;
            }
            if let Some(act) = summary_ui::show_campaign_summary(
                ctx,
                &self.campaign,
                &self.theater,
                &mut self.hud.summary,
                self.settings.ui_font_scale,
            ) {
                match act {
                    summary_ui::SummaryAction::ReturnToMap => {
                        self.hud.summary.open = false;
                    }
                    summary_ui::SummaryAction::SaveArchive => {
                        self.save_now();
                    }
                    summary_ui::SummaryAction::StartNewCampaign(t) => {
                        if self.is_observer() {
                            self.start_observer_campaign(t);
                        } else {
                            self.start_campaign(t);
                        }
                    }
                }
            }
        }
    }

    fn inspector_section(&mut self, ui: &mut egui::Ui) {
        let obs = self.is_observer();
        let me = self.player();
        let human = self.campaign.live_player();
        let owned = |owner: usize| human == Some(owner);
        let c = &self.campaign;
        let snap = &self.snapshot;
        let mut action: Option<UnitAction> = None;
        let mut next_selection: Option<Selection> = None;
        let mut remove_from_group: Option<PursuitTarget> = None;
        let mut mark_target: Option<(f32, f32, String)> = None;
        let mut clear_target = false;
        let mut open_diplomacy = false;
        let mut declare_war_on: Option<usize> = None;
        let mut build_city_b: Option<(u32, CityBuilding)> = None;
        let mut cancel_city_b: Option<u32> = None;
        let mut cancel_queued_city_b: Option<(u32, usize)> = None;
        let mut demolish_b: Option<(u32, CityBuilding)> = None;
        let mut muster_pause: Option<(u32, bool)> = None;
        let mut muster_deploy: Option<u32> = None;
        let mut muster_cancel: Option<u32> = None;
        let mut build_road_link: Option<(SiteRef, SiteRef, RoadTier)> = None;
        let mut cancel_road_id: Option<u32> = None;
        let mut obs_take_command: Option<usize> = None;
        let mut obs_open_tech: Option<usize> = None;
        let tint = |owner: usize| c32(lighten(c.polities[owner].color, 0.3), 1.0);
        match self.selection.clone() {
            Selection::Army(id) => {
                let Some(a) = c.army(id) else { return };
                ui.label(RichText::new(format!("{} — {}", a.name, c.polity_name(a.owner))).strong().color(tint(a.owner)));
                if let Some(m) = a.muster {
                    let pct = a.muster_progress();
                    let rate = c.city_muster_rate_k_per_day(a.owner, m.city_id);
                    let rem_k = (m.target_men_k - a.men_k).max(0.0);
                    let eta_d = (rem_k / rate.max(0.05)).ceil();
                    let city_name = c.city(m.city_id).map_or("city", |ci| ci.name.as_str());
                    let state_tag = if m.paused {
                        "PAUSED"
                    } else if m.stalled {
                        "STALLED (siege / treasury / basin)"
                    } else {
                        "MUSTERING"
                    };
                    let col = if m.stalled {
                        BAD
                    } else if m.paused {
                        TEXT_DIM
                    } else {
                        WARN
                    };
                    ui.label(
                        RichText::new(format!(
                            "{state_tag} at {city_name} — {} / {} ({:.0}%)",
                            fmt_men(a.men_k),
                            fmt_men(m.target_men_k),
                            pct * 100.0
                        ))
                        .small()
                        .strong()
                        .color(col),
                    );
                    ui.add(egui::ProgressBar::new(pct).desired_height(7.0).fill(if m.paused { TEXT_DIM } else { BRASS }));
                    ui.label(
                        RichText::new(format!(
                            "Rate +{rate:.2}k/d  •  -{:.2}g/d  •  ~{eta_d:.0} d left  •  Spent {:.0}g",
                            rate * m.gold_per_k,
                            m.gold_spent
                        ))
                        .small()
                        .color(TEXT_DIM),
                    );
                    if owned(a.owner) {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if m.paused {
                                if ui
                                    .button(RichText::new("▶ Resume").small().strong().color(GOOD))
                                    .on_hover_text("Resume continuous mobilization")
                                    .clicked()
                                {
                                    muster_pause = Some((a.id, false));
                                }
                            } else if ui
                                .button(RichText::new("⏸ Pause").small().strong().color(WARN))
                                .on_hover_text("Pause drawing men & gold (can resume or cancel anytime)")
                                .clicked()
                            {
                                muster_pause = Some((a.id, true));
                            }
                            let can_deploy = a.men_k > 1.1;
                            let dbtn = ui.add_enabled(
                                can_deploy,
                                egui::Button::new(RichText::new(format!("Deploy ({})", fmt_men(a.men_k))).small()).small(),
                            );
                            if dbtn.on_hover_text("Stop raising and field this army immediately (or right-click to march)").clicked() {
                                muster_deploy = Some(a.id);
                            }
                            let refund = (m.gold_spent * 0.5).round();
                            if ui
                                .button(RichText::new("Cancel Muster").small().color(BAD))
                                .on_hover_text(format!("Return {} to basin & refund +{refund:.0}g (50% of spent)", fmt_men(a.men_k)))
                                .clicked()
                            {
                                muster_cancel = Some(a.id);
                            }
                        });
                    }
                } else {
                    men_bar(ui, a.men_k);
                }
                supply_line(ui, &a.supply);
                let mut status = Vec::new();
                if a.embarked {
                    status.push("Embarked at sea".to_string());
                }
                if a.is_routing() {
                    status.push(format!("ROUTING ({:.0} d until it rallies)", a.routing_days.ceil()));
                }
                if a.in_combat {
                    status.push("IN COMBAT".to_string());
                }
                if a.landing_penalty_days > 0.0 {
                    status.push(format!("Landing ({:.1} d)", a.landing_penalty_days));
                }
                if a.waypoints.is_empty() {
                    status.push("Holding position".into());
                } else {
                    let mut pts = vec![(a.lat, a.lon)];
                    pts.extend(a.waypoints.iter().map(|w| (w.0, w.1)));
                    let km: f32 = pts.windows(2).map(|w| great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1)).sum();
                    let sea = a.waypoints.iter().any(|w| w.2);
                    status.push(format!("{}{km:.0} km to go", if sea { "Amphibious • " } else { "" }));
                }
                ui.label(RichText::new(status.join("  •  ")).small());
                if !a.is_mustering() {
                    let col = if a.morale < 0.45 {
                        BAD
                    } else if a.morale < 0.75 {
                        WARN
                    } else {
                        GOOD
                    };
                    ui.label(RichText::new(format!("Morale {:.0}%", a.morale * 100.0)).small().color(col)).on_hover_text(
                        "Falls with losses, faster when flanked or cut off. Below 25% the army breaks and runs; \
                         a surrounded army surrenders. Rest in supply to recover.",
                    );
                }
                if !a.embarked && a.entrenchment > 0.01 {
                    let bonus = c.army_entrench_bonus(a);
                    let pct = (a.entrenchment * 100.0).round();
                    ui.label(
                        RichText::new(format!("Entrenched {pct:.0}% (+{bonus:.2} field defense)"))
                            .small()
                            .color(Color32::from_rgb(225, 198, 130)),
                    );
                }
                pursuit_line(ui, c, a.pursue);
                if let Some(tid) = a.merge_into {
                    if let Some(t) = c.army(tid) {
                        ui.label(
                            RichText::new(format!("Merging with {} ({})", t.name, fmt_men(t.men_k)))
                                .small()
                                .color(Color32::from_rgb(130, 225, 220)),
                        );
                    }
                }
                let cap = a.target_men_k.clamp(1.0, MAX_CORPS_MEN_K);
                let mut pay = format!("Upkeep −{:.2}/day", a.upkeep() + a.reinforce_k_per_day);
                if (cap - TARGET_ARMY_LEVY_K).abs() > 0.4 {
                    pay.push_str(&format!("  •  Cap {}", fmt_men(cap)));
                }
                if a.reinforce_k_per_day > 0.0 {
                    pay.push_str(&format!("  •  Drafting {:.2}k/day", a.reinforce_k_per_day));
                } else if a.men_k < cap - 0.05 && matches!(a.supply, SupplyStatus::Supplied(_)) && !a.in_combat && !a.embarked {
                    pay.push_str("  •  Basin bled dry: no replacements");
                }
                ui.label(RichText::new(pay).small().color(TEXT_DIM));
                let vis_km = c.unit_vision_km(PursuitTarget::Army(id), a.lat, a.lon);
                let (cd, editable) = c.unit_order_status(PursuitTarget::Army(id));
                let (cd_txt, cd_col) = if cd <= 0.05 {
                    (format!("Orders ready  •  Sight ~{vis_km:.0} km"), GOOD)
                } else if editable {
                    (format!("Orders editable (paused/grace)  •  Cooldown {cd:.1}d  •  Sight ~{vis_km:.0} km"), Color32::from_rgb(172, 224, 255))
                } else {
                    (format!("Orders locked: {cd:.1}d courier cooldown  •  Sight ~{vis_km:.0} km"), WARN)
                };
                ui.label(RichText::new(cd_txt).small().color(cd_col));
                if owned(a.owner) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Posture [P]:").small().color(TEXT_DIM));
                        for p in [UnitPosture::Hold, UnitPosture::Engage] {
                            let active = a.posture == p;
                            let tip = match p {
                                UnitPosture::Hold => "Stays on orders or holds trenches/walls without chasing passing rivals",
                                UnitPosture::Engage => "Auto-tracks visible wartime hostiles within engagement range",
                            };
                            if posture_toggle_button(ui, p, active, tip).clicked() && !active {
                                action = Some(UnitAction::SetPosture(vec![PursuitTarget::Army(id)], p));
                            }
                        }
                    });
                    ui.label(
                        RichText::new("Right-click to march or pursue; Shift-right-click forces overland. Shift-click / Shift-drag selects multiple armies.")
                            .small()
                            .color(TEXT_DIM),
                    );
                    ui.horizontal_wrapped(|ui| {
                        match c.can_split_army(id, 0.5) {
                            Ok((keep, det)) => {
                                let label = format!("Split ({} / {})  [S]", fmt_men(keep), fmt_men(det));
                                if ui
                                    .button(RichText::new(label).small())
                                    .on_hover_text("Split into two independent detachments (conserves establishment)")
                                    .clicked()
                                {
                                    action = Some(UnitAction::SplitArmies(vec![id]));
                                }
                            }
                            Err(e) => {
                                ui.add_enabled(false, egui::Button::new(RichText::new("Split  [S]").small()))
                                    .on_disabled_hover_text(e);
                            }
                        }
                        if (!a.waypoints.is_empty() || a.pursue.is_some() || a.merge_into.is_some())
                            && ui.button(RichText::new("Halt  [H]").small()).clicked()
                        {
                            action = Some(UnitAction::HaltUnits(vec![PursuitTarget::Army(id)]));
                        }
                        match c.disband_army_preview(snap, id) {
                            Ok(k) => {
                                let label = if k > 0.0 {
                                    format!("Disband (return ~{})  [X]", fmt_men(k))
                                } else {
                                    "Disband (men scatter: hostile land)  [X]".to_string()
                                };
                                if ui.button(RichText::new(label).small()).clicked() {
                                    action = Some(UnitAction::DisbandArmy(id));
                                }
                            }
                            Err(e) => {
                                ui.add_enabled(false, egui::Button::new(RichText::new("Disband  [X]").small()))
                                    .on_disabled_hover_text(e);
                            }
                        }
                        for (idx, other) in c.merge_candidates(id).into_iter().enumerate() {
                            let Some(b) = c.army(other) else { continue };
                            let total = (a.men_k + b.men_k).min(MAX_CORPS_MEN_K);
                            let key = if idx == 0 { "  [M]" } else { "" };
                            let label = format!("Merge {} ({}) > {}{key}", b.name, fmt_men(b.men_k), fmt_men(total));
                            let full = a.men_k >= MAX_CORPS_MEN_K - 0.05;
                            let resp = ui.add_enabled(!full, egui::Button::new(RichText::new(label).small()));
                            if resp.clicked() {
                                action = Some(UnitAction::Merge(id, other));
                            }
                            resp.on_disabled_hover_text(format!("Already at the {MAX_CORPS_MEN_K:.0}k corps cap"));
                        }
                    });
                }
            }
            Selection::Fleet(id) => {
                let Some(f) = c.fleet(id) else { return };
                ui.label(RichText::new(format!("{} — {}", f.name, c.polity_name(f.owner))).strong().color(tint(f.owner)));
                strength_bar(ui, f.strength);
                supply_line(ui, &f.supply);
                ui.label(
                    RichText::new(format!(
                        "Crew {} sailors (full {}k)  •  Upkeep −{:.2}/day",
                        fmt_men(f.crew_k()),
                        FLEET_CREW_K,
                        f.upkeep()
                    ))
                    .small(),
                );
                let mut s = if f.in_combat { "ENGAGED  •  ".to_string() } else { String::new() };
                if f.waypoints.is_empty() {
                    s.push_str("On station");
                } else {
                    let mut pts = vec![(f.lat, f.lon)];
                    pts.extend(f.waypoints.iter().copied());
                    let km: f32 = pts.windows(2).map(|w| great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1)).sum();
                    s.push_str(&format!("Sailing, {km:.0} km to go"));
                }
                ui.label(RichText::new(s).small());
                let vis_km = c.unit_vision_km(PursuitTarget::Fleet(id), f.lat, f.lon);
                let (cd, editable) = c.unit_order_status(PursuitTarget::Fleet(id));
                let (cd_txt, cd_col) = if cd <= 0.05 {
                    (format!("Orders ready  •  Sight ~{vis_km:.0} km"), GOOD)
                } else if editable {
                    (format!("Orders editable (paused/grace)  •  Cooldown {cd:.1}d  •  Sight ~{vis_km:.0} km"), Color32::from_rgb(172, 224, 255))
                } else {
                    (format!("Orders locked: {cd:.1}d courier cooldown  •  Sight ~{vis_km:.0} km"), WARN)
                };
                ui.label(RichText::new(cd_txt).small().color(cd_col));
                pursuit_line(ui, c, f.pursue);
                if owned(f.owner) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Posture [P]:").small().color(TEXT_DIM));
                        for p in [UnitPosture::Hold, UnitPosture::Engage] {
                            let active = f.posture == p;
                            let tip = match p {
                                UnitPosture::Hold => "Strictly obeys sail/station orders (retreats, blockades) without diverting to chase",
                                UnitPosture::Engage => "Auto-tracks and intercepts visible wartime squadrons/convoys entering engagement range",
                            };
                            if posture_toggle_button(ui, p, active, tip).clicked() && !active {
                                action = Some(UnitAction::SetPosture(vec![PursuitTarget::Fleet(id)], p));
                            }
                        }
                    });
                    ui.label(
                        RichText::new("Right-click water to sail; right-click a visible rival squadron or convoy to pursue; park on a rival lane to blockade it. Refits within 300 km of your Port.")
                            .small()
                            .color(TEXT_DIM),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if (!f.waypoints.is_empty() || f.pursue.is_some())
                            && ui.button(RichText::new("Halt  [H]").small()).clicked()
                        {
                            action = Some(UnitAction::HaltUnits(vec![PursuitTarget::Fleet(id)]));
                        }
                        match c.disband_fleet_preview(id) {
                            Ok((Some(port), k)) => {
                                let resp = ui.button(RichText::new(format!("Decommission (return ~{} sailors)  [X]", fmt_men(k))).small());
                                if resp.on_hover_text(format!("Crews go home to {port}'s coastal basin; upkeep stops")).clicked() {
                                    action = Some(UnitAction::DisbandFleet(id));
                                }
                            }
                            Ok((None, _)) => {
                                let resp = ui.button(RichText::new("Scuttle (far from port: crews lost)  [X]").small());
                                if resp.on_hover_text("Sail within 300 km of your Port to bring the crews home").clicked() {
                                    action = Some(UnitAction::DisbandFleet(id));
                                }
                            }
                            Err(e) => {
                                ui.add_enabled(false, egui::Button::new(RichText::new("Decommission  [X]").small()))
                                    .on_disabled_hover_text(e);
                            }
                        }
                    });
                }
            }
            Selection::Scout(id) => {
                let Some(sc) = c.scout(id) else { return };
                ui.label(RichText::new(format!("{} — {}", sc.name, c.polity_name(sc.owner))).strong().color(tint(sc.owner)));
                let frac = (sc.health / 100.0).clamp(0.0, 1.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(260.0)
                        .fill(health_color(frac).gamma_multiply(0.75))
                        .text(format!("Health {:.0}%  •  {} riders", sc.health, fmt_men(SCOUT_MEN_K))),
                );
                let mut status = Vec::new();
                if sc.harried {
                    status.push("HARRIED — enemy on their heels!".to_string());
                }
                if sc.embarked {
                    status.push("Dispatch boats at sea".to_string());
                }
                if sc.waypoints.is_empty() {
                    status.push("Watching".into());
                } else {
                    let mut pts = vec![(sc.lat, sc.lon)];
                    pts.extend(sc.waypoints.iter().map(|w| (w.0, w.1)));
                    let km: f32 = pts.windows(2).map(|w| great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1)).sum();
                    status.push(format!("Riding, {km:.0} km to go"));
                }
                let col = if sc.harried { BAD } else { Color32::WHITE };
                ui.label(RichText::new(status.join("  •  ")).small().color(col));
                pursuit_line(ui, c, sc.pursue);
                let eff_sight = if sc.embarked {
                    SCOUT_VISION_KM
                } else {
                    c.effective_vision_km(sc.lat, sc.lon, SCOUT_VISION_KM)
                };
                let hg = if eff_sight > SCOUT_VISION_KM + 15.0 { " (high ground)" } else { "" };
                ui.label(
                    RichText::new(format!("Sight {eff_sight:.0} km{hg}  •  Upkeep −{SCOUT_UPKEEP:.2}/day  •  No influence, no captures"))
                        .small()
                        .color(TEXT_DIM),
                );
                if owned(sc.owner) {
                    ui.label(
                        RichText::new("Right-click to ride (boats from any coast) or shadow; Shift-right-click forces overland.")
                            .small()
                            .color(TEXT_DIM),
                    );
                    if let Ok(k) = c.disband_scout_preview(snap, id) {
                        let label = if k > 0.0 { format!("Recall (return ~{})  [X]", fmt_men(k)) } else { "Disband (riders scatter)  [X]".to_string() };
                        if ui.button(RichText::new(label).small()).clicked() {
                            action = Some(UnitAction::DisbandScout(id));
                        }
                    }
                }
            }
            Selection::Contact(id) => {
                let Some(g) = c.ghost_contacts().find(|g| g.entity_id == id) else { return };
                ui.label(RichText::new(format!("Intel: {} — {}", g.name, c.polity_name(g.owner))).strong().color(tint(g.owner)));
                ui.label(RichText::new(contact_summary(c, g)).small().color(TEXT_HEAD));
                ui.label(
                    RichText::new(format!(
                        "Last known position {}  •  fades in {:.0} d",
                        fmt_latlon(g.lat, g.lon, 1),
                        (INTEL_FADE_DAYS as f32 - g.age_days(c.sim_days)).max(0.0)
                    ))
                    .small()
                    .color(TEXT_DIM),
                );
                ui.label(RichText::new("Send scouts, a fleet or an army to refresh the sighting.").small().color(TEXT_DIM));
            }
            Selection::City(id) => {
                let Some(ci) = c.cities.iter().find(|x| x.id == id) else { return };
                let cap = if ci.is_capital { "★ " } else { "" };
                let port_tag = if ci.is_port() { "⚓ " } else { "" };
                ui.label(
                    RichText::new(format!("{cap}{port_tag}{} — {}", ci.name, c.polity_name(ci.owner)))
                        .strong()
                        .color(tint(ci.owner)),
                );
                let trend = if ci.target_size > ci.size + 0.05 || ci.target_size + 0.05 < ci.size {
                    format!(" -> {:.2}", ci.target_size)
                } else {
                    String::new()
                };
                ui.label(
                    RichText::new(format!(
                        "{} {:.2}{trend}  •  Basin {:.1}  •  Hold {:.0}%",
                        ci.tier_label(),
                        ci.size,
                        ci.basin_wealth,
                        (ci.local_influence / 1.25 * 100.0).min(100.0)
                    ))
                    .small(),
                );
                if ci.road_trade > 0.005 || ci.road_transit > 0.005 {
                    let txt = if ci.road_transit > 0.005 {
                        format!("Overland trade +{:.2}/d  •  Transit +{:.2}/d", ci.road_trade, ci.road_transit)
                    } else {
                        format!("Overland trade +{:.2}/d", ci.road_trade)
                    };
                    ui.label(RichText::new(txt).small().color(GOOD));
                }
                if let Some(h) = &ci.harbour {
                    if ci.is_entrepot() {
                        ui.label(RichText::new("◆ Maritime Waystation / Entrepôt").small().strong().color(GOOD));
                    }
                    let wealth_col = if h.export_wealth >= TRUNK_MIN_WEALTH { TEXT_HEAD } else { TEXT_DIM };
                    ui.label(
                        RichText::new(format!(
                            "Sea trade +{:.2}/d  •  Transit +{:.2}/d  •  Exports {:.2}",
                            h.own_trade, h.transit_cargo, h.export_wealth
                        ))
                        .small()
                        .color(wealth_col),
                    );
                    let sb = c.basin_manpower(snap, ci.owner, ci.lat, ci.lon, SAILOR_RADIUS_KM);
                    ui.label(
                        RichText::new(format!(
                            "Harbour: Blockade {:.0}%  •  Sailors {} ({:.0}%)",
                            h.blockade * 100.0,
                            fmt_men(sb.available_k),
                            sb.avg_health * 100.0
                        ))
                        .small()
                        .color(if h.blockade > 0.3 { WARN } else { Color32::from_rgb(175, 215, 245) }),
                    );
                    let (yard, ycol) = if ci.shipyard_halted() {
                        (format!("Shipyard: Halted by blockade ({:.0} d left)", h.shipyard_cooldown.ceil()), BAD)
                    } else if h.shipyard_cooldown > 0.0 {
                        (format!("Shipyard: Building — {:.0} d left", h.shipyard_cooldown.ceil()), WARN)
                    } else {
                        ("Shipyard: Ready".to_string(), GOOD)
                    };
                    ui.label(RichText::new(yard).small().color(ycol));
                }
                if ci.unrest > 0.0 {
                    let native = ci.native_owner.map_or("their old rulers", |n| c.polity_name(n));
                    let mut txt = format!("Unrest {:.0}% — loyal to {native}", ci.unrest * 100.0);
                    if owned(ci.owner) {
                        txt.push_str(&format!(
                            "  •  Garrison {} / {}",
                            fmt_men(c.garrison_men_k(ci)),
                            fmt_men(ci.garrison_needed_k())
                        ));
                    }
                    ui.label(RichText::new(txt).small().color(if ci.is_restless() { BAD } else { WARN })).on_hover_text(
                        "Unrest cuts income, power and exports. At 50% or more the city cannot build or recruit, \
                         and it revolts if fewer than half the needed soldiers stay nearby. It fades with time, \
                         faster under a full garrison.",
                    );
                }
                if let Some((ref hub, hub_owner)) = c.city_shadow(ci.id) {
                    let who = if hub_owner == ci.owner {
                        hub.clone()
                    } else {
                        format!("{hub} ({})", c.polity_name(hub_owner))
                    };
                    ui.label(
                        RichText::new(format!("Overshadowed by {who} (slow growth, modest basin share)"))
                            .small()
                            .color(Color32::from_rgb(235, 190, 120)),
                    );
                }
                let b = c.basin_manpower(snap, ci.owner, ci.lat, ci.lon, LEVY_RADIUS_KM);
                let raise_k = c.city_raiseable_army_k(snap, ci.owner, ci.id).map_or(0.0, |x| x.0);
                ui.label(
                    RichText::new(format!(
                        "Basin levies: {} / {} ({:.0}% healthy)  •  Raiseable: {}",
                        fmt_men(b.available_k),
                        fmt_men(b.max_k),
                        b.avg_health * 100.0,
                        fmt_men(raise_k)
                    ))
                    .small()
                    .color(health_color(b.avg_health)),
                );
                if owned(ci.owner) {
                    if let Some(ma) = c.city_active_muster(ci.id) {
                        if let Some(m) = ma.muster {
                            ui.add_space(4.0);
                            let pct = ma.muster_progress();
                            let st = if m.paused { " (paused)" } else if m.stalled { " (stalled)" } else { "" };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Raising {}: {} / {}{st}",
                                        ma.name,
                                        fmt_men(ma.men_k),
                                        fmt_men(m.target_men_k)
                                    ))
                                    .small()
                                    .strong()
                                    .color(if m.stalled { BAD } else if m.paused { TEXT_DIM } else { WARN }),
                                );
                                if m.paused {
                                    if ui.small_button("▶").on_hover_text("Resume muster").clicked() {
                                        muster_pause = Some((ma.id, false));
                                    }
                                } else if ui.small_button("⏸").on_hover_text("Pause muster").clicked() {
                                    muster_pause = Some((ma.id, true));
                                }
                                if ma.men_k > 1.1 && ui.small_button("Deploy").on_hover_text("Deploy early").clicked() {
                                    muster_deploy = Some(ma.id);
                                }
                                if ui.small_button("×").on_hover_text("Cancel muster").clicked() {
                                    muster_cancel = Some(ma.id);
                                }
                            });
                            ui.add(egui::ProgressBar::new(pct).desired_height(5.0).fill(BRASS));
                        }
                    }
                }
                if owned(ci.owner) || c.is_visible_to_player(ci.lat, ci.lon) {
                    let atk = self.site_attack_status(ci.owner, ci.lat, ci.lon, ci.siege, ci.siege_by);
                    render_site_attack_panel(ui, c, atk);
                } else {
                    ui.label(RichText::new("Beyond your sight: garrison and sieges unknown.").small().color(TEXT_DIM));
                }
                if !ci.buildings.is_empty() && (owned(ci.owner) || c.is_visible_to_player(ci.lat, ci.lon)) {
                    let tags: Vec<&str> = ci.buildings.iter().map(|b| b.label()).collect();
                    ui.label(
                        RichText::new(format!("Upgrades: {}", tags.join(" • ")))
                            .small()
                            .color(Color32::from_rgb(190, 232, 200)),
                    );
                }
                if owned(ci.owner) {
                    if ci.is_under_construction() {
                        ui.add_space(4.0);
                        let pct = ci.build_progress();
                        let paused_lbl = if ci.siege > 0.0 {
                            " — PAUSED (under siege)"
                        } else if ci.is_port() && ci.shipyard_halted() {
                            " — PAUSED (blockaded)"
                        } else {
                            ""
                        };
                        ui.label(
                            RichText::new(format!(
                                "FOUNDING {} — {:.0}% ({:.0} d left){paused_lbl}",
                                if ci.is_port() { "PORT CITY" } else { "SETTLEMENT" },
                                pct * 100.0,
                                ci.build_remaining.ceil()
                            ))
                            .small()
                            .strong()
                            .color(if !paused_lbl.is_empty() { BAD } else { WARN }),
                        );
                        ui.add(egui::ProgressBar::new(pct).desired_height(6.0).fill(BRASS));
                    } else {
                        if let Some(proj) = &ci.building_in_progress {
                            ui.add_space(4.0);
                            let pct = proj.progress();
                            let paused_lbl = if ci.siege > 0.0 {
                                " (siege)"
                            } else if proj.item.requires_port() && ci.shipyard_halted() {
                                " (blockaded)"
                            } else {
                                ""
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Building {} — {:.0}% ({:.0} d){paused_lbl}",
                                        proj.item.label(),
                                        pct * 100.0,
                                        proj.remaining_days.ceil()
                                    ))
                                    .small()
                                    .strong()
                                    .color(if !paused_lbl.is_empty() { BAD } else { WARN }),
                                );
                                if ci.siege <= 0.0 && ui.small_button("Cancel").on_hover_text("Cancel & refund 50% of remaining work").clicked() {
                                    cancel_city_b = Some(ci.id);
                                }
                            });
                            ui.add(egui::ProgressBar::new(pct).desired_height(6.0).fill(BRASS));
                        }
                        if !ci.building_queue.is_empty() {
                            ui.add_space(3.0);
                            ui.label(RichText::new(format!("BUILD QUEUE ({})", ci.building_queue.len())).small().strong().color(Color32::from_rgb(175, 215, 245)));
                            for (qidx, &qb) in ci.building_queue.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("#{} {} ({:.0} d)", qidx + 1, qb.label(), qb.build_days()))
                                            .small()
                                            .color(TEXT_HEAD),
                                    );
                                    if ui
                                        .small_button("×")
                                        .on_hover_text(format!("Remove from queue & refund 100% (+{:.0}g)", ci.paid_for(qb)))
                                        .clicked()
                                    {
                                        cancel_queued_city_b = Some((ci.id, qidx));
                                    }
                                });
                            }
                        }
                        ui.add_space(4.0);
                        let queue_hint = if ci.building_in_progress.is_some() {
                            "CITY UPGRADES (click to queue)"
                        } else {
                            "CITY UPGRADES"
                        };
                        let extra_slots = c.polity_effects(me).extra_slots;
                        let (used, slots) = (ci.used_slots(), ci.building_slots(extra_slots));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(queue_hint).small().strong().color(BRASS));
                            ui.label(
                                RichText::new(format!("{used}/{slots} slots"))
                                    .small()
                                    .monospace()
                                    .color(if used >= slots { WARN } else { TEXT_DIM }),
                            )
                            .on_hover_text(
                                "Village 1, Town 2, City 3, Metropolis 4, +1 for the capital, plus Administration techs. \
                                 A Bastion shares its Fortress's slot.",
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            for b in CityBuilding::ALL {
                                if b.requires_port() && !ci.is_port() {
                                    continue;
                                }
                                if ci.has_or_queued(b) {
                                    continue;
                                }
                                let res = c.can_build_city_upgrade(me, ci.id, b);
                                let ok = res.is_ok();
                                let verb = if ci.building_in_progress.is_some() { "+ " } else { "" };
                                let coastal_tag = if b.requires_port() { "⚓ " } else { "" };
                                let lbl = format!("{verb}{coastal_tag}{} ({:.0}g, {:.0}d)", b.label(), c.upgrade_price(me, b), b.build_days());
                                let btn = ui.add_enabled(
                                    ok,
                                    egui::Button::new(RichText::new(lbl).small().color(if ok { TEXT_HEAD } else { TEXT_DIM })).small(),
                                );
                                let tip = format!("{}  •  Build {:.0} d  •  Upkeep -{:.2}/d", b.summary(), b.build_days(), b.upkeep());
                                match res {
                                    Ok(_) => {
                                        if btn.on_hover_text(tip).clicked() {
                                            build_city_b = Some((ci.id, b));
                                        }
                                    }
                                    Err(why) => {
                                        btn.on_disabled_hover_text(format!("{why}\n{tip}"));
                                    }
                                }
                            }
                        });
                        if !ci.buildings.is_empty() {
                            egui::CollapsingHeader::new(RichText::new("Demolish…").small().color(TEXT_DIM))
                                .id_source(("demolish", ci.id))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for &b in &ci.buildings {
                                            if ui
                                                .small_button(RichText::new(b.label()).small().color(BAD))
                                                .on_hover_text("Tear down for good to free its slot (no refund)")
                                                .clicked()
                                            {
                                                demolish_b = Some((ci.id, b));
                                            }
                                        }
                                    });
                                });
                        }
                        let from = SiteRef::City(ci.id);
                        let active_roads: Vec<_> = c
                            .roads
                            .iter()
                            .filter(|r| !r.is_complete() && r.owner == me && (r.from == from || r.to == from))
                            .collect();
                        if !active_roads.is_empty() {
                            ui.add_space(4.0);
                            ui.label(RichText::new("CORRIDORS UNDER CONSTRUCTION").small().strong().color(BRASS));
                            for r in active_roads {
                                let other = if r.from == from { r.to } else { r.from };
                                let oname = c.site_info(other).map_or_else(|| "?".into(), |x| x.3);
                                let verb = if r.is_upgrading() { "Upgrading" } else { "Laying" };
                                let stall = if r.build_stalled { " [STALLED]" } else { "" };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{verb} {} -> {oname}: {:.0}% ({:.0} d){stall}",
                                            r.tier.label(),
                                            r.built_frac * 100.0,
                                            r.remaining_days().ceil()
                                        ))
                                        .small()
                                        .color(if r.build_stalled { BAD } else { WARN }),
                                    );
                                    if ui.small_button("Cancel").on_hover_text("Cancel & refund 50% of remaining work").clicked() {
                                        cancel_road_id = Some(r.id);
                                    }
                                });
                                ui.add(egui::ProgressBar::new(r.built_frac).desired_height(5.0).fill(if r.build_stalled { BAD } else { BRASS }));
                            }
                        }
                        if let Some(tier) = c.polity_effects(me).max_road_tier {
                            let cands = c.road_candidates_from(&self.world, me, from, tier);
                            if !cands.is_empty() {
                                ui.add_space(4.0);
                                ui.label(RichText::new(format!("LAY {}", tier.label().to_uppercase())).small().strong().color(BRASS));
                                ui.horizontal_wrapped(|ui| {
                                    for (to, name, cost, km, is_upg, est_tr) in cands.into_iter().take(4) {
                                        let afford = c.polities[me].treasury >= cost;
                                        let verb = if is_upg { "Upgrade >" } else { ">" };
                                        let est_days = if is_upg { tier.upgrade_days(km) } else { tier.build_days(km * 1.12) };
                                        let lbl = if est_tr >= 0.02 {
                                            format!("{verb} {name} (~{cost:.0}g, ~{est_days:.0}d, +{est_tr:.2}/d)")
                                        } else {
                                            format!("{verb} {name} (~{cost:.0}g, ~{est_days:.0}d)")
                                        };
                                        let btn = ui.add_enabled(
                                            afford,
                                            egui::Button::new(RichText::new(lbl).small().color(if afford { TEXT_HEAD } else { TEXT_DIM })).small(),
                                        );
                                        let spd_note = match tier {
                                            RoadTier::Road => "2x march for all realms",
                                            RoadTier::Rail => "7.5x rail speed (requires Railways tech to run)",
                                        };
                                        let tip = format!(
                                            "{} to {name} (~{km:.0} km, ~{est_days:.0} d)  •  Est. trade +{est_tr:.2}/d  •  {spd_note}  •  Upkeep -{:.2}/d",
                                            tier.label(),
                                            tier.upkeep()
                                        );
                                        if btn.on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                                            build_road_link = Some((from, to, tier));
                                        }
                                    }
                                });
                            }
                        }
                    }
                } else if ci.is_under_construction() && c.is_visible_to_player(ci.lat, ci.lon) {
                    ui.label(
                        RichText::new(format!(
                            "Under construction ({:.0}%, {:.0} d left)",
                            ci.build_progress() * 100.0,
                            ci.build_remaining.ceil()
                        ))
                        .small()
                        .color(WARN),
                    );
                }
                if !obs && ci.owner != me {
                    let st = c.dip_state(me, ci.owner);
                    let (lbl, col) = match st {
                        DipState::War => ("AT WAR", BAD),
                        DipState::Alliance => ("ALLIED (shared vision & supply)", GOOD),
                        DipState::Peace => ("AT PEACE", TEXT_DIM),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(lbl).small().strong().color(col));
                        if st == DipState::War && !c.allies_of(me).is_empty() {
                            let is_cur = c
                                .war_target_of(me)
                                .is_some_and(|wt| great_circle_km(wt.lat, wt.lon, ci.lat, ci.lon) < 50.0);
                            if is_cur {
                                if ui.small_button("Clear Allied Target").clicked() {
                                    clear_target = true;
                                }
                            } else if ui
                                .small_button("Mark Allied Target")
                                .on_hover_text("Direct allied armies to converge on this city")
                                .clicked()
                            {
                                mark_target = Some((ci.lat, ci.lon, ci.name.clone()));
                            }
                        } else if st == DipState::Peace {
                            if !c.allies_of(me).is_empty() {
                                ui.add_enabled(false, egui::Button::new(RichText::new("Mark Allied Target").small()).small())
                                    .on_disabled_hover_text(format!(
                                        "Requires War with {} to mark as an Allied Target",
                                        c.polity_name(ci.owner)
                                    ));
                            }
                            let war_ok = c.can_declare_war(me, ci.owner);
                            let wbtn = ui.add_enabled(
                                war_ok.is_ok(),
                                egui::Button::new(RichText::new("Declare War").small().color(if war_ok.is_ok() { BAD } else { TEXT_DIM })).small(),
                            );
                            if wbtn.clicked() {
                                declare_war_on = Some(ci.owner);
                            }
                            if let Err(why) = war_ok {
                                wbtn.on_disabled_hover_text(why);
                            } else {
                                wbtn.on_hover_text(format!("Declare war on {} (triggers allies' calls to arms)", c.polity_name(ci.owner)));
                            }
                            if ui.small_button("Diplomacy [D]").clicked() {
                                open_diplomacy = true;
                            }
                        }
                    });
                }
            }
            Selection::Group(units) => {
                let army_ids: Vec<u32> = units
                    .iter()
                    .filter_map(|&u| match u {
                        PursuitTarget::Army(id) => Some(id),
                        _ => None,
                    })
                    .collect();
                let fleet_ids: Vec<u32> = units
                    .iter()
                    .filter_map(|&u| match u {
                        PursuitTarget::Fleet(id) => Some(id),
                        _ => None,
                    })
                    .collect();
                let scout_ids: Vec<u32> = units
                    .iter()
                    .filter_map(|&u| match u {
                        PursuitTarget::Scout(id) => Some(id),
                        _ => None,
                    })
                    .collect();
                ui.label(
                    RichText::new(format!("{} — {}", summarize_unit_counts(&units), c.polity_name(me)))
                        .strong()
                        .color(tint(me)),
                );
                let total_men: f32 = army_ids.iter().filter_map(|&id| c.army(id)).map(|a| a.men_k).sum();
                let total_upkeep: f32 = army_ids
                    .iter()
                    .filter_map(|&id| c.army(id))
                    .map(|a| a.upkeep() + a.reinforce_k_per_day)
                    .sum::<f32>()
                    + fleet_ids.iter().filter_map(|&id| c.fleet(id)).map(|f| f.upkeep()).sum::<f32>()
                    + scout_ids.len() as f32 * SCOUT_UPKEEP;
                let mut summary = Vec::new();
                if !army_ids.is_empty() {
                    summary.push(format!("{} soldiers", fmt_men(total_men)));
                }
                if !fleet_ids.is_empty() {
                    let avg_str: f32 =
                        fleet_ids.iter().filter_map(|&id| c.fleet(id)).map(|f| f.strength).sum::<f32>() / fleet_ids.len() as f32;
                    summary.push(format!("{} fleets ({avg_str:.0}% avg)", fleet_ids.len()));
                }
                summary.push(format!("Upkeep −{total_upkeep:.2}/day"));
                ui.label(RichText::new(summary.join("  •  ")).small().color(TEXT_DIM));

                // Type filter pills when mixed unit types are selected.
                let kinds_present = usize::from(!army_ids.is_empty()) + usize::from(!fleet_ids.is_empty()) + usize::from(!scout_ids.is_empty());
                if kinds_present > 1 {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Filter:").small().color(TEXT_DIM));
                        if !army_ids.is_empty() && ui.small_button(format!("Armies ({})", army_ids.len())).clicked() {
                            next_selection = Some(Selection::from_units(army_ids.iter().copied().map(PursuitTarget::Army)));
                        }
                        if !fleet_ids.is_empty() && ui.small_button(format!("Fleets ({})", fleet_ids.len())).clicked() {
                            next_selection = Some(Selection::from_units(fleet_ids.iter().copied().map(PursuitTarget::Fleet)));
                        }
                        if !scout_ids.is_empty() && ui.small_button(format!("Scouts ({})", scout_ids.len())).clicked() {
                            next_selection = Some(Selection::from_units(scout_ids.iter().copied().map(PursuitTarget::Scout)));
                        }
                    });
                }

                // Group action bar: Combine [M], Split [S], Hold [H].
                ui.horizontal_wrapped(|ui| {
                    let land_armies: Vec<&natural_frontiers::campaign::Army> = army_ids
                        .iter()
                        .filter_map(|&id| c.army(id))
                        .filter(|a| !a.embarked)
                        .collect();
                    if land_armies.len() >= 2 {
                        let lead = land_armies
                            .iter()
                            .copied()
                            .max_by(|a, b| a.men_k.total_cmp(&b.men_k).then_with(|| b.id.cmp(&a.id)))
                            .unwrap();
                        let all_near = land_armies
                            .iter()
                            .all(|a| great_circle_km(lead.lat, lead.lon, a.lat, a.lon) <= MERGE_RADIUS_KM);
                        let target_corps = (total_men / MAX_CORPS_MEN_K).ceil().max(1.0) as usize;
                        let label = if all_near {
                            format!("Combine (> {target_corps} corps)  [M]")
                        } else {
                            "Rally & Combine  [M]".to_string()
                        };
                        let tip = if all_near {
                            format!("Pack selected armies into as few corps as possible (up to {MAX_CORPS_MEN_K:.0}k each)")
                        } else {
                            format!("Merge nearby armies now and march distant ones to auto-merge into {}", lead.name)
                        };
                        if ui.button(RichText::new(label).small()).on_hover_text(tip).clicked() {
                            action = Some(UnitAction::CombineArmies(army_ids.clone()));
                        }
                    }
                    let splittable: Vec<u32> = army_ids
                        .iter()
                        .copied()
                        .filter(|&id| c.can_split_army(id, 0.5).is_ok())
                        .collect();
                    if !splittable.is_empty() {
                        let label = if splittable.len() == 1 {
                            "Split 1 army  [S]".to_string()
                        } else {
                            format!("Split {} armies  [S]", splittable.len())
                        };
                        if ui
                            .button(RichText::new(label).small())
                            .on_hover_text("Split each eligible army in half and select the new detachments")
                            .clicked()
                        {
                            action = Some(UnitAction::SplitArmies(splittable));
                        }
                    }
                    let any_moving = units.iter().any(|&u| match u {
                        PursuitTarget::Army(id) => c
                            .army(id)
                            .is_some_and(|a| !a.waypoints.is_empty() || a.pursue.is_some() || a.merge_into.is_some()),
                        PursuitTarget::Fleet(id) => c.fleet(id).is_some_and(|f| !f.waypoints.is_empty() || f.pursue.is_some()),
                        PursuitTarget::Scout(id) => c.scout(id).is_some_and(|s| !s.waypoints.is_empty() || s.pursue.is_some()),
                    });
                    if any_moving && ui.button(RichText::new("Halt all  [H]").small()).clicked() {
                        action = Some(UnitAction::HaltUnits(units.clone()));
                    }
                    let posture_units: Vec<PursuitTarget> = units
                        .iter()
                        .copied()
                        .filter(|u| matches!(u, PursuitTarget::Army(_) | PursuitTarget::Fleet(_)))
                        .collect();
                    if !posture_units.is_empty() {
                        let all_hold = posture_units.iter().all(|&u| c.unit_posture(u) == Some(UnitPosture::Hold));
                        let all_engage = posture_units.iter().all(|&u| c.unit_posture(u) == Some(UnitPosture::Engage));
                        ui.label(RichText::new("Posture [P]:").small().color(TEXT_DIM));
                        if posture_toggle_button(
                            ui,
                            UnitPosture::Hold,
                            all_hold,
                            "Obey orders/station without auto-chasing passing rivals",
                        )
                        .clicked()
                            && !all_hold
                        {
                            action = Some(UnitAction::SetPosture(posture_units.clone(), UnitPosture::Hold));
                        }
                        if posture_toggle_button(
                            ui,
                            UnitPosture::Engage,
                            all_engage,
                            "Auto-track visible wartime hostiles within engagement range",
                        )
                        .clicked()
                            && !all_engage
                        {
                            action = Some(UnitAction::SetPosture(posture_units, UnitPosture::Engage));
                        }
                    }
                });

                ui.label(
                    RichText::new("Right-click the globe to move all (Shift-right-click overland); right-click a rival unit to pursue. Click a unit below to focus it.")
                        .small()
                        .color(TEXT_DIM),
                );

                // Compact roster of selected units (click name to focus, x to remove).
                egui::ScrollArea::vertical().id_source("group_roster").max_height(130.0).show(ui, |ui| {
                    for &u in &units {
                        let Some((label, sub, col)) = (match u {
                            PursuitTarget::Army(id) => c.army(id).map(|a| {
                                let st = if a.is_routing() {
                                    "routing"
                                } else if a.in_combat {
                                    "combat"
                                } else if a.merge_into.is_some() {
                                    "merging"
                                } else if a.pursue.is_some() {
                                    "pursuing"
                                } else if !a.waypoints.is_empty() {
                                    "marching"
                                } else {
                                    "holding"
                                };
                                (format!("{} ({})", a.name, fmt_men(a.men_k)), st, c32(a.supply.color(), 1.0))
                            }),
                            PursuitTarget::Fleet(id) => c.fleet(id).map(|f| {
                                let st = if f.in_combat {
                                    "engaged"
                                } else if !f.waypoints.is_empty() {
                                    "sailing"
                                } else {
                                    "on station"
                                };
                                (format!("{} ({:.0}%)", f.name, f.strength), st, c32(f.supply.color(), 1.0))
                            }),
                            PursuitTarget::Scout(id) => c.scout(id).map(|s| {
                                let st = if s.harried {
                                    "harried"
                                } else if !s.waypoints.is_empty() {
                                    "riding"
                                } else {
                                    "watching"
                                };
                                (s.name.clone(), st, Color32::from_rgb(160, 235, 228))
                            }),
                        }) else {
                            continue;
                        };
                        ui.horizontal(|ui| {
                            if ui.selectable_label(false, RichText::new(label).small().color(Color32::WHITE)).clicked() {
                                next_selection = Some(Selection::of_unit(u));
                            }
                            if let Some(posture) = c.unit_posture(u) {
                                posture_pip_ui(ui, posture);
                            }
                            ui.label(RichText::new(sub).small().color(col));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("x").on_hover_text("Remove from selection").clicked() {
                                    remove_from_group = Some(u);
                                }
                            });
                        });
                    }
                });
            }
            Selection::None => {
                ui.label(RichText::new("Nothing selected. Click a unit, city or port (Shift-drag to box-select).").small().color(TEXT_DIM));
            }
        }
        if let Some(sel) = next_selection {
            self.selection = sel;
            self.ribbons_dirty = true;
        }
        if let Some(u) = remove_from_group {
            self.selection.remove_unit(u);
            self.ribbons_dirty = true;
        }
        if let Some((la, lo, lbl)) = mark_target {
            match self.dispatch_command_as(
                me,
                CommandAction::SetWarTarget {
                    lat: la,
                    lon: lo,
                    label: lbl,
                },
            ) {
                Ok(ack) => self.set_toast(ack.message, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if clear_target {
            match self.dispatch_command_as(me, CommandAction::ClearWarTarget) {
                Ok(ack) => self.set_toast(ack.message, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if open_diplomacy {
            self.hud.ledger_open = true;
            self.hud.ledger_tab = LedgerTab::Diplomacy;
        }
        if let Some(target) = declare_war_on {
            let r = self
                .dispatch_command_as(me, CommandAction::DeclareWar { target })
                .map(|ack| ack.message);
            self.log_action("diplomacy", None, &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some((cid, b)) = build_city_b {
            let r = self
                .dispatch_command_as(me, CommandAction::BuildCityUpgrade { city_id: cid, building: b })
                .map(|ack| ack.message);
            self.log_action("build_city_upgrade", None, &r);
            match r {
                Ok(m) => {
                    self.sources_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some((city_id, building)) = demolish_b {
            let r = self
                .dispatch_command_as(me, CommandAction::DemolishCityUpgrade { city_id, building })
                .map(|ack| ack.message);
            self.log_action("demolish_city_upgrade", None, &r);
            match r {
                Ok(m) => self.set_toast(m, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some(cid) = cancel_city_b {
            let r = self
                .dispatch_command_as(me, CommandAction::CancelCityUpgrade { city_id: cid })
                .map(|ack| ack.message);
            self.log_action("cancel_city_upgrade", None, &r);
            match r {
                Ok(m) => self.set_toast(m, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some((cid, qidx)) = cancel_queued_city_b {
            let r = self
                .dispatch_command_as(
                    me,
                    CommandAction::CancelQueuedCityUpgrade {
                        city_id: cid,
                        queue_idx: qidx,
                    },
                )
                .map(|ack| ack.message);
            self.log_action("cancel_queued_city_upgrade", None, &r);
            match r {
                Ok(m) => self.set_toast(m, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some((aid, pause)) = muster_pause {
            let r = self
                .dispatch_command_as(
                    me,
                    CommandAction::SetArmyMusterPaused {
                        army_id: aid,
                        paused: pause,
                    },
                )
                .map(|ack| ack.message);
            self.log_action("army_muster_pause", None, &r);
            match r {
                Ok(m) => self.set_toast(m, true),
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some(aid) = muster_deploy {
            let r = self
                .dispatch_command_as(me, CommandAction::DeployMusteringArmy { army_id: aid })
                .map(|ack| ack.message);
            self.log_action("deploy_mustering_army", None, &r);
            match r {
                Ok(m) => {
                    self.sources_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some(aid) = muster_cancel {
            let r = self
                .dispatch_command_as(me, CommandAction::CancelArmyMuster { army_id: aid })
                .map(|ack| ack.message);
            self.log_action("cancel_army_muster", None, &r);
            match r {
                Ok(m) => {
                    if self.selection == Selection::Army(aid) {
                        self.selection = Selection::None;
                    }
                    self.sources_dirty = true;
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some((from, to, tier)) = build_road_link {
            let r = self
                .dispatch_command_as(me, CommandAction::BuildRoad { from, to, tier })
                .map(|ack| ack.message);
            self.log_action("build_road", None, &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if let Some(rid) = cancel_road_id {
            let r = self
                .dispatch_command_as(me, CommandAction::CancelRoadConstruction { road_id: rid })
                .map(|ack| ack.message);
            self.log_action("cancel_road_construction", None, &r);
            match r {
                Ok(m) => {
                    self.ribbons_dirty = true;
                    self.set_toast(m, true);
                }
                Err(e) => self.set_toast(e, false),
            }
        }
        if obs {
            if let Some(pid) = self.selected_owner() {
                if let Some(pol) = self.campaign.polities.get(pid) {
                    ui.add_space(4.0);
                    ui.separator();
                    let net_col = if pol.net_income >= 0.0 { GOOD } else { BAD };
                    let wars_n = (0..self.campaign.polities.len())
                        .filter(|&j| j != pid && self.campaign.polities[j].alive && self.campaign.are_at_war(pid, j))
                        .count();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{:.0}g", pol.treasury)).small().monospace().color(Color32::from_rgb(245, 214, 120)));
                        ui.label(RichText::new(format!("{:+.1}/d", pol.net_income)).small().monospace().color(net_col));
                        ui.label(
                            RichText::new(format!("•  Tech {}/{}", pol.tech.unlocked.len(), TechId::ALL.len()))
                                .small()
                                .color(Color32::from_rgb(172, 224, 255)),
                        );
                        if wars_n > 0 {
                            ui.label(RichText::new(format!("•  {wars_n} war{}", if wars_n == 1 { "" } else { "s" })).small().strong().color(BAD));
                        }
                    });
                    if pol.alive {
                        ui.horizontal(|ui| {
                            if ui.small_button("Inspect Tech [T]").clicked() {
                                obs_open_tech = Some(pid);
                            }
                            if ui
                                .small_button(format!("Take Command of {}", truncate(&pol.name, 14)))
                                .on_hover_text("Leave Observer Mode and take direct control of this realm")
                                .clicked()
                            {
                                obs_take_command = Some(pid);
                            }
                        });
                    }
                }
            }
        }
        if let Some(act) = action {
            self.apply_unit_action(act);
        }
        if let Some(pid) = obs_open_tech {
            self.hud.observer_tech_pid = Some(pid);
            self.hud.tech_open = true;
        }
        if let Some(pid) = obs_take_command {
            self.take_command_of(pid);
            return;
        }
        self.nearby_stack_chips(ui);
    }

    fn nearby_stack_chips(&mut self, ui: &mut egui::Ui) {
        let origin = match &self.selection {
            Selection::Army(id) => self.campaign.army(*id).map(|a| (a.lat, a.lon)),
            Selection::Fleet(id) => self.campaign.fleet(*id).map(|f| (f.lat, f.lon)),
            Selection::City(id) => self.campaign.cities.iter().find(|c| c.id == *id).map(|c| (c.lat, c.lon)),
            Selection::Scout(id) => self.campaign.scout(*id).map(|s| (s.lat, s.lon)),
            Selection::Group(_) | Selection::Contact(_) | Selection::None => None,
        };
        let human = self.campaign.live_player();
        let seen = |owner: usize, la: f32, lo: f32| human == Some(owner) || self.campaign.is_visible_to_player(la, lo);
        let Some((lat, lon)) = origin else { return };
        let radius_km = 145.0;
        let mut items: Vec<(Selection, String, [f32; 3], bool)> = Vec::new();
        let mut own_armies_here: Vec<PursuitTarget> = Vec::new();
        for ci in &self.campaign.cities {
            if great_circle_km(lat, lon, ci.lat, ci.lon) <= radius_km {
                let prefix = match (ci.is_capital, ci.is_port()) {
                    (true, true) => "★⚓ ",
                    (true, false) => "★ ",
                    (false, true) => "⚓ ",
                    (false, false) => "",
                };
                items.push((Selection::City(ci.id), format!("{prefix}{}", ci.name), self.campaign.polities[ci.owner].color, false));
            }
        }
        for a in &self.campaign.armies {
            if great_circle_km(lat, lon, a.lat, a.lon) <= radius_km && seen(a.owner, a.lat, a.lon) {
                if human == Some(a.owner) {
                    own_armies_here.push(PursuitTarget::Army(a.id));
                }
                items.push((
                    Selection::Army(a.id),
                    format!("{} ({})", a.name, fmt_men(a.men_k)),
                    self.campaign.polities[a.owner].color,
                    human == Some(a.owner),
                ));
            }
        }
        for f in &self.campaign.fleets {
            if great_circle_km(lat, lon, f.lat, f.lon) <= radius_km && seen(f.owner, f.lat, f.lon) {
                items.push((
                    Selection::Fleet(f.id),
                    format!("{} ({:.0})", f.name, f.strength),
                    self.campaign.polities[f.owner].color,
                    human == Some(f.owner),
                ));
            }
        }
        for sc in &self.campaign.scouts {
            if great_circle_km(lat, lon, sc.lat, sc.lon) <= radius_km && seen(sc.owner, sc.lat, sc.lon) {
                items.push((
                    Selection::Scout(sc.id),
                    sc.name.clone(),
                    self.campaign.polities[sc.owner].color,
                    human == Some(sc.owner),
                ));
            }
        }
        if items.len() <= 1 {
            return;
        }
        let shift = ui.input(|i| i.modifiers.shift);
        ui.add_space(4.0);
        ui.label(RichText::new("AT THIS SITE").small().strong().color(TEXT_DIM));
        ui.horizontal_wrapped(|ui| {
            if own_armies_here.len() >= 2
                && ui
                    .small_button(format!("Select all {} armies", own_armies_here.len()))
                    .on_hover_text("Select all of your armies at this site together")
                    .clicked()
            {
                self.selection = Selection::from_units(own_armies_here.clone());
                self.ribbons_dirty = true;
            }
            for (sel, label, col, own_unit) in items {
                let active = self.selection.contains_single(&sel);
                let text = RichText::new(label).small().color(if active { Color32::WHITE } else { c32(lighten(col, 0.38), 1.0) });
                if ui.selectable_label(active, text).clicked() {
                    if shift && own_unit {
                        if let Some(u) = sel.unit() {
                            let c = &self.campaign;
                            self.selection.toggle_player_unit(u, |x| c.target_info(x).is_some_and(|i| human == Some(i.0)));
                        }
                    } else {
                        self.selection = sel;
                    }
                    self.ribbons_dirty = true;
                }
            }
        });
    }

    fn lanes_section(&mut self, ui: &mut egui::Ui) {
        let obs = self.is_observer();
        let me = self.player();
        let c = &self.campaign;
        let mut mine: Vec<_> = if obs {
            c.lanes.iter().collect()
        } else {
            c.lanes.iter().filter(|l| l.owner == me || l.partner_owner == Some(me)).collect()
        };
        mine.sort_by(|a, b| b.cargo_value.total_cmp(&a.cargo_value));
        let hdr = if obs {
            format!("WORLD SHIPPING LANES ({})", mine.len())
        } else {
            format!("SHIPPING LANES ({})", mine.len())
        };
        ui.label(RichText::new(hdr).small().strong().color(TEXT_DIM));
        if mine.is_empty() {
            let msg = if obs {
                "No shipping lanes active yet."
            } else {
                "Own two Ports to open a lane."
            };
            ui.label(RichText::new(msg).small().color(TEXT_DIM));
        }
        let mut trunks: Vec<&TradeTrunk> = if obs {
            c.trunks.iter().collect()
        } else {
            c.trunks.iter().filter(|t| t.owner == me).collect()
        };
        if obs {
            trunks.sort_by(|a, b| b.value.total_cmp(&a.value));
        }
        if !trunks.is_empty() {
            ui.label(RichText::new(if obs { "Top world trade trunks" } else { "Trade trunks" }).small().color(TEXT_DIM));
            for t in trunks.iter().take(if obs { 8 } else { 4 }) {
                let col = if t.throughput > 0.6 { TEXT_HEAD } else if t.throughput > 0.2 { WARN } else { BAD };
                ui.horizontal(|ui| {
                    let prefix = if obs {
                        format!("[{}] ", c.polity_name(t.owner))
                    } else {
                        String::new()
                    };
                    ui.label(RichText::new(format!("{prefix}{}", trunk_chain(c, t))).small().color(col));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("+{:.2}/d", t.value)).small().strong().color(GOOD));
                    });
                });
            }
            let shown = if obs { 8 } else { 4 };
            if trunks.len() > shown {
                let rest: f32 = trunks[shown..].iter().map(|t| t.value).sum();
                ui.label(RichText::new(format!("…{} more  +{rest:.2}/d", trunks.len() - shown)).small().color(TEXT_DIM));
            }
            ui.add_space(2.0);
        }
        let name = |id: u32| c.cities.iter().find(|p| p.id == id).map_or("?", |p| p.name.as_str());
        for l in mine.into_iter().take(if obs { 40 } else { usize::MAX }) {
            let col = if l.throughput > 0.6 {
                GOOD
            } else if l.throughput > 0.2 {
                WARN
            } else {
                BAD
            };
            ui.horizontal(|ui| {
                let prefix = if obs {
                    format!("[{}] ", c.polity_name(l.owner))
                } else {
                    String::new()
                };
                ui.label(RichText::new(format!("{prefix}{} - {}", name(l.from_port_id), name(l.to_port_id))).small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(format!("{:.0}%", l.throughput * 100.0)).small().strong().color(col));
                    let cargo_col = if l.cargo_value > 0.005 { GOOD } else { TEXT_DIM };
                    ui.label(RichText::new(format!("+{:.2}/d", l.cargo_value)).small().color(cargo_col));
                });
            });
            let mut detail = format!("{:.0} km", l.sea_km);
            if l.trunk_count > 0 {
                detail.push_str(&format!("  •  {} trunk{}", l.trunk_count, if l.trunk_count == 1 { "" } else { "s" }));
            } else {
                detail.push_str("  •  feeder");
            }
            if let Some((la, lo)) = l.min_security_pos {
                detail.push_str(&format!("  •  choke {}", fmt_latlon(la, lo, 1)));
            }
            ui.label(RichText::new(detail).small().color(TEXT_DIM));
        }

        // Overland trade trunks & road/rail corridors.
        let mut my_roads: Vec<_> = if obs {
            c.roads.iter().collect()
        } else {
            c.roads
                .iter()
                .filter(|r| {
                    r.owner == me
                        || c.site_info(r.from).is_some_and(|x| x.0 == me)
                        || c.site_info(r.to).is_some_and(|x| x.0 == me)
                })
                .collect()
        };
        my_roads.sort_by(|a, b| b.cargo_value.total_cmp(&a.cargo_value));
        let mut my_overland: Vec<&OverlandTrunk> = if obs {
            c.overland_trunks.iter().collect()
        } else {
            c.overland_trunks
                .iter()
                .filter(|t| t.from_owner == me || t.to_owner == me)
                .collect()
        };
        if obs {
            my_overland.sort_by(|a, b| b.value.total_cmp(&a.value));
        }
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        let overland_hdr = if obs {
            let world_inc: f32 = c.polities.iter().filter(|p| p.alive).map(|p| p.overland_trade_income).sum();
            format!("WORLD OVERLAND ROADS & RAIL ({})  •  +{world_inc:.2}/d", my_roads.len())
        } else {
            format!(
                "OVERLAND ROADS & RAIL ({})  •  +{:.2}/d",
                my_roads.len(),
                c.polities.get(me).map_or(0.0, |p| p.overland_trade_income)
            )
        };
        ui.label(
            RichText::new(overland_hdr)
                .small()
                .strong()
                .color(TEXT_DIM),
        );
        if my_roads.is_empty() {
            let msg = if obs {
                "No roads or railways built yet."
            } else {
                "Build Stone Highways or Railways [7] between cities/ports (domestic, allied, or peaceful) to earn overland trade."
            };
            ui.label(RichText::new(msg).small().color(TEXT_DIM));
        }
        if !my_overland.is_empty() {
            ui.label(RichText::new(if obs { "Top overland trunks" } else { "Overland trunks" }).small().color(TEXT_DIM));
            let cap = if obs { 8 } else { 5 };
            for t in my_overland.iter().take(cap) {
                let col = if t.throughput > 0.6 { TEXT_HEAD } else if t.throughput > 0.2 { WARN } else { BAD };
                let share = if obs || (t.from_owner == me && t.to_owner == me) { t.value } else { 0.5 * t.value };
                let tag = if t.all_rail { "[Rail]" } else { "[Road]" };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{tag} {}", overland_trunk_chain(c, t))).small().color(col));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("+{share:.2}/d")).small().strong().color(GOOD));
                    });
                });
            }
            if my_overland.len() > cap {
                let rest: f32 = my_overland[cap..]
                    .iter()
                    .map(|t| if obs || (t.from_owner == me && t.to_owner == me) { t.value } else { 0.5 * t.value })
                    .sum();
                ui.label(RichText::new(format!("…{} more  +{rest:.2}/d", my_overland.len() - cap)).small().color(TEXT_DIM));
            }
            ui.add_space(2.0);
        }
        let sname = |s: SiteRef| c.site_info(s).map_or_else(|| "?".to_string(), |x| x.3);
        for r in my_roads.into_iter().take(if obs { 40 } else { usize::MAX }) {
            let col = if r.throughput > 0.6 {
                GOOD
            } else if r.throughput > 0.2 {
                WARN
            } else {
                BAD
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} - {}", sname(r.from), sname(r.to))).small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(format!("{:.0}%", r.throughput * 100.0)).small().strong().color(col));
                    let cargo_col = if r.cargo_value > 0.005 { GOOD } else { TEXT_DIM };
                    ui.label(RichText::new(format!("+{:.2}/d", r.cargo_value)).small().color(cargo_col));
                });
            });
            let mut detail = format!("{}  •  {:.0} km", r.tier.label(), r.length_km);
            if !r.is_complete() {
                let stall = if r.build_stalled { " [STALLED]" } else { "" };
                detail.push_str(&format!(
                    "  •  building {:.0}% ({:.0} d){stall}",
                    r.built_frac * 100.0,
                    r.remaining_days().ceil()
                ));
            } else if r.trunk_count > 0 {
                detail.push_str(&format!("  •  {} trunk{}", r.trunk_count, if r.trunk_count == 1 { "" } else { "s" }));
            } else {
                detail.push_str("  •  local link");
            }
            ui.label(RichText::new(detail).small().color(TEXT_DIM));
        }
    }

    // ---- Globe + markers ----------------------------------------------------

    fn central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::from_rgb(6, 9, 15)))
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let (modifiers, press_origin, latest_pos) = ui.input(|i| (i.modifiers, i.pointer.press_origin(), i.pointer.latest_pos()));
                let pointer_pos = response.interact_pointer_pos().or(latest_pos);
                // Shift (or Cmd/Ctrl) + Primary drag draws a marquee selection box instead of orbiting.
                if response.drag_started_by(egui::PointerButton::Primary)
                    && self.tool == Tool::Command
                    && (modifiers.shift || modifiers.command || modifiers.ctrl)
                {
                    if let Some(p) = pointer_pos {
                        let start = press_origin.unwrap_or(p);
                        self.box_select = Some((start, p));
                    }
                }
                if let Some((start, _)) = self.box_select {
                    if response.dragged_by(egui::PointerButton::Primary) {
                        if let Some(p) = pointer_pos {
                            self.box_select = Some((start, p));
                        }
                    } else {
                        let end = pointer_pos.unwrap_or(start);
                        let box_rect = Rect::from_two_pos(start, end);
                        self.box_select = None;
                        if box_rect.width().max(box_rect.height()) >= 8.0 {
                            let badges = self.layout_units(rect);
                            self.finish_box_select(box_rect, &badges);
                        }
                    }
                } else if response.dragged_by(egui::PointerButton::Primary) || response.dragged_by(egui::PointerButton::Middle) {
                    self.hud.camera_target = None;
                    self.hud.camera_dist_target = None;
                    let d = response.drag_delta();
                    self.camera.orbit_drag(d.x, d.y, rect.height());
                }
                if response.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        self.hud.camera_dist_target = None;
                        self.camera.zoom(scroll);
                    }
                }
                let aspect = rect.width() / rect.height().max(1.0);
                self.hover = response.hover_pos().and_then(|pos| {
                    let ndc_x = (pos.x - rect.left()) / rect.width() * 2.0 - 1.0;
                    let ndc_y = 1.0 - (pos.y - rect.top()) / rect.height() * 2.0;
                    self.camera.pick_sphere(ndc_x, ndc_y, aspect)
                });
                if response.clicked_by(egui::PointerButton::Primary) {
                    if self.is_mp() && (self.mp.ping_mode || modifiers.alt) {
                        if let Some((la, lo)) = self.hover {
                            let lbl = if self.mp.ping_label.trim().is_empty() {
                                "Ping".to_string()
                            } else {
                                self.mp.ping_label.trim().to_string()
                            };
                            let ch = self.mp.chat_channel.clone();
                            let day = self.campaign.sim_days as f32;
                            match &mut self.net {
                                NetSession::Host(h) => {
                                    h.local_send_ping(ch, la, lo, lbl, day);
                                }
                                NetSession::Client(cl) => {
                                    let _ = cl.send_map_ping(ch, la, lo, lbl);
                                }
                                NetSession::Offline => {}
                            }
                            self.mp.ping_mode = false;
                            self.mp.ping_label.clear();
                        }
                    } else if let Some(pos) = response.interact_pointer_pos() {
                        self.primary_click(pos, rect, modifiers.shift);
                    }
                }
                if response.clicked_by(egui::PointerButton::Secondary) {
                    self.secondary_click(response.interact_pointer_pos(), rect, modifiers.shift);
                }

                let gpu = Arc::clone(&self.gpu);
                let camera = self.camera;
                let p = self.era.params();
                let show_heatmap = self.tool == Tool::FoundCity || self.campaign.awaiting_capital;
                let heatmap_player = if self.campaign.awaiting_capital || self.is_observer() {
                    -1
                } else {
                    self.player() as i32
                };
                if response.hovered() && (self.tool != Tool::Command || self.campaign.awaiting_capital) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                let opts = GlobePaintOptions {
                    show_coasts: self.overlays.coasts,
                    show_rivers: self.overlays.rivers,
                    show_borders: self.overlays.borders,
                    land_alpha: 0.72,
                    sea_overlay_alpha: if self.overlays.sea { 0.65 } else { 0.0 },
                    time: self.start.elapsed().as_secs_f32(),
                    polity_colors: self.campaign.polity_colors(),
                    suez_open: p.suez_open,
                    panama_open: p.panama_open,
                    fog_enabled: self.campaign.fog_active(),
                    arability_heatmap_alpha: if show_heatmap { 1.0 } else { 0.0 },
                    heatmap_player_id: heatmap_player,
                };
                ui.painter().add(egui::PaintCallback {
                    rect,
                    callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_info, painter| {
                        if let Ok(g) = gpu.lock() {
                            g.globe.paint(painter.gl(), &g.sim, &camera, aspect, &opts);
                        }
                    })),
                });

                let painter = ui.painter_at(rect);
                let badges = self.layout_units(rect);
                self.paint_markers(&painter, rect, &badges);
                self.paint_overlays(&painter, rect, response.hover_pos(), &badges);
                self.paint_mp_pings(&painter, rect);
                // Crisp colored viewport border when in a non-Command tool mode so the active mode is unmistakable.
                if !self.is_observer() && !self.campaign.awaiting_capital && self.tool != Tool::Command {
                    let accent = self.tool.accent();
                    let pulse = 0.72 + 0.28 * (self.start.elapsed().as_secs_f32() * 3.0).sin();
                    let col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), (175.0 * pulse) as u8);
                    painter.rect_stroke(rect.shrink(1.5), 0.0, Stroke::new(3.0, col));
                }
            });
    }

    fn paint_markers(&self, painter: &egui::Painter, rect: Rect, badges: &[UnitBadge]) {
        let c = &self.campaign;
        let zoomed = self.camera.distance < 1.9;
        let t_anim = self.start.elapsed().as_secs_f32();
        let map_s = self.settings.map_font_scale;
        let badge_s = (1.0 + (map_s - 1.0) * 0.55).clamp(0.85, 1.35);
        let label_font = FontId::proportional(11.0 * map_s);
        let human = self.campaign.live_player();
        let fog = c.fog_active();
        // Rival sites outside live vision: dimmed rumor, no siege intel.
        let fogged = |owner: usize, lat: f32, lon: f32| fog && human != Some(owner) && !c.is_visible_to_player(lat, lon);

        let proj = self.camera.projector(rect);
        if self.overlays.ref_cities {
            // Real-world places (`data/places.bin`); smaller towns appear as
            // the camera closes in.
            let alt = self.camera.distance - 1.0;
            let min_rank = if alt > 0.9 { 8 } else if alt > 0.5 { 6 } else if alt > 0.25 { 4 } else { 0 };
            for city in self.world.places.iter().filter(|p| p.pop_rank >= min_rank) {
                if let Some(sp) = self.screen_with(&proj, city.lat_rad, city.lon_rad) {
                    painter.circle_filled(sp, 1.8, Color32::from_rgba_unmultiplied(235, 230, 210, 170));
                    painter.text(
                        sp + egui::vec2(4.0, -3.0),
                        Align2::LEFT_BOTTOM,
                        &city.name,
                        FontId::proportional(10.0 * map_s),
                        Color32::from_rgba_unmultiplied(230, 226, 214, 150),
                    );
                }
            }
        }

        // Pass 1: Battle pulses (under sites and units).
        for b in &c.pulses {
            if !c.is_visible_to_player(b.lat, b.lon) {
                continue;
            }
            if let Some(sp) = self.screen_with(&proj, b.lat, b.lon) {
                let t = b.progress();
                let col = if b.is_naval { [0.45, 0.85, 1.0] } else { [1.0, 0.62, 0.25] };
                painter.circle_stroke(sp, 6.0 + 26.0 * t, Stroke::new(2.5 * (1.0 - t) + 0.5, c32(col, 0.9 * (1.0 - t))));
                painter.circle_filled(sp, 4.0 * (1.0 - t), c32(col, 0.8 * (1.0 - t)));
            }
        }

        // Pass 2: Port and City markers (without text labels yet — labels go in Pass 5 with collision avoidance).
        let draw_progress_arc = |center: Pos2, radius: f32, frac: f32, col: Color32, width: f32| {
            let f = frac.clamp(0.02, 1.0);
            let segs = ((f * 24.0).ceil() as usize).max(2);
            let pts: Vec<Pos2> = (0..=segs)
                .map(|k| {
                    let ang = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * f * (k as f32 / segs as f32);
                    center + egui::vec2(ang.cos() * radius, ang.sin() * radius)
                })
                .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(width, col)));
        };
        let mut active_sites: Vec<(Pos2, SiteAttackStatus)> = Vec::new();
        for ci in &c.cities {
            let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
            let hidden = fogged(ci.owner, ci.lat, ci.lon);
            let building_site = ci.is_under_construction();
            let (alpha, rim) = if hidden {
                (0.6, Color32::from_white_alpha(130))
            } else if building_site {
                (0.45, BRASS)
            } else {
                (1.0, Color32::WHITE)
            };
            let col = c32(lighten(c.polities[ci.owner].color, if hidden { 0.3 } else { 0.1 }), alpha);
            if !hidden && !building_site {
                let fl = ci.fort_level();
                if fl >= 1 {
                    let r = if ci.is_capital { 10.5 } else { 6.2 + 1.6 * ci.size };
                    painter.circle_stroke(sp, r, Stroke::new(1.4, BRASS));
                    if fl >= 2 {
                        painter.circle_stroke(sp, r + 2.8, Stroke::new(1.3, Color32::from_rgb(245, 215, 130)));
                    }
                }
            }
            // Coastal port city accent: crisp harbour diamond halo behind the city badge.
            if ci.is_port() {
                let hr = if ci.is_capital { 10.2 } else { 5.4 + 1.4 * ci.size };
                let hpts = vec![
                    sp + egui::vec2(0.0, -hr),
                    sp + egui::vec2(hr, 0.0),
                    sp + egui::vec2(0.0, hr),
                    sp + egui::vec2(-hr, 0.0),
                ];
                let hcol = Color32::from_rgba_unmultiplied(120, 210, 250, if hidden { 110 } else { 215 });
                painter.add(egui::Shape::closed_line(hpts, Stroke::new(1.3, hcol)));
            }
            if ci.is_capital {
                let pts = star(sp, 8.0, 3.6);
                painter.add(egui::Shape::convex_polygon(star(sp, 3.6, 3.6), col, Stroke::NONE));
                for k in 0..5 {
                    let tri = vec![pts[2 * k], pts[(2 * k + 1) % 10], sp, pts[(2 * k + 9) % 10]];
                    painter.add(egui::Shape::convex_polygon(tri, col, Stroke::NONE));
                }
                painter.add(egui::Shape::closed_line(pts, Stroke::new(1.2, rim)));
            } else {
                painter.circle(sp, 3.2 + 1.6 * ci.size, col, Stroke::new(1.2, rim));
            }
            if !hidden {
                if building_site {
                    let r_arc = 6.2 + 1.6 * ci.size;
                    painter.circle_stroke(sp, r_arc, Stroke::new(1.0, Color32::from_rgba_unmultiplied(230, 196, 118, 70)));
                    draw_progress_arc(sp, r_arc, ci.build_progress(), BRASS, 2.0);
                } else if let Some(proj) = &ci.building_in_progress {
                    if human == Some(ci.owner) || c.is_observer() {
                        let r_arc = if ci.is_capital { 12.0 } else { 7.8 + 1.6 * ci.size };
                        draw_progress_arc(sp, r_arc, proj.progress(), BRASS, 1.8);
                    }
                }
                if let Some(h) = &ci.harbour {
                    if h.blockade > 0.3 {
                        let pulse = 0.5 + 0.5 * (t_anim * 5.0).sin();
                        let a = (120.0 + 120.0 * h.blockade) as u8;
                        painter.circle_stroke(sp, 10.5 + 2.0 * pulse, Stroke::new(1.8, Color32::from_rgba_unmultiplied(255, 70, 50, a)));
                    }
                }
            }
            if self.tool == Tool::BuildRoad && self.hud.road_from == Some(SiteRef::City(ci.id)) {
                painter.circle_stroke(sp, 13.0, Stroke::new(2.2, BRASS));
            }
            let atk = self.site_attack_status(ci.owner, ci.lat, ci.lon, ci.siege, ci.siege_by);
            if !hidden && !matches!(atk, SiteAttackStatus::Calm) {
                active_sites.push((sp, atk));
            }
            if self.selection == Selection::City(ci.id) {
                painter.circle_stroke(sp, 11.5, Stroke::new(2.0, Color32::WHITE));
            }
        }

        // Active road/railway construction heads (creeping railhead markers on the map).
        if self.overlays.roads {
            let pulse = 0.5 + 0.5 * (t_anim * 4.5).sin();
            for r in c.roads.iter().filter(|r| !r.is_complete()) {
                let Some((hla, hlo)) = r.head_pos() else { continue };
                if fogged(r.owner, hla, hlo) {
                    continue;
                }
                let Some(sp) = self.screen_with(&proj, hla, hlo) else { continue };
                let head_col = if r.build_stalled { BAD } else { BRASS };
                painter.circle_filled(sp, 3.2, head_col);
                painter.circle_stroke(
                    sp,
                    5.0 + 2.0 * pulse,
                    Stroke::new(
                        1.4,
                        Color32::from_rgba_unmultiplied(head_col.r(), head_col.g(), head_col.b(), (130.0 + 90.0 * (1.0 - pulse)) as u8),
                    ),
                );
            }
        }

        // Pass 2b: Last-seen ghost contacts (fading translucent outlines).
        for g in c.ghost_contacts() {
            let Some(sp) = self.screen_with(&proj, g.lat, g.lon) else { continue };
            let a = 0.15 + 0.50 * g.freshness(c.sim_days);
            let col = c32(lighten(c.polities[g.owner].color, 0.45), a);
            let fill = c32(c.polities[g.owner].color, a * 0.22);
            let stroke = Stroke::new(1.4, col);
            let outline = match g.kind {
                ContactKind::Army => vec![
                    sp + egui::vec2(-12.0, -9.0) * badge_s,
                    sp + egui::vec2(12.0, -9.0) * badge_s,
                    sp + egui::vec2(12.0, 2.0) * badge_s,
                    sp + egui::vec2(0.0, 10.0) * badge_s,
                    sp + egui::vec2(-12.0, 2.0) * badge_s,
                ],
                ContactKind::Fleet => vec![
                    sp + egui::vec2(-13.0, -5.0) * badge_s,
                    sp + egui::vec2(13.0, -5.0) * badge_s,
                    sp + egui::vec2(8.0, 6.0) * badge_s,
                    sp + egui::vec2(-8.0, 6.0) * badge_s,
                ],
                ContactKind::Scout => vec![
                    sp + egui::vec2(0.0, -9.0) * badge_s,
                    sp + egui::vec2(8.0, 0.0) * badge_s,
                    sp + egui::vec2(0.0, 9.0) * badge_s,
                    sp + egui::vec2(-8.0, 0.0) * badge_s,
                ],
            };
            painter.add(egui::Shape::convex_polygon(outline, fill, stroke));
            let tag = match g.kind {
                ContactKind::Army => format!("~{}", fmt_men(g.size_val)),
                ContactKind::Fleet => format!("~{:.0}", g.size_val),
                ContactKind::Scout => "?".to_string(),
            };
            painter.text(
                sp + egui::vec2(0.0, -1.5 * badge_s),
                Align2::CENTER_CENTER,
                tag,
                FontId::proportional(9.5 * badge_s),
                col,
            );
            painter.text(
                sp + egui::vec2(0.0, 12.5 * badge_s),
                Align2::CENTER_TOP,
                format!("{:.0}d", g.age_days(c.sim_days).floor()),
                FontId::proportional(9.0 * badge_s),
                col,
            );
            if self.selection == Selection::Contact(g.entity_id) {
                painter.circle_stroke(sp, 16.0, Stroke::new(1.6, Color32::from_white_alpha(170)));
            }
        }

        // Pass 2c: Terrain-clipped live sight contour of the selected unit(s) (fog only).
        if fog {
            let sel_units = self.selection.units();
            let alpha = if sel_units.len() > 1 { 0.34 } else { 0.55 };
            for unit in sel_units.into_iter().take(4) {
                if let Some((owner, lat, lon, _, embarked)) = c.target_info(unit).filter(|i| human == Some(i.0)) {
                    let base_r = Campaign::sight_km(unit) * c.polity_effects(owner).vision_mult;
                    let hg = !embarked && !matches!(unit, PursuitTarget::Fleet(_));
                    let n = 96;
                    let mut radii: Vec<f32> = (0..n)
                        .map(|k| {
                            let b = k as f32 / n as f32 * std::f32::consts::TAU;
                            c.horizon_distance_km(lat, lon, b, base_r, hg)
                        })
                        .collect();
                    // Two circular 3-point smoothing passes keep ridge shadows legible without radial zig-zags.
                    for _ in 0..2 {
                        let prev = radii.clone();
                        for k in 0..n {
                            let a = prev[(k + n - 1) % n];
                            let m = prev[k];
                            let d = prev[(k + 1) % n];
                            radii[k] = 0.25 * a + 0.5 * m + 0.25 * d;
                        }
                    }
                    let pts: Vec<Option<Pos2>> = (0..=n)
                        .map(|k| {
                            let idx = k % n;
                            let b = idx as f32 / n as f32 * std::f32::consts::TAU;
                            let (la, lo) = destination(lat, lon, b, radii[idx]);
                            self.screen(la, lo, rect)
                        })
                        .collect();
                    let col = c32(lighten(c.polities[owner].color, 0.6), alpha);
                    for k in (0..n).step_by(2) {
                        if let (Some(a), Some(b)) = (pts[k], pts[k + 1]) {
                            painter.line_segment([a, b], Stroke::new(1.2, col));
                        }
                    }
                }
            }
        }

        // Pass 3: Fanned unit badges (leader lines first, then non-selected units, then selected unit on top).
        let mut occupied: Vec<Rect> = Vec::new();
        for b in badges {
            if b.fanned {
                painter.line_segment(
                    [b.anchor, b.pos],
                    Stroke::new(1.1, Color32::from_rgba_unmultiplied(230, 236, 248, 125)),
                );
                painter.circle_filled(b.anchor, 2.2, Color32::from_rgba_unmultiplied(245, 248, 255, 190));
            }
            occupied.push(Rect::from_center_size(b.pos, egui::vec2(34.0, 26.0)));
        }

        let box_rect = self.box_select.map(|(a, b)| Rect::from_two_pos(a, b));
        for selected_pass in [false, true] {
            for b in badges {
                let is_sel = self.selection.is_unit_selected(b.unit);
                let in_box = box_rect.is_some_and(|r| human == Some(b.owner) && (r.contains(b.pos) || r.contains(b.anchor)));
                if (is_sel || in_box) != selected_pass {
                    continue;
                }
                let sp = b.pos;
                if b.kind == UnitKind::Scout {
                    let Some(sc) = c.scout(b.id) else { continue };
                    let col = c32(c.polities[sc.owner].color, 1.0);
                    let trim = Color32::from_rgb(175, 248, 240);
                    // Sleek recon pennant: a tall diamond with a forward chevron.
                    let diamond = vec![
                        sp + egui::vec2(0.0, -11.0) * badge_s,
                        sp + egui::vec2(9.0, 0.0) * badge_s,
                        sp + egui::vec2(0.0, 11.0) * badge_s,
                        sp + egui::vec2(-9.0, 0.0) * badge_s,
                    ];
                    painter.add(egui::Shape::convex_polygon(diamond, col, Stroke::new(1.8, trim)));
                    painter.text(
                        sp + egui::vec2(0.0, -0.5 * badge_s),
                        Align2::CENTER_CENTER,
                        "S",
                        FontId::proportional(10.5 * badge_s),
                        Color32::WHITE,
                    );
                    painter.add(egui::Shape::line(
                        vec![
                            sp + egui::vec2(10.5, -5.0) * badge_s,
                            sp + egui::vec2(14.5, 0.0) * badge_s,
                            sp + egui::vec2(10.5, 5.0) * badge_s,
                        ],
                        Stroke::new(1.4, trim),
                    ));
                    if sc.embarked {
                        painter.line_segment([sp + egui::vec2(-8.0, 13.5), sp + egui::vec2(8.0, 13.5)], Stroke::new(2.0, Color32::from_rgb(90, 150, 220)));
                    }
                    if sc.health < 99.5 {
                        let w = 18.0;
                        let bar = Rect::from_min_size(sp + egui::vec2(-w * 0.5, 15.5), egui::vec2(w, 2.5));
                        painter.rect_filled(bar, 1.0, Color32::from_black_alpha(160));
                        let frac = (sc.health / 100.0).clamp(0.0, 1.0);
                        painter.rect_filled(Rect::from_min_size(bar.min, egui::vec2(w * frac, 2.5)), 1.0, health_color(frac));
                    }
                    if sc.harried {
                        painter.circle_stroke(sp, 14.0 + 2.0 * (t_anim * 9.0).sin(), Stroke::new(1.6, Color32::from_rgb(255, 90, 70)));
                    }
                    if is_sel {
                        painter.circle_stroke(sp, 16.0, Stroke::new(2.2, Color32::WHITE));
                    } else if in_box {
                        painter.circle_stroke(sp, 16.0, Stroke::new(1.8, Color32::from_rgb(130, 225, 255)));
                    }
                } else if b.kind == UnitKind::Army {
                    let Some(a) = c.army(b.id) else { continue };
                    let col = c32(c.polities[a.owner].color, 1.0);
                    let w = 12.0 * badge_s;
                    let shield = vec![
                        sp + egui::vec2(-w, -9.0 * badge_s),
                        sp + egui::vec2(w, -9.0 * badge_s),
                        sp + egui::vec2(w, 2.0 * badge_s),
                        sp + egui::vec2(0.0, 10.0 * badge_s),
                        sp + egui::vec2(-w, 2.0 * badge_s),
                    ];
                    let stroke_col = if let Some(m) = a.muster {
                        if m.stalled {
                            BAD
                        } else if m.paused {
                            TEXT_DIM
                        } else {
                            WARN
                        }
                    } else {
                        c32(a.supply.color(), 1.0)
                    };
                    painter.add(egui::Shape::convex_polygon(shield, col, Stroke::new(1.8, stroke_col)));
                    let shield_txt = if let Some(m) = a.muster {
                        if m.paused {
                            format!("⏸{}", fmt_men(a.men_k))
                        } else {
                            format!("{}/{}", fmt_men(a.men_k), fmt_men(m.target_men_k))
                        }
                    } else {
                        fmt_men(a.men_k)
                    };
                    painter.text(
                        sp + egui::vec2(0.0, -2.0 * badge_s),
                        Align2::CENTER_CENTER,
                        shield_txt,
                        FontId::proportional((if a.is_mustering() { 8.6 } else { 10.0 }) * badge_s),
                        Color32::WHITE,
                    );
                    if let Some(m) = a.muster {
                        let arc_col = if m.stalled { BAD } else if m.paused { TEXT_DIM } else { WARN };
                        painter.circle_stroke(sp, 14.5 * badge_s, Stroke::new(1.0, Color32::from_rgba_unmultiplied(230, 196, 118, 65)));
                        draw_progress_arc(sp, 14.5 * badge_s, a.muster_progress(), arc_col, 2.2);
                    }
                    if a.embarked {
                        let hull = vec![
                            sp + egui::vec2(-14.0, 11.0),
                            sp + egui::vec2(14.0, 11.0),
                            sp + egui::vec2(9.0, 17.0),
                            sp + egui::vec2(-9.0, 17.0),
                        ];
                        painter.add(egui::Shape::convex_polygon(
                            hull,
                            Color32::from_rgb(70, 120, 190),
                            Stroke::new(1.0, Color32::WHITE),
                        ));
                    }
                    if !a.embarked && a.entrenchment >= 0.15 {
                        let alpha = (110.0 + 145.0 * a.entrenchment.clamp(0.0, 1.0)) as u8;
                        let trench_col = Color32::from_rgba_unmultiplied(228, 198, 128, alpha);
                        let lip = vec![
                            sp + egui::vec2(-14.5, 4.5),
                            sp + egui::vec2(-10.0, 11.5),
                            sp + egui::vec2(0.0, 14.0),
                            sp + egui::vec2(10.0, 11.5),
                            sp + egui::vec2(14.5, 4.5),
                        ];
                        painter.add(egui::Shape::line(lip, Stroke::new(1.8, trench_col)));
                        if a.entrenchment >= 0.70 {
                            let outer = vec![
                                sp + egui::vec2(-12.0, 13.0),
                                sp + egui::vec2(0.0, 17.0),
                                sp + egui::vec2(12.0, 13.0),
                            ];
                            painter.add(egui::Shape::line(outer, Stroke::new(1.3, trench_col)));
                        }
                    }
                    if a.is_routing() {
                        painter.text(
                            sp + egui::vec2(0.0, -24.0),
                            Align2::CENTER_CENTER,
                            "ROUT",
                            FontId::proportional(11.0),
                            Color32::from_rgb(255, 120, 100),
                        );
                    }
                    if a.in_combat {
                        painter.circle_stroke(
                            sp,
                            15.0 + 2.0 * (t_anim * 8.0).sin(),
                            Stroke::new(1.6, Color32::from_rgb(255, 150, 60)),
                        );
                    }
                    if a.landing_penalty_days > 0.0 {
                        painter.circle_stroke(
                            sp,
                            14.0,
                            Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 210, 120, 200)),
                        );
                    }
                    if is_sel {
                        painter.circle_stroke(sp, 17.0, Stroke::new(2.2, Color32::WHITE));
                    } else if in_box {
                        painter.circle_stroke(sp, 17.0, Stroke::new(1.8, Color32::from_rgb(130, 225, 255)));
                    }
                    if human == Some(a.owner) {
                        paint_posture_icon(painter, sp + egui::vec2(11.5, -9.0), 6.2, a.posture, true);
                    }
                } else {
                    let Some(f) = c.fleet(b.id) else { continue };
                    let col = c32(c.polities[f.owner].color, 1.0);
                    let hull = vec![
                        sp + egui::vec2(-13.0, -5.0) * badge_s,
                        sp + egui::vec2(13.0, -5.0) * badge_s,
                        sp + egui::vec2(8.0, 6.0) * badge_s,
                        sp + egui::vec2(-8.0, 6.0) * badge_s,
                    ];
                    painter.add(egui::Shape::convex_polygon(hull, col, Stroke::new(1.6, c32(f.supply.color(), 1.0))));
                    painter.line_segment(
                        [sp + egui::vec2(0.0, -5.0 * badge_s), sp + egui::vec2(0.0, -12.0 * badge_s)],
                        Stroke::new(1.4, Color32::WHITE),
                    );
                    painter.text(
                        sp + egui::vec2(0.0, 0.5 * badge_s),
                        Align2::CENTER_CENTER,
                        format!("{:.0}", f.strength),
                        FontId::proportional(9.5 * badge_s),
                        Color32::WHITE,
                    );
                    if f.in_combat {
                        painter.circle_stroke(
                            sp,
                            16.0 + 2.0 * (t_anim * 8.0).sin(),
                            Stroke::new(1.5, Color32::from_rgb(120, 220, 255)),
                        );
                    }
                    if is_sel {
                        painter.circle_stroke(sp, 18.0, Stroke::new(2.2, Color32::WHITE));
                    } else if in_box {
                        painter.circle_stroke(sp, 18.0, Stroke::new(1.8, Color32::from_rgb(130, 225, 255)));
                    }
                    if human == Some(f.owner) {
                        paint_posture_icon(painter, sp + egui::vec2(12.5, -8.5), 6.2, f.posture, true);
                    }
                }
            }
        }

        // Pass 3b: Pursuit reticles and rally-merge markers for selected unit(s).
        let mut drawn_quarries: Vec<PursuitTarget> = Vec::new();
        for unit in self.selection.units() {
            if let Some(quarry) = c.pursuit_of(unit) {
                if !drawn_quarries.contains(&quarry) && c.target_visible(quarry) {
                    drawn_quarries.push(quarry);
                    let at = badges.iter().find(|b| b.unit == quarry).map(|b| b.pos).or_else(|| {
                        c.target_info(quarry).and_then(|(_, la, lo, _, _)| self.screen(la, lo, rect))
                    });
                    if let Some(sp) = at {
                        let pulse = 0.5 + 0.5 * (t_anim * 5.0).sin();
                        let r = 19.0 + 3.0 * pulse;
                        let col = Color32::from_rgba_unmultiplied(255, 120, 70, (170.0 + 70.0 * pulse) as u8);
                        painter.circle_stroke(sp, r, Stroke::new(1.8, col));
                        for k in 0..4 {
                            let a = k as f32 * std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_4;
                            let d = egui::vec2(a.cos(), a.sin());
                            painter.line_segment([sp + d * (r - 5.0), sp + d * (r + 5.0)], Stroke::new(2.0, col));
                        }
                    }
                }
            }
            if let PursuitTarget::Army(id) = unit {
                if let Some(tid) = c.army(id).and_then(|a| a.merge_into) {
                    let from = badges.iter().find(|b| b.unit == unit).map(|b| b.pos);
                    let to = badges.iter().find(|b| b.unit == PursuitTarget::Army(tid)).map(|b| b.pos);
                    if let (Some(a), Some(b)) = (from, to) {
                        let col = Color32::from_rgba_unmultiplied(120, 230, 225, 175);
                        painter.line_segment([a, b], Stroke::new(1.5, col));
                        painter.circle_stroke(b, 20.0, Stroke::new(1.5, col));
                    }
                }
            }
        }

        // Pass 3c: Allied War Target beacon on the globe.
        if let Some(wt) = human.and_then(|m| c.war_target_of(m)) {
            if let Some(sp) = self.screen(wt.lat, wt.lon, rect) {
                let pulse = 0.5 + 0.5 * (t_anim * 4.5).sin();
                let r = 18.0 + 4.0 * pulse;
                let col = Color32::from_rgba_unmultiplied(245, 200, 90, (185.0 + 60.0 * pulse) as u8);
                painter.circle_stroke(sp, r, Stroke::new(2.0, col));
                painter.circle_stroke(sp, r + 4.5, Stroke::new(1.2, Color32::from_rgba_unmultiplied(245, 95, 85, 180)));
                painter.text(
                    sp + egui::vec2(0.0, -r - 6.0),
                    Align2::CENTER_BOTTOM,
                    format!("TARGET: {}", wt.label),
                    FontId::proportional(10.0 * map_s),
                    col,
                );
            }
        }

        // Pass 4: High-visibility siege / contested overlays on top of units so nothing hides attack status.
        for (sp, atk) in active_sites {
            match atk {
                SiteAttackStatus::UnderSiege {
                    attacker,
                    progress,
                    rate,
                    ..
                } => {
                    let frac = (progress / CAPTURE_DAYS).clamp(0.0, 1.0);
                    let att_col = c32(lighten(c.polities[attacker].color, 0.35), 1.0);
                    let pulse = 0.5 + 0.5 * (t_anim * 6.0).sin();
                    painter.circle_stroke(sp, 13.5, Stroke::new(4.0, Color32::from_rgba_unmultiplied(10, 12, 18, 210)));
                    siege_ring_colored(painter, sp, 13.5, frac.max(0.06), att_col);
                    painter.circle_stroke(
                        sp,
                        16.5 + 2.0 * pulse,
                        Stroke::new(1.3, Color32::from_rgba_unmultiplied(255, 130, 70, 180)),
                    );

                    // Compact siege pill directly above the site.
                    let tag = if rate > 1.5 {
                        format!("SIEGE {:.0}% ×3", frac * 100.0)
                    } else {
                        format!("SIEGE {:.0}%", frac * 100.0)
                    };
                    let galley = painter.layout_no_wrap(tag, FontId::proportional(10.0 * map_s), Color32::WHITE);
                    let pill_w = galley.size().x.max(52.0) + 10.0;
                    let pill_h = galley.size().y + 7.0;
                    let pill = Rect::from_center_size(sp + egui::vec2(0.0, -24.0), egui::vec2(pill_w, pill_h));
                    painter.rect_filled(pill, 4.0, Color32::from_rgba_unmultiplied(14, 14, 22, 230));
                    painter.rect_stroke(pill, 4.0, Stroke::new(1.0, att_col));
                    painter.galley(
                        egui::pos2(pill.center().x - galley.size().x * 0.5, pill.top() + 2.0),
                        galley,
                        Color32::WHITE,
                    );
                    let bar = Rect::from_min_max(
                        egui::pos2(pill.left() + 4.0, pill.bottom() - 4.0),
                        egui::pos2(pill.right() - 4.0, pill.bottom() - 1.5),
                    );
                    painter.rect_filled(bar, 1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 45));
                    let fill = Rect::from_min_max(
                        bar.min,
                        egui::pos2(bar.left() + bar.width() * frac, bar.bottom()),
                    );
                    painter.rect_filled(fill, 1.0, att_col);
                    occupied.push(pill.expand(2.0));
                }
                SiteAttackStatus::Contested {
                    attackers,
                    defenders,
                    ..
                } => {
                    let pulse = 0.5 + 0.5 * (t_anim * 7.0).sin();
                    painter.circle_stroke(
                        sp,
                        13.5 + 1.8 * pulse,
                        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 200, 75, 220)),
                    );
                    let tag = format!("CONTESTED {attackers}v{defenders}");
                    let galley = painter.layout_no_wrap(tag, FontId::proportional(9.5 * map_s), WARN);
                    let pill = Rect::from_center_size(
                        sp + egui::vec2(0.0, -23.0),
                        galley.size() + egui::vec2(8.0, 4.0),
                    );
                    painter.rect_filled(pill, 4.0, Color32::from_rgba_unmultiplied(16, 14, 20, 220));
                    painter.rect_stroke(pill, 4.0, Stroke::new(1.0, WARN));
                    painter.galley(pill.min + egui::vec2(4.0, 2.0), galley, WARN);
                    occupied.push(pill.expand(2.0));
                }
                SiteAttackStatus::Calm => {}
            }
        }

        // Pass 5: Priority-ordered, collision-avoiding city and port labels.
        struct PendingLabel<'a> {
            priority: u8,
            anchor: Pos2,
            text: &'a str,
            font: FontId,
            color: Color32,
            must_draw: bool,
        }
        let mut labels: Vec<PendingLabel<'_>> = Vec::new();
        for ci in &c.cities {
            let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
            let under_atk = !fogged(ci.owner, ci.lat, ci.lon)
                && !matches!(self.site_attack_status(ci.owner, ci.lat, ci.lon, ci.siege, ci.siege_by), SiteAttackStatus::Calm);
            let sel = self.selection == Selection::City(ci.id);
            if !(zoomed || ci.is_capital || sel || under_atk) {
                continue;
            }
            let priority = if sel || under_atk {
                0
            } else if ci.is_capital {
                1
            } else {
                2
            };
            labels.push(PendingLabel {
                priority,
                anchor: sp,
                text: &ci.name,
                font: label_font.clone(),
                color: if ci.is_port() {
                    Color32::from_rgb(212, 236, 255)
                } else {
                    Color32::from_rgb(246, 240, 226)
                },
                must_draw: priority <= 1,
            });
        }
        labels.sort_by_key(|l| l.priority);

        for lbl in labels {
            let galley = painter.layout_no_wrap(lbl.text.to_string(), lbl.font.clone(), lbl.color);
            let sz = galley.size();
            let candidates = [
                egui::pos2(lbl.anchor.x + 10.0, lbl.anchor.y - sz.y - 4.0), // NE
                egui::pos2(lbl.anchor.x + 10.0, lbl.anchor.y + 6.0),        // SE
                egui::pos2(lbl.anchor.x - sz.x - 10.0, lbl.anchor.y - sz.y - 4.0), // NW
                egui::pos2(lbl.anchor.x - sz.x - 10.0, lbl.anchor.y + 6.0), // SW
            ];
            let mut chosen: Option<Rect> = None;
            let mut best_fallback: Option<(f32, Rect)> = None;
            for min in candidates {
                let r = Rect::from_min_size(min, sz).expand(1.5);
                let overlap: f32 = occupied
                    .iter()
                    .map(|o| {
                        let ix = r.intersect(*o);
                        if ix.is_positive() { ix.width() * ix.height() } else { 0.0 }
                    })
                    .sum();
                if overlap == 0.0 {
                    chosen = Some(r);
                    break;
                }
                if best_fallback.map_or(true, |(best, _)| overlap < best) {
                    best_fallback = Some((overlap, r));
                }
            }
            let final_rect = chosen.or_else(|| if lbl.must_draw { best_fallback.map(|(_, r)| r) } else { None });
            if let Some(r) = final_rect {
                let pos = r.min + egui::vec2(1.5, 1.5);
                let shadow = painter.layout_no_wrap(lbl.text.to_string(), lbl.font, Color32::from_black_alpha(205));
                painter.galley(pos + egui::vec2(1.0, 1.0), shadow, Color32::BLACK);
                painter.galley(pos, galley, Color32::WHITE);
                occupied.push(r);
            }
        }

        // Pass 6: Per-mode on-map affordance pills over player cities (Raise Army size, Fleet shipyard, Scout, Road targets).
        if let Some(me) = human {
            if !c.awaiting_capital && self.tool != Tool::Command && self.tool != Tool::FoundCity {
                let pill_font = FontId::proportional(10.5 * map_s);
                let accent = self.tool.accent();
                let pulse = 0.5 + 0.5 * (t_anim * 4.0).sin();
                let draw_city_pill = |sp: Pos2, text: String, fg: Color32, border: Color32, ring: bool| {
                    if ring {
                        painter.circle_stroke(
                            sp,
                            13.0 + 2.5 * pulse,
                            Stroke::new(1.8, Color32::from_rgba_unmultiplied(border.r(), border.g(), border.b(), 195)),
                        );
                    }
                    let g = painter.layout_no_wrap(text, pill_font.clone(), fg);
                    let sz = g.size() + egui::vec2(10.0, 4.0);
                    let r = Rect::from_center_size(sp + egui::vec2(0.0, -21.0), sz);
                    painter.rect_filled(r, 4.0, Color32::from_rgba_unmultiplied(10, 14, 22, 225));
                    painter.rect_stroke(r, 4.0, Stroke::new(1.2, border));
                    painter.galley(r.min + egui::vec2(5.0, 2.0), g, Color32::WHITE);
                };
                match self.tool {
                    Tool::RaiseArmy => {
                        for ci in c.cities.iter().filter(|ci| ci.owner == me && !ci.is_under_construction()) {
                            let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
                            if let Some(ma) = c.city_active_muster(ci.id) {
                                let m = ma.muster.unwrap();
                                let icon = if m.paused { "⏸" } else if m.stalled { "!" } else { "⏳" };
                                let col = if m.stalled { BAD } else if m.paused { TEXT_DIM } else { WARN };
                                draw_city_pill(
                                    sp,
                                    format!("{icon} {}/{}", fmt_men(ma.men_k), fmt_men(m.target_men_k)),
                                    col,
                                    col,
                                    true,
                                );
                            } else if ci.siege > 0.0 {
                                draw_city_pill(sp, "Siege".into(), BAD, BAD, false);
                            } else if let Some((raise_k, _)) = c.city_raiseable_army_k(&self.snapshot, me, ci.id) {
                                if raise_k >= MIN_ARMY_LEVY_K {
                                    let rich = raise_k >= TARGET_ARMY_LEVY_K * 0.85;
                                    let col = if rich { GOOD } else { accent };
                                    draw_city_pill(sp, format!("⚔ +{}", fmt_men(raise_k)), col, col, true);
                                } else {
                                    draw_city_pill(
                                        sp,
                                        format!("low {}", fmt_men(raise_k)),
                                        TEXT_DIM,
                                        EDGE_DIM,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                    Tool::BuildFleet => {
                        for ci in c.cities.iter().filter(|ci| ci.owner == me && !ci.is_under_construction() && ci.is_port()) {
                            let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
                            let h = ci.harbour.as_ref().unwrap();
                            let sailors = c.basin_manpower(&self.snapshot, me, ci.lat, ci.lon, SAILOR_RADIUS_KM).available_k;
                            if h.blockade >= 0.55 {
                                draw_city_pill(sp, "⚓ Blockaded".into(), BAD, BAD, false);
                            } else if h.shipyard_cooldown > 0.0 {
                                draw_city_pill(sp, format!("⚓ Busy {:.0}d", h.shipyard_cooldown.ceil()), WARN, WARN, false);
                            } else if sailors < FLEET_CREW_K {
                                draw_city_pill(sp, format!("⚓ {} sailors", fmt_men(sailors)), TEXT_DIM, EDGE_DIM, false);
                            } else {
                                draw_city_pill(sp, format!("⚓ Ready ({})", fmt_men(sailors)), accent, accent, true);
                            }
                        }
                    }
                    Tool::RaiseScout => {
                        for ci in c.cities.iter().filter(|ci| ci.owner == me && !ci.is_under_construction()) {
                            let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
                            let avail = c.basin_manpower(&self.snapshot, me, ci.lat, ci.lon, LEVY_RADIUS_KM).available_k;
                            if avail >= SCOUT_MEN_K {
                                draw_city_pill(sp, format!("👁 +{}k ({SCOUT_COST:.0}g)", SCOUT_MEN_K), accent, accent, true);
                            } else {
                                draw_city_pill(sp, "low levy".into(), TEXT_DIM, EDGE_DIM, false);
                            }
                        }
                    }
                    Tool::BuildRoad => {
                        if let Some(tier) = c.polity_effects(me).max_road_tier {
                            if let Some(from) = self.hud.road_from {
                                for (to, _, cost, _, is_upg, est_tr) in c.road_candidates_from(&self.world, me, from, tier) {
                                    let SiteRef::City(tid) = to;
                                    let Some(ci) = c.city(tid) else { continue };
                                    let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
                                    let verb = if is_upg { "↑" } else { "+" };
                                    let col = if c.polities[me].treasury >= cost { GOOD } else { TEXT_DIM };
                                    let lbl = if est_tr >= 0.02 {
                                        format!("{verb}{cost:.0}g (+{est_tr:.2}/d)")
                                    } else {
                                        format!("{verb}{cost:.0}g")
                                    };
                                    draw_city_pill(sp, lbl, col, col, c.polities[me].treasury >= cost);
                                }
                            } else {
                                for ci in c.cities.iter().filter(|ci| ci.owner == me && !ci.is_under_construction()) {
                                    let Some(sp) = self.screen_with(&proj, ci.lat, ci.lon) else { continue };
                                    painter.circle_stroke(
                                        sp,
                                        12.0 + 2.0 * pulse,
                                        Stroke::new(1.6, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 185)),
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn paint_overlays(&self, painter: &egui::Painter, rect: Rect, hover_pos: Option<Pos2>, badges: &[UnitBadge]) {
        // Active marquee selection box.
        if let Some((a, b)) = self.box_select {
            let r = Rect::from_two_pos(a, b);
            painter.rect_filled(r, 2.0, Color32::from_rgba_unmultiplied(120, 210, 255, 36));
            painter.rect_stroke(r, 2.0, Stroke::new(1.4, Color32::from_rgba_unmultiplied(150, 230, 255, 220)));
        }
        let ui_s = self.settings.ui_font_scale;
        // Toast (styled brass-obsidian pill below top bar).
        if let Some((msg, ok, t)) = &self.toast {
            if t.elapsed().as_secs_f32() < 4.0 {
                let galley = painter.layout_no_wrap(msg.clone(), FontId::proportional(13.5 * ui_s), if *ok { GOOD } else { BAD });
                let size = galley.size() + egui::vec2(22.0, 10.0);
                let r = Rect::from_min_size(rect.center_top() + egui::vec2(-size.x * 0.5, 14.0), size);
                painter.rect_filled(r, 6.0, CARD_BG);
                painter.rect_stroke(r, 6.0, Stroke::new(1.0, if *ok { BRASS_DIM } else { BAD }));
                painter.galley(r.min + egui::vec2(11.0, 5.0), galley, Color32::WHITE);
            }
        }
        // Map-bloom progress pill only while initial PDE warmup is unfurling.
        if self.bloom_left > 0 {
            let total = warmup_substeps(self.era).max(1) as f32;
            let status = format!("Unfurling the world…  {:.0}%", 100.0 * (1.0 - self.bloom_left as f32 / total));
            let galley = painter.layout_no_wrap(status, FontId::proportional(13.0 * ui_s), TEXT_HEAD);
            let size = galley.size() + egui::vec2(22.0, 10.0);
            let r = Rect::from_min_size(rect.center_top() + egui::vec2(-size.x * 0.5, 56.0), size);
            painter.rect_filled(r, 6.0, CARD_BG);
            painter.rect_stroke(r, 6.0, Stroke::new(1.0, BRASS_DIM));
            painter.galley(r.min + egui::vec2(11.0, 5.0), galley, Color32::WHITE);
        }

        self.paint_threat_rings(painter, rect);

        // Hover tooltip.
        let (Some(pos), Some((lat, lon))) = (hover_pos, self.hover) else { return };
        let w = &self.world;
        let c = &self.campaign;
        let pct = |v: f32| (v / 1.25 * 100.0).clamp(0.0, 100.0);
        let mut lines: Vec<(String, Color32)> = Vec::new();
        let human = self.campaign.live_player();
        let sees = |owner: usize, la: f32, lo: f32| human == Some(owner) || c.is_visible_to_player(la, lo);

        // Show hovered entities (cities, ports, armies, fleets) right at the top of the tooltip!
        let hits = self.hits_at(pos, rect, badges);
        // When commanding own units, show a brass snap ring on a hovered City/Port target.
        if self.tool == Tool::Command && human.is_some() {
            let own_sel: Vec<PursuitTarget> = self
                .selection
                .units()
                .into_iter()
                .filter(|&u| c.target_info(u).is_some_and(|i| human == Some(i.0)))
                .collect();
            let hovering_quarry = hits
                .iter()
                .filter_map(|(_, sel)| sel.unit())
                .any(|t| c.target_info(t).is_some_and(|i| human != Some(i.0)));
            if !own_sel.is_empty() && !hovering_quarry {
                if let Some(site) = self.snap_order_site(pos, rect) {
                    let has_land = own_sel.iter().any(|u| matches!(u, PursuitTarget::Army(_) | PursuitTarget::Scout(_)));
                    if has_land || site.water.is_some() {
                        painter.circle_stroke(site.screen, 13.5, Stroke::new(1.8, BRASS));
                    }
                }
            }
        }
        for (_, sel) in hits.iter().take(4) {
            match *sel {
                Selection::City(id) => {
                    if let Some(ci) = c.cities.iter().find(|x| x.id == id) {
                        let cap = if ci.is_capital { "★ " } else { "" };
                        let ptag = if ci.is_port() { "⚓ " } else { "" };
                        let col = c32(lighten(c.polities[ci.owner].color, 0.35), 1.0);
                        let extra = if let Some(h) = &ci.harbour {
                            if h.blockade > 0.05 {
                                format!("  •  Port (Blockade {:.0}%)", h.blockade * 100.0)
                            } else {
                                "  •  Port".to_string()
                            }
                        } else {
                            String::new()
                        };
                        lines.push((
                            format!(
                                "{cap}{ptag}{} ({})  •  {} {:.1}  •  Hold {:.0}%{extra}",
                                ci.name,
                                c.polity_name(ci.owner),
                                ci.tier_label(),
                                ci.size,
                                pct(ci.local_influence)
                            ),
                            col,
                        ));
                        let atk = if sees(ci.owner, ci.lat, ci.lon) {
                            self.site_attack_status(ci.owner, ci.lat, ci.lon, ci.siege, ci.siege_by)
                        } else {
                            lines.push(("  Beyond your sight".to_string(), TEXT_DIM));
                            SiteAttackStatus::Calm
                        };
                        match atk {
                            SiteAttackStatus::UnderSiege {
                                attacker,
                                progress,
                                rate,
                                ..
                            } => {
                                let eta = if rate > 0.0 {
                                    format!(" ({:.1} d left)", ((CAPTURE_DAYS - progress).max(0.0)) / rate)
                                } else {
                                    String::new()
                                };
                                lines.push((
                                    format!(
                                        "  UNDER SIEGE by {} — {:.0}%{eta}",
                                        c.polity_name(attacker),
                                        (progress / CAPTURE_DAYS * 100.0).clamp(0.0, 100.0)
                                    ),
                                    BAD,
                                ));
                            }
                            SiteAttackStatus::Contested {
                                attackers,
                                defenders,
                                lead_attacker,
                            } => {
                                lines.push((
                                    format!(
                                        "  CONTESTED ({} {attackers} vs {defenders} defending)",
                                        c.polity_name(lead_attacker)
                                    ),
                                    WARN,
                                ));
                            }
                            SiteAttackStatus::Calm => {}
                        }
                    }
                }
                Selection::Army(id) => {
                    if let Some(a) = c.army(id) {
                        let col = c32(lighten(c.polities[a.owner].color, 0.35), 1.0);
                        let mut line = format!(
                            "{} ({})  •  {} men  •  {}",
                            a.name,
                            c.polity_name(a.owner),
                            fmt_men(a.men_k),
                            a.supply.label()
                        );
                        if human == Some(a.owner) {
                            line.push_str(&format!("  •  {}", a.posture.label()));
                        }
                        if !a.embarked && a.entrenchment >= 0.05 {
                            line.push_str(&format!("  •  Dug {:.0}%", a.entrenchment * 100.0));
                        }
                        lines.push((line, col));
                    }
                }
                Selection::Fleet(id) => {
                    if let Some(f) = c.fleet(id) {
                        let col = c32(lighten(c.polities[f.owner].color, 0.35), 1.0);
                        let mut line = format!(
                            "{} ({})  •  Hull {:.0}%  •  {} sailors  •  {}",
                            f.name,
                            c.polity_name(f.owner),
                            f.strength,
                            fmt_men(f.crew_k()),
                            f.supply.label()
                        );
                        if human == Some(f.owner) {
                            line.push_str(&format!("  •  {}", f.posture.label()));
                        }
                        lines.push((line, col));
                    }
                }
                Selection::Scout(id) => {
                    if let Some(sc) = c.scout(id) {
                        let col = c32(lighten(c.polities[sc.owner].color, 0.35), 1.0);
                        let mut l = format!("{} ({})  •  Health {:.0}%  •  sight {SCOUT_VISION_KM:.0} km", sc.name, c.polity_name(sc.owner), sc.health);
                        if sc.harried {
                            l.push_str("  •  HARRIED");
                        }
                        lines.push((l, col));
                    }
                }
                Selection::Contact(id) => {
                    if let Some(g) = c.ghost_contacts().find(|g| g.entity_id == id) {
                        let col = c32(lighten(c.polities[g.owner].color, 0.45), 0.85);
                        lines.push((contact_summary(c, g), col));
                        lines.push((format!("  {} (last known position)", g.name), TEXT_DIM));
                    }
                }
                Selection::None | Selection::Group(_) => {}
            }
        }
        if hits.len() > 1 {
            lines.push((format!("Click to cycle ({} items here)", hits.len()), TEXT_DIM));
        }

        let wc = w.water_class_at(lat, lon);
        let terrain = match wc {
            WATER_LAND if w.ruggedness_at(lat, lon) > 0.45 || w.elev_at(lat, lon) > 2000.0 => "Mountains",
            WATER_LAND if w.arability_at(lat, lon) < 0.12 => "Barren land",
            WATER_LAND if w.arability_at(lat, lon) > 0.6 => "Fertile land",
            WATER_LAND => "Land",
            WATER_LAKE => "Lake",
            WATER_COASTAL => "Coastal waters",
            WATER_OPEN_OCEAN => "Open ocean",
            WATER_SEA_ICE => "Sea ice",
            WATER_SUEZ | WATER_PANAMA => canal_label(wc, self.campaign.era).unwrap_or("Canal"),
            _ => "?",
        };
        let header_col = if lines.is_empty() { TEXT_HEAD } else { Color32::from_rgb(190, 200, 218) };
        lines.push((format!("{terrain}  {}", fmt_latlon(lat, lon, 2)), header_col));
        if wc == WATER_LAND {
            lines.push((
                format!(
                    "Elevation {:.0} m  •  Arability {:.0}%",
                    w.elev_at(lat, lon),
                    w.arability_at(lat, lon) * 100.0
                ),
                Color32::from_rgb(205, 214, 230),
            ));
        }
        if wc == WATER_LAND {
            if let Some((pid, v, r)) = self.snapshot.dominant_land(lat, lon) {
                let mut s = format!("Land: {} {:.0}%", c.polity_name(pid), pct(v));
                if r > 0.05 {
                    s.push_str(&format!("  (contested, rival {:.0}%)", pct(r)));
                }
                lines.push((s, Color32::from_rgb(205, 214, 230)));
            }
        } else if let Some((pid, v, _)) = self.snapshot.dominant_sea(lat, lon) {
            lines.push((format!("Sea control: {} {:.0}%", c.polity_name(pid), pct(v)), Color32::from_rgb(205, 214, 230)));
        }
        if c.fog_active() && !c.is_visible_to_player(lat, lon) {
            lines.push(("Beyond your sight (fog of war)".to_string(), TEXT_DIM));
        }
        let hint: Option<(String, bool)> = if c.awaiting_capital {
            Some(if w.is_land(lat, lon, self.era) {
                let msg = if c.is_observer() {
                    "Click: seed regional AI powers here"
                } else {
                    "Click: found your capital here"
                };
                (msg.into(), true)
            } else {
                ("Pick a land location".into(), false)
            })
        } else if let Some(me) = human {
            match self.tool {
                Tool::FoundCity => Some(match c.can_found_city(w, &self.snapshot, me, lat, lon) {
                    Ok(cost) => {
                        let out = c.found_city_outlook(&self.snapshot, me, lat, lon);
                        let pot_tier = natural_frontiers::campaign::city_tier_label(out.target_size);
                        let water = c.coastal_water_for(w, lat, lon);
                        if let Some((wl, wo)) = water {
                            if let Some(wsp) = self.screen(wl, wo, rect) {
                                let cyan = Color32::from_rgb(90, 220, 255);
                                painter.line_segment([pos, wsp], Stroke::new(1.6, cyan));
                                painter.circle_filled(wsp, 4.5, cyan);
                                painter.circle_stroke(pos, 10.0, Stroke::new(1.8, cyan));
                            }
                        } else {
                            painter.circle_stroke(pos, 10.0, Stroke::new(1.8, Tool::FoundCity.accent()));
                        }
                        let kind_lbl = if water.is_some() {
                            "⚓ Coastal Port City"
                        } else {
                            "Inland City"
                        };
                        let note = if let Some((hub, hub_owner)) = out.overshadowed_by {
                            let who = if hub_owner == me {
                                hub
                            } else {
                                format!("{hub} ({})", c.polity_name(hub_owner))
                            };
                            format!("overshadowed by {who} -> {pot_tier} {:.1}", out.target_size)
                        } else if out.local_share < 0.70 {
                            format!("shared basin -> {pot_tier} {:.1}", out.target_size)
                        } else {
                            format!("open basin -> {pot_tier} {:.1}", out.target_size)
                        };
                        (format!("✔ Found {kind_lbl} ({cost:.0}g, {CITY_BUILD_DAYS:.0} d) — {note}"), true)
                    }
                    Err(e) => (format!("✖ {e}"), false),
                }),
                Tool::RaiseArmy => Some(match c.can_raise_army(w, &self.snapshot, me, lat, lon) {
                    Ok(m) => (
                        format!(
                            "✔ Begin Raising {} Army at {} (~{:.0}g over ~{:.0} d; basin {} / {}, {:.0}%)",
                            fmt_men(m.men_k),
                            m.site,
                            m.cost,
                            m.est_days,
                            fmt_men(m.basin.available_k),
                            fmt_men(m.basin.max_k),
                            m.basin.avg_health * 100.0
                        ),
                        true,
                    ),
                    Err(e) => (format!("✖ {e}"), false),
                }),
                Tool::BuildFleet => Some(match c.can_build_fleet(&self.snapshot, me, lat, lon) {
                    Ok(l) => (
                        format!(
                            "✔ Launch Squadron at {} ({FLEET_CREW_K:.0}k sailors; basin {}; slipway ready)",
                            l.port,
                            fmt_men(l.sailors.available_k)
                        ),
                        true,
                    ),
                    Err(e) => (format!("✖ {e}"), false),
                }),
                Tool::RaiseScout => Some(match c.can_raise_scout(w, &self.snapshot, me, lat, lon) {
                    Ok(m) => (
                        format!(
                            "✔ Raise Scout at {} ({}k men; basin {})",
                            m.site,
                            SCOUT_MEN_K,
                            fmt_men(m.basin.available_k)
                        ),
                        true,
                    ),
                    Err(e) => (format!("✖ {e}"), false),
                }),
                Tool::BuildRoad => {
                    let tier = c.polity_effects(me).max_road_tier;
                    let Some(tier) = tier else {
                        return;
                    };
                    let eligible = |owner: usize| -> bool {
                        if self.hud.road_from.is_none() {
                            owner == me
                        } else {
                            !c.are_at_war(me, owner)
                        }
                    };
                    let mut nearest: Option<(f32, SiteRef, String)> = None;
                    for ci in c.cities.iter().filter(|ci| !ci.is_under_construction()) {
                        if eligible(ci.owner) {
                            let d = great_circle_km(lat, lon, ci.lat, ci.lon);
                            if d <= 120.0 && nearest.as_ref().map_or(true, |b| d < b.0) {
                                nearest = Some((d, SiteRef::City(ci.id), ci.name.clone()));
                            }
                        }
                    }
                    Some(match (self.hud.road_from, nearest) {
                        (None, Some((_, _, name))) => (format!("✔ Click to start {} from {name}", tier.label()), true),
                        (None, None) => ("Click one of your Cities to start a corridor".into(), false),
                        (Some(from), Some((_, to, name))) if from != to => {
                            let d = c
                                .site_info(from)
                                .zip(c.site_info(to))
                                .map_or(0.0, |(a, b)| great_circle_km(a.1, a.2, b.1, b.2));
                            let existing = c.roads.iter().find(|r| r.connects(from, to));
                            let (est_cost, is_upg, est_km, est_days) = if let Some(ex) = existing {
                                let upg = (tier.build_cost(ex.length_km) - ex.tier.build_cost(ex.length_km) * 0.65).max(25.0).round();
                                (upg, true, ex.length_km, tier.upgrade_days(ex.length_km))
                            } else {
                                let ek = d * 1.12;
                                (tier.build_cost(ek), false, ek, tier.build_days(ek))
                            };
                            let est_tr = c.estimate_road_trade_delta(me, from, to, tier, est_km, is_upg);
                            let ok = d <= tier.max_length_km()
                                && c.polities[me].treasury >= est_cost
                                && existing.map_or(true, |ex| ex.is_complete() && ex.tier < tier);
                            (
                                format!("{} to {name} (~{d:.0} km, ~{est_cost:.0}g, ~{est_days:.0} d, +{est_tr:.2}/d)", tier.label()),
                                ok,
                            )
                        }
                        (Some(_), _) => ("Click a domestic, allied, or peaceful City (Esc to cancel)".into(), true),
                    })
                }
                Tool::Command => None,
            }
        } else {
            None
        };
        let font = FontId::proportional(12.0 * ui_s);
        let mut rows = Vec::new();
        for (l, col) in lines {
            rows.push(painter.layout_no_wrap(l, font.clone(), col));
        }
        if let Some((h, ok)) = hint {
            rows.push(painter.layout_no_wrap(h, font, if ok { GOOD } else { BAD }));
        }
        let width = rows.iter().map(|g| g.size().x).fold(0.0, f32::max);
        let height: f32 = rows.iter().map(|g| g.size().y + 2.0).sum();
        let mut origin = pos + egui::vec2(18.0, 14.0);
        if origin.x + width + 16.0 > rect.right() {
            origin.x = pos.x - width - 30.0;
        }
        if origin.y + height + 12.0 > rect.bottom() {
            origin.y = pos.y - height - 24.0;
        }
        painter.rect_filled(
            Rect::from_min_size(origin, Vec2::new(width + 14.0, height + 8.0)),
            5.0,
            Color32::from_rgba_unmultiplied(8, 12, 20, 215),
        );
        let mut y = origin.y + 4.0;
        for g in rows {
            let h = g.size().y;
            painter.galley(egui::pos2(origin.x + 7.0, y), g, Color32::WHITE);
            y += h + 2.0;
        }
    }
}

fn water_class_name(wc: u8) -> &'static str {
    match wc {
        WATER_LAND => "land",
        WATER_LAKE => "lake",
        WATER_COASTAL => "coastal",
        WATER_OPEN_OCEAN => "open_ocean",
        WATER_SEA_ICE => "sea_ice",
        WATER_SUEZ => "suez",
        WATER_PANAMA => "panama",
        _ => "?",
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Ten points alternating outer / inner radius, starting at the top.
fn star(c: Pos2, r_out: f32, r_in: f32) -> Vec<Pos2> {
    (0..10)
        .map(|k| {
            let a = -std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::PI / 5.0;
            let r = if k % 2 == 0 { r_out } else { r_in };
            c + egui::vec2(a.cos() * r, a.sin() * r)
        })
        .collect()
}

fn siege_ring_colored(painter: &egui::Painter, c: Pos2, r: f32, frac: f32, col: Color32) {
    let n = 36;
    let end = (frac.clamp(0.0, 1.0) * n as f32).round() as usize;
    let pts: Vec<Pos2> = (0..=end)
        .map(|k| {
            let a = -std::f32::consts::FRAC_PI_2 + k as f32 / n as f32 * std::f32::consts::TAU;
            c + egui::vec2(a.cos() * r, a.sin() * r)
        })
        .collect();
    if pts.len() >= 2 {
        painter.add(egui::Shape::line(pts, Stroke::new(3.0, col)));
    }
}

fn render_site_attack_panel(ui: &mut egui::Ui, c: &Campaign, atk: SiteAttackStatus) {
    match atk {
        SiteAttackStatus::UnderSiege {
            attacker,
            attackers,
            progress,
            rate,
        } => {
            let frac = (progress / CAPTURE_DAYS).clamp(0.0, 1.0);
            let att_name = c.polity_name(attacker);
            let att_col = c32(lighten(c.polities[attacker].color, 0.25), 1.0);
            let eta = if rate > 0.0 {
                format!("{:.1} d left", ((CAPTURE_DAYS - progress).max(0.0)) / rate)
            } else {
                "recovering".into()
            };
            ui.add_space(2.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_width(260.0)
                    .fill(att_col.gamma_multiply(0.85))
                    .text(format!("Siege by {att_name}: {:.0}% ({eta})", frac * 100.0)),
            );
            let speed_note = if rate > 1.5 {
                format!("{attackers} attacking  •  3× speed (influence majority)")
            } else if rate > 0.0 {
                format!("{attackers} attacking  •  1× speed (defender holds influence)")
            } else {
                "Besiegers withdrawn — siege decaying".into()
            };
            ui.label(RichText::new(speed_note).small().color(BAD));
        }
        SiteAttackStatus::Contested {
            attackers,
            defenders,
            lead_attacker,
        } => {
            ui.label(
                RichText::new(format!(
                    "CONTESTED by {} ({attackers} attacking vs {defenders} defending — clear defenders to besiege)",
                    c.polity_name(lead_attacker)
                ))
                .small()
                .color(WARN),
            );
        }
        SiteAttackStatus::Calm => {}
    }
}

fn health_color(h: f32) -> Color32 {
    if h > 0.75 {
        GOOD
    } else if h > 0.45 {
        WARN
    } else {
        BAD
    }
}

/// Troop bar against the standard 25k corps (overfull corps up to 45k show in gold).
fn men_bar(ui: &mut egui::Ui, men_k: f32) {
    let frac = (men_k / TARGET_ARMY_LEVY_K).clamp(0.0, 1.0);
    let col = if men_k > TARGET_ARMY_LEVY_K + 0.05 {
        Color32::from_rgb(245, 214, 120)
    } else if frac > 0.6 {
        GOOD
    } else if frac > 0.3 {
        WARN
    } else {
        BAD
    };
    ui.add(
        egui::ProgressBar::new(frac)
            .desired_width(260.0)
            .fill(col.gamma_multiply(0.75))
            .text(format!(
                "{} men  (standard {}k / max {}k)",
                fmt_men(men_k),
                TARGET_ARMY_LEVY_K,
                MAX_CORPS_MEN_K
            )),
    );
}

fn strength_bar(ui: &mut egui::Ui, strength: f32) {
    let frac = (strength / 100.0).clamp(0.0, 1.0);
    let col = if frac > 0.6 {
        GOOD
    } else if frac > 0.3 {
        WARN
    } else {
        BAD
    };
    ui.add(
        egui::ProgressBar::new(frac)
            .desired_width(260.0)
            .fill(col.gamma_multiply(0.75))
            .text(format!("Hull {strength:.0}%")),
    );
}

fn supply_line(ui: &mut egui::Ui, s: &SupplyStatus) {
    let lvl = match s {
        SupplyStatus::Supplied(v) | SupplyStatus::Strained(v) => format!(" ({:.0}%)", (v / 1.25 * 100.0).min(100.0)),
        SupplyStatus::CutOff => " — starving!".into(),
    };
    ui.label(RichText::new(format!("Supply: {}{lvl}", s.label())).small().color(c32(s.color(), 1.0)));
}

/// `Pursuing <target>` line for a unit inspector.
fn pursuit_line(ui: &mut egui::Ui, c: &Campaign, pursue: Option<PursuitTarget>) {
    let Some(t) = pursue else { return };
    let txt = match c.target_info(t) {
        Some((owner, _, _, name, _)) if c.target_visible(t) => format!("Pursuing {name} ({})", c.polity_name(owner)),
        Some(_) => "Pursuing (quarry out of sight)".to_string(),
        None => "Pursuing (quarry lost)".to_string(),
    };
    ui.label(RichText::new(txt).small().strong().color(Color32::from_rgb(255, 150, 90)));
}

/// `Last seen 14d ago — ~25k (Austria)` for a ghost contact.
fn contact_summary(c: &Campaign, g: &IntelContact) -> String {
    let size = match g.kind {
        ContactKind::Army => format!("~{} men", fmt_men(g.size_val)),
        ContactKind::Fleet => format!("squadron, hull ~{:.0}%", g.size_val),
        ContactKind::Scout => "scouts".to_string(),
    };
    format!("Last seen {:.0}d ago — {size} ({})", g.age_days(c.sim_days).floor(), c.polity_name(g.owner))
}

fn epoch_short_label(era: Era) -> &'static str {
    match era {
        Era::Ancient => "Ancient",
        Era::Napoleonic => "Napoleonic",
        Era::Rail => "Railway",
        Era::Modern => "Modern",
    }
}

fn epoch_tooltip(era: Era) -> &'static str {
    match era {
        Era::Ancient => "Antiquity: start at the root of the tech tree and evolve organically through the ages.",
        Era::Napoleonic => "Napoleonic Age: early-modern doctrines unlocked; Suez & Panama isthmuses closed.",
        Era::Rail => "Railway Age: steam ships, rail corridors, and the Suez Canal open.",
        Era::Modern => "Modern Era: full tech tree unlocked; Suez & Panama Canals open.",
    }
}

fn fmt_forces_short(n: &NationPreview) -> String {
    format!("{}C · {}P · {}A · {}F", n.cities, n.ports, n.armies, n.fleets)
}

fn fmt_forces_long(n: &NationPreview) -> String {
    let p = |count: usize, sg: &str, pl: &str| format!("{count} {}", if count == 1 { sg } else { pl });
    format!(
        "{}  ·  {}  ·  {}  ·  {}",
        p(n.cities, "City", "Cities"),
        p(n.ports, "Port", "Ports"),
        p(n.armies, "Army", "Armies"),
        p(n.fleets, "Fleet", "Fleets"),
    )
}

impl App {
    // ---- Start Screen -------------------------------------------------------

    fn start_screen_panel(&mut self, ctx: &egui::Context) {
        let mut pick_scenario: Option<usize> = None;
        let mut pick_nation: Option<usize> = None;
        let mut pick_era: Option<Era> = None;
        let mut begin_game = false;
        let mut do_host = false;
        let mut do_host_save: Option<PathBuf> = None;
        let mut do_join = false;
        let mut load_path: Option<PathBuf> = None;

        let ui_s = self.settings.ui_font_scale;
        let panel_w = (392.0 * (1.0 + (ui_s - 1.0) * 0.52))
            .clamp(360.0, (ctx.screen_rect().width() * 0.48).max(360.0).min(520.0));

        egui::SidePanel::left("start_screen_panel")
            .resizable(false)
            .exact_width(panel_w)
            .frame(
                egui::Frame::none()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.0, BRASS_DIM))
                    .inner_margin(egui::Margin::symmetric(16.0, 14.0)),
            )
            .show(ctx, |ui| {
                // Masthead
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("NATURAL FRONTIERS").size(22.0 * ui_s).strong().color(TEXT_HEAD));
                        ui.label(
                            RichText::new("Geopolitical Continuum Campaign")
                                .size(11.5 * ui_s)
                                .color(BRASS),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        let active = self.hud.settings_open;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Settings")
                                        .small()
                                        .strong()
                                        .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                )
                                .fill(if active {
                                    Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                } else {
                                    PILL_BG
                                })
                                .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM })),
                            )
                            .on_hover_text("Font sizes, UI scale, audio & map defaults (Cmd/Ctrl+,)")
                            .clicked()
                        {
                            self.hud.settings_open = !self.hud.settings_open;
                        }
                    });
                });
                ui.add_space(8.0);
                let sep_rect = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [
                        Pos2::new(sep_rect.left(), sep_rect.top()),
                        Pos2::new(sep_rect.right(), sep_rect.top()),
                    ],
                    Stroke::new(1.0, BRASS_DIM),
                );
                ui.add_space(10.0);

                // Reserve space for the pinned Start CTA footer at the bottom.
                let footer_h = (74.0 * ui_s.max(1.0)).min(126.0);
                let scroll_h = (ui.available_height() - footer_h).max(160.0);
                egui::ScrollArea::vertical()
                    .id_source("start_screen_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 1. Scenarios (2-column grid of cards)
                        ui.label(RichText::new("SCENARIO").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        let scen_idx = self.start_menu.scenario_idx;
                        let card_w = ((ui.available_width() - 8.0) * 0.5).floor().max(120.0);
                        let card_h = (46.0 * ui_s).max(40.0);
                        egui::Grid::new("start_scenarios_grid")
                            .num_columns(2)
                            .spacing([8.0, 7.0])
                            .show(ui, |ui| {
                                for (idx, scen) in self.start_menu.scenarios.iter().enumerate() {
                                    let active = idx == scen_idx;
                                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(card_w, card_h), egui::Sense::click());
                                    if ui.is_rect_visible(rect) {
                                        let hovered = resp.hovered();
                                        let fill = if active {
                                            Color32::from_rgba_unmultiplied(146, 118, 58, 72)
                                        } else if hovered {
                                            Color32::from_rgba_unmultiplied(32, 42, 60, 220)
                                        } else {
                                            Color32::from_rgba_unmultiplied(19, 25, 37, 210)
                                        };
                                        let stroke = if active {
                                            Stroke::new(1.4, BRASS)
                                        } else if hovered {
                                            Stroke::new(1.0, BRASS_DIM)
                                        } else {
                                            Stroke::new(1.0, EDGE_DIM)
                                        };
                                        let p = ui.painter();
                                        p.rect(rect, egui::Rounding::same(5.0), fill, stroke);
                                        if active {
                                            p.rect_filled(
                                                Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                                                egui::Rounding { nw: 5.0, sw: 5.0, ne: 0.0, se: 0.0 },
                                                BRASS,
                                            );
                                        }
                                        let tx = rect.left() + 10.0;
                                        p.text(
                                            Pos2::new(tx, rect.top() + 7.0),
                                            Align2::LEFT_TOP,
                                            scen.id,
                                            FontId::proportional(13.0 * ui_s),
                                            if active { TEXT_HEAD } else { TEXT_BODY },
                                        );
                                        let badge = if scen.id == "Global 64" {
                                            "64 Powers · Free".to_string()
                                        } else if scen.is_custom {
                                            "Free Placement".to_string()
                                        } else {
                                            format!("{} Powers", scen.nations.len())
                                        };
                                        p.text(
                                            Pos2::new(tx, rect.bottom() - 7.0),
                                            Align2::LEFT_BOTTOM,
                                            badge,
                                            FontId::proportional(10.5 * ui_s),
                                            if active { BRASS } else { TEXT_DIM },
                                        );
                                    }
                                    if resp.clicked() {
                                        pick_scenario = Some(idx);
                                    }
                                    if idx % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });

                        // Selected scenario briefing box
                        ui.add_space(7.0);
                        let scen = self.start_menu.current_scenario();
                        egui::Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(17, 23, 34, 210))
                            .stroke(Stroke::new(1.0, EDGE_DIM))
                            .rounding(egui::Rounding::same(5.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 7.0))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(100.0));
                                ui.label(RichText::new(scen.subtitle).small().strong().color(BRASS));
                                ui.label(RichText::new(scen.description).small().color(TEXT_BODY));
                            });

                        // 2. Starting Epoch selector
                        ui.add_space(12.0);
                        ui.label(RichText::new("STARTING EPOCH").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        let era_cur = self.start_menu.era;
                        let btn_w = ((ui.available_width() - 18.0) / 4.0).floor().max(64.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for era in Era::ALL {
                                let active = era == era_cur;
                                let resp = ui
                                    .add_sized(
                                        [btn_w, (26.0 * ui_s).max(24.0)],
                                        egui::Button::new(
                                            RichText::new(epoch_short_label(era))
                                                .small()
                                                .strong()
                                                .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                        )
                                        .fill(if active {
                                            Color32::from_rgba_unmultiplied(150, 122, 62, 115)
                                        } else {
                                            PILL_BG
                                        })
                                        .stroke(Stroke::new(if active { 1.3 } else { 1.0 }, if active { BRASS } else { EDGE_DIM })),
                                    )
                                    .on_hover_text(epoch_tooltip(era));
                                if resp.clicked() {
                                    pick_era = Some(era);
                                }
                            }
                        });

                        // 3. Mode switcher (Play a Nation vs Watch Bots / AI Observer)
                        ui.add_space(12.0);
                        ui.label(RichText::new("GAME MODE").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        let mode_obs = self.start_menu.observer;
                        let mode_w = ((ui.available_width() - 6.0) * 0.5).floor().max(110.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for (is_obs, lbl, tip) in [
                                (false, "Play a Nation", "Take direct command of one realm"),
                                (true, "Watch Bots (Observer)", "All powers are AI-controlled — sit back and watch them duke it out"),
                            ] {
                                let active = mode_obs == is_obs;
                                let resp = ui
                                    .add_sized(
                                        [mode_w, (28.0 * ui_s).max(25.0)],
                                        egui::Button::new(
                                            RichText::new(lbl)
                                                .small()
                                                .strong()
                                                .color(if active { TEXT_HEAD } else { TEXT_BODY }),
                                        )
                                        .fill(if active {
                                            Color32::from_rgba_unmultiplied(150, 122, 62, 125)
                                        } else {
                                            PILL_BG
                                        })
                                        .stroke(Stroke::new(if active { 1.3 } else { 1.0 }, if active { BRASS } else { EDGE_DIM })),
                                    )
                                    .on_hover_text(tip);
                                if resp.clicked() && !active {
                                    self.start_menu.observer = is_obs;
                                    if is_obs {
                                        let cam = self.start_menu.current_scenario().camera;
                                        self.focus_on_with_dist(cam.0.to_radians(), cam.1.to_radians(), cam.2);
                                    }
                                }
                            }
                        });

                        // 4. Playable Nation Selector (or Observer briefing card)
                        ui.add_space(12.0);
                        let scen = self.start_menu.current_scenario();
                        if self.start_menu.observer {
                            ui.label(RichText::new("OBSERVER MODE").small().strong().color(BRASS));
                            ui.add_space(4.0);
                            egui::Frame::none()
                                .fill(Color32::from_rgba_unmultiplied(20, 28, 42, 200))
                                .stroke(Stroke::new(1.0, BRASS_DIM))
                                .rounding(egui::Rounding::same(5.0))
                                .inner_margin(egui::Margin::symmetric(10.0, 9.0))
                                .show(ui, |ui| {
                                    ui.set_width((ui.available_width() - 2.0).max(100.0));
                                    let head = if scen.id == "Global 64" {
                                        "All 64 Global Powers — AI Battle Royale".to_string()
                                    } else if scen.is_custom {
                                        "Regional AI Brawl — Pick Any Spot on Earth".to_string()
                                    } else {
                                        format!("All {} Powers — AI Only", scen.nations.len())
                                    };
                                    ui.label(RichText::new(head).strong().color(TEXT_HEAD));
                                    ui.add_space(3.0);
                                    let desc = if scen.id == "Global 64" {
                                        "Launches immediately with 64 AI empires across every continent. Full map visibility, fast-forward up to 16x, live standings, and Next Front camera jumps."
                                    } else if scen.is_custom {
                                        "Begin, then click any land on Earth to seed 6 regional AI powers around that spot and watch them fight for supremacy."
                                    } else {
                                        "Every realm is commanded by the AI. Full map visibility (AIs still scout under symmetric fog), speeds up to 16x, live standings, and you can take command of any realm mid-game."
                                    };
                                    ui.label(RichText::new(desc).small().color(TEXT_BODY));
                                });
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("CHOOSE NATION").small().strong().color(BRASS));
                                if !scen.is_custom {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new("click list or globe").small().color(TEXT_DIM));
                                    });
                                }
                            });
                            ui.add_space(4.0);

                            if scen.is_custom {
                                egui::Frame::none()
                                    .fill(Color32::from_rgba_unmultiplied(20, 28, 42, 200))
                                    .stroke(Stroke::new(1.0, BRASS_DIM))
                                    .rounding(egui::Rounding::same(5.0))
                                    .inner_margin(egui::Margin::symmetric(10.0, 9.0))
                                    .show(ui, |ui| {
                                        ui.set_width((ui.available_width() - 2.0).max(100.0));
                                        ui.label(RichText::new("Your Realm — Custom Placement").strong().color(TEXT_HEAD));
                                        ui.add_space(3.0);
                                        let cdesc = if scen.id == "Global 64" {
                                            "Begin the campaign, then click any land on Earth to found your capital. 63 rival AI powers will rise across the globe."
                                        } else {
                                            "Begin the campaign, then click any land on Earth to found your capital. Four to five regional AI powers will rise around your frontier."
                                        };
                                        ui.label(RichText::new(cdesc).small().color(TEXT_BODY));
                                    });
                            } else {
                                let cur_n = self.start_menu.nation_idx;
                                let row_w = ui.available_width().max(120.0);
                                let row_h = (30.0 * ui_s).max(26.0);
                                for nation in &scen.nations {
                                    let active = nation.index == cur_n;
                                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(row_w, row_h), egui::Sense::click());
                                    if ui.is_rect_visible(rect) {
                                        let hovered = resp.hovered();
                                        let ncol = c32(nation.color, 1.0);
                                        let fill = if active {
                                            Color32::from_rgba_unmultiplied(
                                                ((nation.color[0] * 75.0) as u8).saturating_add(28),
                                                ((nation.color[1] * 75.0) as u8).saturating_add(26),
                                                ((nation.color[2] * 75.0) as u8).saturating_add(28),
                                                165,
                                            )
                                        } else if hovered {
                                            Color32::from_rgba_unmultiplied(32, 42, 60, 215)
                                        } else {
                                            Color32::from_rgba_unmultiplied(18, 24, 36, 195)
                                        };
                                        let stroke = if active {
                                            Stroke::new(1.3, BRASS)
                                        } else if hovered {
                                            Stroke::new(1.0, BRASS_DIM)
                                        } else {
                                            Stroke::new(1.0, Color32::from_rgba_unmultiplied(68, 82, 108, 95))
                                        };
                                        let p = ui.painter();
                                        p.rect(rect, egui::Rounding::same(4.5), fill, stroke);
                                        let cy = rect.center().y;
                                        let dot_c = Pos2::new(rect.left() + 14.0, cy);
                                        p.circle_filled(dot_c, 5.2, ncol);
                                        p.circle_stroke(
                                            dot_c,
                                            5.2,
                                            Stroke::new(1.1, if active { TEXT_HEAD } else { Color32::from_black_alpha(180) }),
                                        );
                                        let name_galley = p.layout_no_wrap(
                                            nation.name.to_string(),
                                            FontId::proportional(13.0 * ui_s),
                                            if active { TEXT_HEAD } else { TEXT_BODY },
                                        );
                                        let name_pos = Pos2::new(rect.left() + 26.0, cy - name_galley.size().y * 0.5);
                                        let name_w = name_galley.size().x;
                                        p.galley(name_pos, name_galley, if active { TEXT_HEAD } else { TEXT_BODY });

                                        let cap_txt = format!("· {}", nation.capital);
                                        p.text(
                                            Pos2::new(rect.left() + 31.0 + name_w, cy),
                                            Align2::LEFT_CENTER,
                                            cap_txt,
                                            FontId::proportional(11.0 * ui_s),
                                            if active { Color32::from_rgb(218, 212, 196) } else { TEXT_DIM },
                                        );

                                        p.text(
                                            Pos2::new(rect.right() - 8.0, cy),
                                            Align2::RIGHT_CENTER,
                                            fmt_forces_short(nation),
                                            FontId::monospace(10.0 * ui_s),
                                            if active { BRASS } else { TEXT_DIM },
                                        );
                                    }
                                    let tip = format!("{} — Capital: {}\n{}", nation.name, nation.capital, fmt_forces_long(nation));
                                    if resp.on_hover_text(tip).clicked() {
                                        pick_nation = Some(nation.index);
                                    }
                                    ui.add_space(2.0);
                                }
                            }
                        }

                        // 4. Collapsible Load Saved Game drawer
                        ui.add_space(10.0);
                        let load_lbl = if self.start_menu.load_open {
                            "v Load Saved Game"
                        } else {
                            "> Load Saved Game"
                        };
                        if ui
                            .add_sized(
                                [ui.available_width(), 24.0],
                                egui::Button::new(RichText::new(load_lbl).small().color(TEXT_BODY))
                                    .fill(Color32::from_rgba_unmultiplied(18, 24, 36, 175))
                                    .stroke(Stroke::new(1.0, EDGE_DIM)),
                            )
                            .clicked()
                        {
                            self.start_menu.load_open = !self.start_menu.load_open;
                            if self.start_menu.load_open {
                                self.start_menu.cached_saves = telemetry::list_saves();
                            }
                        }
                        if self.start_menu.load_open {
                            ui.add_space(4.0);
                            if self.start_menu.cached_saves.is_empty() {
                                ui.label(RichText::new("No saved campaigns in saves/ yet.").small().color(TEXT_DIM));
                            } else {
                                for p in self.start_menu.cached_saves.iter().take(12) {
                                    if ui
                                        .add_sized(
                                            [ui.available_width(), 22.0],
                                            egui::Button::new(RichText::new(telemetry::save_label(p)).small()).truncate(),
                                        )
                                        .on_hover_text(p.display().to_string())
                                        .clicked()
                                    {
                                        load_path = Some(p.clone());
                                    }
                                }
                            }
                        }

                        // 5. Multiplayer Table (Host / Join via Relay or Direct TCP)
                        ui.add_space(10.0);
                        let mp_lbl = if self.mp.panel_open {
                            "v Multiplayer Table (Online / LAN)"
                        } else {
                            "> Multiplayer Table (Online / LAN)"
                        };
                        if ui
                            .add_sized(
                                [ui.available_width(), 24.0],
                                egui::Button::new(RichText::new(mp_lbl).small().strong().color(BRASS))
                                    .fill(Color32::from_rgba_unmultiplied(24, 30, 44, 195))
                                    .stroke(Stroke::new(1.0, BRASS_DIM)),
                            )
                            .clicked()
                        {
                            self.mp.panel_open = !self.mp.panel_open;
                        }
                        if self.mp.panel_open {
                            ui.add_space(6.0);
                            egui::Frame::none()
                                .fill(Color32::from_rgba_unmultiplied(15, 20, 30, 210))
                                .stroke(Stroke::new(1.0, EDGE_DIM))
                                .rounding(5.0)
                                .inner_margin(egui::Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Name:").small().color(TEXT_DIM));
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.mp.player_name)
                                                .desired_width(ui.available_width()),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.selectable_value(&mut self.mp.transport, MpTransportMode::Iroh, "P2P (iroh)");
                                        ui.selectable_value(&mut self.mp.transport, MpTransportMode::Relay, "Relay");
                                        ui.selectable_value(&mut self.mp.transport, MpTransportMode::Direct, "Direct");
                                    });
                                    ui.add_space(4.0);
                                    match self.mp.transport {
                                        MpTransportMode::Iroh => {
                                            ui.label(
                                                RichText::new("Encrypted QUIC P2P + auto relay (zero port forwarding)")
                                                    .small()
                                                    .color(TEXT_DIM),
                                            );
                                        }
                                        MpTransportMode::Relay => {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new("Relay:").small().color(TEXT_DIM));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.mp.relay_addr)
                                                        .desired_width(ui.available_width()),
                                                );
                                            });
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new("Code (opt):").small().color(TEXT_DIM));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.mp.preferred_code)
                                                        .hint_text("auto e.g. ALPS-42")
                                                        .desired_width(ui.available_width()),
                                                );
                                            });
                                        }
                                        MpTransportMode::Direct => {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new("Port:").small().color(TEXT_DIM));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.mp.direct_port)
                                                        .desired_width(72.0),
                                                );
                                            });
                                        }
                                    }
                                    ui.add_space(4.0);
                                    if ui
                                        .add_sized(
                                            [ui.available_width(), 26.0],
                                            egui::Button::new(RichText::new("Host Table").small().strong().color(TEXT_HEAD))
                                                .fill(Color32::from_rgba_unmultiplied(128, 102, 48, 170))
                                                .stroke(Stroke::new(1.0, BRASS)),
                                        )
                                        .clicked()
                                    {
                                        do_host = true;
                                    }
                                    ui.add_space(4.0);
                                    let hs_lbl = if self.mp.host_save_open {
                                        "v Host Saved Table..."
                                    } else {
                                        "> Host Saved Table..."
                                    };
                                    if ui
                                        .add_sized(
                                            [ui.available_width(), 22.0],
                                            egui::Button::new(RichText::new(hs_lbl).small().color(TEXT_BODY))
                                                .fill(PILL_BG)
                                                .stroke(Stroke::new(1.0, EDGE_DIM)),
                                        )
                                        .clicked()
                                    {
                                        self.mp.host_save_open = !self.mp.host_save_open;
                                        if self.mp.host_save_open {
                                            self.mp.host_cached_saves = telemetry::list_saves();
                                        }
                                    }
                                    if self.mp.host_save_open {
                                        for p in self.mp.host_cached_saves.iter().take(6) {
                                            if ui
                                                .add_sized(
                                                    [ui.available_width(), 20.0],
                                                    egui::Button::new(RichText::new(telemetry::save_label(p)).small())
                                                        .truncate(),
                                                )
                                                .clicked()
                                            {
                                                do_host_save = Some(p.clone());
                                            }
                                        }
                                    }
                                    ui.add_space(6.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Join:").small().color(TEXT_DIM));
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.mp.join_target)
                                                .hint_text("iroh ticket, ALPS-42, or host:7879")
                                                .desired_width(ui.available_width()),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    if ui
                                        .add_sized(
                                            [ui.available_width(), 24.0],
                                            egui::Button::new(RichText::new("Join Table").small().strong().color(TEXT_HEAD))
                                                .fill(Color32::from_rgba_unmultiplied(40, 82, 62, 185))
                                                .stroke(Stroke::new(1.0, GOOD)),
                                        )
                                        .clicked()
                                    {
                                        do_join = true;
                                    }
                                });
                        }
                    });

                // Pinned bottom Begin Campaign CTA
                ui.add_space(6.0);
                let bot_sep = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [
                        Pos2::new(bot_sep.left(), bot_sep.top()),
                        Pos2::new(bot_sep.right(), bot_sep.top()),
                    ],
                    Stroke::new(1.0, BRASS_DIM),
                );
                ui.add_space(9.0);

                let cta_text = if self.start_menu.observer {
                    format!("▶  Watch Bots ({})", self.start_menu.current_scenario().id)
                } else if let Some(n) = self.start_menu.current_nation() {
                    format!("▶  Begin Campaign as {}", n.name)
                } else if self.start_menu.current_scenario().id == "Global 64" {
                    "▶  Begin Global 64".to_string()
                } else {
                    "▶  Begin Custom Start".to_string()
                };
                let cta_tip = if self.start_menu.observer {
                    "Launch live AI-only simulation (Enter)"
                } else {
                    "Start campaign paused at Day 0 (Enter)"
                };
                if ui
                    .add_sized(
                        [ui.available_width(), (38.0 * ui_s).max(34.0)],
                        egui::Button::new(RichText::new(cta_text).size(14.5 * ui_s).strong().color(TEXT_HEAD))
                            .fill(Color32::from_rgba_unmultiplied(148, 118, 56, 155))
                            .stroke(Stroke::new(1.5, BRASS)),
                    )
                    .on_hover_text(cta_tip)
                    .clicked()
                {
                    begin_game = true;
                }
                ui.add_space(4.0);
                ui.vertical_centered(|ui| {
                    let sub = if self.start_menu.observer {
                        "Observer games start live at 2x — Space pauses, keys 1–5 change speed"
                    } else {
                        "New campaigns begin paused — press Space or ▶ when ready"
                    };
                    ui.label(
                        RichText::new(sub)
                            .size(10.5 * ui_s)
                            .color(TEXT_DIM),
                    );
                });
            });

        if let Some(idx) = pick_scenario {
            self.select_start_scenario(idx);
        }
        if let Some(era) = pick_era {
            self.select_start_era(era);
        }
        if let Some(nidx) = pick_nation {
            self.select_start_nation(nidx);
        }
        if begin_game {
            self.begin_selected_campaign();
        }
        if do_host {
            self.host_multiplayer_table();
        }
        if let Some(sp) = do_host_save {
            self.host_multiplayer_table_from_save(&sp);
        }
        if do_join {
            self.join_multiplayer_table();
        }
        if let Some(p) = load_path {
            if let Err(e) = self.load_from(&p) {
                self.set_toast(format!("Load failed: {e}"), false);
            }
        }
    }

    /// Hit-test a nation on the Start Screen globe preview (capitals first, then territory wash, then nearby cities).
    fn pick_start_nation_on_globe(&self, screen_pos: Pos2, latlon: Option<(f32, f32)>, rect: Rect) -> Option<usize> {
        let scen = self.start_menu.current_scenario();
        if scen.is_custom || scen.nations.is_empty() {
            return None;
        }
        // 1. Capital marker screen-space pick.
        let mut best_cap: Option<(usize, f32)> = None;
        for n in &scen.nations {
            if let Some(sp) = self.screen(n.capital_lat_deg.to_radians(), n.capital_lon_deg.to_radians(), rect) {
                let d = sp.distance(screen_pos);
                if d <= 28.0 && best_cap.map_or(true, |b| d < b.1) {
                    best_cap = Some((n.index, d));
                }
            }
        }
        if let Some((idx, _)) = best_cap {
            return Some(idx);
        }
        let (lat, lon) = latlon?;
        // 2. Dominant land influence in the live GPU fluid preview.
        if let Some((pid, val, _)) = self.snapshot.dominant_land(lat, lon) {
            if val >= 0.08 && pid < scen.nations.len() {
                return Some(pid);
            }
        }
        // 3. Fallback: nearest seeded city within 320 km (useful during the first frames of bloom).
        let mut best_city: Option<(usize, f32)> = None;
        for ci in &self.campaign.cities {
            let d = great_circle_km(lat, lon, ci.lat, ci.lon);
            if d <= 320.0 && ci.owner < scen.nations.len() && best_city.map_or(true, |b| d < b.1) {
                best_city = Some((ci.owner, d));
            }
        }
        best_city.map(|(pid, _)| pid)
    }

    fn central_start_preview(&mut self, ctx: &egui::Context) {
        let mut clicked_nation: Option<usize> = None;
        let mut hovered_nation: Option<usize> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::from_rgb(6, 9, 15)))
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                if response.dragged_by(egui::PointerButton::Primary) || response.dragged_by(egui::PointerButton::Middle) {
                    self.hud.camera_target = None;
                    self.hud.camera_dist_target = None;
                    let d = response.drag_delta();
                    self.camera.orbit_drag(d.x, d.y, rect.height());
                }
                if response.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        self.hud.camera_dist_target = None;
                        self.camera.zoom(scroll);
                    }
                }
                let aspect = rect.width() / rect.height().max(1.0);
                self.hover = response.hover_pos().and_then(|pos| {
                    let ndc_x = (pos.x - rect.left()) / rect.width() * 2.0 - 1.0;
                    let ndc_y = 1.0 - (pos.y - rect.top()) / rect.height() * 2.0;
                    self.camera.pick_sphere(ndc_x, ndc_y, aspect)
                });
                if let Some(pos) = response.hover_pos() {
                    hovered_nation = self.pick_start_nation_on_globe(pos, self.hover, rect);
                }
                if response.clicked_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        clicked_nation = self.pick_start_nation_on_globe(pos, self.hover, rect);
                    }
                }

                let gpu = Arc::clone(&self.gpu);
                let camera = self.camera;
                let p = self.start_menu.era.params();
                let opts = GlobePaintOptions {
                    show_coasts: true,
                    show_rivers: true,
                    show_borders: false,
                    land_alpha: 0.78,
                    sea_overlay_alpha: 0.50,
                    time: self.start.elapsed().as_secs_f32(),
                    polity_colors: self.campaign.polity_colors(),
                    suez_open: p.suez_open,
                    panama_open: p.panama_open,
                    fog_enabled: false,
                    arability_heatmap_alpha: 0.0,
                    heatmap_player_id: -1,
                };
                ui.painter().add(egui::PaintCallback {
                    rect,
                    callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_info, painter| {
                        if let Ok(g) = gpu.lock() {
                            g.globe.paint(painter.gl(), &g.sim, &camera, aspect, &opts);
                        }
                    })),
                });

                let painter = ui.painter_at(rect);
                self.paint_start_preview_markers(&painter, rect, response.hover_pos(), hovered_nation);
            });

        // Floating top-right selected realm card on the globe pane.
        let scen = self.start_menu.current_scenario().clone();
        let era = self.start_menu.era;
        egui::Area::new(egui::Id::new("start_selected_card"))
            .anchor(Align2::RIGHT_TOP, [-18.0, 18.0])
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(CARD_BG, BRASS_DIM, egui::Margin::symmetric(14.0, 10.0)).show(ui, |ui| {
                    ui.set_min_width(240.0);
                    if self.start_menu.observer {
                        ui.label(RichText::new("Observer Mode").size(self.settings.ui_pt(15.0)).strong().color(BRASS));
                        let powers_lbl = if scen.id == "Global 64" {
                            "64 AI Powers".to_string()
                        } else if scen.is_custom {
                            "6 Regional AI Powers".to_string()
                        } else {
                            format!("{} AI Powers", scen.nations.len())
                        };
                        ui.label(
                            RichText::new(format!("{powers_lbl}  ·  {}  ·  {}", scen.id, era.label()))
                                .small()
                                .color(TEXT_HEAD),
                        );
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new("All realms AI-controlled  ·  Full visibility  ·  Up to 16x speed")
                                .small()
                                .color(TEXT_BODY),
                        );
                    } else if let Some(n) = self.start_menu.current_nation() {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                            ui.painter().circle_filled(r.center(), 5.5, c32(n.color, 1.0));
                            ui.painter().circle_stroke(r.center(), 5.5, Stroke::new(1.2, TEXT_HEAD));
                            ui.label(RichText::new(n.name).size(self.settings.ui_pt(15.0)).strong().color(TEXT_HEAD));
                        });
                        ui.label(
                            RichText::new(format!("Capital: {}  ·  {}  ·  {}", n.capital, scen.id, era.label()))
                                .small()
                                .color(BRASS),
                        );
                        ui.add_space(3.0);
                        ui.label(RichText::new(fmt_forces_long(n)).small().color(TEXT_BODY));
                    } else {
                        ui.label(RichText::new("Custom Start").size(self.settings.ui_pt(15.0)).strong().color(TEXT_HEAD));
                        ui.label(RichText::new(format!("Free Placement  ·  {}", era.label())).small().color(BRASS));
                        ui.add_space(3.0);
                        ui.label(RichText::new("Pick any coastline or river valley once you begin").small().color(TEXT_BODY));
                    }
                });
            });

        // Subtle bottom-center interaction hint inside the globe pane (offset right by half the sidebar width).
        let hint_txt = if self.start_menu.observer {
            if scen.is_custom && scen.id != "Global 64" {
                "Drag to orbit  ·  Scroll to zoom  ·  Click Watch Bots, then pick any region on Earth"
            } else {
                "Drag to orbit  ·  Scroll to zoom  ·  Press Enter or click Watch Bots to launch"
            }
        } else if scen.is_custom {
            "Drag to orbit  ·  Scroll to zoom  ·  Press Enter or click Begin to place your capital"
        } else {
            "Drag to orbit  ·  Scroll to zoom  ·  Click any realm on the globe to play as it"
        };
        let ui_s = self.settings.ui_font_scale;
        let panel_w = (392.0 * (1.0 + (ui_s - 1.0) * 0.52))
            .clamp(360.0, (ctx.screen_rect().width() * 0.48).max(360.0).min(520.0));
        egui::Area::new(egui::Id::new("start_globe_hint"))
            .anchor(Align2::CENTER_BOTTOM, [panel_w * 0.5, -16.0])
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                card_frame(CARD_BG_SOFT, EDGE_DIM, egui::Margin::symmetric(12.0, 5.0)).show(ui, |ui| {
                    ui.label(RichText::new(hint_txt).small().color(TEXT_DIM));
                });
            });

        if let Some(nidx) = clicked_nation {
            if self.screen == Screen::Lobby {
                let res = match &mut self.net {
                    NetSession::Host(h) => {
                        let next = if h.local_polity() == Some(nidx) { None } else { Some(nidx) };
                        h.local_claim_polity(next)
                    }
                    NetSession::Client(cl) => {
                        let next = if cl.my_polity() == Some(nidx) { None } else { Some(nidx) };
                        cl.claim_polity(next)
                    }
                    NetSession::Offline => Ok(()),
                };
                if let Err(e) = res {
                    self.set_toast(e, false);
                }
            } else {
                self.select_start_nation(nidx);
            }
        }
    }

    fn paint_start_preview_markers(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        hover_pos: Option<Pos2>,
        hovered_nation: Option<usize>,
    ) {
        let scen = self.start_menu.current_scenario();
        if scen.is_custom {
            return;
        }
        let selected_idx = if self.start_menu.observer {
            None
        } else {
            Some(self.start_menu.nation_idx)
        };
        let t_anim = self.start.elapsed().as_secs_f32();
        let c = &self.campaign;

        // 1. Secondary cities as subtle geographic anchors (coastal ports carry a soft cyan ring).
        for ci in &c.cities {
            if ci.is_capital {
                continue;
            }
            if let Some(sp) = self.screen(ci.lat, ci.lon, rect) {
                let col = c.polities.get(ci.owner).map_or(TEXT_BODY, |p| c32(lighten(p.color, 0.25), 0.92));
                let r = if selected_idx == Some(ci.owner) { 3.3 } else { 2.4 };
                painter.circle_filled(sp, r, col);
                painter.circle_stroke(sp, r, Stroke::new(0.8, Color32::from_black_alpha(170)));
                if ci.is_port() {
                    painter.circle_stroke(sp, r + 1.4, Stroke::new(0.9, Color32::from_rgba_unmultiplied(120, 210, 250, 175)));
                }
            }
        }

        // 2. Capital stars & nation nameplates (draw selected last so it always sits on top).
        let mut order: Vec<usize> = (0..scen.nations.len()).collect();
        order.sort_by_key(|&i| (selected_idx == Some(i), Some(i) == hovered_nation));
        let mut placed_labels: Vec<Rect> = Vec::new();

        for idx in order {
            let n = &scen.nations[idx];
            let Some(sp) = self.screen(n.capital_lat_deg.to_radians(), n.capital_lon_deg.to_radians(), rect) else {
                continue;
            };
            let is_sel = selected_idx == Some(idx);
            let is_hov = hovered_nation == Some(idx);
            let ncol = c32(n.color, 1.0);
            let bright = c32(lighten(n.color, 0.45), 1.0);

            if is_sel {
                let pulse = 0.5 + 0.5 * (t_anim * 3.0).sin();
                painter.circle_stroke(
                    sp,
                    12.5 + 4.5 * pulse,
                    Stroke::new(1.6, Color32::from_rgba_unmultiplied(212, 178, 108, (185.0 - 75.0 * pulse) as u8)),
                );
                painter.circle_stroke(sp, 9.5, Stroke::new(1.8, BRASS));
            } else if is_hov {
                painter.circle_stroke(sp, 9.5, Stroke::new(1.4, bright));
            }

            let star_pts = star(sp, if is_sel { 7.8 } else { 6.2 }, if is_sel { 3.5 } else { 2.8 });
            painter.add(egui::Shape::convex_polygon(
                star_pts,
                if is_sel { BRASS } else { bright },
                Stroke::new(1.1, Color32::from_black_alpha(220)),
            ));
            painter.circle_filled(sp, 2.2, ncol);

            // Nation pill label with simple vertical collision avoidance.
            let label = if is_sel {
                format!("★ {}", n.name)
            } else {
                n.name.to_string()
            };
            let font = FontId::proportional(self.settings.map_pt(if is_sel { 12.5 } else { 11.5 }));
            let galley = painter.layout_no_wrap(label, font, if is_sel { TEXT_HEAD } else { TEXT_BODY });
            let pad = egui::vec2(7.0, 3.0);
            let pill_size = galley.size() + pad * 2.0;
            let mut pill_min = Pos2::new(sp.x - pill_size.x * 0.5, sp.y - 12.0 - pill_size.y);
            let mut pill_rect = Rect::from_min_size(pill_min, pill_size);
            if placed_labels.iter().any(|r| r.intersects(pill_rect)) {
                pill_min = Pos2::new(sp.x - pill_size.x * 0.5, sp.y + 12.0);
                pill_rect = Rect::from_min_size(pill_min, pill_size);
            }
            for _ in 0..4 {
                if let Some(hit) = placed_labels.iter().find(|r| r.intersects(pill_rect)) {
                    pill_rect = pill_rect.translate(egui::vec2(0.0, hit.bottom() - pill_rect.top() + 3.0));
                } else {
                    break;
                }
            }
            let bg = if is_sel {
                Color32::from_rgba_unmultiplied(24, 28, 38, 238)
            } else if is_hov {
                Color32::from_rgba_unmultiplied(20, 26, 38, 228)
            } else {
                Color32::from_rgba_unmultiplied(12, 16, 24, 210)
            };
            let border = if is_sel {
                Stroke::new(1.4, BRASS)
            } else if is_hov {
                Stroke::new(1.2, bright)
            } else {
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(ncol.r(), ncol.g(), ncol.b(), 170))
            };
            painter.rect(pill_rect, egui::Rounding::same(4.0), bg, border);
            painter.galley(pill_rect.min + pad, galley, if is_sel { TEXT_HEAD } else { TEXT_BODY });
            placed_labels.push(pill_rect);
        }

        // 3. Hover tooltip near cursor when hovering a nation on the globe.
        if let (Some(hp), Some(hidx)) = (hover_pos, hovered_nation) {
            if let Some(n) = scen.nations.get(hidx) {
                let txt = if selected_idx == Some(hidx) {
                    format!("{} (Selected)  ·  Capital: {}", n.name, n.capital)
                } else {
                    format!("Click to play as {}  ·  Capital: {}", n.name, n.capital)
                };
                let galley = painter.layout_no_wrap(txt, FontId::proportional(self.settings.ui_pt(11.5)), TEXT_HEAD);
                let pad = egui::vec2(8.0, 4.0);
                let size = galley.size() + pad * 2.0;
                let mut pos = hp + egui::vec2(14.0, 14.0);
                if pos.x + size.x > rect.right() - 10.0 {
                    pos.x = hp.x - size.x - 10.0;
                }
                if pos.y + size.y > rect.bottom() - 10.0 {
                    pos.y = hp.y - size.y - 10.0;
                }
                let tip_rect = Rect::from_min_size(pos, size);
                painter.rect(
                    tip_rect,
                    egui::Rounding::same(4.0),
                    CARD_BG,
                    Stroke::new(1.0, c32(lighten(n.color, 0.35), 0.9)),
                );
                painter.galley(tip_rect.min + pad, galley, TEXT_HEAD);
            }
        }
    }

    /// Multiplayer Lobby left side panel (Host rules + Room Code + Player Roster + Nation Claiming).
    fn lobby_panel(&mut self, ctx: &egui::Context) {
        let ui_s = self.settings.ui_font_scale;
        let panel_w = (400.0 * (1.0 + (ui_s - 1.0) * 0.52))
            .clamp(360.0, (ctx.screen_rect().width() * 0.48).max(360.0).min(520.0));

        let is_host = matches!(self.net, NetSession::Host(_));
        let mut copy_info: Option<String> = None;
        let mut claim_polity: Option<Option<usize>> = None;
        let mut toggle_ready: Option<bool> = None;
        let mut update_rules: Option<LobbyRules> = None;
        let mut start_match = false;
        let mut leave = false;

        let (join_info, lobby_opt, my_pid) = match &self.net {
            NetSession::Host(h) => (h.join_info().to_string(), Some(h.lobby.clone()), Some(HOST_PLAYER_ID)),
            NetSession::Client(cl) => (cl.target_addr.clone(), cl.lobby.clone(), cl.my_player_id),
            NetSession::Offline => (String::new(), None, None),
        };

        egui::SidePanel::left("mp_lobby_panel")
            .resizable(false)
            .exact_width(panel_w)
            .frame(
                egui::Frame::none()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.0, BRASS_DIM))
                    .inner_margin(egui::Margin::symmetric(16.0, 14.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if is_host { "MULTIPLAYER TABLE (HOST)" } else { "MULTIPLAYER TABLE" })
                                .size(19.0 * ui_s)
                                .strong()
                                .color(TEXT_HEAD),
                        );
                        ui.label(RichText::new(short_join_info(&join_info)).small().monospace().color(BRASS))
                            .on_hover_text("Click Copy to share full invite ticket / address");
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        if ui
                            .button(RichText::new("Leave").small().color(BAD))
                            .clicked()
                        {
                            leave = true;
                        }
                        if ui
                            .button(RichText::new("Copy").small().color(TEXT_HEAD))
                            .on_hover_text("Copy room link / address for friends")
                            .clicked()
                        {
                            copy_info = Some(join_info.clone());
                        }
                    });
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let Some(lobby) = lobby_opt else {
                    ui.label(RichText::new("Connecting to host...").color(TEXT_DIM));
                    return;
                };

                egui::ScrollArea::vertical()
                    .id_source("mp_lobby_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Rules summary (editable by host).
                        ui.label(RichText::new("TABLE RULES").small().strong().color(BRASS));
                        ui.add_space(4.0);
                        let mut rules = lobby.rules.clone();
                        let mut rules_changed = false;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{} · {}", rules.theater, rules.era.label())).strong().color(TEXT_HEAD));
                        });
                        if is_host {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Pause quorum:").small().color(TEXT_DIM));
                                if ui.selectable_label(rules.pause_quorum == PauseQuorumMode::Majority, "Majority").clicked() {
                                    rules.pause_quorum = PauseQuorumMode::Majority;
                                    rules_changed = true;
                                }
                                if ui.selectable_label(rules.pause_quorum == PauseQuorumMode::Unanimous, "Unanimous").clicked() {
                                    rules.pause_quorum = PauseQuorumMode::Unanimous;
                                    rules_changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Speed:").small().color(TEXT_DIM));
                                if ui.selectable_label(rules.speed_rule == SpeedRule::LowestRequested, "Slowest vote").clicked() {
                                    rules.speed_rule = SpeedRule::LowestRequested;
                                    rules_changed = true;
                                }
                                if ui.selectable_label(rules.speed_rule == SpeedRule::HostLocked, "Host locked").clicked() {
                                    rules.speed_rule = SpeedRule::HostLocked;
                                    rules_changed = true;
                                }
                            });
                            if ui.checkbox(&mut rules.fog_enabled, "Military Fog of War").changed() {
                                rules_changed = true;
                            }
                            if rules_changed {
                                update_rules = Some(rules);
                            }
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "Fog: {}  ·  Pause: {} quorum",
                                    if rules.fog_enabled { "On" } else { "Off" },
                                    rules.pause_quorum.label()
                                ))
                                .small()
                                .color(TEXT_DIM),
                            );
                        }

                        ui.add_space(10.0);
                        ui.label(RichText::new(format!("PLAYERS ({})", lobby.players.len())).small().strong().color(BRASS));
                        ui.add_space(4.0);
                        let scen = natural_frontiers::campaign::scenario_info(&lobby.rules.theater);
                        for pl in &lobby.players {
                            let nation_lbl = pl
                                .claimed_polity
                                .and_then(|pid| scen.nations.get(pid).map(|n| n.name))
                                .unwrap_or(if scen.is_custom { "Blind Placement" } else { "Unclaimed" });
                            let status = if !pl.connected {
                                "Offline"
                            } else if pl.ready {
                                "Ready"
                            } else {
                                "Waiting"
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&pl.name).strong().color(TEXT_HEAD));
                                ui.label(RichText::new(format!("— {nation_lbl}")).small().color(TEXT_BODY));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(status)
                                            .small()
                                            .color(if pl.ready { GOOD } else { TEXT_DIM }),
                                    );
                                });
                            });
                        }

                        if !scen.is_custom && !scen.nations.is_empty() {
                            ui.add_space(10.0);
                            ui.label(RichText::new("CLAIM A REALM").small().strong().color(BRASS));
                            ui.add_space(4.0);
                            for n in &scen.nations {
                                let owner = lobby.players.iter().find(|p| p.claimed_polity == Some(n.index));
                                let mine = owner.is_some_and(|p| Some(p.player_id) == my_pid);
                                let taken_other = owner.is_some() && !mine;
                                let txt = match owner {
                                    Some(p) => format!("{}  ({})", n.name, p.name),
                                    None => format!("{}  ·  {}", n.name, n.capital),
                                };
                                if ui
                                    .add_enabled(
                                        !taken_other,
                                        egui::Button::new(RichText::new(txt).small().color(if mine { TEXT_HEAD } else { TEXT_BODY }))
                                            .fill(if mine {
                                                Color32::from_rgba_unmultiplied(146, 118, 58, 95)
                                            } else {
                                                PILL_BG
                                            })
                                            .stroke(Stroke::new(1.0, if mine { BRASS } else { EDGE_DIM })),
                                    )
                                    .clicked()
                                {
                                    claim_polity = Some(if mine { None } else { Some(n.index) });
                                }
                            }
                        }

                        ui.add_space(14.0);
                        if is_host {
                            if ui
                                .add_sized(
                                    [ui.available_width(), 36.0],
                                    egui::Button::new(RichText::new("▶  Start Multiplayer Match").strong().color(TEXT_HEAD))
                                        .fill(Color32::from_rgba_unmultiplied(148, 118, 56, 165))
                                        .stroke(Stroke::new(1.4, BRASS)),
                                )
                                .clicked()
                            {
                                start_match = true;
                            }
                        } else if let Some(me_pl) = lobby.players.iter().find(|p| Some(p.player_id) == my_pid) {
                            let lbl = if me_pl.ready { "Cancel Ready" } else { "Ready Up" };
                            if ui
                                .add_sized(
                                    [ui.available_width(), 34.0],
                                    egui::Button::new(RichText::new(lbl).strong().color(TEXT_HEAD))
                                        .fill(if me_pl.ready {
                                            Color32::from_rgba_unmultiplied(44, 92, 62, 210)
                                        } else {
                                            Color32::from_rgba_unmultiplied(148, 118, 56, 155)
                                        })
                                        .stroke(Stroke::new(1.2, if me_pl.ready { GOOD } else { BRASS })),
                                )
                                .clicked()
                            {
                                toggle_ready = Some(!me_pl.ready);
                            }
                        }
                    });
            });

        if let Some(txt) = copy_info {
            ctx.output_mut(|o| o.copied_text = txt);
            self.set_toast("Copied join info to clipboard", true);
        }
        if let Some(rules) = update_rules {
            if let NetSession::Host(h) = &mut self.net {
                h.update_rules(rules);
            }
        }
        if let Some(pol) = claim_polity {
            let res = match &mut self.net {
                NetSession::Host(h) => h.local_claim_polity(pol),
                NetSession::Client(cl) => cl.claim_polity(pol),
                NetSession::Offline => Ok(()),
            };
            if let Err(e) = res {
                self.set_toast(e, false);
            }
        }
        if let Some(rdy) = toggle_ready {
            if let NetSession::Client(cl) = &self.net {
                if let Err(e) = cl.set_ready(rdy) {
                    self.set_toast(e, false);
                }
            }
        }
        if start_match {
            let pending_save = self.mp.pending_host_save.take();
            if let NetSession::Host(h) = &mut self.net {
                if let Some((saved_state, saved_snap)) = pending_save {
                    self.era = saved_state.era;
                    self.theater = saved_state.theater;
                    self.campaign = saved_state.campaign;
                    self.snapshot = saved_snap.clone().unwrap_or_default();
                    self.pending_seed = saved_snap;
                } else {
                    let theater = h.lobby.rules.theater.clone();
                    let era = h.lobby.rules.era;
                    self.era = era;
                    self.theater = theater.clone();
                    self.campaign = Campaign::new(&self.world, era, &theater);
                    self.snapshot = FieldSnapshot::new();
                    self.pending_seed = None;
                }
                self.sim_clock.reset();
                self.alert_tracker.reset();
                match h.start_match(&mut self.campaign, &self.world, &self.snapshot) {
                    Ok(SessionPhase::Placement) => {
                        self.screen = Screen::Playing;
                        self.paused = true;
                        self.set_toast("Blind placement started — click Earth to pin your capital", true);
                    }
                    Ok(SessionPhase::Playing) => {
                        self.screen = Screen::Playing;
                        self.paused = h.pause.paused;
                        self.speed = h.lobby.active_speed;
                        self.player_idx = h.local_polity().unwrap_or(0);
                        self.needs_warmup = true;
                        self.ribbons_dirty = true;
                        self.set_toast("Match started — press Space to vote Resume", true);
                    }
                    Ok(_) => {}
                    Err(e) => self.set_toast(e, false),
                }
            }
        }
        if leave {
            self.leave_multiplayer_table();
        }
    }

    /// Compact floating Table Roster popover showing connected players, pause votes,
    /// disconnect status, and host AI Caretaker toggles.
    fn mp_roster_window(&mut self, ctx: &egui::Context) {
        if !self.mp.roster_open || !self.is_mp() {
            return;
        }
        let is_host = matches!(self.net, NetSession::Host(_));
        let mut toggle_caretaker: Option<(natural_frontiers::campaign::PlayerId, bool)> = None;
        let mut do_leave = false;
        let mut open = self.mp.roster_open;

        let (lobby_opt, pause_copy, join_info) = match &self.net {
            NetSession::Host(h) => (Some(h.lobby.clone()), h.pause.clone(), h.join_info().to_string()),
            NetSession::Client(cl) => (cl.lobby.clone(), cl.pause.clone(), cl.target_addr.clone()),
            NetSession::Offline => return,
        };

        egui::Window::new("Multiplayer Table")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::RIGHT_TOP, [-12.0, 52.0])
            .frame(
                egui::Frame::none()
                    .fill(CARD_BG)
                    .stroke(Stroke::new(1.1, BRASS_DIM))
                    .rounding(6.0)
                    .inner_margin(egui::Margin::same(10.0)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(270.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(short_join_info(&join_info)).small().monospace().color(BRASS))
                        .on_hover_text("Click Copy to share full invite ticket / address");
                    if ui.small_button("Copy").clicked() {
                        ctx.output_mut(|o| o.copied_text = join_info.clone());
                    }
                });
                if let Some(reason) = &pause_copy.reason {
                    ui.label(RichText::new(reason).small().color(WARN));
                }
                if let Some(g) = pause_copy.disconnect_grace_secs {
                    ui.label(RichText::new(format!("Disconnect grace: {:.0}s", g.ceil())).small().color(BAD));
                }
                ui.separator();
                if let Some(lobby) = lobby_opt {
                    for pl in &lobby.players {
                        let realm = pl
                            .claimed_polity
                            .map(|pid| self.campaign.polity_name(pid))
                            .unwrap_or("Spectator");
                        let voted = pause_copy.has_voted(pl.player_id);
                        ui.horizontal(|ui| {
                            let dot_col = if !pl.connected {
                                BAD
                            } else if pl.ai_caretaker {
                                WARN
                            } else {
                                GOOD
                            };
                            ui.label(RichText::new("●").color(dot_col));
                            ui.label(RichText::new(&pl.name).strong().color(TEXT_HEAD));
                            ui.label(RichText::new(format!("({realm})")).small().color(TEXT_DIM));
                            if voted {
                                ui.label(
                                    RichText::new(if pause_copy.paused { "▶" } else { "⏸" })
                                        .small()
                                        .color(GOOD),
                                );
                            }
                            if is_host && pl.player_id != HOST_PLAYER_ID {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let lbl = if pl.ai_caretaker { "AI On" } else { "AI Off" };
                                    if ui.small_button(lbl).clicked() {
                                        toggle_caretaker = Some((pl.player_id, !pl.ai_caretaker));
                                    }
                                });
                            }
                        });
                    }
                }
                ui.add_space(6.0);
                ui.separator();
                if ui.button(RichText::new("Leave Table").small().color(BAD)).clicked() {
                    do_leave = true;
                }
            });

        self.mp.roster_open = open;
        if let Some((pid, en)) = toggle_caretaker {
            if let NetSession::Host(h) = &mut self.net {
                h.set_ai_caretaker(pid, en, &mut self.campaign);
            }
        }
        if do_leave {
            self.leave_multiplayer_table();
        }
    }

    /// Floating Table Chat & Private Backroom DM drawer (with channel-scoped Map Ping trigger).
    fn mp_chat_window(&mut self, ctx: &egui::Context) {
        if !self.mp.chat_open || !self.is_mp() {
            return;
        }
        let (my_pid, lobby_opt, messages, pings): (
            Option<natural_frontiers::campaign::PlayerId>,
            Option<natural_frontiers::net::protocol::LobbySnapshot>,
            Vec<ChatMessage>,
            Vec<(MapPing, f32)>,
        ) = match &self.net {
            NetSession::Host(h) => (
                Some(HOST_PLAYER_ID),
                Some(h.lobby.clone()),
                h.chat_log.clone(),
                h.active_pings.clone(),
            ),
            NetSession::Client(cl) => (
                cl.my_player_id,
                cl.lobby.clone(),
                cl.chat_log.clone(),
                cl.active_pings.clone(),
            ),
            NetSession::Offline => return,
        };

        let mut open = self.mp.chat_open;
        let mut send_now = false;
        let mut jump_to: Option<(f32, f32)> = None;
        let mut new_channel: Option<ChatChannel> = None;

        egui::Window::new("Table & Backroom Dispatches")
            .open(&mut open)
            .collapsible(true)
            .resizable(true)
            .default_size([340.0, 290.0])
            .anchor(Align2::LEFT_BOTTOM, [12.0, -76.0])
            .frame(
                egui::Frame::none()
                    .fill(CARD_BG)
                    .stroke(Stroke::new(1.1, BRASS_DIM))
                    .rounding(6.0)
                    .inner_margin(egui::Margin::same(10.0)),
            )
            .show(ctx, |ui| {
                // Channel selector: Public Table + quick private 1-on-1 / multi-party chips.
                ui.horizontal_wrapped(|ui| {
                    let is_table = self.mp.chat_channel == ChatChannel::Table;
                    if ui
                        .selectable_label(is_table, RichText::new("Table (All)").small().strong())
                        .clicked()
                    {
                        new_channel = Some(ChatChannel::Table);
                    }
                    if let (Some(me), Some(lobby)) = (my_pid, &lobby_opt) {
                        for pl in &lobby.players {
                            if pl.player_id == me {
                                continue;
                            }
                            let in_priv = match &self.mp.chat_channel {
                                ChatChannel::Table => false,
                                ChatChannel::Private(ms) => ms.contains(&pl.player_id),
                            };
                            let lbl = format!("DM: {}", pl.name);
                            if ui
                                .selectable_label(
                                    in_priv,
                                    RichText::new(lbl)
                                        .small()
                                        .color(if in_priv { Color32::from_rgb(120, 232, 224) } else { TEXT_BODY }),
                                )
                                .on_hover_text("Click to toggle this player in a secret DM / coalition thread")
                                .clicked()
                            {
                                let mut next_members = match &self.mp.chat_channel {
                                    ChatChannel::Table => vec![me, pl.player_id],
                                    ChatChannel::Private(ms) => {
                                        let mut v = ms.clone();
                                        if let Some(pos) = v.iter().position(|&id| id == pl.player_id) {
                                            v.remove(pos);
                                        } else {
                                            v.push(pl.player_id);
                                        }
                                        if !v.contains(&me) {
                                            v.push(me);
                                        }
                                        v
                                    }
                                };
                                next_members.sort();
                                next_members.dedup();
                                if next_members.len() <= 1 {
                                    new_channel = Some(ChatChannel::Table);
                                } else {
                                    new_channel = Some(ChatChannel::Private(next_members));
                                }
                            }
                        }
                    }
                });

                // Unmistakable banner for private vs public channel.
                let is_private = matches!(self.mp.chat_channel, ChatChannel::Private(_));
                if is_private {
                    let names: Vec<String> = match (&self.mp.chat_channel, &lobby_opt) {
                        (ChatChannel::Private(ms), Some(l)) => ms
                            .iter()
                            .filter_map(|id| l.players.iter().find(|p| p.player_id == *id).map(|p| p.name.clone()))
                            .collect(),
                        _ => Vec::new(),
                    };
                    ui.label(
                        RichText::new(format!("PRIVATE THREAD: {}", names.join(", ")))
                            .small()
                            .strong()
                            .color(Color32::from_rgb(120, 232, 224)),
                    );
                }
                ui.separator();

                // Active channel pings (clickable camera jumps).
                let scoped_pings: Vec<&MapPing> = pings
                    .iter()
                    .map(|(p, _)| p)
                    .filter(|p| p.channel == self.mp.chat_channel)
                    .collect();
                if !scoped_pings.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for p in scoped_pings {
                            let tag = format!("◎ {}: {}", p.from_name, p.label);
                            if ui.small_button(RichText::new(tag).color(BRASS)).clicked() {
                                jump_to = Some((p.lat, p.lon));
                            }
                        }
                    });
                    ui.separator();
                }

                // Message feed filtered to the selected channel.
                let avail_h = (ui.available_height() - 36.0).max(90.0);
                egui::ScrollArea::vertical()
                    .id_source("mp_chat_feed")
                    .max_height(avail_h)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        let mut shown = 0usize;
                        for m in messages.iter().filter(|m| m.channel == self.mp.chat_channel) {
                            shown += 1;
                            let name_col = m
                                .from_polity
                                .and_then(|pid| self.campaign.polities.get(pid))
                                .map_or(TEXT_HEAD, |p| c32(lighten(p.color, 0.35), 1.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(format!("[D{:.0}]", m.sim_day)).small().monospace().color(TEXT_DIM));
                                ui.label(RichText::new(format!("{}:", m.from_name)).small().strong().color(name_col));
                                ui.label(RichText::new(&m.text).small().color(TEXT_BODY));
                            });
                        }
                        if shown == 0 {
                            ui.label(
                                RichText::new(if is_private {
                                    "No secret dispatches in this thread yet."
                                } else {
                                    "Table chat is quiet. Send a message or Alt+Click the globe to ping."
                                })
                                .small()
                                .color(TEXT_DIM),
                            );
                        }
                    });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let ping_on = self.mp.ping_mode;
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("◎")
                                    .strong()
                                    .color(if ping_on { Color32::from_rgb(16, 18, 24) } else { BRASS }),
                            )
                            .fill(if ping_on { BRASS } else { PILL_BG })
                            .stroke(Stroke::new(1.0, if ping_on { BRASS } else { EDGE_DIM })),
                        )
                        .on_hover_text("Click then click globe (or Alt+Click) to drop a scoped Map Ping")
                        .clicked()
                    {
                        self.mp.ping_mode = !self.mp.ping_mode;
                        if self.mp.ping_mode {
                            self.set_toast("Click the globe to drop a Map Ping for this channel", true);
                        }
                    }
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.mp.chat_draft)
                            .hint_text(if is_private { "Whisper..." } else { "Message table..." })
                            .desired_width((ui.available_width() - 56.0).max(80.0)),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        send_now = true;
                        resp.request_focus();
                    }
                    if ui.button("Send").clicked() {
                        send_now = true;
                    }
                });
            });

        self.mp.chat_open = open;
        if self.mp.chat_open {
            self.mp.chat_unread = 0;
        }
        if let Some(ch) = new_channel {
            self.mp.chat_channel = ch;
        }
        if let Some((la, lo)) = jump_to {
            self.focus_on(la, lo);
        }
        if send_now && !self.mp.chat_draft.trim().is_empty() {
            let text = std::mem::take(&mut self.mp.chat_draft);
            let ch = self.mp.chat_channel.clone();
            let day = self.campaign.sim_days as f32;
            let res = match &mut self.net {
                NetSession::Host(h) => {
                    h.local_send_chat(ch, text, day);
                    Ok(())
                }
                NetSession::Client(cl) => cl.send_chat(ch, text),
                NetSession::Offline => Ok(()),
            };
            if let Err(e) = res {
                self.set_toast(format!("Chat failed: {e}"), false);
            }
        }
    }

    /// Render active channel-scoped multiplayer Map Pings as pulsing concentric rings on the 3D globe.
    fn paint_mp_pings(&self, painter: &egui::Painter, rect: Rect) {
        let pings: &[(MapPing, f32)] = match &self.net {
            NetSession::Host(h) => &h.active_pings,
            NetSession::Client(cl) => &cl.active_pings,
            NetSession::Offline => return,
        };
        if pings.is_empty() {
            return;
        }
        let proj = self.camera.projector(rect);
        for (ping, age) in pings {
            let Some(sp) = self.screen_with(&proj, ping.lat, ping.lon) else { continue };
            let fade = (1.0 - (*age / MAP_PING_TTL_SECS)).clamp(0.0, 1.0);
            let is_priv = matches!(ping.channel, ChatChannel::Private(_));
            let base = if is_priv {
                Color32::from_rgb(100, 232, 224)
            } else {
                BRASS
            };
            let phase = (*age * 2.4).fract();
            let r_outer = 10.0 + phase * 26.0;
            let a_outer = ((1.0 - phase) * fade * 220.0) as u8;
            let a_inner = (fade * 235.0) as u8;
            painter.circle_stroke(
                sp,
                r_outer,
                Stroke::new(2.0, Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a_outer)),
            );
            painter.circle_stroke(
                sp,
                6.5,
                Stroke::new(1.8, Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a_inner)),
            );
            painter.circle_filled(
                sp,
                3.0,
                Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a_inner),
            );
            let tag = if is_priv {
                format!("[DM] {}: {}", ping.from_name, ping.label)
            } else {
                format!("{}: {}", ping.from_name, ping.label)
            };
            painter.text(
                sp + egui::vec2(10.0, -8.0),
                Align2::LEFT_BOTTOM,
                tag,
                FontId::proportional(self.settings.ui_pt(11.5)),
                Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a_inner),
            );
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let now = Instant::now();
        let frame_dt = (now - self.last_frame).as_secs_f32();
        let real_dt = frame_dt.min(0.1);
        self.last_frame = now;
        self.frame_time += (frame_dt.min(0.5) - self.frame_time) * 0.05;
        self.sync_theme_if_needed(ctx);
        self.handle_screenshots(ctx);
        self.handle_keys(ctx);
        if let Some(gl) = frame.gl().cloned() {
            let t = Instant::now();
            self.gpu_frame(&gl, real_dt);
            self.gpu_ms += (t.elapsed().as_secs_f32() * 1000.0 - self.gpu_ms) * 0.1;
        }
        self.step_camera_focus(real_dt);
        if self.screen == Screen::Playing {
            self.ingest_alerts(real_dt);
        }

        self.update_music(real_dt);
        if self.screen == Screen::Lobby {
            self.lobby_panel(ctx);
            self.central_start_preview(ctx);
            self.mp_chat_window(ctx);
            self.settings_window(ctx);
            self.debug_panel(ctx);
            ctx.request_repaint_after(Duration::from_millis(33));
            return;
        }
        if self.screen == Screen::Start {
            self.start_screen_panel(ctx);
            self.central_start_preview(ctx);
            self.settings_window(ctx);
            self.debug_panel(ctx);
            self.autoshot(ctx);
            if self.bloom_left == 0 && self.hud.camera_target.is_none() && self.hud.camera_dist_target.is_none() {
                ctx.request_repaint_after(Duration::from_millis(33));
            } else {
                ctx.request_repaint();
            }
            return;
        }

        // Keep the selection valid (units die, merge, cities flip).
        let human = self.campaign.live_player();
        match &self.selection {
            Selection::Army(id) if self.campaign.army(*id).is_none() => self.selection = Selection::None,
            Selection::Fleet(id) if self.campaign.fleet(*id).is_none() => self.selection = Selection::None,
            Selection::Scout(id) if self.campaign.scout(*id).is_none() => self.selection = Selection::None,
            Selection::Contact(id) if !self.campaign.ghost_contacts().any(|g| g.entity_id == *id) => self.selection = Selection::None,
            Selection::Group(units) => {
                let alive: Vec<PursuitTarget> = units
                    .iter()
                    .copied()
                    .filter(|&u| self.campaign.target_info(u).is_some_and(|i| human == Some(i.0)))
                    .collect();
                if alive.len() != units.len() {
                    self.selection = Selection::from_units(alive);
                    self.ribbons_dirty = true;
                }
            }
            _ => {}
        }
        // A selected rival unit that slips into the fog is lost from view.
        if let Some(unit) = self.selection.unit() {
            if self.campaign.target_info(unit).is_some_and(|i| human != Some(i.0)) && !self.campaign.target_visible(unit) {
                self.selection = Selection::None;
                self.ribbons_dirty = true;
            }
        }
        self.top_bar(ctx);
        self.central(ctx);
        if !self.hud.summary.open {
            self.outliner_panel(ctx);
            self.inspector_card(ctx);
            self.command_dock(ctx);
            self.event_ticker(ctx);
            self.war_room(ctx);
            self.map_layers_bar(ctx);
            self.ledger_window(ctx);
            self.tech_window(ctx);
            self.treaty_window(ctx);
            self.supremacy_banner(ctx);
        }
        self.campaign_banners(ctx);
        self.mp_roster_window(ctx);
        self.mp_chat_window(ctx);
        self.settings_window(ctx);
        self.debug_panel(ctx);
        if let Some((after, false)) = self.auto_report {
            if self.bloom_left == 0 && self.start.elapsed().as_secs_f32() >= after {
                self.auto_report = Some((after, true));
                self.request_report(ctx);
            }
        }
        self.telemetry_frame();
        self.autoshot(ctx);
        if (self.paused || self.campaign.awaiting_capital || self.campaign.game_over.is_some()) && self.bloom_left == 0 {
            // Keep lane pulses and sea sheen animating, at a gentler rate.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(p) = self.pending_report.take() {
            self.finish_report(p, None);
        }
        self.log_event("exit", json!({ "day": self.campaign.sim_days }));
        self.write_live_state();
        if let (Some(gl), Ok(g)) = (gl, self.gpu.lock()) {
            g.sim.destroy(gl);
            g.globe.destroy(gl);
        }
    }
}

/// Start the score unless disabled (`NF_MUSIC=0`) or running an automated capture.
fn start_music(volume: f32, muted: bool) -> Option<MusicPlayer> {
    let off = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty() && v != "0");
    if std::env::var("NF_MUSIC").is_ok_and(|v| v == "0") || off("NF_SCREENSHOT") || off("NF_AUTO_REPORT") {
        return None;
    }
    MusicPlayer::start(&assets_dir().join("music"), volume, muted)
}

fn assets_dir() -> PathBuf {
    let local = Path::new("assets");
    if local.join("music").exists() {
        return local.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn data_dir() -> PathBuf {
    let local = Path::new("data");
    if local.join("continuum.bin").exists() {
        return local.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("data")
}

/// `--load <path>` (or `--load=<path>`), else `NF_LOAD=<path>`.
fn unit_kind_of(u: PursuitTarget) -> UnitKind {
    match u {
        PursuitTarget::Army(_) => UnitKind::Army,
        PursuitTarget::Fleet(_) => UnitKind::Fleet,
        PursuitTarget::Scout(_) => UnitKind::Scout,
    }
}

fn summarize_unit_counts(units: &[PursuitTarget]) -> String {
    let mut armies = 0usize;
    let mut fleets = 0usize;
    let mut scouts = 0usize;
    for &u in units {
        match u {
            PursuitTarget::Army(_) => armies += 1,
            PursuitTarget::Fleet(_) => fleets += 1,
            PursuitTarget::Scout(_) => scouts += 1,
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if armies > 0 {
        parts.push(format!("{armies} {}", if armies == 1 { "Army" } else { "Armies" }));
    }
    if fleets > 0 {
        parts.push(format!("{fleets} {}", if fleets == 1 { "Fleet" } else { "Fleets" }));
    }
    if scouts > 0 {
        parts.push(format!("{scouts} {}", if scouts == 1 { "Scout" } else { "Scouts" }));
    }
    if parts.is_empty() {
        "0 Units".to_string()
    } else {
        parts.join(", ")
    }
}

fn fan_grid_cluster(badges: &mut [UnitBadge], cluster: &[usize], centroid: Pos2) {
    let k = cluster.len();
    let cols = k.min(3);
    let rows = (k + cols - 1) / cols;
    let step_x = 34.0;
    let step_y = 27.0;
    for (slot, &idx) in cluster.iter().enumerate() {
        let row = slot / cols;
        let col = slot % cols;
        let row_len = if row + 1 == rows && k % cols != 0 { k % cols } else { cols };
        let x = (col as f32 - (row_len as f32 - 1.0) * 0.5) * step_x;
        let y = (row as f32 - (rows as f32 - 1.0) * 0.5) * step_y;
        badges[idx].pos = centroid + egui::vec2(x, y);
        badges[idx].fanned = true;
    }
}

fn co_moving_stack(a: &UnitBadge, b: &UnitBadge) -> bool {
    if !a.moving || !b.moving || a.owner != b.owner || a.anchor.distance(b.anchor) >= 10.0 {
        return false;
    }
    if a.vel_km_per_day < 1.0 && b.vel_km_per_day < 1.0 {
        return true;
    }
    if a.vel_km_per_day < 1.0 || b.vel_km_per_day < 1.0 {
        return false;
    }
    let v_min = a.vel_km_per_day.min(b.vel_km_per_day);
    let v_max = a.vel_km_per_day.max(b.vel_km_per_day);
    v_min >= 0.95 * v_max && (a.vel_bearing - b.vel_bearing).cos() >= 0.965
}

fn layout_unit_badges(badges: &mut [UnitBadge], sites: &[Pos2], me: usize) {
    badges.sort_by_key(|b| (b.owner != me, b.owner, b.kind, b.id));
    let n = badges.len();

    // Pass 1: Stationary units cluster around shared spots / cities / ports and separate cleanly.
    let mut visited = vec![false; n];
    for i in 0..n {
        if visited[i] || badges[i].moving {
            continue;
        }
        let mut cluster = vec![i];
        visited[i] = true;
        let mut head = 0;
        while head < cluster.len() {
            let u = cluster[head];
            head += 1;
            for j in 0..n {
                if !visited[j] && !badges[j].moving && badges[u].anchor.distance(badges[j].anchor) < 28.0 {
                    visited[j] = true;
                    cluster.push(j);
                }
            }
        }
        if cluster.len() == 1 {
            let b = &mut badges[cluster[0]];
            if let Some(site) = sites.iter().copied().find(|s| s.distance(b.anchor) < 15.0) {
                let dir = b.anchor - site;
                let off = if dir.length_sq() > 9.0 {
                    dir.normalized() * 24.0
                } else {
                    egui::vec2(23.0, -10.0)
                };
                b.pos = site + off;
                b.fanned = true;
            }
            continue;
        }

        cluster.sort_unstable();
        let mut sum = Vec2::ZERO;
        for &idx in &cluster {
            sum += badges[idx].anchor.to_vec2();
        }
        let centroid = (sum / cluster.len() as f32).to_pos2();
        let near_site = sites
            .iter()
            .copied()
            .min_by(|a, b| a.distance(centroid).total_cmp(&b.distance(centroid)))
            .filter(|s| s.distance(centroid) < 24.0);

        let k = cluster.len();
        if let Some(site) = near_site {
            // Fan cleanly in a ring around the city/port so the site dot & siege ring stay wide open.
            let radius = (28.0 + (k.saturating_sub(4) as f32) * 4.5).min(46.0);
            for (slot, &idx) in cluster.iter().enumerate() {
                let angle = -std::f32::consts::FRAC_PI_4 + (slot as f32 / k as f32) * std::f32::consts::TAU;
                badges[idx].pos = site + egui::vec2(angle.cos() * radius, angle.sin() * radius);
                badges[idx].fanned = true;
            }
        } else {
            fan_grid_cluster(badges, &cluster, centroid);
        }
    }

    // Final pairwise separation among stationary units so adjacent stationary clusters
    // never overlap, while moving units glide past at true speed without dragging anything.
    let min_x = 34.0_f32;
    let min_y = 26.0_f32;
    for _ in 0..6 {
        let mut moved = false;
        for i in 0..n {
            if badges[i].moving {
                continue;
            }
            for j in (i + 1)..n {
                if badges[j].moving {
                    continue;
                }
                let delta = badges[j].pos - badges[i].pos;
                let ox = min_x - delta.x.abs();
                let oy = min_y - delta.y.abs();
                if ox > 0.0 && oy > 0.0 {
                    let push = if ox < oy {
                        let s = if delta.x >= 0.0 { 1.0 } else { -1.0 };
                        egui::vec2(s * (ox * 0.5 + 0.5), 0.0)
                    } else {
                        let s = if delta.y >= 0.0 { 1.0 } else { -1.0 };
                        egui::vec2(0.0, s * (oy * 0.5 + 0.5))
                    };
                    badges[i].pos -= push;
                    badges[j].pos += push;
                    badges[i].fanned = true;
                    badges[j].fanned = true;
                    moved = true;
                }
            }
        }
        if !moved {
            break;
        }
    }

    // Pass 2: Moving units stay at their true anchor, except tight same-owner stacks
    // traveling together at matching speed and heading (whose centroid moves at 1x speed).
    for i in 0..n {
        if visited[i] || !badges[i].moving {
            continue;
        }
        let mut cluster = vec![i];
        visited[i] = true;
        let mut head = 0;
        while head < cluster.len() {
            let u = cluster[head];
            head += 1;
            for j in 0..n {
                if !visited[j] && co_moving_stack(&badges[u], &badges[j]) {
                    visited[j] = true;
                    cluster.push(j);
                }
            }
        }
        if cluster.len() >= 2 {
            cluster.sort_unstable();
            let mut sum = Vec2::ZERO;
            for &idx in &cluster {
                sum += badges[idx].anchor.to_vec2();
            }
            let centroid = (sum / cluster.len() as f32).to_pos2();
            fan_grid_cluster(badges, &cluster, centroid);
        }
    }
}

fn load_arg() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--load" {
            return args.next().map(PathBuf::from);
        }
        if let Some(p) = a.strip_prefix("--load=") {
            return Some(PathBuf::from(p));
        }
    }
    std::env::var("NF_LOAD").ok().filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn main() -> eframe::Result<()> {
    let load = load_arg();
    let dir = data_dir();
    let world = ContinuumWorld::load_dir(&dir).unwrap_or_else(|e| {
        eprintln!("Could not load Earth data from {}: {e}", dir.display());
        eprintln!("Bake it first:");
        eprintln!("    uv run scripts/bake_world.py       # downloads ETOPO + Natural Earth, writes overlays.bin");
        eprintln!("    uv run scripts/bake_continuum.py   # writes data/continuum.bin");
        std::process::exit(1);
    });
    let t_visual = Instant::now();
    let visual = match VisualAtlas::load(&dir.join("visual_4k.bin")) {
        Ok(a) => {
            eprintln!(
                "4K visual relief: {}x{} atlas loaded in {:.0} ms",
                a.width,
                a.height,
                t_visual.elapsed().as_secs_f64() * 1000.0
            );
            Some(a)
        }
        Err(e) => {
            eprintln!("Note: 4K visual relief unavailable ({e}); rendering the 0.25 deg map.");
            eprintln!("      Bake it with `uv run scripts/bake_continuum.py --visual-only` for razor-sharp close-ups.");
            None
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Natural Frontiers")
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([1024.0, 660.0]),
        depth_buffer: 24,
        multisampling: 4,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Natural Frontiers",
        options,
        Box::new(move |cc| {
            let app = App::new(cc, world, visual, load).map_err(|e| format!("GPU init failed: {e}"))?;
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fleet_badge(id: u32, owner: usize, x: f32, y: f32, moving: bool, speed: f32, bearing: f32) -> UnitBadge {
        let p = egui::pos2(x, y);
        UnitBadge {
            unit: PursuitTarget::Fleet(id),
            owner,
            kind: UnitKind::Fleet,
            id,
            anchor: p,
            pos: p,
            fanned: false,
            moving,
            vel_km_per_day: speed,
            vel_bearing: bearing,
        }
    }

    #[test]
    fn moving_ship_passing_stationary_allied_ship_has_no_slowdown_or_drag() {
        for step in -40..=40 {
            let px = 200.0 + step as f32;
            let mut badges = vec![
                fleet_badge(1, 0, px, 200.0, true, 160.0, 0.5),
                fleet_badge(2, 1, 200.0, 200.0, false, 0.0, 0.0),
            ];
            layout_unit_badges(&mut badges, &[], 0);
            let mine = badges.iter().find(|b| b.id == 1).unwrap();
            let ally = badges.iter().find(|b| b.id == 2).unwrap();
            assert_eq!(mine.pos, mine.anchor, "moving player ship dragged at step {step}");
            assert!(!mine.fanned, "moving player ship should not fan at step {step}");
            assert_eq!(ally.pos, ally.anchor, "stationary allied ship dragged at step {step}");
            assert!(!ally.fanned);
        }
    }

    #[test]
    fn moving_ship_passing_moving_allied_ship_has_no_drag() {
        let mut badges = vec![
            fleet_badge(1, 0, 200.0, 200.0, true, 160.0, 1.0),
            fleet_badge(2, 1, 202.0, 200.0, true, 160.0, 1.0),
        ];
        layout_unit_badges(&mut badges, &[], 0);
        for b in &badges {
            assert_eq!(b.pos, b.anchor);
            assert!(!b.fanned);
        }
    }

    #[test]
    fn co_moving_same_owner_stack_fans_without_slowdown() {
        let mut t0 = vec![
            fleet_badge(1, 0, 100.0, 200.0, true, 160.0, 0.0),
            fleet_badge(2, 0, 100.0, 200.0, true, 160.0, 0.0),
        ];
        let mut t1 = vec![
            fleet_badge(1, 0, 125.0, 200.0, true, 160.0, 0.0),
            fleet_badge(2, 0, 125.0, 200.0, true, 160.0, 0.0),
        ];
        layout_unit_badges(&mut t0, &[], 0);
        layout_unit_badges(&mut t1, &[], 0);
        assert!(t0[0].pos.distance(t0[1].pos) >= 33.0, "co-moving stack should fan cleanly");
        assert!((t1[0].pos.x - t0[0].pos.x - 25.0).abs() < 1e-4, "co-moving stack moves at 1x speed");
        assert!((t1[1].pos.x - t0[1].pos.x - 25.0).abs() < 1e-4);
    }

    #[test]
    fn faster_own_ship_overtaking_slower_own_ship_has_no_drag() {
        let mut badges = vec![
            fleet_badge(1, 0, 200.0, 200.0, true, 160.0, 0.0),
            fleet_badge(2, 0, 204.0, 200.0, true, 125.0, 0.0),
        ];
        layout_unit_badges(&mut badges, &[], 0);
        for b in &badges {
            assert_eq!(b.pos, b.anchor);
            assert!(!b.fanned);
        }
    }

    #[test]
    fn stationary_stacked_ships_and_port_still_fan_cleanly() {
        let port = egui::pos2(200.0, 200.0);
        let mut badges = vec![
            fleet_badge(1, 0, 200.0, 200.0, false, 0.0, 0.0),
            fleet_badge(2, 1, 204.0, 200.0, false, 0.0, 0.0),
        ];
        layout_unit_badges(&mut badges, &[port], 0);
        assert!(badges[0].pos.distance(port) >= 24.0);
        assert!(badges[1].pos.distance(port) >= 24.0);
        assert!(badges[0].pos.distance(badges[1].pos) >= 26.0);
    }
}
