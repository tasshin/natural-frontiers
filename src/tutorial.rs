//! Interactive step-by-step tutorial state machine, objective detection,
//! UI callout targets, and dynamic globe beacons for Natural Frontiers.
//!
//! Designed around progressive disclosure: four short acts teaching one
//! concept and one concrete action at a time inside the calm Central
//! Mediterranean `Tutorial` theater.

use crate::campaign::{Campaign, SCOUT_COST};
use crate::continuum::great_circle_km;
use crate::tech::CityBuilding;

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
                "Your crimson borders flow like a fluid across plains and stall against the Alps."
            }
            Self::UnpauseTime => {
                "Campaigns start paused so you can plan calmly before letting time flow."
            }
            Self::InspectCapital => {
                "Cities pump influence into the countryside and anchor your gold and levies."
            }
            Self::UpgradeCity => {
                "Buildings fill a city's slots—a Granary boosts food and levies; a University speeds research."
            }
            Self::FoundCity => {
                "Settle bright-green fertile land where you hold at least 16% influence. Coastal cities become ports."
            }
            Self::BuildRoad => {
                "Highways double march speed and pull your influence along the road between two cities."
            }
            Self::StartResearch => {
                "Research unlocks stronger fleets, railways, wider vision, and faster orders."
            }
            Self::SailFleet => {
                "Fleets project blue sea control and protect the shipping lanes linking your ports."
            }
            Self::BuildFleet => {
                "New squadrons crew coastal sailors and tie up a port's shipyard while building."
            }
            Self::RaiseScout => {
                "Enemy units hide in the fog of war. Fast Scouts reveal distant land and sea."
            }
            Self::MarchArmy => {
                "Armies carry influence with them. White rim = Supplied (≥25% friendly fluid); red = Cut off."
            }
            Self::ForgeAlliance => {
                "Allies share vision, supply, and trade. Greece across the Adriatic is friendly toward Rome."
            }
            Self::WarAndCapture => {
                "Declare war on Carthage, then send an army to Palermo—it embarks automatically from a port."
            }
            Self::PeaceAndVictory => {
                "Negotiate cities or gold via Diplomacy → Terms, or hold 45% of world power for 240 days after Day 365 to win."
            }
        }
    }

    pub fn objective(&self, campaign: &Campaign, player: usize) -> &'static str {
        match self {
            Self::SurveyMap => "Left-drag to pan the globe, or scroll to zoom.",
            Self::UnpauseTime => "Press Space (or click Play above) and let 2 days pass.",
            Self::InspectCapital => "Left-click Rome on the map.",
            Self::UpgradeCity => "Click Granary or University in Rome's panel (or Cities [B]).",
            Self::FoundCity => "Click City [2], then click fertile green land in the Po Valley.",
            Self::BuildRoad => "Click Road [6], click Rome, then click Naples or Ravenna.",
            Self::StartResearch => "Click Choose research (or press [T]) and pick any technology.",
            Self::SailFleet => "Left-click Classis Tyrrhena, then right-click water near Sicily.",
            Self::BuildFleet => "Click Fleet [4], then click a highlighted port (Naples or Ostia).",
            Self::RaiseScout => "Click Scout [5], then click Naples or Rome.",
            Self::MarchArmy => "Select Legio I Italica and right-click southern Italy.",
            Self::ForgeAlliance => "Open Diplomacy [D] and click Alliance next to Greece.",
            Self::WarAndCapture => {
                if !campaign.enemies_of(player).is_empty() {
                    "Select your army and right-click Palermo in Sicily to capture it."
                } else {
                    "Open Diplomacy [D] and click Declare war next to Carthage (twice)."
                }
            }
            Self::PeaceAndVictory => {
                if !campaign.enemies_of(player).is_empty() {
                    "Open Diplomacy [D] → Terms, or click Keep playing whenever you're ready."
                } else {
                    "You've learned the basics! Keep playing freely or return to the Start Screen."
                }
            }
        }
    }

    pub fn tip(self) -> Option<&'static str> {
        match self {
            Self::SurveyMap => Some("Press F1 anytime for the full shortcut sheet."),
            Self::UnpauseTime => Some("Use + / − to change speed, or Space to pause again."),
            Self::InspectCapital => Some("Hover Treasury and Levies in the top bar for details."),
            Self::UpgradeCity => Some("Just start one building for now—we'll save gold for later steps."),
            Self::FoundCity => Some("The bright outline shows land with ≥16% friendly influence."),
            Self::BuildRoad => Some("Press Esc to leave a build tool and return to Command."),
            Self::StartResearch => Some("Patronage in the Research window trades gold for faster tech."),
            Self::SailFleet => Some("Use Sea and Lanes at bottom right to view sea control."),
            Self::BuildFleet => Some("Fleets repair within 300 km of any friendly port."),
            Self::RaiseScout => Some("Right-click scouts toward Sicily to spot Carthage's forces."),
            Self::MarchArmy => Some("You can also raise extra armies anytime with Army [3]."),
            Self::ForgeAlliance => Some("Press [G] to view the Relations web."),
            Self::WarAndCapture => Some("Escort embarked armies with your fleet for safety."),
            Self::PeaceAndVictory => Some("Captured cities start restless until garrisoned or settled."),
        }
    }
}

