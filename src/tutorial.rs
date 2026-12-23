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
            Self::LivingMap => "The Map & Time",
            Self::Growth => "Growing Your Realm",
            Self::SeaAndIntel => "Ships & Scouting",
            Self::StatecraftAndWar => "Armies, Diplomacy & War",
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
            Self::SurveyMap => "Look Around the Map",
            Self::UnpauseTime => "Start & Pause Time",
            Self::InspectCapital => "Inspect Your Capital",
            Self::UpgradeCity => "Build a City Upgrade",
            Self::FoundCity => "Found a New City",
            Self::BuildRoad => "Build a Road",
            Self::StartResearch => "Start Researching Tech",
            Self::SailFleet => "Move Your Fleet",
            Self::BuildFleet => "Build a Second Fleet",
            Self::RaiseScout => "Scout Through the Fog",
            Self::MarchArmy => "March Your Army",
            Self::ForgeAlliance => "Make an Ally",
            Self::WarAndCapture => "Declare War & Take Palermo",
            Self::PeaceAndVictory => "Make Peace & Win",
        }
    }

    pub fn body(self) -> &'static str {
        match self {
            Self::SurveyMap => {
                "The red shading shows territory Rome controls—there are no fixed borders here. Your control spreads easily across flat plains and down rivers, while mountains like the Alps to the north naturally block it."
            }
            Self::UnpauseTime => {
                "The game runs in real time, but you can pause anytime with Space to read the map, check cities, or plan orders without being rushed. Hit Play when you want things to happen, and pause again whenever you need a moment to think."
            }
            Self::InspectCapital => {
                "Cities are what claim and hold the land around them. The farmland inside your territory earns gold each day and provides levies—local recruits from the surrounding region used to raise armies and crew ships."
            }
            Self::UpgradeCity => {
                "Every city has limited upgrade slots (your capital gets an extra one). A Granary increases gold income and local recruits, a University speeds up research, and a Fortress makes a city much harder to capture."
            }
            Self::FoundCity => {
                "Founding a new city pushes your territory outward and brings new farmland into your economy. You can settle land where you hold at least 16% control—the glowing outline marks valid sites, bright green is the richest farmland, and coastal cities automatically become ports."
            }
            Self::BuildRoad => {
                "Roads link two cities so armies travel twice as fast between them and your territory control holds stronger along the route. Completed roads also earn overland trade income."
            }
            Self::StartResearch => {
                "Technology unlocks major advantages across six branches—including railways, stronger ships, wider sight range, and faster orders. Your capital and Universities generate research points daily, and you can add optional gold funding inside the Research window to go faster."
            }
            Self::SailFleet => {
                "Coastal ports automatically connect into sea trade routes that earn extra gold—unless enemy ships block them. Moving your fleet extends blue sea control over nearby waters to keep trade open and protect armies crossing the sea."
            }
            Self::BuildFleet => {
                "Building a new fleet drafts 4,000 sailors from the nearby coast and keeps that port's shipyard busy until the ships launch. Enemy fleets blockading a port will stall construction, so keep home waters guarded."
            }
            Self::RaiseScout => {
                "Enemy armies and fleets stay hidden outside your sight range—you only see fading ghosts where they were last spotted. Fast Scouts ride across land, cross water on their own, and see farther from high ground to reveal threats early."
            }
            Self::MarchArmy => {
                "Armies extend your territory control wherever they march, letting you push borders forward or hold a frontier. Watch the ring around an army: white means well supplied (reinforcing on ≥25% friendly control), amber means low supply, and red means cut off and starving."
            }
            Self::ForgeAlliance => {
                "Allies share live vision, supply lines, and sea trade routes, and can defend each other in war. Greece across the Adriatic is friendly toward Rome, making them a natural partner before you fight Carthage."
            }
            Self::WarAndCapture => {
                "You must declare war before attacking a rival's cities or forces. Once at war, right-click Palermo with your army—it will march to a friendly port and sail across automatically—then hold the city until your local control overwhelms Carthage's."
            }
            Self::PeaceAndVictory => {
                "Wars end by total conquest or by negotiating a treaty in Diplomacy → Terms, where your War Score (from captured cities and battles) decides what a rival will give up. You win by defeating all rivals or holding 45% of world power for 240 days after Day 365."
            }
        }
    }

    pub fn objective(&self, campaign: &Campaign, player: usize) -> &'static str {
        match self {
            Self::SurveyMap => "Drag the map with the left mouse button to pan, or scroll to zoom.",
            Self::UnpauseTime => "Press Space (or click Play above) and let 2 days pass. Press Space again anytime to pause.",
            Self::InspectCapital => "Left-click Rome on the map to open its city panel.",
            Self::UpgradeCity => "Click Granary or University in Rome's panel (or open Cities [B]).",
            Self::FoundCity => "Click City [2], then click bright-green land inside the white outline (try the Po Valley).",
            Self::BuildRoad => "Click Road [6], click Rome, then click Naples or Ravenna.",
            Self::StartResearch => "Click Choose research in the top bar (or press [T]) and pick any technology.",
            Self::SailFleet => "Left-click Classis Tyrrhena near Naples, then right-click the water near Sicily.",
            Self::BuildFleet => "Click Fleet [4], then click a highlighted coastal port (Naples or Ostia).",
            Self::RaiseScout => "Click Scout [5], then click Naples or Rome to recruit scouts.",
            Self::MarchArmy => "Left-click Legio I Italica, then right-click southern Italy to march it into position.",
            Self::ForgeAlliance => "Click Diplomacy [D], then click Alliance next to Greece.",
            Self::WarAndCapture => {
                if !campaign.enemies_of(player).is_empty() {
                    "Select your army and right-click Palermo in Sicily to invade and capture it."
                } else {
                    "Open Diplomacy [D] and click Declare war next to Carthage (click twice to confirm)."
                }
            }
            Self::PeaceAndVictory => {
                if !campaign.enemies_of(player).is_empty() {
                    "Open Diplomacy [D] → Terms to inspect peace options, or click Keep playing whenever you're ready."
                } else {
                    "Tutorial complete! Click Keep playing to continue freely, or return to the Start Screen."
                }
            }
        }
    }

    pub fn tip(self) -> Option<&'static str> {
        match self {
            Self::SurveyMap => Some("Press F1 anytime to see every keyboard and mouse shortcut."),
            Self::UnpauseTime => Some("Use 1×–8× (or + / −) to speed up quiet stretches, and Space to pause the instant something happens."),
            Self::InspectCapital => Some("Hover over Gold and Levies in the top bar to see your daily income, upkeep, and available recruits."),
            Self::UpgradeCity => Some("Start just one upgrade for now so you save gold for the next lessons."),
            Self::FoundCity => Some("If a site is too far from your cities, wait for borders to grow or march an army there to extend control."),
            Self::BuildRoad => Some("Press Esc anytime to leave a build tool and return to normal clicking."),
            Self::StartResearch => Some("New technologies also unlock higher-tier city buildings like Bastions and Grand Markets."),
            Self::SailFleet => Some("On a Mac, right-click works with two-finger click or Control+click. Toggle Sea and Lanes (bottom right) to inspect ocean control."),
            Self::BuildFleet => Some("Damaged fleets repair automatically whenever they are within 300 km of one of your ports."),
            Self::RaiseScout => Some("Select your scouts and right-click toward Sicily or North Africa to spot Carthage's forces."),
            Self::MarchArmy => Some("You can also recruit extra armies from any city with Army [3], or hold Shift + right-click to march strictly overland."),
            Self::ForgeAlliance => Some("Click Relations [G] anytime to view a map of alliances, rivalries, and border tensions."),
            Self::WarAndCapture => Some("Keep your fleet near the crossing to protect your embarked army from enemy ships."),
            Self::PeaceAndVictory => Some("Captured cities start unstable and earn little at first—keep an army nearby so they settle faster and don't revolt."),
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
                    lat_rad: 39.10f32.to_radians(),
                    lon_rad: 12.10f32.to_radians(),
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

        // Verify Classis Tyrrhena can sail straight to the Tyrrhenian Sea beacon waypoint
        let fleet_id = c.fleets.iter().find(|f| f.owner == 0).expect("Rome starting fleet").id;
        c.order_fleet(&w, fleet_id, 39.10f32.to_radians(), 12.10f32.to_radians())
            .expect("Classis Tyrrhena should find a sea route to the Tyrrhenian Sea waypoint");
        assert!(
            !c.fleet(fleet_id).unwrap().waypoints.is_empty(),
            "ordering fleet should populate sea waypoints"
        );
    }
}
