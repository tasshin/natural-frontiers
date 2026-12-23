//! Interactive step-by-step tutorial state machine, objective detection,
//! UI callout targets, and dynamic globe beacons for Natural Frontiers.
//!
//! Designed around progressive disclosure: four short acts teaching one
//! concept and one concrete action at a time inside the calm Central
//! Mediterranean `Tutorial` theater.

use crate::campaign::Campaign;
use crate::continuum::great_circle_km;

/// Seconds to display the green completion checkmark before auto-advancing.
pub const STEP_ADVANCE_DELAY_SECS: f32 = 0.85;

/// Broad chapter grouping for the tutorial's progress header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialAct {
    LivingMap,
    Growth,
    SeaAndIntel,
    StatecraftAndWar,
}

impl TutorialAct {
    pub fn numeral(self) -> &'static str {
        match self {
            Self::LivingMap => "Act I",
            Self::Growth => "Act II",
            Self::SeaAndIntel => "Act III",
            Self::StatecraftAndWar => "Act IV",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::LivingMap => "The Living Map",
            Self::Growth => "Growth & Infrastructure",
            Self::SeaAndIntel => "Sea Power & Intelligence",
            Self::StatecraftAndWar => "Statecraft, War & Victory",
        }
    }
}

/// Ordered tutorial lessons. Every step teaches a single mechanic and waits
/// for one clear player action (with Skip always available).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TutorialStep {
    SurveyMap,
    UnpauseTime,
    InspectCapital,
    UpgradeCity,
    FoundCity,
    BuildRoad,
    StartResearch,
    SailFleet,
    BuildFleet,
    RaiseScout,
    MarchArmy,
    ForgeAlliance,
    WarAndCapture,
    PeaceAndVictory,
}

impl TutorialStep {
    pub const ALL: [TutorialStep; 14] = [
        Self::SurveyMap,
        Self::UnpauseTime,
        Self::InspectCapital,
        Self::UpgradeCity,
        Self::FoundCity,
        Self::BuildRoad,
        Self::StartResearch,
        Self::SailFleet,
        Self::BuildFleet,
        Self::RaiseScout,
        Self::MarchArmy,
        Self::ForgeAlliance,
        Self::WarAndCapture,
        Self::PeaceAndVictory,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL[idx.min(Self::ALL.len() - 1)]
    }

    pub fn act(self) -> TutorialAct {
        match self {
            Self::SurveyMap | Self::UnpauseTime | Self::InspectCapital => TutorialAct::LivingMap,
            Self::UpgradeCity | Self::FoundCity | Self::BuildRoad | Self::StartResearch => TutorialAct::Growth,
            Self::SailFleet | Self::BuildFleet | Self::RaiseScout => TutorialAct::SeaAndIntel,
            Self::MarchArmy | Self::ForgeAlliance | Self::WarAndCapture | Self::PeaceAndVictory => {
                TutorialAct::StatecraftAndWar
            }
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::SurveyMap => "Survey Your Frontier",
            Self::UnpauseTime => "Start the Clock",
            Self::InspectCapital => "Inspect Your Capital",
            Self::UpgradeCity => "Construct a Building",
            Self::FoundCity => "Found a New City",
            Self::BuildRoad => "Build a Highway",
            Self::StartResearch => "Chart Your Research",
            Self::SailFleet => "Project Sea Control",
            Self::BuildFleet => "Lay Down a Squadron",
            Self::RaiseScout => "Pierce the Fog of War",
            Self::MarchArmy => "March & Manage Supply",
            Self::ForgeAlliance => "Forge an Alliance",
            Self::WarAndCapture => "Declare War & Take Palermo",
            Self::PeaceAndVictory => "Peace Terms & Supremacy",
        }
    }