/// Progressive-disclosure guardrails for the active tutorial step.
/// When no tutorial is active, [`TutorialGates::all_open`] unlocks every control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TutorialGates {
    /// Pause/resume and speed controls.
    pub allow_clock: bool,
    /// Constructing city upgrades inside the inspector or Cities ledger.
    pub allow_buildings: bool,
    /// Prevent spamming extra buildings on Step 4 after the player already started one.
    pub limit_one_building: bool,
    /// Cities ledger button (`[B]`).
    pub allow_cities_screen: bool,
    /// Bottom-center command dock visibility.
    pub show_dock: bool,
    /// Per-tile unlock flags `[Command, City, Army, Fleet, Scout, Road]`.
    pub dock_tools: [bool; 6],
    /// Research pill & Research window (`[T]`).
    pub allow_research: bool,
    /// Bottom-right map layers strip & Forces list (`[O]`).
    pub show_layers_and_forces: bool,
    /// Diplomacy (`[D]`), Relations (`[G]`), and Ledger (`[L]`).
    pub allow_diplomacy: bool,
    /// Declaring war (syncs to `Campaign::tutorial_peace_lock`).
    pub allow_war: bool,
}

impl TutorialGates {
    pub const fn all_open() -> Self {
        Self {
            allow_clock: true,
            allow_buildings: true,
            limit_one_building: false,
            allow_cities_screen: true,
            show_dock: true,
            dock_tools: [true; 6],
            allow_research: true,
            show_layers_and_forces: true,
            allow_diplomacy: true,
            allow_war: true,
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
    /// Current step just satisfied its objective; waits for the player to click Next.
    StepCompleted(TutorialStep),
}

/// Persistent session state for the active interactive tutorial.
#[derive(Clone, Debug)]
pub struct TutorialState {
    pub active: bool,
    pub step_idx: usize,
    pub completed_mask: u32,
    pub collapsed: bool,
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

    /// Advance to the next step (or graduate on the final step).
    pub fn next_step(&mut self) {
        if !self.active {
            return;
        }
        if self.is_final_step() {
            self.finish();
        } else {
            self.step_idx += 1;
        }
    }

    /// Skip the current step (or graduate on the final step).
    pub fn skip_step(&mut self) {
        self.next_step();
    }

    /// Return to the previous step for review.
    pub fn prev_step(&mut self) {
        if !self.active || self.step_idx == 0 {
            return;
        }
        self.step_idx -= 1;
    }

    /// Jump directly to a given step index (clamped; used by headless captures / tests).
    pub fn jump_to(&mut self, idx: usize) {
        self.step_idx = idx.min(TutorialStep::ALL.len() - 1);
    }

    /// Conclude the tutorial and hand full free play to the user.
    pub fn finish(&mut self) {
        self.mark_completed(TutorialStep::PeaceAndVictory);
        self.active = false;
        self.graduated = true;
    }

    /// Dismiss the tutorial panel without graduating.
    pub fn dismiss(&mut self) {
        self.active = false;
    }

    /// Active progressive-disclosure guardrails for the current step.
    pub fn gates(&self) -> TutorialGates {
        if !self.active {
            return TutorialGates::all_open();
        }
        let idx = self.step_idx;
        let at_least = |s: TutorialStep| idx >= s.index();
        TutorialGates {
            allow_clock: at_least(TutorialStep::UnpauseTime),
            allow_buildings: at_least(TutorialStep::UpgradeCity),
            limit_one_building: self.current_step() == TutorialStep::UpgradeCity
                && self.is_step_completed(TutorialStep::UpgradeCity),
            allow_cities_screen: at_least(TutorialStep::UpgradeCity),
            show_dock: at_least(TutorialStep::FoundCity),
            dock_tools: [
                at_least(TutorialStep::FoundCity),
                at_least(TutorialStep::FoundCity),
                at_least(TutorialStep::MarchArmy),
                at_least(TutorialStep::BuildFleet),
                at_least(TutorialStep::RaiseScout),
                at_least(TutorialStep::BuildRoad),
            ],
            allow_research: at_least(TutorialStep::StartResearch),
            show_layers_and_forces: at_least(TutorialStep::SailFleet),
            allow_diplomacy: at_least(TutorialStep::ForgeAlliance),
            allow_war: at_least(TutorialStep::WarAndCapture),
        }
    }

    /// Minimum treasury needed to comfortably complete the current spending step
    /// without ever getting stuck waiting for gold.
    pub fn required_gold_for_step(&self, campaign: &Campaign) -> Option<f32> {
        if !self.active || self.is_step_completed(self.current_step()) {
            return None;
        }
        let me = campaign.player_id();
        match self.current_step() {
            TutorialStep::UpgradeCity => {
                let g = campaign.upgrade_price(me, CityBuilding::Granary);
                let u = campaign.upgrade_price(me, CityBuilding::University);
                Some(g.max(u) + 25.0)
            }
            TutorialStep::FoundCity => Some(campaign.city_price(me) + 25.0),
            TutorialStep::BuildRoad => Some(75.0),
            TutorialStep::BuildFleet => Some(campaign.fleet_price(me) + 25.0),
            TutorialStep::RaiseScout => Some(SCOUT_COST + 25.0),
            TutorialStep::MarchArmy => Some(75.0),
            TutorialStep::WarAndCapture => Some(100.0),
            _ => None,
        }
    }

    /// Ensure the player has enough gold for the current uncompleted spending step.
    /// Returns the gold granted (`> 0.0`) when a Royal Treasury Grant was issued.
    pub fn ensure_step_gold(&self, campaign: &mut Campaign) -> f32 {
        let Some(min_gold) = self.required_gold_for_step(campaign) else {
            return 0.0;
        };
        let me = campaign.player_id();
        campaign.ensure_tutorial_treasury(me, min_gold)
    }

    /// Which HUD control should pulse for the current step.
    pub fn ui_target(&self, campaign: &Campaign) -> TutorialUiTarget {
        if !self.active || self.collapsed || self.is_step_completed(self.current_step()) {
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
        if !self.active || self.collapsed || self.is_step_completed(self.current_step()) {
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

    /// Evaluate the current step by one frame. Satisfied objectives are marked
    /// complete without auto-advancing so the player chooses when to proceed.
    pub fn evaluate(&mut self, campaign: &Campaign, sig: &TutorialFrameSignals) -> TutorialTick {
        if !self.active {
            return TutorialTick::Idle;
        }
        if sig.treaty_window_open {
            self.saw_treaty_window = true;
        }
        let step = self.current_step();
        if !self.is_step_completed(step) && self.objective_satisfied(campaign, sig) {
            self.mark_completed(step);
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

        // Step 1: SurveyMap completes without auto-advancing until player clicks Next.
        assert_eq!(tut.current_step(), TutorialStep::SurveyMap);
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::Idle);
        sig.camera_lon += 0.10;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::SurveyMap));
        assert!(tut.is_step_completed(TutorialStep::SurveyMap));
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::Idle);
        assert_eq!(tut.current_step(), TutorialStep::SurveyMap, "should wait for player to proceed");
        tut.next_step();
        assert_eq!(tut.current_step(), TutorialStep::UnpauseTime);

        // Step 2: UnpauseTime
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::PlayButton);
        sig.paused = false;
        c.sim_days = 2.5;
        assert_eq!(tut.evaluate(&c, &sig), TutorialTick::StepCompleted(TutorialStep::UnpauseTime));
        assert_eq!(tut.ui_target(&c), TutorialUiTarget::None, "highlight clears once completed");
        tut.next_step();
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
        assert!(tut.gates().allow_war, "war unlocks at WarAndCapture");
        c.tutorial_peace_lock = false;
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

    #[test]
    fn tutorial_guardrails_block_early_war_unlock_progressively_and_grant_gold() {
        let w = load_world();
        let mut c = Campaign::new_for_player(&w, Era::Napoleonic, TUTORIAL_THEATER, 0);
        let (lat, lon, dist) = (41.9f32.to_radians(), 12.5f32.to_radians(), 1.85);
        let mut tut = TutorialState::start(&c, lat, lon, dist);

        // Peace lock blocks wars before Step 13 (even after Day 150)
        assert!(c.tutorial_peace_lock);
        assert!(c.can_declare_war(0, 1).is_err());
        assert!(c.can_declare_war(1, 0).is_err());
        c.sim_days = 150.0;
        assert!(c.can_declare_war(1, 0).is_err());

        // Step 1: only globe pan/zoom (dock, clock, buildings, diplomacy all locked)
        let g1 = tut.gates();
        assert!(!g1.allow_clock);
        assert!(!g1.allow_buildings);
        assert!(!g1.show_dock);
        assert!(!g1.allow_research);
        assert!(!g1.allow_diplomacy);
        assert!(!g1.allow_war);

        // Step 5 (FoundCity): dock appears with Command & City unlocked, Fleet still locked
        tut.jump_to(TutorialStep::FoundCity.index());
        let g5 = tut.gates();
        assert!(g5.show_dock);
        assert!(g5.dock_tools[1]);
        assert!(!g5.dock_tools[3]);
        assert!(!g5.allow_diplomacy);

        // If player ran out of gold before BuildFleet, Royal Grant tops them up automatically
        tut.jump_to(TutorialStep::BuildFleet.index());
        c.polities[0].treasury = 5.0;
        let granted = tut.ensure_step_gold(&mut c);
        assert!(granted > 50.0, "expected automatic treasury grant, got {granted}");
        assert!(
            c.polities[0].treasury >= c.fleet_price(0),
            "player must always be able to afford a fleet on BuildFleet step"
        );
    }
}