    pub fn body(self) -> &'static str {
        match self {
            Self::SurveyMap => {
                "Influence flows like a fluid across plains and rivers, stalling against mountain chains like the Alps. Drag the globe to pan and scroll to zoom."
            }
            Self::UnpauseTime => {
                "Campaigns start paused so you can plan calmly. Unpause time to watch your crimson borders breathe, harvest income flow in, and sea lanes pulse."
            }
            Self::InspectCapital => {
                "Cities pump influence into the countryside and anchor your harvest and manpower basin. Click Rome to inspect its stats and building slots."
            }
            Self::UpgradeCity => {
                "Cities hold limited building slots (capitals get one extra). A Granary boosts harvest and levies; a University accelerates research."
            }
            Self::FoundCity => {
                "You can settle fertile land where you hold at least 16% influence. Selecting City [2] reveals the arability map—bright green marks prime soil, and coastal sites double as ports."
            }
            Self::BuildRoad => {
                "Highways double march speed and pull influence along the corridor. Select Road [6], click one of your cities, then click a second city to link them."
            }
            Self::StartResearch => {
                "Research unlocks stronger fleets, railways, wider sightlines, and faster orders across six branches. Universities and patronage speed up breakthroughs."
            }
            Self::SailFleet => {
                "Ports automatically weave shipping lanes that earn maritime trade—unless rival sea control chokes them. Fleets project blue sea control and guard sea lanes."
            }
            Self::BuildFleet => {
                "Building a squadron crews 4k coastal sailors and occupies a port's shipyard while under construction. Fleets also escort amphibious convoys and blockade enemy ports."
            }
            Self::RaiseScout => {
                "Enemy forces hide outside live vision, leaving fading last-seen ghosts. Fast Scouts ride overland or launch dispatch boats from any coast, seeing farther from high ground."
            }
            Self::MarchArmy => {
                "Armies project mobile influence as they march. Watch their rim: white means Supplied (reinforcing on ≥25% friendly fluid), amber is Strained, and red means Cut off."
            }
            Self::ForgeAlliance => {
                "Allies share live vision, supply lines, and maritime trade lanes. Greece across the Adriatic is cordial toward Rome and ready to sign a pact."
            }
            Self::WarAndCapture => {
                "Declare war in Diplomacy [D] (two clicks confirm), then right-click Palermo in Sicily with an army—it embarks automatically from a friendly port. Overwhelm local influence to capture it."
            }
            Self::PeaceAndVictory => {
                "Captured cities start restless until garrisoned or settled. Open Diplomacy [D] → Terms beside Carthage to negotiate using War Score—or conquer on! After Day 365, holding 45% of world power for 240 days wins by Supremacy."
            }
        }
    }

    pub fn objective(&self, campaign: &Campaign, player: usize) -> &'static str {
        match self {
            Self::SurveyMap => "Left-drag to turn the globe or scroll to zoom.",
            Self::UnpauseTime => "Press Space (or click Play above) and let a couple of days pass.",
            Self::InspectCapital => "Left-click Rome (or any of your cities) on the globe.",
            Self::UpgradeCity => "Start any building in a city (from the inspector or Cities [B]).",
            Self::FoundCity => "Select City [2] and click fertile green land (try the Po Valley).",
            Self::BuildRoad => "Select Road [6], click Rome, then click Naples or Ravenna.",
            Self::StartResearch => "Open Research [T] and pick any technology to study.",
            Self::SailFleet => "Select Classis Tyrrhena and right-click water toward Sicily.",
            Self::BuildFleet => "Select Fleet [4] and click a highlighted coastal port (Naples or Ostia).",
            Self::RaiseScout => "Select Scout [5] and click Naples or Rome to raise scouts.",
            Self::MarchArmy => "Select Legio I Italica (or raise a corps with [3]) and right-click southern Italy.",
            Self::ForgeAlliance => "Open Diplomacy [D] and propose an Alliance with Greece.",
            Self::WarAndCapture => {
                let at_war = !campaign.enemies_of(player).is_empty();
                if at_war {
                    "Right-click Palermo in Sicily with your army and capture it."
                } else {
                    "Open Diplomacy [D] and declare War on Carthage (click twice)."
                }
            }
            Self::PeaceAndVictory => {
                if !campaign.enemies_of(player).is_empty() {
                    "Open Diplomacy [D] → Terms to inspect War Score, or finish the tutorial."
                } else {
                    "You are ready to command! Keep playing freely or return to the Start Screen."
                }
            }
        }
    }

    pub fn tip(self) -> Option<&'static str> {
        match self {
            Self::SurveyMap => Some("Tip: Short clicks never spin the globe; press F1 anytime for every shortcut."),
            Self::UnpauseTime => Some("Tip: Use + and - (or click 1x / 2x / 4x) to change game speed."),
            Self::InspectCapital => Some("Tip: Hover Treasury and Levies in the top bar for live economic breakdowns."),
            Self::UpgradeCity => Some("Tip: Press [B] for the Cities ledger to manage upgrades across your whole realm."),
            Self::FoundCity => Some("Tip: Watch the bright outline—that marks land with ≥16% friendly influence."),
            Self::BuildRoad => Some("Tip: Press Esc anytime to return from a build tool to Command mode."),
            Self::StartResearch => Some("Tip: Research patronage in the Research window converts gold into faster tech."),
            Self::SailFleet => Some("Tip: Toggle the Sea and Lanes buttons in the bottom-right strip to inspect sea control."),
            Self::BuildFleet => Some("Tip: Fleets only refit within 300 km of a friendly port."),
            Self::RaiseScout => Some("Tip: Right-click your scouts toward Sicily or Tunisia to uncover Carthage's forces."),
            Self::MarchArmy => Some("Tip: Hold Shift while right-clicking to force an overland march instead of embarking."),
            Self::ForgeAlliance => Some("Tip: Press [G] to open the Relations web and view friendships and rivalries at a glance."),
            Self::WarAndCapture => Some("Tip: Escort embarked convoys with your fleet so enemy ships cannot intercept them."),
            Self::PeaceAndVictory => Some("Tip: Press [L] for the Ledger to track Great Powers, Trade, and your Chronicle."),
        }
    }
}

/// Which HUD widget should display a pulsing brass callout frame for the current step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialUiTarget {
    None,
    PlayButton,
    CitiesButton,
    ResearchPill,
    DiplomacyButton,
    /// Index into the command dock (`0=Command, 1=City, 2=Army, 3=Fleet, 4=Scout, 5=Road`).
    DockTool(usize),
}

/// A pulsing compass beacon painted directly on the globe for the current step.
#[derive(Clone, Debug, PartialEq)]
pub struct TutorialGlobeBeacon {
    pub lat_rad: f32,
    pub lon_rad: f32,
    pub label: String,
    /// Optional focus distance when the user clicks "Show me".
    pub focus_dist: f32,
}

/// Live UI and camera signals passed into [`TutorialState::evaluate`] each frame.
#[derive(Clone, Copy, Debug)]
pub struct TutorialFrameSignals {
    pub paused: bool,
    pub camera_lat: f32,
    pub camera_lon: f32,
    pub camera_dist: f32,
    pub selected_own_city: bool,
    pub treaty_window_open: bool,
    pub dt_secs: f32,
}

/// Outcome of a single tutorial evaluation tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TutorialTick {
    Idle,
    /// Current step just satisfied its objective (play checkmark celebration).
    StepCompleted(TutorialStep),
    /// Celebratory beat ended and the tutorial advanced to a new step.
    AdvancedTo(TutorialStep),
}

/// Persistent session state for the active interactive tutorial.
#[derive(Clone, Debug)]
pub struct TutorialState {
    pub active: bool,
    pub step_idx: usize,
    pub completed_mask: u32,
    pub collapsed: bool,
    /// Countdown after an objective completes before auto-advancing.
    pub advance_delay: Option<f32>,
    /// True once the player explicitly finishes or dismisses the final step.
    pub graduated: bool,

    // Baseline snapshots taken when the tutorial begins (for clean delta checks).
    init_cam_lat: f32,
    init_cam_lon: f32,
    init_cam_dist: f32,
    init_cities: usize,
    init_roads: usize,
    init_techs: usize,
    init_fleets: usize,
    init_scouts: usize,
    init_armies: usize,
    init_captures: u32,
    init_fleet_pos: Option<(f32, f32)>,
    init_army_pos: Option<(f32, f32)>,
    saw_treaty_window: bool,
}

impl Default for TutorialState {
    fn default() -> Self {
        Self {
            active: false,
            step_idx: 0,
            completed_mask: 0,
            collapsed: false,
            advance_delay: None,
            graduated: false,
            init_cam_lat: 0.0,
            init_cam_lon: 0.0,
            init_cam_dist: 1.85,
            init_cities: 0,
            init_roads: 0,
            init_techs: 0,
            init_fleets: 0,
            init_scouts: 0,
            init_armies: 0,
            init_captures: 0,
            init_fleet_pos: None,
            init_army_pos: None,
            saw_treaty_window: false,
        }
    }
}

impl TutorialState {
    /// Start a fresh tutorial from Step 1, capturing baseline counts from `campaign`.
    pub fn start(campaign: &Campaign, cam_lat: f32, cam_lon: f32, cam_dist: f32) -> Self {
        let me = campaign.player_id();
        let init_cities = campaign.cities.iter().filter(|c| c.owner == me).count();
        let init_roads = campaign.roads.len();
        let init_techs = campaign.polities.get(me).map_or(0, |p| p.tech.unlocked.len());
        let init_fleets = campaign.fleets.iter().filter(|f| f.owner == me).count();
        let init_scouts = campaign.scouts.iter().filter(|s| s.owner == me).count();
        let init_armies = campaign.armies.iter().filter(|a| a.owner == me).count();
        let init_captures = campaign
            .polities
            .get(me)
            .map_or(0, |p| p.stats.cities_captured + p.stats.ports_captured);
        let init_fleet_pos = campaign.fleets.iter().find(|f| f.owner == me).map(|f| (f.lat, f.lon));
        let init_army_pos = campaign.armies.iter().find(|a| a.owner == me).map(|a| (a.lat, a.lon));

        Self {
            active: true,
            step_idx: 0,
            completed_mask: 0,
            collapsed: false,
            advance_delay: None,
            graduated: false,
            init_cam_lat: cam_lat,
            init_cam_lon: cam_lon,
            init_cam_dist: cam_dist,
            init_cities,
            init_roads,
            init_techs,
            init_fleets,
            init_scouts,
            init_armies,
            init_captures,
            init_fleet_pos,
            init_army_pos,
            saw_treaty_window: false,
        }
    }

    pub fn current_step(&self) -> TutorialStep {
        TutorialStep::from_index(self.step_idx)
    }

    pub fn total_steps(&self) -> usize {
        TutorialStep::ALL.len()
    }

    pub fn is_step_completed(&self, step: TutorialStep) -> bool {
        (self.completed_mask & (1u32 << step.index())) != 0
    }

    fn mark_completed(&mut self, step: TutorialStep) {
        self.completed_mask |= 1u32 << step.index();
    }

    pub fn is_final_step(&self) -> bool {
        self.step_idx + 1 >= TutorialStep::ALL.len()
    }

    /// Skip the current step (or graduate on the final step).
    pub fn skip_step(&mut self) {
        if !self.active {
            return;
        }
        self.advance_delay = None;
        if self.is_final_step() {
            self.finish();
        } else {
            self.step_idx += 1;
        }
    }

    /// Return to the previous step for review.
    pub fn prev_step(&mut self) {
        if !self.active || self.step_idx == 0 {
            return;
        }
        self.advance_delay = None;
        self.step_idx -= 1;
    }

    /// Jump directly to a given step index (clamped; used by headless captures / tests).
    pub fn jump_to(&mut self, idx: usize) {
        self.step_idx = idx.min(TutorialStep::ALL.len() - 1);
        self.advance_delay = None;
    }

    /// Conclude the tutorial and hand full free play to the user.
    pub fn finish(&mut self) {
        self.mark_completed(TutorialStep::PeaceAndVictory);
        self.active = false;
        self.graduated = true;
        self.advance_delay = None;
    }

    /// Dismiss the tutorial panel without graduating.
    pub fn dismiss(&mut self) {
        self.active = false;
        self.advance_delay = None;
    }

    /// Which HUD control should pulse for the current step.
    pub fn ui_target(&self, campaign: &Campaign) -> TutorialUiTarget {
        if !self.active || self.collapsed || self.advance_delay.is_some() {
            return TutorialUiTarget::None;
        }
        let me = campaign.player_id();
        match self.current_step() {
            TutorialStep::SurveyMap => TutorialUiTarget::None,
            TutorialStep::UnpauseTime => TutorialUiTarget::PlayButton,
            TutorialStep::InspectCapital => TutorialUiTarget::None,
            TutorialStep::UpgradeCity => TutorialUiTarget::CitiesButton,
            TutorialStep::FoundCity => TutorialUiTarget::DockTool(1),
            TutorialStep::BuildRoad => TutorialUiTarget::DockTool(5),
            TutorialStep::StartResearch => TutorialUiTarget::ResearchPill,
            TutorialStep::SailFleet => TutorialUiTarget::None,
            TutorialStep::BuildFleet => TutorialUiTarget::DockTool(3),
            TutorialStep::RaiseScout => TutorialUiTarget::DockTool(4),
            TutorialStep::MarchArmy => TutorialUiTarget::None,
            TutorialStep::ForgeAlliance => TutorialUiTarget::DiplomacyButton,
            TutorialStep::WarAndCapture => {
                if campaign.enemies_of(me).is_empty() {
                    TutorialUiTarget::DiplomacyButton
                } else {
                    TutorialUiTarget::None
                }
            }
            TutorialStep::PeaceAndVictory => {
                if !campaign.enemies_of(me).is_empty() && !self.saw_treaty_window {
                    TutorialUiTarget::DiplomacyButton
                } else {
                    TutorialUiTarget::None
                }
            }
        }
    }

    /// Globe beacons for the current step (dynamically tracking live units/cities).
    pub fn globe_beacons(&self, campaign: &Campaign) -> Vec<TutorialGlobeBeacon> {
        if !self.active || self.collapsed {
            return Vec::new();
        }
        let me = campaign.player_id();
        let own_city = |name: &str| {
            campaign
                .cities
                .iter()
                .find(|c| c.owner == me && c.name == name)
                .or_else(|| campaign.cities.iter().find(|c| c.owner == me && c.is_capital))
        };
        let any_city = |name: &str| campaign.cities.iter().find(|c| c.name == name);

        let mut out = Vec::new();
        match self.current_step() {
            TutorialStep::SurveyMap | TutorialStep::UnpauseTime | TutorialStep::StartResearch => {}
            TutorialStep::InspectCapital | TutorialStep::UpgradeCity => {
                if let Some(c) = own_city("Rome") {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: c.name.clone(),
                        focus_dist: 1.55,
                    });
                }
            }
            TutorialStep::FoundCity => {
                // Fertile Po Valley corridor just NW of Ravenna inside Rome's influence.
                out.push(TutorialGlobeBeacon {
                    lat_rad: 44.75f32.to_radians(),
                    lon_rad: 11.45f32.to_radians(),
                    label: "Po Valley".into(),
                    focus_dist: 1.55,
                });
            }
            TutorialStep::BuildRoad => {
                if let Some(c) = own_city("Rome") {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: c.name.clone(),
                        focus_dist: 1.60,
                    });
                }
                if let Some(c) = campaign.cities.iter().find(|c| c.owner == me && c.name == "Naples") {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: c.name.clone(),
                        focus_dist: 1.60,
                    });
                }
            }
            TutorialStep::SailFleet => {
                if let Some(f) = campaign.fleets.iter().find(|f| f.owner == me) {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: f.lat,
                        lon_rad: f.lon,
                        label: f.name.clone(),
                        focus_dist: 1.60,
                    });
                }
                out.push(TutorialGlobeBeacon {
                    lat_rad: 38.85f32.to_radians(),
                    lon_rad: 14.35f32.to_radians(),
                    label: "Sail Here".into(),
                    focus_dist: 1.65,
                });
            }
            TutorialStep::BuildFleet => {
                if let Some(p) = campaign
                    .cities
                    .iter()
                    .find(|c| c.owner == me && c.is_port() && c.name == "Naples")
                    .or_else(|| campaign.cities.iter().find(|c| c.owner == me && c.is_port()))
                {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: p.lat,
                        lon_rad: p.lon,
                        label: format!("{} (Port)", p.name),
                        focus_dist: 1.55,
                    });
                }
            }
            TutorialStep::RaiseScout => {
                if let Some(c) = campaign
                    .cities
                    .iter()
                    .find(|c| c.owner == me && c.name == "Naples")
                    .or_else(|| own_city("Rome"))
                {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: format!("Muster Scout ({})", c.name),
                        focus_dist: 1.55,
                    });
                }
            }
            TutorialStep::MarchArmy => {
                if let Some(a) = campaign.armies.iter().find(|a| a.owner == me) {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: a.lat,
                        lon_rad: a.lon,
                        label: a.name.clone(),
                        focus_dist: 1.60,
                    });
                }
                out.push(TutorialGlobeBeacon {
                    lat_rad: 39.25f32.to_radians(),
                    lon_rad: 16.15f32.to_radians(),
                    label: "Stage Here".into(),
                    focus_dist: 1.65,
                });
            }
            TutorialStep::ForgeAlliance => {
                if let Some(c) = any_city("Athens") {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: "Greece (Athens)".into(),
                        focus_dist: 1.80,
                    });
                }
            }
            TutorialStep::WarAndCapture => {
                if let Some(c) = any_city("Palermo").filter(|c| c.owner != me) {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: "Palermo (Target)".into(),
                        focus_dist: 1.60,
                    });
                } else if let Some(c) = any_city("Carthage").filter(|c| c.owner != me) {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: "Carthage".into(),
                        focus_dist: 1.65,
                    });
                }
            }
            TutorialStep::PeaceAndVictory => {
                if let Some(c) = any_city("Carthage") {
                    out.push(TutorialGlobeBeacon {
                        lat_rad: c.lat,
                        lon_rad: c.lon,
                        label: "Carthage".into(),
                        focus_dist: 1.75,
                    });
                }
            }
        }
        out
    }

    /// Primary camera focus target when the player clicks "Show me".
    pub fn focus_target(&self, campaign: &Campaign) -> Option<(f32, f32, f32)> {
        let beacons = self.globe_beacons(campaign);
        if let Some(b) = beacons.first() {
            return Some((b.lat_rad, b.lon_rad, b.focus_dist));
        }
        let me = campaign.player_id();
        campaign
            .cities
            .iter()
            .find(|c| c.owner == me && c.is_capital)
            .map(|c| (c.lat, c.lon, 1.72))
    }

    /// Check whether the current step's objective is satisfied right now.
    pub fn objective_satisfied(&self, campaign: &Campaign, sig: &TutorialFrameSignals) -> bool {
        let me = campaign.player_id();
        match self.current_step() {
            TutorialStep::SurveyMap => {
                let d_lat = (sig.camera_lat - self.init_cam_lat).abs();
                let d_lon = (sig.camera_lon - self.init_cam_lon).abs();
                let d_dist = (sig.camera_dist - self.init_cam_dist).abs();
                d_lat > 0.035 || d_lon > 0.035 || d_dist > 0.08
            }
            TutorialStep::UnpauseTime => (!sig.paused && campaign.sim_days >= 2.0) || campaign.sim_days >= 3.0,
            TutorialStep::InspectCapital => sig.selected_own_city,
            TutorialStep::UpgradeCity => campaign
                .cities
                .iter()
                .any(|c| c.owner == me && (!c.buildings.is_empty() || c.building_in_progress.is_some())),
            TutorialStep::FoundCity => {
                let own_cities = campaign.cities.iter().filter(|c| c.owner == me).count();
                own_cities > self.init_cities
            }
            TutorialStep::BuildRoad => campaign.roads.len() > self.init_roads,
            TutorialStep::StartResearch => campaign.polities.get(me).is_some_and(|p| {
                p.tech.active.is_some() || p.tech.unlocked.len() > self.init_techs
            }),
            TutorialStep::SailFleet => campaign.fleets.iter().any(|f| {
                if f.owner != me {
                    return false;
                }
                if !f.waypoints.is_empty() {
                    return true;
                }
                self.init_fleet_pos
                    .is_some_and(|(la, lo)| great_circle_km(la, lo, f.lat, f.lon) >= 40.0)
            }),
            TutorialStep::BuildFleet => {
                let fleets_now = campaign.fleets.iter().filter(|f| f.owner == me).count();
                let building_ship = campaign
                    .cities
                    .iter()
                    .any(|c| c.owner == me && c.harbour.as_ref().is_some_and(|h| h.shipyard_cooldown > 0.0));
                fleets_now > self.init_fleets || building_ship
            }
            TutorialStep::RaiseScout => {
                campaign.scouts.iter().filter(|s| s.owner == me).count() > self.init_scouts
            }
            TutorialStep::MarchArmy => {
                let armies_now = campaign.armies.iter().filter(|a| a.owner == me).count();
                if armies_now > self.init_armies {
                    return true;
                }
                campaign.armies.iter().any(|a| {
                    if a.owner != me {
                        return false;
                    }
                    if !a.waypoints.is_empty() {
                        return true;
                    }
                    self.init_army_pos
                        .is_some_and(|(la, lo)| great_circle_km(la, lo, a.lat, a.lon) >= 40.0)
                })
            }
            TutorialStep::ForgeAlliance => !campaign.allies_of(me).is_empty(),
            TutorialStep::WarAndCapture => {
                let captures_now = campaign
                    .polities
                    .get(me)
                    .map_or(0, |p| p.stats.cities_captured + p.stats.ports_captured);
                let owns_palermo = campaign.cities.iter().any(|c| c.owner == me && c.name == "Palermo");
                owns_palermo || captures_now > self.init_captures
            }
            TutorialStep::PeaceAndVictory => {
                // Final graduation step stays visible until the user clicks "Keep playing"
                // or "Start screen", while marking itself completed if they open Terms or sign peace.
                sig.treaty_window_open || self.saw_treaty_window
            }
        }
    }

    /// Advance the tutorial state machine by one frame.
    pub fn evaluate(&mut self, campaign: &Campaign, sig: &TutorialFrameSignals) -> TutorialTick {
        if !self.active {
            return TutorialTick::Idle;
        }
        if sig.treaty_window_open {
            self.saw_treaty_window = true;
        }
        let step = self.current_step();

        // Final step never auto-hides: mark complete when inspected, let the player close it.
        if self.is_final_step() {
            if !self.is_step_completed(step) && self.objective_satisfied(campaign, sig) {
                self.mark_completed(step);
                return TutorialTick::StepCompleted(step);
            }
            return TutorialTick::Idle;
        }

        if let Some(rem) = self.advance_delay.as_mut() {
            *rem -= sig.dt_secs.clamp(0.0, 0.1);
            if *rem <= 0.0 {
                self.advance_delay = None;
                self.step_idx = (self.step_idx + 1).min(TutorialStep::ALL.len() - 1);
                return TutorialTick::AdvancedTo(self.current_step());
            }
            return TutorialTick::Idle;
        }

        if self.objective_satisfied(campaign, sig) {
            self.mark_completed(step);
            self.advance_delay = Some(STEP_ADVANCE_DELAY_SECS);
            return TutorialTick::StepCompleted(step);
        }

        TutorialTick::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::campaign::{Campaign, TUTORIAL_THEATER};
    use crate::continuum::{ContinuumWorld, Era};
    use crate::tech::{CityBuilding, TechId};
    use std::path::Path;

    fn load_world() -> ContinuumWorld {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        ContinuumWorld::load_dir(&dir).expect("data/continuum.bin and data/overlays.bin required for tests")
    }

    fn base_signals(lat: f32, lon: f32, dist: f32) -> TutorialFrameSignals {
        TutorialFrameSignals {
            paused: true,
            camera_lat: lat,
            camera_lon: lon,
            camera_dist: dist,
            selected_own_city: false,
            treaty_window_open: false,
            dt_secs: 0.05,
        }
    }

    #[test]
    fn tutorial_theater_seeds_three_mediterranean_powers_and_cordial_greece() {
        let w = load_world();
        let c = Campaign::new_for_player(&w, Era::Napoleonic, TUTORIAL_THEATER, 0);
        assert!(c.is_tutorial());
        assert_eq!(c.polities.len(), 3);
        assert_eq!(c.polities[0].name, "Rome");
        assert_eq!(c.polities[1].name, "Carthage");
        assert_eq!(c.polities[2].name, "Greece");
        assert!(c.polities[0].treasury >= 350.0, "Rome should start with a comfortable tutorial treasury");
        assert!(c.polities[0].tech.active.is_none(), "Rome should wait for the player to pick a tech in tutorial");
        // Greece should gladly accept an Alliance from Rome.
        let (ok, why) = c.will_accept_alliance(0, 2);
        assert!(ok, "Greece should accept Rome's alliance in tutorial, got: {why}");
        // Po Valley beacon spot should be fertile land.
        let po_lat = 44.75f32.to_radians();
        let po_lon = 11.45f32.to_radians();
        assert!(w.is_land(po_lat, po_lon, Era::Napoleonic), "Po Valley beacon must be on land");
        assert!(w.arability_at(po_lat, po_lon) >= 0.45, "Po Valley beacon should be fertile");
    }

    #[test]
    fn tutorial_progresses_through_acts_and_supports_skip_and_back() {
        let w = load_world();
        let mut c = Campaign::new_for_player(&w, Era::Napoleonic, TUTORIAL_THEATER, 0);
        let (lat, lon, dist) = (41.9f32.to_radians(), 12.5f32.to_radians(), 1.85);
        let mut tut = TutorialState::start(&c, lat, lon, dist);
        let mut sig = base_signals(lat, lon, dist);

        // Step 1: SurveyMap
        assert_eq!(tut.current_step(), TutorialStep::SurveyMap);
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::Idle);
        sig.camera_lon += 0.10;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::SurveyMap));
        // Advance after delay
        sig.dt_secs = 0.1;
        let mut advanced = TutorialTick::Idle;
        for _ in 0..12 {
            advanced = tut.evaluate(&c, &sig);
            if advanced != TutorialTick::Idle {
                break;
            }
        }
        assert_eq!(advanced, TutorialTick::AdvancedTo(TutorialStep::UnpauseTime));
        assert!(tut.is_step_completed(TutorialStep::SurveyMap));

        // Step 2: UnpauseTime
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::PlayButton);
        sig.paused = false;
        c.sim_days = 2.5;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::UnpauseTime));
        tut.skip_step();
        assert_eq!(tut.current_step(), TutorialStep::InspectCapital);

        // Step 3: InspectCapital
        assert!(!tut.globe_beacons(&c).is_empty());
        sig.selected_own_city = true;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::InspectCapital));
        tut.skip_step();
        assert_eq!(tut.current_step(), TutorialStep::UpgradeCity);

        // Step 4: UpgradeCity
        let rome_id = c.cities.iter().find(|ci| ci.owner == 0 && ci.name == "Rome").unwrap().id;
        c.build_city_upgrade(0, rome_id, CityBuilding::Granary).expect("build Granary in Rome");
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::UpgradeCity));

        // Step back and skip forward
        tut.prev_step();
        assert_eq!(tut.current_step(), TutorialStep::InspectCapital);
        tut.jump_to(TutorialStep::StartResearch.index());
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::ResearchPill);
        let next_tech = TechId::ALL
            .into_iter()
            .find(|&t| c.polities[0].tech.can_research(t))
            .expect("Napoleonic era has researchable Tier 2 techs");
        c.set_active_tech(0, next_tech).expect("pick tech");
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::StartResearch));

        // Alliance step
        tut.jump_to(TutorialStep::ForgeAlliance.index());
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::DiplomacyButton);
        c.propose_alliance(0, 2).expect("ally with Greece");
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::ForgeAlliance));

        // WarAndCapture step switches from DiplomacyButton to Palermo beacon once at war
        tut.jump_to(TutorialStep::WarAndCapture.index());
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::DiplomacyButton);
        c.declare_war(0, 1).expect("declare war on Carthage");
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::None);
        assert!(tut.globe_beacons(&c).iter().any(|b| b.label.contains("Palermo")));

        // Final step never auto-dismisses until finish()
        tut.jump_to(TutorialStep::PeaceAndVictory.index());
        sig.treaty_window_open = true;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::PeaceAndVictory));
        assert!(tut.active);
        tut.finish();
        assert!(!tut.active);
        assert!(tut.graduated);
    }
}
