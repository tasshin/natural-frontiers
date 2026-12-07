//! Pausable real-time continuum campaign: Cities, Ports, Shipping Lanes,
//! Armies and Fleets on continuous `(lat_rad, lon_rad)` coordinates, driving
//! (and driven by) the GPU influence fluid.
//!
//! Data flow per frame:
//! 1. [`Campaign::build_gpu_sources`] turns entities into [`FieldSource`]s that
//!    the GPU PDE relaxes toward.
//! 2. Every GPU readback (~4 Hz) [`Campaign::on_snapshot`] samples the
//!    [`FieldSnapshot`] for shipping-lane security, port feeds and the economy.
//! 3. [`Campaign::tick`] advances movement, supply, combat, capture, treasury
//!    and the regional AI by `sim_days`.

use crate::continuum::{great_circle_km, latlon_to_unit, unit_to_latlon, ContinuumWorld, Era, MAX_POLITIES};
use crate::gpu_sim::{FieldSnapshot, FieldSource, SNAP_H, SNAP_W};
use crate::pathfind::{find_army_route, find_sea_path};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Tunables
// ---------------------------------------------------------------------------

pub const CITY_COST: f32 = 55.0;
pub const PORT_COST: f32 = 60.0;
pub const ARMY_COST: f32 = 45.0;
pub const FLEET_COST: f32 = 50.0;
pub const MAX_ARMIES: usize = 6;
pub const MAX_FLEETS: usize = 5;
pub const START_TREASURY: f32 = 120.0;

pub const CITY_MIN_SPACING_KM: f32 = 180.0;
pub const PORT_MIN_SPACING_KM: f32 = 140.0;
pub const FOUND_CITY_MIN_INFLUENCE: f32 = 0.16;
pub const BUILD_PORT_MIN_INFLUENCE: f32 = 0.14;
/// Raise armies / fleets within this distance of a friendly City or Port.
pub const MUSTER_RADIUS_KM: f32 = 120.0;

pub const SUPPLIED_LEVEL: f32 = 0.25;
pub const STRAINED_LEVEL: f32 = 0.08;

pub const ARMY_ENGAGE_KM: f32 = 130.0;
pub const FLEET_ENGAGE_KM: f32 = 175.0;
pub const CONVOY_INTERCEPT_KM: f32 = 160.0;
pub const CAPTURE_KM: f32 = 85.0;
pub const CAPTURE_DAYS: f32 = 4.0;

pub const LANE_MIN_KM: f32 = 180.0;
/// Treasury per day per unit of (area-weighted arable land x control share).
pub const HARVEST_RATE: f32 = 0.16;
/// GPU warmup for a fresh campaign: Jacobi-like substeps at a coarse `dt`.
/// The first [`WARMUP_SUBSTEPS`] run synchronously so territories and sea
/// control already glow when the window opens; the rest of
/// [`warmup_substeps`] blooms over the first second or two of frames.
pub const WARMUP_SUBSTEPS: u32 = 160;
pub const WARMUP_DT: f32 = 1.0;

/// Total warmup sweeps for `era`. A sweep relaxes roughly one pixel of
/// diffusion, so the count scales with the era's diffusion length squared
/// (`land_diff / land_decay`); Napoleonic needs ~600 to reach ~85% of its
/// 200-day bloom. Clamped to `300..=1200`.
pub fn warmup_substeps(era: Era) -> u32 {
    let ratio = |e: Era| {
        let p = e.params();
        p.land_diff_rate / p.land_decay
    };
    let scale = ratio(era) / ratio(Era::Napoleonic);
    ((600.0 * scale).round() as u32).clamp(300, 1200)
}
/// AI realms only defend (no offensives) during the opening days.
pub const AI_CALM_DAYS: f32 = 30.0;

pub const THEATERS: [&str; 4] = ["Europe & Med", "Eurasia", "Americas", "Custom Start"];

/// Day length of a battle pulse animation.
const PULSE_DAYS: f32 = 2.5;
const LOG_CAP: usize = 80;

// ---------------------------------------------------------------------------
// GPU source shapes (the knobs that, together with `EraParams`, set how far
// and how fast influence blooms).
// ---------------------------------------------------------------------------

/// Land source of a City: compact core; the PDE (not the gaussian) shapes the
/// territory along plains, rivers and passes.
pub fn city_source(c: &City) -> FieldSource {
    let power = c.power();
    FieldSource {
        lat_rad: c.lat,
        lon_rad: c.lon,
        radius_rad: (0.36 + 0.15 * power).to_radians(),
        strength: 0.6 + 0.35 * power,
        polity: c.owner as u8,
    }
}

/// Harbour land anchor, pumped up by the trade arriving on Shipping Lanes.
pub fn port_land_source(p: &Port) -> FieldSource {
    let feed = p.incoming_lane_feed.clamp(0.0, 2.0);
    FieldSource {
        lat_rad: p.land_lat,
        lon_rad: p.land_lon,
        radius_rad: (0.28 + 0.12 * feed).to_radians(),
        strength: 0.35 + 0.55 * feed,
        polity: p.owner as u8,
    }
}

/// Coastal naval authority projected from the harbour mouth.
pub fn port_sea_source(p: &Port) -> FieldSource {
    FieldSource {
        lat_rad: p.water_lat,
        lon_rad: p.water_lon,
        radius_rad: 0.55_f32.to_radians(),
        strength: 0.8 * (1.0 - 0.6 * p.blockade.clamp(0.0, 1.0)),
        polity: p.owner as u8,
    }
}

/// Mobile land power projection of a marching army.
pub fn army_source(a: &Army) -> FieldSource {
    let s = (a.strength / 100.0).clamp(0.0, 1.0);
    FieldSource {
        lat_rad: a.lat,
        lon_rad: a.lon,
        radius_rad: (0.42 + 0.22 * s).to_radians(),
        strength: 1.7 * s,
        polity: a.owner as u8,
    }
}

/// Wide mobile sea control of a fleet.
pub fn fleet_source(f: &Fleet) -> FieldSource {
    let s = (f.strength / 100.0).clamp(0.0, 1.0);
    FieldSource {
        lat_rad: f.lat,
        lon_rad: f.lon,
        radius_rad: (0.75 + 0.45 * s).to_radians(),
        strength: 1.9 * s,
        polity: f.owner as u8,
    }
}

// ---------------------------------------------------------------------------
// Entities
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SupplyStatus {
    Supplied(f32),
    Strained(f32),
    CutOff,
}

impl SupplyStatus {
    pub fn from_level(level: f32) -> Self {
        if level >= SUPPLIED_LEVEL {
            SupplyStatus::Supplied(level)
        } else if level >= STRAINED_LEVEL {
            SupplyStatus::Strained(level)
        } else {
            SupplyStatus::CutOff
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            SupplyStatus::Supplied(_) => "Supplied",
            SupplyStatus::Strained(_) => "Strained",
            SupplyStatus::CutOff => "Cut off",
        }
    }

    /// Combat effectiveness multiplier.
    pub fn combat_mult(&self) -> f32 {
        match self {
            SupplyStatus::Supplied(_) => 1.0,
            SupplyStatus::Strained(_) => 0.72,
            SupplyStatus::CutOff => 0.45,
        }
    }

    pub fn speed_mult(&self) -> f32 {
        match self {
            SupplyStatus::Supplied(_) => 1.0,
            SupplyStatus::Strained(_) => 0.85,
            SupplyStatus::CutOff => 0.65,
        }
    }

    /// `[r, g, b]` in 0..1 for UI badges.
    pub fn color(&self) -> [f32; 3] {
        match self {
            SupplyStatus::Supplied(_) => [0.40, 0.88, 0.52],
            SupplyStatus::Strained(_) => [0.98, 0.76, 0.26],
            SupplyStatus::CutOff => [0.96, 0.28, 0.24],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct City {
    pub id: u32,
    pub owner: usize,
    pub name: String,
    pub lat: f32,
    pub lon: f32,
    pub is_capital: bool,
    pub arability: f32,
    /// 1.0 .. 2.5
    pub size: f32,
    /// Owner's land influence at the city (from the latest snapshot).
    pub local_influence: f32,
    /// Accumulated siege days by `siege_by`.
    pub siege: f32,
    pub siege_by: Option<usize>,
}

impl City {
    pub fn power(&self) -> f32 {
        self.size * (0.55 + 0.75 * self.arability) * if self.is_capital { 1.3 } else { 1.0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Port {
    pub id: u32,
    pub owner: usize,
    pub name: String,
    pub land_lat: f32,
    pub land_lon: f32,
    pub water_lat: f32,
    pub water_lon: f32,
    /// Sum of connected lanes' throughput (0..2).
    pub incoming_lane_feed: f32,
    /// 0 = open sea lanes, 1 = fully blockaded.
    pub blockade: f32,
    pub siege: f32,
    pub siege_by: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShippingLane {
    pub owner: usize,
    pub from_port_id: u32,
    pub to_port_id: u32,
    pub waypoints: Vec<(f32, f32)>,
    pub sea_km: f32,
    /// 0..1
    pub throughput: f32,
    /// Worst hostile choke point along the lane, if any.
    pub min_security_pos: Option<(f32, f32)>,
    /// ~60 km resampling of `waypoints` used for security checks (derived:
    /// not saved, rebuilt by [`Campaign::restore_after_load`]).
    #[serde(skip)]
    pub samples: Vec<(f32, f32)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Army {
    pub id: u32,
    pub owner: usize,
    pub name: String,
    pub lat: f32,
    pub lon: f32,
    /// 0..100
    pub strength: f32,
    pub embarked: bool,
    /// `(lat, lon, is_sea)`
    pub waypoints: Vec<(f32, f32, bool)>,
    pub supply: SupplyStatus,
    pub in_combat: bool,
    pub landing_penalty_days: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fleet {
    pub id: u32,
    pub owner: usize,
    pub name: String,
    pub lat: f32,
    pub lon: f32,
    /// 0..100
    pub strength: f32,
    pub waypoints: Vec<(f32, f32)>,
    pub supply: SupplyStatus,
    pub in_combat: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Polity {
    pub id: usize,
    pub is_player: bool,
    pub name: String,
    pub color: [f32; 3],
    pub treasury: f32,
    pub harvest_income: f32,
    pub trade_income: f32,
    pub upkeep: f32,
    pub net_income: f32,
    /// Controlled land area, thousand km^2 (influence-share weighted).
    pub land_mass: f32,
    /// Controlled sea area, thousand km^2.
    pub sea_mass: f32,
    pub alive: bool,
    ai_cooldown: f32,
    raised: u32,
    launched: u32,
}

impl Polity {
    /// Armies ever raised (including the starting forces).
    pub fn armies_raised(&self) -> u32 {
        self.raised
    }

    /// Fleets ever launched (including the starting squadrons).
    pub fn fleets_launched(&self) -> u32 {
        self.launched
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BattlePulse {
    pub lat: f32,
    pub lon: f32,
    /// Sim days since the pulse was emitted.
    pub age: f32,
    pub is_naval: bool,
}

impl BattlePulse {
    /// 0 (fresh) .. 1 (expired).
    pub fn progress(&self) -> f32 {
        (self.age / PULSE_DAYS).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub day: f32,
    pub polity: Option<usize>,
    pub text: String,
    /// Monotonic sequence number (1-based) across the whole campaign, so
    /// consumers (telemetry) can tail new entries even though `log` is capped.
    #[serde(default)]
    pub seq: u64,
}

/// Per snapshot cell static statistics for the economy integral.
#[derive(Clone, Copy, Debug, Default)]
struct SnapCell {
    /// cos(lat): relative cell area.
    area: f32,
    land_frac: f32,
    sea_frac: f32,
    arability: f32,
}

/// Equator snapshot cell area in thousand km^2 (1.5 deg x 1.5 deg).
const SNAP_CELL_KKM2: f32 = 27.8;

// ---------------------------------------------------------------------------
// Campaign
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
pub struct Campaign {
    pub era: Era,
    pub theater: String,
    pub polities: Vec<Polity>,
    pub cities: Vec<City>,
    pub ports: Vec<Port>,
    pub lanes: Vec<ShippingLane>,
    pub armies: Vec<Army>,
    pub fleets: Vec<Fleet>,
    pub pulses: Vec<BattlePulse>,
    pub log: Vec<LogEntry>,
    pub sim_days: f64,
    /// Ports or era changed: lanes must be rebuilt.
    pub lanes_dirty: bool,
    /// Custom Start before the player picked a capital.
    pub awaiting_capital: bool,
    pub game_over: Option<String>,
    /// Total log entries ever pushed (the `seq` of the newest entry).
    #[serde(default)]
    log_seq: u64,
    next_id: u32,
    rng: u64,
    /// Derived from the world raster: rebuilt by [`Campaign::restore_after_load`].
    #[serde(skip)]
    snap_cells: Vec<SnapCell>,
    /// Pathfinding cache (derived, not saved).
    #[serde(skip)]
    lane_cache: HashMap<(u32, u32), Option<SeaRoute>>,
    last_snapshot_day: Option<f64>,
    ai_turn_rr: usize,
}

/// A sea route: `(lat, lon)` waypoints and length in km.
type SeaRoute = (Vec<(f32, f32)>, f32);
/// Candidate lane: (partner port index, waypoints, km).
type LaneCandidate = (usize, Vec<(f32, f32)>, f32);
/// Accepted lane: (port index a, port index b, waypoints, km).
type LaneLink = (usize, usize, Vec<(f32, f32)>, f32);

/// Seed data: `(name, lat_deg, lon_deg)`.
type Site = (&'static str, f32, f32);

struct PolitySeed {
    name: &'static str,
    color: [f32; 3],
    /// First city is the capital.
    cities: &'static [Site],
    ports: &'static [Site],
    armies: &'static [Site],
    /// Fleets spawn at the water anchor nearest to the site.
    fleets: &'static [Site],
}

const C_BLUE: [f32; 3] = [0.22, 0.46, 0.94];
const C_RED: [f32; 3] = [0.88, 0.22, 0.24];
const C_GOLD: [f32; 3] = [0.96, 0.78, 0.20];
const C_GREEN: [f32; 3] = [0.12, 0.68, 0.42];
const C_ORANGE: [f32; 3] = [0.96, 0.50, 0.14];
const C_PURPLE: [f32; 3] = [0.60, 0.34, 0.86];
const C_TEAL: [f32; 3] = [0.18, 0.76, 0.84];
const C_PINK: [f32; 3] = [0.90, 0.44, 0.70];

pub const PALETTE: [[f32; 3]; MAX_POLITIES] = [C_BLUE, C_RED, C_GOLD, C_GREEN, C_ORANGE, C_PURPLE, C_TEAL, C_PINK];

const EUROPE: &[PolitySeed] = &[
    PolitySeed {
        name: "France",
        color: C_BLUE,
        cities: &[("Paris", 48.86, 2.35), ("Lyon", 45.76, 4.84), ("Bordeaux", 44.84, -0.58), ("Toulouse", 43.60, 1.44), ("Strasbourg", 48.57, 7.75)],
        ports: &[("Marseille", 43.30, 5.37), ("Brest", 48.39, -4.49)],
        armies: &[("Armée du Rhin", 48.70, 7.20), ("Armée d'Italie", 45.30, 5.90)],
        fleets: &[("Toulon Squadron", 43.10, 5.90), ("Brest Squadron", 48.30, -4.80)],
    },
    PolitySeed {
        name: "Britain",
        color: C_RED,
        cities: &[("London", 51.51, -0.13), ("Manchester", 53.48, -2.24), ("Edinburgh", 55.95, -3.19), ("Dublin", 53.35, -6.26)],
        ports: &[("Portsmouth", 50.80, -1.09), ("Gibraltar", 36.14, -5.35), ("Malta", 35.90, 14.51)],
        armies: &[("Home Army", 51.30, 0.40)],
        fleets: &[("Channel Fleet", 50.40, -1.20), ("Mediterranean Fleet", 36.05, -5.10)],
    },
    PolitySeed {
        name: "Austria",
        color: C_GOLD,
        cities: &[("Vienna", 48.21, 16.37), ("Prague", 50.08, 14.44), ("Budapest", 47.50, 19.04), ("Milan", 45.46, 9.19), ("Lemberg", 49.84, 24.03)],
        ports: &[("Trieste", 45.65, 13.78), ("Ragusa", 42.65, 18.09)],
        armies: &[("Army of Bohemia", 49.20, 13.60), ("Army of Italy", 45.30, 10.20)],
        fleets: &[("Adriatic Squadron", 45.30, 13.30)],
    },
    PolitySeed {
        name: "Ottomans",
        color: C_GREEN,
        cities: &[("Istanbul", 41.01, 28.98), ("Ankara", 39.93, 32.86), ("Sofia", 42.70, 23.32), ("Athens", 37.98, 23.73), ("Damascus", 33.51, 36.29)],
        ports: &[("Istanbul", 41.00, 28.97), ("Smyrna", 38.42, 27.14), ("Beirut", 33.89, 35.50)],
        armies: &[("Army of Rumelia", 42.40, 24.80), ("Army of Syria", 34.20, 36.60)],
        fleets: &[("Aegean Fleet", 38.60, 26.40)],
    },
    PolitySeed {
        name: "Spain",
        color: C_ORANGE,
        cities: &[("Madrid", 40.42, -3.70), ("Seville", 37.39, -5.98), ("Zaragoza", 41.65, -0.89), ("Valladolid", 41.65, -4.72)],
        ports: &[("Cadiz", 36.53, -6.29), ("Barcelona", 41.39, 2.17)],
        armies: &[("Army of Castile", 41.20, -2.40)],
        fleets: &[("Cadiz Squadron", 36.40, -6.60)],
    },
    PolitySeed {
        name: "Russia",
        color: C_PURPLE,
        cities: &[("St. Petersburg", 59.94, 30.31), ("Moscow", 55.76, 37.62), ("Kiev", 50.45, 30.52), ("Warsaw", 52.23, 21.01), ("Minsk", 53.90, 27.56)],
        ports: &[("Kronstadt", 59.99, 29.77), ("Sevastopol", 44.62, 33.53)],
        armies: &[("Army of the West", 52.60, 22.80), ("Army of the South", 48.50, 30.80)],
        fleets: &[("Black Sea Fleet", 44.40, 33.20)],
    },
    PolitySeed {
        name: "Egypt",
        color: C_TEAL,
        cities: &[("Cairo", 30.04, 31.24), ("Asyut", 27.18, 31.18), ("Gaza", 31.50, 34.47)],
        ports: &[("Alexandria", 31.20, 29.92), ("Acre", 32.93, 35.08), ("Suez", 29.97, 32.55)],
        armies: &[("Army of Egypt", 30.90, 32.80)],
        fleets: &[("Alexandria Squadron", 31.50, 29.80)],
    },
];

const EURASIA: &[PolitySeed] = &[
    PolitySeed {
        name: "Russia",
        color: C_PURPLE,
        cities: &[("St. Petersburg", 59.94, 30.31), ("Moscow", 55.76, 37.62), ("Kazan", 55.79, 49.12), ("Tobolsk", 58.20, 68.25), ("Kiev", 50.45, 30.52), ("Orenburg", 51.77, 55.10)],
        ports: &[("Kronstadt", 59.99, 29.77), ("Odessa", 46.48, 30.73)],
        armies: &[("Army of the Caucasus", 46.00, 42.00), ("Army of the Steppe", 51.50, 56.50)],
        fleets: &[("Black Sea Fleet", 45.80, 31.20)],
    },
    PolitySeed {
        name: "Qing China",
        color: C_GOLD,
        cities: &[("Beijing", 39.90, 116.40), ("Nanjing", 32.06, 118.80), ("Xi'an", 34.34, 108.94), ("Chengdu", 30.57, 104.07), ("Wuhan", 30.59, 114.31)],
        ports: &[("Guangzhou", 23.13, 113.26), ("Tianjin", 39.08, 117.70), ("Shanghai", 31.23, 121.47)],
        armies: &[("Green Standard Army", 38.50, 112.50), ("Southern Banner", 25.50, 112.00)],
        fleets: &[("Beiyang Squadron", 38.80, 118.80)],
    },
    PolitySeed {
        name: "Ottomans",
        color: C_GREEN,
        cities: &[("Istanbul", 41.01, 28.98), ("Ankara", 39.93, 32.86), ("Baghdad", 33.31, 44.37), ("Damascus", 33.51, 36.29)],
        ports: &[("Istanbul", 41.00, 28.97), ("Smyrna", 38.42, 27.14), ("Basra", 30.51, 47.81)],
        armies: &[("Army of Anatolia", 39.50, 38.50)],
        fleets: &[("Aegean Fleet", 38.60, 26.40)],
    },
    PolitySeed {
        name: "Persia",
        color: C_TEAL,
        cities: &[("Tehran", 35.69, 51.39), ("Isfahan", 32.65, 51.67), ("Tabriz", 38.08, 46.29), ("Mashhad", 36.30, 59.60), ("Shiraz", 29.59, 52.58)],
        ports: &[("Bushehr", 28.92, 50.84), ("Bandar Abbas", 27.18, 56.27)],
        armies: &[("Qizilbash Host", 37.20, 49.00)],
        fleets: &[],
    },
    PolitySeed {
        name: "Mughal India",
        color: C_ORANGE,
        cities: &[("Delhi", 28.61, 77.21), ("Lahore", 31.55, 74.34), ("Pune", 18.52, 73.86), ("Kolkata", 22.57, 88.36), ("Hyderabad", 17.39, 78.49)],
        ports: &[("Mumbai", 18.94, 72.84), ("Madras", 13.08, 80.27), ("Kolkata", 22.00, 88.10)],
        armies: &[("Army of Hindustan", 27.50, 77.60), ("Deccan Army", 19.00, 76.50)],
        fleets: &[("Bombay Marine", 18.80, 72.40)],
    },
    PolitySeed {
        name: "Japan",
        color: C_RED,
        cities: &[("Edo", 35.68, 139.69), ("Osaka", 34.69, 135.50), ("Sendai", 38.27, 140.87)],
        ports: &[("Edo Bay", 35.45, 139.75), ("Nagasaki", 32.75, 129.88)],
        armies: &[("Shogunate Army", 35.20, 137.00)],
        fleets: &[("Edo Squadron", 35.00, 139.80)],
    },
    PolitySeed {
        name: "Siam",
        color: C_PINK,
        cities: &[("Bangkok", 13.75, 100.50), ("Chiang Mai", 18.79, 98.98), ("Nakhon Ratchasima", 14.97, 102.10)],
        ports: &[("Bangkok", 13.55, 100.55), ("Malacca", 2.19, 102.25)],
        armies: &[("Royal Siamese Army", 14.50, 100.80)],
        fleets: &[("Gulf Squadron", 12.80, 100.70)],
    },
];

const AMERICAS: &[PolitySeed] = &[
    PolitySeed {
        name: "United States",
        color: C_BLUE,
        cities: &[("Washington", 38.90, -77.04), ("New York", 40.71, -74.00), ("Pittsburgh", 40.44, -79.99), ("Nashville", 36.16, -86.78), ("St. Louis", 38.63, -90.20)],
        ports: &[("New York", 40.60, -74.00), ("Charleston", 32.78, -79.93), ("New Orleans", 29.95, -90.07)],
        armies: &[("Army of the Ohio", 39.50, -84.00), ("Army of the Southwest", 32.50, -92.50)],
        fleets: &[("Atlantic Squadron", 40.30, -73.60), ("Gulf Squadron", 29.20, -89.40)],
    },
    PolitySeed {
        name: "British Canada",
        color: C_RED,
        cities: &[("Montreal", 45.50, -73.57), ("Toronto", 43.65, -79.38), ("Quebec", 46.81, -71.21)],
        ports: &[("Halifax", 44.65, -63.58), ("Quebec", 46.80, -71.20)],
        armies: &[("Army of Upper Canada", 44.20, -77.50)],
        fleets: &[("North America Station", 44.40, -63.20)],
    },
    PolitySeed {
        name: "Mexico",
        color: C_GREEN,
        cities: &[("Mexico City", 19.43, -99.13), ("Guadalajara", 20.67, -103.35), ("Monterrey", 25.69, -100.32), ("San Antonio", 29.42, -98.49)],
        ports: &[("Veracruz", 19.17, -96.13), ("Acapulco", 16.85, -99.88)],
        armies: &[("Army of the North", 27.50, -99.50)],
        fleets: &[("Gulf Flotilla", 19.40, -95.80)],
    },
    PolitySeed {
        name: "Gran Colombia",
        color: C_GOLD,
        cities: &[("Bogota", 4.71, -74.07), ("Caracas", 10.48, -66.90), ("Quito", -0.18, -78.47)],
        ports: &[("Cartagena", 10.39, -75.51), ("Panama", 8.98, -79.52), ("Guayaquil", -2.19, -79.89)],
        armies: &[("Liberation Army", 7.00, -72.50)],
        fleets: &[("Caribbean Squadron", 10.80, -75.80)],
    },
    PolitySeed {
        name: "Brazil",
        color: C_TEAL,
        cities: &[("Rio de Janeiro", -22.91, -43.17), ("Salvador", -12.97, -38.50), ("Sao Paulo", -23.55, -46.63), ("Recife", -8.05, -34.88)],
        ports: &[("Rio de Janeiro", -22.95, -43.10), ("Salvador", -12.97, -38.52)],
        armies: &[("Imperial Army", -21.50, -45.00)],
        fleets: &[("Imperial Squadron", -23.20, -42.80)],
    },
    PolitySeed {
        name: "Argentina",
        color: C_PURPLE,
        cities: &[("Buenos Aires", -34.60, -58.38), ("Cordoba", -31.42, -64.18), ("Mendoza", -32.89, -68.84)],
        ports: &[("Buenos Aires", -34.60, -58.30), ("Bahia Blanca", -38.72, -62.27)],
        armies: &[("Army of the Andes", -32.50, -66.00)],
        fleets: &[("River Plate Squadron", -35.00, -56.80)],
    },
    PolitySeed {
        name: "Peru",
        color: C_ORANGE,
        cities: &[("Lima", -12.05, -77.04), ("Cusco", -13.53, -71.97), ("Arequipa", -16.40, -71.54)],
        ports: &[("Callao", -12.05, -77.15), ("Arica", -18.48, -70.32)],
        armies: &[("Army of Peru", -13.00, -75.50)],
        fleets: &[("Pacific Squadron", -12.30, -77.60)],
    },
];

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Point `km` along the great circle from `(lat, lon)` at `bearing` (rad, 0 = north).
pub fn destination(lat: f32, lon: f32, bearing: f32, km: f32) -> (f32, f32) {
    let d = km / crate::continuum::EARTH_RADIUS_KM;
    let lat2 = (lat.sin() * d.cos() + lat.cos() * d.sin() * bearing.cos()).clamp(-1.0, 1.0).asin();
    let lon2 = lon + (bearing.sin() * d.sin() * lat.cos()).atan2(d.cos() - lat.sin() * lat2.sin());
    let lon2 = (lon2 + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    (lat2, lon2)
}

/// Move from `a` toward `b` by `km` along the great circle.
fn step_toward(a: (f32, f32), b: (f32, f32), km: f32) -> ((f32, f32), bool) {
    let dist = great_circle_km(a.0, a.1, b.0, b.1);
    if dist <= km || dist < 1e-3 {
        return (b, true);
    }
    let ua = latlon_to_unit(a.0, a.1);
    let ub = latlon_to_unit(b.0, b.1);
    let ang = ua.dot(ub).clamp(-1.0, 1.0).acos();
    let t = km / dist;
    let p = if ang < 1e-5 {
        ua.lerp(ub, t)
    } else {
        (ua * ((1.0 - t) * ang).sin() + ub * (t * ang).sin()) / ang.sin()
    };
    (unit_to_latlon(p), false)
}

/// Resample a polyline to points at most `step_km` apart.
fn resample(points: &[(f32, f32)], step_km: f32) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for w in points.windows(2) {
        let km = great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1);
        let n = ((km / step_km).ceil() as usize).max(1);
        let ua = latlon_to_unit(w[0].0, w[0].1);
        let ub = latlon_to_unit(w[1].0, w[1].1);
        for k in 0..n {
            out.push(unit_to_latlon(ua.lerp(ub, k as f32 / n as f32)));
        }
    }
    if let Some(&l) = points.last() {
        out.push(l);
    }
    out
}

fn ll(lat_deg: f32, lon_deg: f32) -> (f32, f32) {
    (lat_deg.to_radians(), lon_deg.to_radians())
}

impl Campaign {
    fn empty(world: &ContinuumWorld, era: Era, theater: &str) -> Self {
        Self {
            era,
            theater: theater.to_string(),
            polities: Vec::new(),
            cities: Vec::new(),
            ports: Vec::new(),
            lanes: Vec::new(),
            armies: Vec::new(),
            fleets: Vec::new(),
            pulses: Vec::new(),
            log: Vec::new(),
            sim_days: 0.0,
            lanes_dirty: true,
            awaiting_capital: false,
            game_over: None,
            log_seq: 0,
            next_id: 1,
            rng: 0x9E37_79B9_7F4A_7C15,
            snap_cells: build_snap_cells(world),
            lane_cache: HashMap::new(),
            last_snapshot_day: None,
            ai_turn_rr: 0,
        }
    }

    /// Start a preset theater (`THEATERS`); "Custom Start" waits for
    /// [`Campaign::found_custom_capital`].
    pub fn new(world: &ContinuumWorld, era: Era, theater: &str) -> Self {
        let mut c = Self::empty(world, era, theater);
        let seeds = match theater {
            "Eurasia" => EURASIA,
            "Americas" => AMERICAS,
            "Custom Start" => {
                c.awaiting_capital = true;
                c.push_log(None, "Custom Start: click any land on Earth to found your capital.".into());
                return c;
            }
            _ => EUROPE,
        };
        for (i, seed) in seeds.iter().enumerate().take(MAX_POLITIES) {
            c.add_polity(seed.name, seed.color, i == 0);
            for (k, &(name, la, lo)) in seed.cities.iter().enumerate() {
                c.seed_city(world, i, name, ll(la, lo), k == 0);
            }
            for &(name, la, lo) in seed.ports {
                c.seed_port(world, i, name, ll(la, lo));
            }
            for &(name, la, lo) in seed.armies {
                c.seed_army(world, i, name, ll(la, lo));
            }
            for &(name, la, lo) in seed.fleets {
                c.seed_fleet(world, i, name, ll(la, lo));
            }
        }
        let player = &c.polities[0].name;
        c.push_log(
            Some(0),
            format!("{theater}: you lead {player}. Space pauses; right-click to march and sail."),
        );
        c
    }

    /// Custom Start: found the player's capital at `(lat, lon)` and seed
    /// regional AI rivals around it.
    pub fn found_custom_capital(&mut self, world: &ContinuumWorld, lat: f32, lon: f32) -> Result<(), String> {
        if !self.awaiting_capital {
            return Err("Capital already founded".into());
        }
        let era = self.era;
        let (lat, lon) = world.nearest_land_near(lat, lon, era, 1).ok_or("Pick a land location")?;
        let name = world
            .nearest_city(lat, lon, 90.0)
            .map(|(c, _)| c.name.clone())
            .unwrap_or_else(|| "New Capital".to_string());
        self.add_polity("Your Realm", PALETTE[0], true);
        self.seed_city(world, 0, &name, (lat, lon), true);
        if world.nearest_water_near(lat, lon, era, 3).is_some() {
            self.seed_port(world, 0, &format!("{name} Harbour"), (lat, lon));
        }
        self.seed_army(world, 0, "Royal Guard", (lat, lon));
        self.polities[0].treasury = START_TREASURY + 40.0;

        // Rivals: real cities 650..2800 km away, spread apart.
        let mut cands: Vec<(f32, f32, String, f32)> = world
            .overlays
            .cities
            .iter()
            .filter(|c| world.nearest_land_near(c.lat_rad, c.lon_rad, era, 1).is_some())
            .map(|c| (c.lat_rad, c.lon_rad, c.name.clone(), great_circle_km(lat, lon, c.lat_rad, c.lon_rad)))
            .filter(|c| (650.0..2800.0).contains(&c.3))
            .collect();
        cands.sort_by(|a, b| a.3.total_cmp(&b.3));
        let mut chosen: Vec<(f32, f32, String)> = Vec::new();
        for c in cands {
            if chosen.len() >= 5 {
                break;
            }
            if chosen.iter().all(|o| great_circle_km(o.0, o.1, c.0, c.1) > 650.0) {
                chosen.push((c.0, c.1, c.2));
            }
        }
        // Not enough real cities nearby: fertile spots on random bearings.
        let mut tries = 0;
        while chosen.len() < 4 && tries < 200 {
            tries += 1;
            let b = self.rand() * std::f32::consts::TAU;
            let d = 700.0 + 1500.0 * self.rand();
            let (pl, po) = destination(lat, lon, b, d);
            if !world.is_land(pl, po, era) || world.arability_at(pl, po) < 0.35 {
                continue;
            }
            if chosen.iter().all(|o| great_circle_km(o.0, o.1, pl, po) > 650.0) {
                chosen.push((pl, po, format!("Realm {}", chosen.len() + 1)));
            }
        }
        for (k, (cl, co, cname)) in chosen.into_iter().enumerate() {
            let pid = k + 1;
            let Some((cl, co)) = world.nearest_land_near(cl, co, era, 1) else { continue };
            self.add_polity(&format!("Realm of {cname}"), PALETTE[pid % MAX_POLITIES], false);
            self.seed_city(world, pid, &cname, (cl, co), true);
            // A second city toward the player, if it lands on fertile ground.
            let b = bearing(cl, co, lat, lon) + (self.rand() - 0.5) * 1.6;
            let (sl, so) = destination(cl, co, b, 260.0);
            if world.is_land(sl, so, era) && world.arability_at(sl, so) > 0.2 {
                self.seed_city(world, pid, &format!("{cname} March"), (sl, so), false);
            }
            if world.nearest_water_near(cl, co, era, 3).is_some() {
                self.seed_port(world, pid, &format!("{cname} Harbour"), (cl, co));
            }
            self.seed_army(world, pid, &format!("Host of {cname}"), (cl, co));
        }
        self.awaiting_capital = false;
        self.lanes_dirty = true;
        self.push_log(Some(0), format!("{name} founded as your capital; {} rivals rise around you.", self.polities.len() - 1));
        Ok(())
    }

    fn add_polity(&mut self, name: &str, color: [f32; 3], is_player: bool) -> usize {
        let id = self.polities.len();
        let cooldown = 2.0 + 3.0 * self.rand();
        self.polities.push(Polity {
            id,
            is_player,
            name: name.to_string(),
            color,
            treasury: START_TREASURY,
            harvest_income: 0.0,
            trade_income: 0.0,
            upkeep: 0.0,
            net_income: 0.0,
            land_mass: 0.0,
            sea_mass: 0.0,
            alive: true,
            ai_cooldown: cooldown,
            raised: 0,
            launched: 0,
        });
        id
    }

    fn next_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn rand(&mut self) -> f32 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        ((x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }

    pub fn push_log(&mut self, polity: Option<usize>, text: String) {
        self.log_seq += 1;
        self.log.push(LogEntry {
            day: self.sim_days as f32,
            polity,
            text,
            seq: self.log_seq,
        });
        if self.log.len() > LOG_CAP {
            let drop = self.log.len() - LOG_CAP;
            self.log.drain(0..drop);
        }
    }

    fn seed_city(&mut self, world: &ContinuumWorld, owner: usize, name: &str, at: (f32, f32), capital: bool) {
        let Some((lat, lon)) = world.nearest_land_near(at.0, at.1, self.era, 3) else { return };
        let id = self.next_id();
        let arability = world.arability_at(lat, lon).max(0.15);
        self.cities.push(City {
            id,
            owner,
            name: name.to_string(),
            lat,
            lon,
            is_capital: capital,
            arability,
            size: if capital { 1.7 } else { 1.15 },
            local_influence: 0.0,
            siege: 0.0,
            siege_by: None,
        });
    }

    fn seed_port(&mut self, world: &ContinuumWorld, owner: usize, name: &str, at: (f32, f32)) {
        let Some((wl, wo)) = world.nearest_water_near(at.0, at.1, self.era, 6) else { return };
        let (ll_, lo) = world.nearest_land_near(at.0, at.1, self.era, 2).unwrap_or(at);
        let id = self.next_id();
        self.ports.push(Port {
            id,
            owner,
            name: name.to_string(),
            land_lat: ll_,
            land_lon: lo,
            water_lat: wl,
            water_lon: wo,
            incoming_lane_feed: 0.0,
            blockade: 0.0,
            siege: 0.0,
            siege_by: None,
        });
        self.lanes_dirty = true;
    }

    fn seed_army(&mut self, world: &ContinuumWorld, owner: usize, name: &str, at: (f32, f32)) {
        let Some((lat, lon)) = world.nearest_land_near(at.0, at.1, self.era, 4) else { return };
        let id = self.next_id();
        self.polities[owner].raised += 1;
        self.armies.push(Army {
            id,
            owner,
            name: name.to_string(),
            lat,
            lon,
            strength: 100.0,
            embarked: false,
            waypoints: Vec::new(),
            supply: SupplyStatus::Supplied(1.0),
            in_combat: false,
            landing_penalty_days: 0.0,
        });
    }

    fn seed_fleet(&mut self, world: &ContinuumWorld, owner: usize, name: &str, at: (f32, f32)) {
        let Some((lat, lon)) = world.nearest_water_near(at.0, at.1, self.era, 6) else { return };
        let id = self.next_id();
        self.polities[owner].launched += 1;
        self.fleets.push(Fleet {
            id,
            owner,
            name: name.to_string(),
            lat,
            lon,
            strength: 100.0,
            waypoints: Vec::new(),
            supply: SupplyStatus::Supplied(1.0),
            in_combat: false,
        });
    }

    /// Sequence number of the newest log entry (0 if nothing was logged yet).
    pub fn log_seq(&self) -> u64 {
        self.log_seq
    }

    /// Log entries newer than `seq`, oldest first. Entries already evicted by
    /// the log cap are gone; compare `seq` gaps to detect that.
    pub fn log_since(&self, seq: u64) -> impl Iterator<Item = &LogEntry> {
        self.log.iter().filter(move |e| e.seq > seq)
    }

    /// Rebuild the derived (non-serialized) state after deserializing a save:
    /// snapshot-cell statistics, lane security samples and pathfinding caches.
    pub fn restore_after_load(&mut self, world: &ContinuumWorld) {
        self.snap_cells = build_snap_cells(world);
        self.lane_cache.clear();
        for lane in &mut self.lanes {
            lane.samples = resample(&lane.waypoints, 60.0);
        }
        // Saves written before `seq` existed: renumber so tailing still works.
        if self.log.iter().any(|e| e.seq == 0) {
            let base = self.log_seq.saturating_sub(self.log.len() as u64);
            for (i, e) in self.log.iter_mut().enumerate() {
                e.seq = base + i as u64 + 1;
            }
            self.log_seq = self.log_seq.max(base + self.log.len() as u64);
        }
    }

    // ---- Queries ----------------------------------------------------------

    pub fn player(&self) -> Option<&Polity> {
        self.polities.iter().find(|p| p.is_player)
    }

    pub fn player_id(&self) -> usize {
        self.polities.iter().position(|p| p.is_player).unwrap_or(0)
    }

    pub fn polity_name(&self, pid: usize) -> &str {
        self.polities.get(pid).map_or("?", |p| p.name.as_str())
    }

    pub fn army(&self, id: u32) -> Option<&Army> {
        self.armies.iter().find(|a| a.id == id)
    }

    pub fn fleet(&self, id: u32) -> Option<&Fleet> {
        self.fleets.iter().find(|f| f.id == id)
    }

    pub fn polity_colors(&self) -> [[f32; 3]; MAX_POLITIES] {
        let mut out = PALETTE;
        for p in self.polities.iter().take(MAX_POLITIES) {
            out[p.id] = p.color;
        }
        out
    }

    /// `(land_lat, land_lon, water_lat, water_lon)` of `pid`'s ports.
    pub fn friendly_ports(&self, pid: usize) -> Vec<(f32, f32, f32, f32)> {
        self.ports
            .iter()
            .filter(|p| p.owner == pid)
            .map(|p| (p.land_lat, p.land_lon, p.water_lat, p.water_lon))
            .collect()
    }

    fn nearest_friendly_port_km(&self, pid: usize, lat: f32, lon: f32) -> f32 {
        self.ports
            .iter()
            .filter(|p| p.owner == pid)
            .map(|p| great_circle_km(lat, lon, p.water_lat, p.water_lon))
            .fold(f32::INFINITY, f32::min)
    }

    // ---- GPU sources ------------------------------------------------------

    /// `(land_sources, sea_sources)` for [`crate::gpu_sim::GpuFieldSim::set_sources`].
    pub fn build_gpu_sources(&self) -> (Vec<FieldSource>, Vec<FieldSource>) {
        let mut land = Vec::with_capacity(self.cities.len() + self.ports.len() + self.armies.len());
        let mut sea = Vec::with_capacity(self.ports.len() + self.fleets.len());
        // Mobile units first so they are never truncated by MAX_SOURCES.
        for a in self.armies.iter().filter(|a| !a.embarked && a.strength > 0.5) {
            land.push(army_source(a));
        }
        for c in &self.cities {
            land.push(city_source(c));
        }
        for p in &self.ports {
            land.push(port_land_source(p));
        }
        for f in self.fleets.iter().filter(|f| f.strength > 0.5) {
            sea.push(fleet_source(f));
        }
        for p in &self.ports {
            sea.push(port_sea_source(p));
        }
        (land, sea)
    }

    // ---- Era ---------------------------------------------------------------

    pub fn set_era(&mut self, world: &ContinuumWorld, era: Era) {
        if era == self.era {
            return;
        }
        self.era = era;
        self.lane_cache.clear();
        self.lanes_dirty = true;
        // Re-route units with standing orders under the new era's geography.
        let army_orders: Vec<(u32, (f32, f32))> = self
            .armies
            .iter()
            .filter_map(|a| a.waypoints.last().map(|w| (a.id, (w.0, w.1))))
            .collect();
        for (id, (la, lo)) in army_orders {
            if self.order_army(world, id, la, lo).is_err() {
                if let Some(a) = self.armies.iter_mut().find(|a| a.id == id) {
                    a.waypoints.clear();
                }
            }
        }
        let fleet_orders: Vec<(u32, (f32, f32))> =
            self.fleets.iter().filter_map(|f| f.waypoints.last().map(|w| (f.id, *w))).collect();
        for (id, (la, lo)) in fleet_orders {
            if self.order_fleet(world, id, la, lo).is_err() {
                if let Some(f) = self.fleets.iter_mut().find(|f| f.id == id) {
                    f.waypoints.clear();
                }
            }
        }
        self.push_log(None, format!("The world enters the {}.", era.label()));
    }

    // ---- Shipping lanes ---------------------------------------------------

    fn lane_path(&mut self, world: &ContinuumWorld, a: &Port, b: &Port) -> Option<SeaRoute> {
        let key = (a.id.min(b.id), a.id.max(b.id));
        if let Some(v) = self.lane_cache.get(&key) {
            return v.clone().map(|(mut pts, km)| {
                if a.id > b.id {
                    pts.reverse();
                }
                (pts, km)
            });
        }
        let (lo, hi) = if a.id <= b.id { (a, b) } else { (b, a) };
        let r = find_sea_path(world, self.era, (lo.water_lat, lo.water_lon), (hi.water_lat, hi.water_lon));
        self.lane_cache.insert(key, r.clone());
        r.map(|(mut pts, km)| {
            if a.id > b.id {
                pts.reverse();
            }
            (pts, km)
        })
    }

    /// Rebuild every polity's port-to-port lane network (cheap when cached).
    pub fn rebuild_lanes(&mut self, world: &ContinuumWorld) {
        self.lanes_dirty = false;
        let max_km = self.era.params().shipping_max_km;
        let old: HashMap<(u32, u32), f32> = self
            .lanes
            .iter()
            .map(|l| ((l.from_port_id.min(l.to_port_id), l.from_port_id.max(l.to_port_id)), l.throughput))
            .collect();
        let mut lanes = Vec::new();
        for pid in 0..self.polities.len() {
            let ports: Vec<Port> = self.ports.iter().filter(|p| p.owner == pid).cloned().collect();
            if ports.len() < 2 {
                continue;
            }
            let mut links: Vec<LaneLink> = Vec::new();
            for i in 0..ports.len() {
                let mut cands: Vec<(usize, f32)> = (0..ports.len())
                    .filter(|&j| j != i)
                    .map(|j| {
                        (
                            j,
                            great_circle_km(ports[i].water_lat, ports[i].water_lon, ports[j].water_lat, ports[j].water_lon),
                        )
                    })
                    .collect();
                cands.sort_by(|a, b| a.1.total_cmp(&b.1));
                let mut routed: Vec<LaneCandidate> = Vec::new();
                for &(j, _) in cands.iter().take(4) {
                    if let Some((pts, km)) = self.lane_path(world, &ports[i], &ports[j]) {
                        if (LANE_MIN_KM..=max_km).contains(&km) {
                            routed.push((j, pts, km));
                        }
                    }
                }
                routed.sort_by(|a, b| a.2.total_cmp(&b.2));
                let mut taken: Vec<usize> = Vec::new();
                for (j, pts, km) in routed {
                    if taken.len() >= 2 {
                        break;
                    }
                    if let Some(&first) = taken.first() {
                        let first_km = links
                            .iter()
                            .find(|l| (l.0 == i && l.1 == first) || (l.0 == first && l.1 == i))
                            .map_or(km, |l| l.3);
                        // Second link: a distinct basin, not a triangle edge.
                        let triangle = links.iter().any(|l| (l.0 == first && l.1 == j) || (l.0 == j && l.1 == first));
                        if triangle || km > 3.0 * first_km {
                            continue;
                        }
                    }
                    taken.push(j);
                    if !links.iter().any(|l| (l.0 == i && l.1 == j) || (l.0 == j && l.1 == i)) {
                        links.push((i, j, pts, km));
                    }
                }
            }
            for (i, j, pts, km) in links {
                let (a, b) = (ports[i].id, ports[j].id);
                let thr = old.get(&(a.min(b), a.max(b))).copied().unwrap_or(1.0);
                lanes.push(ShippingLane {
                    owner: pid,
                    from_port_id: a,
                    to_port_id: b,
                    samples: resample(&pts, 60.0),
                    waypoints: pts,
                    sea_km: km,
                    throughput: thr,
                    min_security_pos: None,
                });
            }
        }
        self.lanes = lanes;
    }

    // ---- Snapshot integration ---------------------------------------------

    /// Lane security, port feeds and the economy from a fresh GPU readback.
    pub fn on_snapshot(&mut self, snap: &FieldSnapshot) {
        let dt = match self.last_snapshot_day {
            Some(d) => (self.sim_days - d).max(0.0) as f32,
            None => 1e3,
        };
        self.last_snapshot_day = Some(self.sim_days);
        let rate = 1.0 - (-dt * 0.6).exp();
        let n = self.polities.len().min(MAX_POLITIES);
        let alive: Vec<bool> = self.polities.iter().map(|p| p.alive).collect();

        // Lanes.
        for lane in &mut self.lanes {
            let o = lane.owner;
            let mut worst = 0.0f32;
            let mut worst_pos = None;
            for &(la, lo) in &lane.samples {
                let s = snap.sample_sea(la, lo);
                let friendly = s[o];
                let hostile = (0..n).filter(|&p| p != o && alive[p]).map(|p| s[p]).fold(0.0, f32::max);
                // Only clear naval domination chokes a lane; contested water dims it.
                let risk = smoothstep(0.30, 0.85, hostile - friendly);
                if risk > worst {
                    worst = risk;
                    worst_pos = Some((la, lo));
                }
            }
            let target = 0.02 + 0.98 * (1.0 - worst).powf(1.4);
            lane.throughput = (lane.throughput + (target - lane.throughput) * rate).clamp(0.0, 1.0);
            lane.min_security_pos = if worst > 0.05 { worst_pos } else { None };
        }

        // Ports.
        for port in &mut self.ports {
            let mut feed = 0.0;
            let mut count = 0;
            for l in &self.lanes {
                if l.from_port_id == port.id || l.to_port_id == port.id {
                    feed += l.throughput;
                    count += 1;
                }
            }
            port.incoming_lane_feed = feed.min(2.0);
            let s = snap.sample_sea(port.water_lat, port.water_lon);
            let o = port.owner;
            let hostile = (0..n).filter(|&p| p != o && alive[p]).map(|p| s[p]).fold(0.0, f32::max);
            let local = smoothstep(0.05, 0.40, hostile - s[o.min(MAX_POLITIES - 1)]);
            let lane_block = if count > 0 { 1.0 - feed / count as f32 } else { 0.0 };
            port.blockade = lane_block.max(local).clamp(0.0, 1.0);
        }

        // Cities.
        for c in &mut self.cities {
            c.local_influence = snap.sample_land(c.lat, c.lon)[c.owner.min(MAX_POLITIES - 1)];
        }

        // Economy integral over the 240x120 snapshot.
        let mut harvest = [0.0f32; MAX_POLITIES];
        let mut land_mass = [0.0f32; MAX_POLITIES];
        let mut sea_mass = [0.0f32; MAX_POLITIES];
        for (i, cell) in self.snap_cells.iter().enumerate() {
            if cell.land_frac > 0.0 {
                let l = &snap.land[i];
                let total: f32 = l.iter().sum();
                if total > 0.02 {
                    let denom = total.max(1.0);
                    for p in 0..n {
                        let share = l[p] / denom;
                        harvest[p] += cell.area * cell.land_frac * cell.arability * share;
                        land_mass[p] += cell.area * cell.land_frac * share;
                    }
                }
            }
            if cell.sea_frac > 0.0 {
                let s = &snap.sea[i];
                let total: f32 = s.iter().sum();
                if total > 0.02 {
                    let denom = total.max(1.0);
                    for p in 0..n {
                        sea_mass[p] += cell.area * cell.sea_frac * s[p] / denom;
                    }
                }
            }
        }
        let mut trade = [0.0f32; MAX_POLITIES];
        for l in &self.lanes {
            if l.owner < MAX_POLITIES {
                trade[l.owner] += l.throughput * (0.30 + 0.12 * (l.sea_km / 1000.0).min(5.0));
            }
        }
        for p in self.polities.iter_mut().take(MAX_POLITIES) {
            p.harvest_income = HARVEST_RATE * harvest[p.id];
            p.trade_income = trade[p.id];
            p.land_mass = land_mass[p.id] * SNAP_CELL_KKM2;
            p.sea_mass = sea_mass[p.id] * SNAP_CELL_KKM2;
        }
    }

    // ---- Player / AI actions ----------------------------------------------

    pub fn can_found_city(&self, world: &ContinuumWorld, snapshot: &FieldSnapshot, pid: usize, lat: f32, lon: f32) -> Result<f32, String> {
        let p = self.polities.get(pid).ok_or("No such polity")?;
        if !p.alive {
            return Err("Your realm has fallen".into());
        }
        if !world.is_land(lat, lon, self.era) {
            return Err("Cities must be founded on land".into());
        }
        if let Some(c) = self
            .cities
            .iter()
            .find(|c| great_circle_km(lat, lon, c.lat, c.lon) < CITY_MIN_SPACING_KM)
        {
            return Err(format!("Too close to {} (min {CITY_MIN_SPACING_KM:.0} km)", c.name));
        }
        let fresh = !self.cities.iter().any(|c| c.owner == pid);
        if !fresh {
            let f = snapshot.sample_land(lat, lon)[pid.min(MAX_POLITIES - 1)];
            if f < FOUND_CITY_MIN_INFLUENCE {
                return Err(format!("Needs {:.0}% influence here (have {:.0}%)", FOUND_CITY_MIN_INFLUENCE * 100.0, f * 100.0));
            }
        }
        if p.treasury < CITY_COST {
            return Err(format!("Needs {CITY_COST:.0} treasury (have {:.0})", p.treasury));
        }
        Ok(CITY_COST)
    }

    pub fn found_city(&mut self, world: &ContinuumWorld, snapshot: &FieldSnapshot, pid: usize, lat: f32, lon: f32) -> Result<u32, String> {
        let cost = self.can_found_city(world, snapshot, pid, lat, lon)?;
        self.polities[pid].treasury -= cost;
        let name = world
            .nearest_city(lat, lon, 70.0)
            .filter(|(c, _)| !self.cities.iter().any(|x| x.name == c.name))
            .map(|(c, _)| c.name.clone())
            .unwrap_or_else(|| self.generate_name(world, lat, lon));
        let capital = !self.cities.iter().any(|c| c.owner == pid);
        let id = self.next_id();
        self.cities.push(City {
            id,
            owner: pid,
            name: name.clone(),
            lat,
            lon,
            is_capital: capital,
            arability: world.arability_at(lat, lon).max(0.1),
            size: 1.0,
            local_influence: 0.0,
            siege: 0.0,
            siege_by: None,
        });
        self.push_log(Some(pid), format!("{} founds {name}.", self.polity_name(pid)));
        Ok(id)
    }

    fn generate_name(&mut self, world: &ContinuumWorld, lat: f32, lon: f32) -> String {
        const STEMS: [&str; 12] = [
            "Nova", "Fort", "Port", "Saint", "New", "Castel", "Burg", "Villa", "Mount", "Haven", "March", "Gate",
        ];
        let base = world
            .nearest_city(lat, lon, 900.0)
            .map(|(c, _)| c.name.clone())
            .unwrap_or_else(|| format!("{:.0}°{:.0}°", lat.to_degrees(), lon.to_degrees()));
        let stem = STEMS[(self.rand() * STEMS.len() as f32) as usize % STEMS.len()];
        let mut name = format!("{stem} {base}");
        let mut k = 2;
        while self.cities.iter().any(|c| c.name == name) {
            name = format!("{stem} {base} {k}");
            k += 1;
        }
        name
    }

    /// `(cost, water_lat, water_lon)` if a port can be built at this coast.
    pub fn can_build_port(&self, world: &ContinuumWorld, snapshot: &FieldSnapshot, pid: usize, lat: f32, lon: f32) -> Result<(f32, f32, f32), String> {
        let p = self.polities.get(pid).ok_or("No such polity")?;
        if !p.alive {
            return Err("Your realm has fallen".into());
        }
        if !world.is_land(lat, lon, self.era) {
            return Err("Ports are built on the shore (click coastal land)".into());
        }
        let (wl, wo) = world
            .nearest_water_near(lat, lon, self.era, 2)
            .ok_or("No navigable water within reach of this shore")?;
        if let Some(o) = self
            .ports
            .iter()
            .find(|o| great_circle_km(lat, lon, o.land_lat, o.land_lon) < PORT_MIN_SPACING_KM)
        {
            return Err(format!("Too close to port {} (min {PORT_MIN_SPACING_KM:.0} km)", o.name));
        }
        let f = snapshot.sample_land(lat, lon)[pid.min(MAX_POLITIES - 1)];
        if f < BUILD_PORT_MIN_INFLUENCE {
            return Err(format!("Needs {:.0}% influence here (have {:.0}%)", BUILD_PORT_MIN_INFLUENCE * 100.0, f * 100.0));
        }
        if p.treasury < PORT_COST {
            return Err(format!("Needs {PORT_COST:.0} treasury (have {:.0})", p.treasury));
        }
        Ok((PORT_COST, wl, wo))
    }

    pub fn build_port(&mut self, world: &ContinuumWorld, snapshot: &FieldSnapshot, pid: usize, lat: f32, lon: f32) -> Result<u32, String> {
        let (cost, wl, wo) = self.can_build_port(world, snapshot, pid, lat, lon)?;
        self.polities[pid].treasury -= cost;
        let name = match self.cities.iter().find(|c| great_circle_km(lat, lon, c.lat, c.lon) < 120.0) {
            Some(c) => format!("{} Harbour", c.name),
            None => {
                let n = self.generate_name(world, lat, lon);
                format!("{n} Harbour")
            }
        };
        let id = self.next_id();
        self.ports.push(Port {
            id,
            owner: pid,
            name: name.clone(),
            land_lat: lat,
            land_lon: lon,
            water_lat: wl,
            water_lon: wo,
            incoming_lane_feed: 0.0,
            blockade: 0.0,
            siege: 0.0,
            siege_by: None,
        });
        self.lanes_dirty = true;
        self.push_log(Some(pid), format!("{} opens the port of {name}.", self.polity_name(pid)));
        Ok(id)
    }

    /// Muster site (land point) of a friendly City or Port near `(lat, lon)`.
    fn muster_site(&self, pid: usize, lat: f32, lon: f32) -> Option<((f32, f32), String)> {
        let mut best: Option<(f32, (f32, f32), String)> = None;
        for c in self.cities.iter().filter(|c| c.owner == pid) {
            let d = great_circle_km(lat, lon, c.lat, c.lon);
            if d <= MUSTER_RADIUS_KM && best.as_ref().map_or(true, |b| d < b.0) {
                best = Some((d, (c.lat, c.lon), c.name.clone()));
            }
        }
        for p in self.ports.iter().filter(|p| p.owner == pid) {
            let d = great_circle_km(lat, lon, p.land_lat, p.land_lon);
            if d <= MUSTER_RADIUS_KM && best.as_ref().map_or(true, |b| d < b.0) {
                best = Some((d, (p.land_lat, p.land_lon), p.name.clone()));
            }
        }
        best.map(|(_, at, n)| (at, n))
    }

    pub fn try_raise_army(&mut self, world: &ContinuumWorld, pid: usize, lat: f32, lon: f32) -> Result<u32, String> {
        let p = self.polities.get(pid).ok_or("No such polity")?;
        if !p.alive {
            return Err("Your realm has fallen".into());
        }
        if self.armies.iter().filter(|a| a.owner == pid).count() >= MAX_ARMIES {
            return Err(format!("Army cap reached ({MAX_ARMIES})"));
        }
        if p.treasury < ARMY_COST {
            return Err(format!("Needs {ARMY_COST:.0} treasury (have {:.0})", p.treasury));
        }
        let (at, site) = self
            .muster_site(pid, lat, lon)
            .ok_or_else(|| format!("Raise armies within {MUSTER_RADIUS_KM:.0} km of your City or Port"))?;
        let (la, lo) = world.nearest_land_near(at.0, at.1, self.era, 3).ok_or("No land to muster on")?;
        self.polities[pid].treasury -= ARMY_COST;
        self.polities[pid].raised += 1;
        let n = self.polities[pid].raised;
        let id = self.next_id();
        let name = format!("{} {}", ordinal(n), "Army");
        self.armies.push(Army {
            id,
            owner: pid,
            name: name.clone(),
            lat: la,
            lon: lo,
            strength: 70.0,
            embarked: false,
            waypoints: Vec::new(),
            supply: SupplyStatus::Supplied(1.0),
            in_combat: false,
            landing_penalty_days: 0.0,
        });
        self.push_log(Some(pid), format!("{} raises the {name} at {site}.", self.polity_name(pid)));
        Ok(id)
    }

    pub fn try_build_fleet(&mut self, world: &ContinuumWorld, pid: usize, lat: f32, lon: f32) -> Result<u32, String> {
        let p = self.polities.get(pid).ok_or("No such polity")?;
        if !p.alive {
            return Err("Your realm has fallen".into());
        }
        if self.fleets.iter().filter(|f| f.owner == pid).count() >= MAX_FLEETS {
            return Err(format!("Fleet cap reached ({MAX_FLEETS})"));
        }
        if p.treasury < FLEET_COST {
            return Err(format!("Needs {FLEET_COST:.0} treasury (have {:.0})", p.treasury));
        }
        let port = self
            .ports
            .iter()
            .filter(|pt| pt.owner == pid)
            .map(|pt| {
                (
                    great_circle_km(lat, lon, pt.land_lat, pt.land_lon)
                        .min(great_circle_km(lat, lon, pt.water_lat, pt.water_lon)),
                    pt,
                )
            })
            .filter(|(d, _)| *d <= MUSTER_RADIUS_KM)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, pt)| (pt.water_lat, pt.water_lon, pt.name.clone()))
            .ok_or_else(|| format!("Build fleets within {MUSTER_RADIUS_KM:.0} km of your Port"))?;
        let _ = world;
        self.polities[pid].treasury -= FLEET_COST;
        self.polities[pid].launched += 1;
        let n = self.polities[pid].launched;
        let id = self.next_id();
        let name = format!("{} Squadron", ordinal(n));
        self.fleets.push(Fleet {
            id,
            owner: pid,
            name: name.clone(),
            lat: port.0,
            lon: port.1,
            strength: 75.0,
            waypoints: Vec::new(),
            supply: SupplyStatus::Supplied(1.0),
            in_combat: false,
        });
        self.push_log(Some(pid), format!("{} launches the {name} at {}.", self.polity_name(pid), port.2));
        Ok(id)
    }

    /// March (or ship) an army to `(lat, lon)` by the fastest land or amphibious route.
    pub fn order_army(&mut self, world: &ContinuumWorld, army_id: u32, target_lat: f32, target_lon: f32) -> Result<(), String> {
        let a = self.army(army_id).ok_or("No such army")?;
        // Clicking near any Port (including tiny 1-pixel islands like Malta) snaps
        // cleanly onto that port's landing pixel so coastal assaults never miss.
        let (t_lat, t_lon) = self
            .ports
            .iter()
            .map(|p| (p, great_circle_km(target_lat, target_lon, p.land_lat, p.land_lon)))
            .filter(|&(_, d)| d <= 55.0)
            .min_by(|x, y| x.1.total_cmp(&y.1))
            .map(|(p, _)| (p.land_lat, p.land_lon))
            .unwrap_or((target_lat, target_lon));
        let ports = self.friendly_ports(a.owner);
        let route = find_army_route(world, self.era, (a.lat, a.lon), (t_lat, t_lon), &ports)
            .ok_or("No route: unreachable overland and no friendly port to embark")?;
        let a = self.armies.iter_mut().find(|a| a.id == army_id).unwrap();
        a.waypoints = route.waypoints;
        Ok(())
    }

    /// Sail a fleet to the navigable water nearest `(lat, lon)`.
    pub fn order_fleet(&mut self, world: &ContinuumWorld, fleet_id: u32, target_lat: f32, target_lon: f32) -> Result<(), String> {
        let f = self.fleet(fleet_id).ok_or("No such fleet")?;
        let goal = world
            .nearest_water_near(target_lat, target_lon, self.era, 4)
            .ok_or("Fleets sail on navigable water")?;
        let (pts, _) = find_sea_path(world, self.era, (f.lat, f.lon), goal).ok_or("No sea route to there")?;
        let f = self.fleets.iter_mut().find(|f| f.id == fleet_id).unwrap();
        f.waypoints = pts.into_iter().skip(1).collect();
        Ok(())
    }

    // ---- Simulation -------------------------------------------------------

    /// Advance the campaign by `sim_days` using the latest GPU snapshot.
    pub fn tick(&mut self, sim_days: f32, world: &ContinuumWorld, snapshot: &FieldSnapshot) {
        if sim_days <= 0.0 || self.awaiting_capital {
            return;
        }
        let dt = sim_days.min(2.0);
        let day_before = self.sim_days;
        self.sim_days += dt as f64;
        if self.lanes_dirty {
            self.rebuild_lanes(world);
        }
        self.move_units(world, dt);
        self.update_supply(snapshot, dt);
        let pulse_now = day_before.floor() != self.sim_days.floor();
        self.resolve_combat(world, snapshot, dt, pulse_now);
        self.resolve_captures(snapshot, dt);
        self.economy(dt);
        self.run_ai(world, snapshot, dt);
        for p in &mut self.pulses {
            p.age += dt;
        }
        self.pulses.retain(|p| p.age < PULSE_DAYS);
    }

    fn move_units(&mut self, world: &ContinuumWorld, dt: f32) {
        let era = self.era;
        let params = era.params();
        let convoy = params.fleet_speed_km_per_day * crate::pathfind::CONVOY_SPEED_FACTOR;
        let port_sites: Vec<(usize, f32, f32)> = self.ports.iter().map(|p| (p.owner, p.land_lat, p.land_lon)).collect();
        let mut landings: Vec<(usize, String, bool)> = Vec::new();
        for a in &mut self.armies {
            if a.waypoints.is_empty() {
                continue;
            }
            if a.landing_penalty_days > 0.0 {
                a.landing_penalty_days = (a.landing_penalty_days - dt).max(0.0);
                continue;
            }
            let mut budget_days = dt;
            let mut guard = 0;
            while budget_days > 1e-5 && !a.waypoints.is_empty() && guard < 64 {
                guard += 1;
                let (tl, to, sea) = a.waypoints[0];
                let speed = if sea {
                    convoy
                } else {
                    params.army_speed_km_per_day * (0.35 + 0.65 * world.land_cond_at(a.lat, a.lon).max(0.05)) * a.supply.speed_mult()
                };
                let km = speed * budget_days;
                let dist = great_circle_km(a.lat, a.lon, tl, to);
                a.embarked = sea;
                let ((la, lo), reached) = step_toward((a.lat, a.lon), (tl, to), km);
                a.lat = la;
                a.lon = lo;
                if !reached {
                    break;
                }
                budget_days -= dist / speed.max(1e-3);
                a.waypoints.remove(0);
                let next_sea = a.waypoints.first().map(|w| w.2);
                if sea && next_sea != Some(true) {
                    // Disembark.
                    a.embarked = false;
                    let at_port = port_sites
                        .iter()
                        .any(|&(o, pl, po)| o == a.owner && great_circle_km(a.lat, a.lon, pl, po) < 60.0);
                    if !at_port {
                        a.landing_penalty_days = crate::pathfind::BEACH_LANDING_DAYS;
                    } else {
                        a.landing_penalty_days = crate::pathfind::PORT_LANDING_DAYS;
                    }
                    landings.push((a.owner, a.name.clone(), at_port));
                    break;
                }
            }
        }
        for (owner, name, at_port) in landings {
            let txt = if at_port {
                format!("{} disembarks at a friendly port.", name)
            } else {
                format!("{} storms ashore on an open beach!", name)
            };
            self.push_log(Some(owner), txt);
        }
        let fleet_speed = params.fleet_speed_km_per_day;
        for f in &mut self.fleets {
            let mut budget_km = fleet_speed * f.supply.speed_mult() * dt;
            while budget_km > 1e-3 && !f.waypoints.is_empty() {
                let (tl, to) = f.waypoints[0];
                let dist = great_circle_km(f.lat, f.lon, tl, to);
                let ((la, lo), reached) = step_toward((f.lat, f.lon), (tl, to), budget_km);
                f.lat = la;
                f.lon = lo;
                if !reached {
                    break;
                }
                budget_km -= dist;
                f.waypoints.remove(0);
            }
        }
    }

    fn update_supply(&mut self, snap: &FieldSnapshot, dt: f32) {
        let port_water: Vec<(usize, f32, f32)> = self.ports.iter().map(|p| (p.owner, p.water_lat, p.water_lon)).collect();
        let port_reach = |owner: usize, lat: f32, lon: f32| -> f32 {
            let d = port_water
                .iter()
                .filter(|p| p.0 == owner)
                .map(|p| great_circle_km(lat, lon, p.1, p.2))
                .fold(f32::INFINITY, f32::min);
            (1.0 - d / 1500.0).clamp(0.0, 1.0) * 0.5
        };
        for a in &mut self.armies {
            let o = a.owner.min(MAX_POLITIES - 1);
            let level = if a.embarked {
                snap.sample_sea(a.lat, a.lon)[o].max(port_reach(a.owner, a.lat, a.lon))
            } else {
                snap.sample_land(a.lat, a.lon)[o]
            };
            a.supply = SupplyStatus::from_level(level);
        }
        for f in &mut self.fleets {
            let o = f.owner.min(MAX_POLITIES - 1);
            let level = snap.sample_sea(f.lat, f.lon)[o] + port_reach(f.owner, f.lat, f.lon);
            f.supply = SupplyStatus::from_level(level);
        }
        // Reinforcement and attrition.
        let treasury: Vec<f32> = self.polities.iter().map(|p| p.treasury).collect();
        for a in &mut self.armies {
            let paid = treasury.get(a.owner).copied().unwrap_or(0.0) > 0.0;
            match a.supply {
                SupplyStatus::Supplied(_) if paid && !a.in_combat && !a.embarked => {
                    a.strength = (a.strength + 1.6 * dt).min(100.0);
                }
                SupplyStatus::Supplied(_) => {}
                SupplyStatus::Strained(_) => a.strength -= 0.3 * dt,
                SupplyStatus::CutOff => a.strength -= 2.5 * dt,
            }
            if !paid {
                a.strength -= 0.5 * dt;
            }
        }
        for f in &mut self.fleets {
            let paid = treasury.get(f.owner).copied().unwrap_or(0.0) > 0.0;
            match f.supply {
                SupplyStatus::Supplied(_) if paid && !f.in_combat => f.strength = (f.strength + 1.2 * dt).min(100.0),
                SupplyStatus::Supplied(_) => {}
                SupplyStatus::Strained(_) => f.strength -= 0.2 * dt,
                SupplyStatus::CutOff => f.strength -= 1.5 * dt,
            }
        }
    }

    fn defense_at(&self, world: &ContinuumWorld, snap: &FieldSnapshot, owner: usize, lat: f32, lon: f32) -> f32 {
        let mut d = 1.0 + 0.9 * world.ruggedness_at(lat, lon);
        if world.elev_at(lat, lon) > 1000.0 {
            d += 0.25;
        }
        if self
            .cities
            .iter()
            .any(|c| c.owner == owner && great_circle_km(lat, lon, c.lat, c.lon) < CAPTURE_KM)
        {
            d += 0.4;
        } else if self
            .ports
            .iter()
            .any(|p| p.owner == owner && great_circle_km(lat, lon, p.land_lat, p.land_lon) < CAPTURE_KM)
        {
            d += 0.2;
        }
        let home = snap.sample_land(lat, lon)[owner.min(MAX_POLITIES - 1)].min(1.0);
        d * (1.0 + 0.3 * home)
    }

    fn resolve_combat(&mut self, world: &ContinuumWorld, snap: &FieldSnapshot, dt: f32, pulse_now: bool) {
        let na = self.armies.len();
        let nf = self.fleets.len();
        let mut army_dmg = vec![0.0f32; na];
        let mut fleet_dmg = vec![0.0f32; nf];
        let mut army_fight = vec![false; na];
        let mut fleet_fight = vec![false; nf];
        let mut pulses = Vec::new();

        // Army vs army (on land).
        let defense: Vec<f32> = self
            .armies
            .iter()
            .map(|a| self.defense_at(world, snap, a.owner, a.lat, a.lon))
            .collect();
        for i in 0..na {
            for j in (i + 1)..na {
                let (a, b) = (&self.armies[i], &self.armies[j]);
                if a.owner == b.owner || a.embarked || b.embarked {
                    continue;
                }
                if great_circle_km(a.lat, a.lon, b.lat, b.lon) > ARMY_ENGAGE_KM {
                    continue;
                }
                army_fight[i] = true;
                army_fight[j] = true;
                army_dmg[j] += 0.09 * a.strength * a.supply.combat_mult() / defense[j] * dt;
                army_dmg[i] += 0.09 * b.strength * b.supply.combat_mult() / defense[i] * dt;
                if pulse_now {
                    pulses.push(mid(a.lat, a.lon, b.lat, b.lon, false));
                }
            }
        }
        // Fleet vs fleet.
        for i in 0..nf {
            for j in (i + 1)..nf {
                let (a, b) = (&self.fleets[i], &self.fleets[j]);
                if a.owner == b.owner || great_circle_km(a.lat, a.lon, b.lat, b.lon) > FLEET_ENGAGE_KM {
                    continue;
                }
                fleet_fight[i] = true;
                fleet_fight[j] = true;
                let sb = snap.sample_sea(b.lat, b.lon)[b.owner.min(MAX_POLITIES - 1)].min(1.0);
                let sa = snap.sample_sea(a.lat, a.lon)[a.owner.min(MAX_POLITIES - 1)].min(1.0);
                fleet_dmg[j] += 0.10 * a.strength * a.supply.combat_mult() / (1.0 + 0.25 * sb) * dt;
                fleet_dmg[i] += 0.10 * b.strength * b.supply.combat_mult() / (1.0 + 0.25 * sa) * dt;
                if pulse_now {
                    pulses.push(mid(a.lat, a.lon, b.lat, b.lon, true));
                }
            }
        }
        // Fleets intercept embarked convoys.
        for (fi, f) in self.fleets.iter().enumerate() {
            for (ai, a) in self.armies.iter().enumerate() {
                if !a.embarked || a.owner == f.owner {
                    continue;
                }
                if great_circle_km(a.lat, a.lon, f.lat, f.lon) > CONVOY_INTERCEPT_KM {
                    continue;
                }
                fleet_fight[fi] = true;
                army_fight[ai] = true;
                army_dmg[ai] += 0.35 * f.strength * f.supply.combat_mult() * dt;
                fleet_dmg[fi] += 0.02 * a.strength * dt;
                if pulse_now {
                    pulses.push(mid(a.lat, a.lon, f.lat, f.lon, true));
                }
            }
        }

        for (i, a) in self.armies.iter_mut().enumerate() {
            a.in_combat = army_fight[i];
            a.strength -= army_dmg[i];
        }
        for (i, f) in self.fleets.iter_mut().enumerate() {
            f.in_combat = fleet_fight[i];
            f.strength -= fleet_dmg[i];
        }
        self.pulses.extend(pulses);

        // Casualties.
        let dead_armies: Vec<(usize, String, bool)> = self
            .armies
            .iter()
            .filter(|a| a.strength <= 1.0)
            .map(|a| (a.owner, a.name.clone(), a.embarked))
            .collect();
        let dead_fleets: Vec<(usize, String)> =
            self.fleets.iter().filter(|f| f.strength <= 1.0).map(|f| (f.owner, f.name.clone())).collect();
        self.armies.retain(|a| a.strength > 1.0);
        self.fleets.retain(|f| f.strength > 1.0);
        for (o, n, at_sea) in dead_armies {
            let pn = self.polity_name(o).to_string();
            let txt = if at_sea {
                format!("{pn}'s {n} is sunk at sea with all hands!")
            } else {
                format!("{pn}'s {n} has been destroyed.")
            };
            self.push_log(Some(o), txt);
        }
        for (o, n) in dead_fleets {
            let pn = self.polity_name(o).to_string();
            self.push_log(Some(o), format!("{pn}'s {n} goes down."));
        }
    }

    fn resolve_captures(&mut self, snap: &FieldSnapshot, dt: f32) {
        // (kind 0 = city, 1 = port, index, new owner)
        let mut flips: Vec<(u8, usize, usize)> = Vec::new();
        let armies = &self.armies;
        let besiege = |owner: usize, siege: &mut f32, siege_by: &mut Option<usize>, lat: f32, lon: f32| -> Option<usize> {
            let mut attackers: Vec<&Army> = armies
                .iter()
                .filter(|a| !a.embarked && a.owner != owner && great_circle_km(lat, lon, a.lat, a.lon) < CAPTURE_KM)
                .collect();
            let defended = armies
                .iter()
                .any(|a| !a.embarked && a.owner == owner && great_circle_km(lat, lon, a.lat, a.lon) < CAPTURE_KM);
            if attackers.is_empty() || defended {
                *siege = (*siege - 2.0 * dt).max(0.0);
                if *siege == 0.0 {
                    *siege_by = None;
                }
                return None;
            }
            attackers.sort_by(|a, b| b.strength.total_cmp(&a.strength));
            let att = attackers[0].owner;
            if *siege_by != Some(att) {
                *siege_by = Some(att);
                *siege = 0.0;
            }
            let field = snap.sample_land(lat, lon);
            let rate = if field[att.min(MAX_POLITIES - 1)] > field[owner.min(MAX_POLITIES - 1)] { 3.0 } else { 1.0 };
            *siege += rate * dt;
            (*siege >= CAPTURE_DAYS).then_some(att)
        };
        for (i, c) in self.cities.iter_mut().enumerate() {
            if let Some(att) = besiege(c.owner, &mut c.siege, &mut c.siege_by, c.lat, c.lon) {
                flips.push((0, i, att));
            }
        }
        for (i, p) in self.ports.iter_mut().enumerate() {
            if let Some(att) = besiege(p.owner, &mut p.siege, &mut p.siege_by, p.land_lat, p.land_lon) {
                flips.push((1, i, att));
            }
        }
        for (kind, i, att) in flips {
            if kind == 0 {
                let old = self.cities[i].owner;
                let was_capital = self.cities[i].is_capital;
                {
                    let c = &mut self.cities[i];
                    c.owner = att;
                    c.is_capital = false;
                    c.size = (c.size * 0.85).max(1.0);
                    c.siege = 0.0;
                    c.siege_by = None;
                }
                let name = self.cities[i].name.clone();
                let (on, an) = (self.polity_name(old).to_string(), self.polity_name(att).to_string());
                self.push_log(Some(att), format!("{an} captures {name} from {on}!"));
                if was_capital {
                    let next = self
                        .cities
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.owner == old)
                        .max_by(|a, b| a.1.size.total_cmp(&b.1.size))
                        .map(|(k, _)| k);
                    if let Some(k) = next {
                        self.cities[k].is_capital = true;
                        let nn = self.cities[k].name.clone();
                        self.push_log(Some(old), format!("{on} moves its capital to {nn}."));
                    }
                }
            } else {
                let old = self.ports[i].owner;
                {
                    let p = &mut self.ports[i];
                    p.owner = att;
                    p.siege = 0.0;
                    p.siege_by = None;
                    p.incoming_lane_feed = 0.0;
                }
                self.lanes_dirty = true;
                let name = self.ports[i].name.clone();
                let (on, an) = (self.polity_name(old).to_string(), self.polity_name(att).to_string());
                self.push_log(Some(att), format!("{an} seizes the port of {name} from {on}!"));
            }
        }
        // Eliminations.
        for pid in 0..self.polities.len() {
            if !self.polities[pid].alive {
                continue;
            }
            let has = self.cities.iter().any(|c| c.owner == pid) || self.ports.iter().any(|p| p.owner == pid);
            if !has {
                self.polities[pid].alive = false;
                self.armies.retain(|a| a.owner != pid);
                self.fleets.retain(|f| f.owner != pid);
                let n = self.polities[pid].name.clone();
                self.push_log(Some(pid), format!("{n} has fallen."));
                if self.polities[pid].is_player {
                    self.game_over = Some(format!("{n} has fallen. Start a new campaign from the Theater menu."));
                }
            }
        }
        if self.game_over.is_none() {
            let rivals_alive = self.polities.iter().any(|p| !p.is_player && p.alive);
            if !rivals_alive && self.polities.len() > 1 {
                self.game_over = Some("Every rival has fallen: your realm stands alone. Victory!".into());
            }
        }
    }

    fn economy(&mut self, dt: f32) {
        for p in &mut self.polities {
            if !p.alive {
                p.net_income = 0.0;
                continue;
            }
            let pid = p.id;
            let mut upkeep = 0.0;
            for a in self.armies.iter().filter(|a| a.owner == pid) {
                upkeep += 0.10 + 0.0006 * a.strength;
                if matches!(a.supply, SupplyStatus::Supplied(_)) && a.strength < 100.0 && !a.in_combat && !a.embarked {
                    upkeep += 0.25; // reinforcements
                }
            }
            upkeep += 0.15 * self.fleets.iter().filter(|f| f.owner == pid).count() as f32;
            upkeep += self.cities.iter().filter(|c| c.owner == pid).map(|c| 0.02 * c.size).sum::<f32>();
            upkeep += 0.05 * self.ports.iter().filter(|q| q.owner == pid).count() as f32;
            p.upkeep = upkeep;
            p.net_income = p.harvest_income + p.trade_income - upkeep;
            p.treasury += p.net_income * dt;
        }
        for c in &mut self.cities {
            let growth = 0.004 * (0.9 * c.arability + 0.5 * c.local_influence.min(1.2) - 0.45);
            c.size = (c.size + growth * dt).clamp(1.0, 2.5);
        }
    }

    // ---- Regional AI ------------------------------------------------------

    fn run_ai(&mut self, world: &ContinuumWorld, snap: &FieldSnapshot, dt: f32) {
        let n = self.polities.len();
        if n == 0 {
            return;
        }
        for p in &mut self.polities {
            p.ai_cooldown -= dt;
        }
        // At most one AI realm thinks per tick (keeps pathfinding off the frame budget).
        for k in 0..n {
            let pid = (self.ai_turn_rr + k) % n;
            let p = &self.polities[pid];
            if p.is_player || !p.alive || p.ai_cooldown > 0.0 {
                continue;
            }
            self.polities[pid].ai_cooldown = 4.0 + 2.0 * self.rand();
            self.ai_turn_rr = (pid + 1) % n;
            self.ai_act(world, snap, pid);
            break;
        }
    }

    fn ai_act(&mut self, world: &ContinuumWorld, snap: &FieldSnapshot, pid: usize) {
        let my_cities: Vec<(u32, f32, f32)> =
            self.cities.iter().filter(|c| c.owner == pid).map(|c| (c.id, c.lat, c.lon)).collect();
        if my_cities.is_empty() && !self.ports.iter().any(|p| p.owner == pid) {
            return;
        }
        // Threatened cities: enemy armies within 450 km.
        let mut threats: Vec<(f32, f32, f32)> = Vec::new(); // (lat, lon, threat)
        for &(_, cl, co) in &my_cities {
            let t: f32 = self
                .armies
                .iter()
                .filter(|a| a.owner != pid)
                .map(|a| {
                    let d = great_circle_km(cl, co, a.lat, a.lon);
                    if d < 450.0 {
                        a.strength / 100.0 * (1.0 - d / 450.0)
                    } else {
                        0.0
                    }
                })
                .sum();
            if t > 0.05 {
                threats.push((cl, co, t));
            }
        }
        threats.sort_by(|a, b| b.2.total_cmp(&a.2));
        let my_armies = self.armies.iter().filter(|a| a.owner == pid).count();
        let my_fleets = self.fleets.iter().filter(|f| f.owner == pid).count();
        let my_ports: Vec<(f32, f32)> =
            self.ports.iter().filter(|p| p.owner == pid).map(|p| (p.land_lat, p.land_lon)).collect();
        let treasury = self.polities[pid].treasury;
        let reserve = if threats.is_empty() { 25.0 } else { 5.0 };
        let army_cap = (2 + my_cities.len() / 3).min(MAX_ARMIES);

        // ---- 1. Build ----
        let roll = self.rand();
        if my_armies < army_cap && treasury > ARMY_COST + reserve && (!threats.is_empty() || roll < 0.45) {
            let at = threats
                .first()
                .map(|t| (t.0, t.1))
                .or_else(|| self.cities.iter().find(|c| c.owner == pid && c.is_capital).map(|c| (c.lat, c.lon)))
                .or_else(|| my_cities.first().map(|c| (c.1, c.2)));
            if let Some((la, lo)) = at {
                let _ = self.try_raise_army(world, pid, la, lo);
            }
        } else if !my_ports.is_empty() && my_fleets < my_ports.len().min(3) && treasury > FLEET_COST + reserve && roll < 0.65 {
            // Prefer the port whose lanes are least secure.
            let port = self
                .ports
                .iter()
                .filter(|p| p.owner == pid)
                .max_by(|a, b| a.blockade.total_cmp(&b.blockade))
                .map(|p| (p.land_lat, p.land_lon));
            if let Some((la, lo)) = port {
                let _ = self.try_build_fleet(world, pid, la, lo);
            }
        } else if treasury > CITY_COST + reserve && my_cities.len() < 12 && roll < 0.85 {
            if let Some((la, lo)) = self.ai_city_site(world, snap, pid, &my_cities) {
                let _ = self.found_city(world, snap, pid, la, lo);
            }
        } else if treasury > PORT_COST + reserve && my_ports.len() < 4 {
            if let Some((la, lo)) = self.ai_port_site(world, snap, pid, &my_cities) {
                let _ = self.build_port(world, snap, pid, la, lo);
            }
        }

        // ---- 2. One army order ----
        let idle: Vec<(u32, f32, f32, f32)> = self
            .armies
            .iter()
            .filter(|a| a.owner == pid && a.waypoints.is_empty() && !a.in_combat && a.landing_penalty_days <= 0.0)
            .map(|a| (a.id, a.lat, a.lon, a.strength))
            .collect();
        if let Some(threat) = threats.first().copied() {
            let covered = self
                .armies
                .iter()
                .any(|a| a.owner == pid && great_circle_km(a.lat, a.lon, threat.0, threat.1) < 100.0);
            if !covered {
                if let Some(&(id, ..)) = idle
                    .iter()
                    .min_by(|a, b| great_circle_km(a.1, a.2, threat.0, threat.1).total_cmp(&great_circle_km(b.1, b.2, threat.0, threat.1)))
                {
                    let _ = self.order_army(world, id, threat.0, threat.1);
                    return self.ai_fleet_order(world, pid);
                }
            }
        }
        if let Some(&(id, al, ao, st)) = idle.iter().max_by(|a, b| a.3.total_cmp(&b.3)) {
            if st >= 60.0 && self.sim_days >= AI_CALM_DAYS as f64 {
                // Push a contested marchland or raid a weakly held site; strongly
                // held heartlands are left alone unless they lie in our marches.
                let mut best: Option<(f32, f32, f32)> = None;
                let sites = self
                    .cities
                    .iter()
                    .filter(|c| c.owner != pid)
                    .map(|c| (c.lat, c.lon, c.owner, if c.is_capital { 0.5 } else { 0.0 }))
                    .chain(self.ports.iter().filter(|p| p.owner != pid).map(|p| (p.land_lat, p.land_lon, p.owner, 0.0)))
                    .collect::<Vec<_>>();
                for (sl, so, owner, cap) in sites {
                    let d = great_circle_km(al, ao, sl, so);
                    if d > 900.0 {
                        continue;
                    }
                    let field = snap.sample_land(sl, so);
                    let hold = field[owner.min(MAX_POLITIES - 1)];
                    let mine = field[pid.min(MAX_POLITIES - 1)];
                    let marchland = mine > 0.08 && mine >= 0.5 * hold;
                    let weak = hold < 0.45;
                    if !(marchland || weak) {
                        continue;
                    }
                    let guard: f32 = self
                        .armies
                        .iter()
                        .filter(|a| a.owner == owner && great_circle_km(a.lat, a.lon, sl, so) < 250.0)
                        .map(|a| a.strength / 100.0)
                        .sum();
                    if guard > 0.8 * st / 100.0 {
                        continue;
                    }
                    let score = d / 600.0 + 1.6 * guard + 1.2 * hold + cap - 0.4 * self.rand();
                    if best.map_or(true, |b| score < b.2) {
                        best = Some((sl, so, score));
                    }
                }
                if let Some((sl, so, score)) = best {
                    if score < 2.6 {
                        let _ = self.order_army(world, id, sl, so);
                    }
                }
            } else if let Some(cap) = self.cities.iter().find(|c| c.owner == pid && c.is_capital) {
                if great_circle_km(al, ao, cap.lat, cap.lon) > 150.0 {
                    let (cl, co) = (cap.lat, cap.lon);
                    let _ = self.order_army(world, id, cl, co);
                }
            }
        }
        self.ai_fleet_order(world, pid);
    }

    fn ai_fleet_order(&mut self, world: &ContinuumWorld, pid: usize) {
        let idle: Vec<(u32, f32, f32)> = self
            .fleets
            .iter()
            .filter(|f| f.owner == pid && f.waypoints.is_empty() && !f.in_combat)
            .map(|f| (f.id, f.lat, f.lon))
            .collect();
        let Some(&(id, fl, fo)) = idle.first() else { return };
        // a) Protect our most threatened lane.
        let own = self
            .lanes
            .iter()
            .filter(|l| l.owner == pid && l.throughput < 0.75)
            .filter_map(|l| l.min_security_pos.map(|p| (p, l.throughput)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(((la, lo), _)) = own {
            if great_circle_km(fl, fo, la, lo) > 60.0 {
                let _ = self.order_fleet(world, id, la, lo);
                return;
            }
        }
        // b) Hunt a nearby enemy fleet or convoy.
        let prey = self
            .fleets
            .iter()
            .filter(|f| f.owner != pid)
            .map(|f| (f.lat, f.lon, great_circle_km(fl, fo, f.lat, f.lon)))
            .chain(
                self.armies
                    .iter()
                    .filter(|a| a.owner != pid && a.embarked)
                    .map(|a| (a.lat, a.lon, 0.6 * great_circle_km(fl, fo, a.lat, a.lon))),
            )
            .filter(|p| p.2 < 900.0)
            .min_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((la, lo, _)) = prey {
            let _ = self.order_fleet(world, id, la, lo);
            return;
        }
        // c) Blockade the nearest rival lane at its point closest to us.
        let mut best: Option<(f32, f32, f32)> = None;
        for l in self.lanes.iter().filter(|l| l.owner != pid) {
            for &(la, lo) in l.samples.iter().step_by(3) {
                let d = great_circle_km(fl, fo, la, lo);
                if d < 1600.0 && best.map_or(true, |b| d < b.2) {
                    best = Some((la, lo, d));
                }
            }
        }
        if let Some((la, lo, d)) = best {
            if d > 80.0 {
                let _ = self.order_fleet(world, id, la, lo);
            }
        }
    }

    fn ai_city_site(&mut self, world: &ContinuumWorld, snap: &FieldSnapshot, pid: usize, mine: &[(u32, f32, f32)]) -> Option<(f32, f32)> {
        if mine.is_empty() {
            return None;
        }
        let mut best: Option<(f32, f32, f32)> = None;
        for _ in 0..28 {
            let k = (self.rand() * mine.len() as f32) as usize % mine.len();
            let (_, cl, co) = mine[k];
            let b = self.rand() * std::f32::consts::TAU;
            let d = 200.0 + 380.0 * self.rand();
            let (la, lo) = destination(cl, co, b, d);
            if !world.is_land(la, lo, self.era) {
                continue;
            }
            let field = snap.sample_land(la, lo);
            let f = field[pid.min(MAX_POLITIES - 1)];
            if !(0.18..=0.50).contains(&f) {
                continue;
            }
            let rival = field.iter().enumerate().filter(|(i, _)| *i != pid).map(|(_, v)| *v).fold(0.0, f32::max);
            if rival > f {
                continue;
            }
            let ar = world.arability_at(la, lo);
            if ar < 0.30 || self.can_found_city(world, snap, pid, la, lo).is_err() {
                continue;
            }
            let river = (world.river_rank_at(la, lo) as f32 / 255.0).min(1.0);
            let score = ar + 0.3 * river + 0.15 * self.rand();
            if best.map_or(true, |b| score > b.2) {
                best = Some((la, lo, score));
            }
        }
        best.map(|b| (b.0, b.1))
    }

    fn ai_port_site(&mut self, world: &ContinuumWorld, snap: &FieldSnapshot, pid: usize, mine: &[(u32, f32, f32)]) -> Option<(f32, f32)> {
        if mine.is_empty() {
            return None;
        }
        let mut best: Option<(f32, f32, f32)> = None;
        for _ in 0..28 {
            let k = (self.rand() * mine.len() as f32) as usize % mine.len();
            let (_, cl, co) = mine[k];
            let b = self.rand() * std::f32::consts::TAU;
            let d = 350.0 * self.rand();
            let (la, lo) = destination(cl, co, b, d);
            let Some((wl, wo)) = world.nearest_water_near(la, lo, self.era, 3) else { continue };
            let Some((sl, so)) = world.nearest_land_near(wl, wo, self.era, 1) else { continue };
            if self.can_build_port(world, snap, pid, sl, so).is_err() {
                continue;
            }
            // Prefer coasts far from our existing ports (a new basin).
            let spread = self.nearest_friendly_port_km(pid, wl, wo).min(2500.0);
            let score = spread / 1000.0 + 0.2 * self.rand();
            if best.map_or(true, |b| score > b.2) {
                best = Some((sl, so, score));
            }
        }
        best.map(|b| (b.0, b.1))
    }
}

fn mid(la: f32, lo: f32, lb: f32, ob: f32, naval: bool) -> BattlePulse {
    let p = (latlon_to_unit(la, lo) + latlon_to_unit(lb, ob)) * 0.5;
    let (lat, lon) = unit_to_latlon(p);
    BattlePulse {
        lat,
        lon,
        age: 0.0,
        is_naval: naval,
    }
}

fn bearing(lat1: f32, lon1: f32, lat2: f32, lon2: f32) -> f32 {
    let dlon = lon2 - lon1;
    let y = dlon.sin() * lat2.cos();
    let x = lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * dlon.cos();
    y.atan2(x)
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn build_snap_cells(world: &ContinuumWorld) -> Vec<SnapCell> {
    let bx = world.width / SNAP_W;
    let by = world.height / SNAP_H;
    let mut out = vec![SnapCell::default(); SNAP_W * SNAP_H];
    for cy in 0..SNAP_H {
        let lat = std::f32::consts::FRAC_PI_2 - (cy as f32 + 0.5) / SNAP_H as f32 * std::f32::consts::PI;
        for cx in 0..SNAP_W {
            let (mut land, mut sea, mut ar) = (0usize, 0usize, 0.0f32);
            for y in cy * by..(cy + 1) * by {
                for x in cx * bx..(cx + 1) * bx {
                    let i = world.idx(x, y);
                    match world.water_class[i] {
                        crate::continuum::WATER_LAND => {
                            land += 1;
                            ar += world.arability[i] as f32 / 255.0;
                        }
                        crate::continuum::WATER_COASTAL | crate::continuum::WATER_OPEN_OCEAN => sea += 1,
                        _ => {}
                    }
                }
            }
            let n = (bx * by) as f32;
            out[cy * SNAP_W + cx] = SnapCell {
                area: lat.cos().max(0.0),
                land_frac: land as f32 / n,
                sea_frac: sea as f32 / n,
                arability: if land > 0 { ar / land as f32 } else { 0.0 },
            };
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::OnceLock;

    fn world() -> &'static ContinuumWorld {
        static W: OnceLock<ContinuumWorld> = OnceLock::new();
        W.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
            ContinuumWorld::load_dir(&dir).expect("load continuum + overlays")
        })
    }

    /// Synthetic fluid: each polity radiates from its cities / ports / units.
    fn fake_snapshot(c: &Campaign) -> FieldSnapshot {
        let mut s = FieldSnapshot::new();
        for y in 0..SNAP_H {
            for x in 0..SNAP_W {
                let (lat, lon) = crate::continuum::uv_to_latlon((x as f32 + 0.5) / SNAP_W as f32, (y as f32 + 0.5) / SNAP_H as f32);
                let i = y * SNAP_W + x;
                for city in &c.cities {
                    let d = great_circle_km(lat, lon, city.lat, city.lon);
                    let v = 1.2 * (-d / 350.0).exp();
                    s.land[i][city.owner] = s.land[i][city.owner].max(v);
                }
                for p in &c.ports {
                    let d = great_circle_km(lat, lon, p.water_lat, p.water_lon);
                    let v = 1.1 * (-d / 300.0).exp();
                    s.sea[i][p.owner] = s.sea[i][p.owner].max(v);
                }
                for f in &c.fleets {
                    let d = great_circle_km(lat, lon, f.lat, f.lon);
                    let v = 1.3 * (-d / 250.0).exp();
                    s.sea[i][f.owner] = s.sea[i][f.owner].max(v);
                }
            }
        }
        s
    }

    #[test]
    fn warmup_scales_with_era_bloom() {
        assert_eq!(warmup_substeps(Era::Napoleonic), 600);
        assert!(warmup_substeps(Era::Ancient) < warmup_substeps(Era::Napoleonic));
        assert!(warmup_substeps(Era::Rail) > warmup_substeps(Era::Napoleonic));
        assert!(warmup_substeps(Era::Modern) <= 1200);
        assert!(Era::ALL.iter().all(|&e| warmup_substeps(e) > WARMUP_SUBSTEPS));
    }

    #[test]
    fn europe_preset_is_geographically_valid() {
        let w = world();
        let c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        assert_eq!(c.polities.len(), 7);
        assert!(c.polities[0].is_player && c.polities[0].name == "France");
        for city in &c.cities {
            assert!(w.is_land(city.lat, city.lon, c.era), "{} not on land", city.name);
        }
        for p in &c.ports {
            assert!(w.is_navigable_water(p.water_lat, p.water_lon, c.era), "{} water anchor dry", p.name);
            assert!(great_circle_km(p.land_lat, p.land_lon, p.water_lat, p.water_lon) < 180.0, "{}", p.name);
        }
        for f in &c.fleets {
            assert!(w.is_navigable_water(f.lat, f.lon, c.era), "{} not at sea", f.name);
        }
        assert!(c.armies.iter().all(|a| w.is_land(a.lat, a.lon, c.era)));
        for pid in 0..7 {
            assert_eq!(c.cities.iter().filter(|x| x.owner == pid && x.is_capital).count(), 1);
        }
        let (land, sea) = c.build_gpu_sources();
        assert!(land.len() <= crate::gpu_sim::MAX_SOURCES && sea.len() <= crate::gpu_sim::MAX_SOURCES);
        assert!(land.iter().chain(sea.iter()).all(|s| s.strength > 0.0 && s.radius_rad > 0.0));
    }

    #[test]
    fn every_theater_seeds() {
        let w = world();
        for t in ["Eurasia", "Americas"] {
            let mut c = Campaign::new(w, Era::Napoleonic, t);
            assert!(c.polities.len() >= 6, "{t}");
            assert!(c.cities.len() >= 20 && c.ports.len() >= 10 && c.fleets.len() >= 5, "{t}");
            c.rebuild_lanes(w);
            assert!(c.lanes.len() >= 4, "{t}: {} lanes", c.lanes.len());
        }
        let mut c = Campaign::new(w, Era::Napoleonic, "Custom Start");
        assert!(c.awaiting_capital && c.polities.is_empty());
        assert!(c.found_custom_capital(w, 0.0, (-30.0_f32).to_radians()).is_err(), "mid-Atlantic is water");
        c.found_custom_capital(w, 50.45_f32.to_radians(), 30.52_f32.to_radians()).unwrap();
        assert!(!c.awaiting_capital);
        assert!(c.polities.len() >= 4, "{} polities", c.polities.len());
        assert!(c.polities[0].is_player);
    }

    #[test]
    fn shipping_lanes_form_and_feel_blockades() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        c.rebuild_lanes(w);
        let id = |n: &str| c.ports.iter().find(|p| p.name == n).unwrap().id;
        let (marseille, brest) = (id("Marseille"), id("Brest"));
        let lane = c
            .lanes
            .iter()
            .find(|l| (l.from_port_id == marseille && l.to_port_id == brest) || (l.from_port_id == brest && l.to_port_id == marseille))
            .expect("Marseille <-> Brest lane");
        assert!(lane.sea_km > 2500.0, "around Iberia: {} km", lane.sea_km);
        for &(la, lo) in &lane.waypoints {
            assert!(w.nearest_water_near(la, lo, c.era, 1).is_some());
        }
        // Unopposed lanes run at full throughput.
        let mut snap = FieldSnapshot::new();
        c.on_snapshot(&snap);
        assert!(c.lanes.iter().all(|l| l.throughput > 0.95));
        // A British blockade squadron parked at Gibraltar strangles the French lane.
        for (i, cell) in snap.sea.iter_mut().enumerate() {
            let (x, y) = (i % SNAP_W, i / SNAP_W);
            let (lat, lon) = crate::continuum::uv_to_latlon((x as f32 + 0.5) / SNAP_W as f32, (y as f32 + 0.5) / SNAP_H as f32);
            if great_circle_km(lat, lon, 35.95_f32.to_radians(), (-5.6_f32).to_radians()) < 300.0 {
                cell[1] = 1.2;
            }
        }
        c.sim_days += 10.0;
        c.on_snapshot(&snap);
        let lane = c
            .lanes
            .iter()
            .find(|l| (l.from_port_id == marseille && l.to_port_id == brest) || (l.from_port_id == brest && l.to_port_id == marseille))
            .unwrap();
        assert!(lane.throughput < 0.1, "blockaded throughput {}", lane.throughput);
        let choke = lane.min_security_pos.expect("choke point recorded");
        assert!(great_circle_km(choke.0, choke.1, 35.95_f32.to_radians(), (-5.6_f32).to_radians()) < 350.0);
        let m = c.ports.iter().find(|p| p.name == "Marseille").unwrap();
        assert!(m.blockade > 0.4, "Marseille blockade {}", m.blockade);
        let (land, _) = c.build_gpu_sources();
        assert!(!land.is_empty());
    }

    #[test]
    fn economy_integrates_fertile_land() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        c.rebuild_lanes(w);
        let snap = fake_snapshot(&c);
        c.on_snapshot(&snap);
        let fr = &c.polities[0];
        let eg = &c.polities[6];
        assert!(fr.harvest_income > 0.5, "France harvest {}", fr.harvest_income);
        assert!(fr.land_mass > eg.land_mass * 0.5);
        assert!(fr.trade_income > 0.0);
        let before = fr.treasury;
        c.tick(1.0, w, &snap);
        assert!((c.polities[0].treasury - before - c.polities[0].net_income).abs() < 1.0);
    }

    #[test]
    fn supply_follows_influence() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let snap = fake_snapshot(&c);
        // Teleport a French army deep into the Sahara.
        let a = c.armies.iter_mut().find(|a| a.owner == 0).unwrap();
        let id = a.id;
        a.lat = 24.0_f32.to_radians();
        a.lon = 12.0_f32.to_radians();
        let before = a.strength;
        c.tick(1.0, w, &snap);
        let a = c.army(id).unwrap();
        assert_eq!(a.supply, SupplyStatus::CutOff);
        assert!(a.strength < before - 1.0);
        // Armies at home are supplied.
        let home = c.armies.iter().find(|a| a.owner == 0 && a.id != id).unwrap();
        assert!(matches!(home.supply, SupplyStatus::Supplied(_)), "{:?}", home.supply);
    }

    #[test]
    fn undefended_city_falls_and_capital_moves() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let snap = fake_snapshot(&c);
        // Clear Austrian armies, park a French army on Vienna.
        c.armies.retain(|a| a.owner != 2);
        let vienna = c.cities.iter().find(|x| x.name == "Vienna").unwrap().clone();
        let a = c.armies.iter_mut().find(|a| a.owner == 0).unwrap();
        a.lat = vienna.lat;
        a.lon = vienna.lon + 0.002;
        a.waypoints.clear();
        for _ in 0..12 {
            c.tick(0.5, w, &snap);
        }
        let v = c.cities.iter().find(|x| x.id == vienna.id).unwrap();
        assert_eq!(v.owner, 0, "Vienna should fall after ~4 days");
        assert!(!v.is_capital);
        assert_eq!(c.cities.iter().filter(|x| x.owner == 2 && x.is_capital).count(), 1);
    }

    #[test]
    fn armies_fight_and_fleets_sink_convoys() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let snap = fake_snapshot(&c);
        let fr = c.armies.iter().position(|a| a.owner == 0).unwrap();
        let at = c.armies.iter().position(|a| a.owner == 2).unwrap();
        let (la, lo) = (48.3_f32.to_radians(), 11.0_f32.to_radians());
        for (i, d) in [(fr, 0.0f32), (at, 0.4f32)] {
            c.armies[i].lat = la;
            c.armies[i].lon = lo + d.to_radians();
            c.armies[i].waypoints.clear();
        }
        let (fid, aid) = (c.armies[fr].id, c.armies[at].id);
        c.tick(1.0, w, &snap);
        assert!(c.army(fid).unwrap().in_combat && c.army(aid).unwrap().in_combat);
        assert!(c.army(fid).unwrap().strength < 100.0 && c.army(aid).unwrap().strength < 100.0);

        // An embarked convoy next to an enemy fleet is mauled.
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let fleet = c.fleets.iter().find(|f| f.owner == 1).unwrap().clone();
        let a = c.armies.iter_mut().find(|a| a.owner == 0).unwrap();
        a.lat = fleet.lat;
        a.lon = fleet.lon + 0.01;
        a.embarked = true; // a convoy riding at anchor
        a.waypoints.clear();
        let id = a.id;
        c.tick(1.0, w, &snap);
        let hit = c.army(id).map_or(0.0, |a| a.strength);
        assert!(hit < 75.0, "convoy strength {hit}");
    }

    #[test]
    fn placement_rules() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let snap = fake_snapshot(&c);
        let p = |a: f32, b: f32| (a.to_radians(), b.to_radians());
        // Water, too close, too little influence, fine.
        let (la, lo) = p(45.0, -10.0);
        assert!(c.can_found_city(w, &snap, 0, la, lo).is_err());
        let (la, lo) = p(48.9, 2.6);
        assert!(c.can_found_city(w, &snap, 0, la, lo).unwrap_err().contains("close"));
        let (la, lo) = p(55.0, 60.0);
        assert!(c.can_found_city(w, &snap, 0, la, lo).unwrap_err().contains("influence"));
        let (la, lo) = p(47.3, 0.7); // Tours
        assert_eq!(c.can_found_city(w, &snap, 0, la, lo), Ok(CITY_COST));
        let id = c.found_city(w, &snap, 0, la, lo).unwrap();
        assert!(c.cities.iter().any(|x| x.id == id && x.owner == 0));
        // Ports need a coast.
        let (la, lo) = p(47.0, 2.5);
        assert!(c.can_build_port(w, &snap, 0, la, lo).is_err());
        let (la, lo) = p(47.22, -2.1); // Saint-Nazaire area
        let land = w.nearest_land_near(la, lo, c.era, 2).unwrap();
        let r = c.can_build_port(w, &snap, 0, land.0, land.1);
        assert!(r.is_ok(), "{r:?}");
        // Armies muster at cities; fleets at ports.
        let paris = c.cities.iter().find(|x| x.name == "Paris").unwrap().clone();
        assert!(c.try_raise_army(w, 0, paris.lat, paris.lon).is_ok());
        let (la, lo) = p(46.0, 2.0);
        assert!(c.try_raise_army(w, 0, la, lo).is_err());
        let marseille = c.ports.iter().find(|x| x.name == "Marseille").unwrap().clone();
        c.polities[0].treasury = 500.0;
        let fid = c.try_build_fleet(w, 0, marseille.land_lat, marseille.land_lon).unwrap();
        let f = c.fleet(fid).unwrap();
        assert!(w.is_navigable_water(f.lat, f.lon, c.era));
    }

    #[test]
    fn orders_move_units_and_ai_lives() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        c.rebuild_lanes(w);
        let snap = fake_snapshot(&c);
        let a = c.armies.iter().find(|a| a.owner == 0).unwrap().clone();
        c.order_army(w, a.id, 47.3_f32.to_radians(), 0.7_f32.to_radians()).unwrap();
        assert!(!c.army(a.id).unwrap().waypoints.is_empty());
        let f = c.fleets.iter().find(|f| f.owner == 0).unwrap().clone();
        c.order_fleet(w, f.id, 41.0_f32.to_radians(), 9.0_f32.to_radians()).unwrap();
        for _ in 0..240 {
            c.tick(0.5, w, &snap);
        }
        let a2 = c.army(a.id).map(|x| (x.lat, x.lon));
        if let Some((la, lo)) = a2 {
            assert!(great_circle_km(la, lo, a.lat, a.lon) > 50.0, "army did not move");
        }
        for f in &c.fleets {
            assert!(w.nearest_water_near(f.lat, f.lon, c.era, 1).is_some(), "{} beached", f.name);
        }
        // The AI spent money on something (cities, ports, armies or fleets).
        let ai_built = c.cities.len() > 26 || c.armies.len() > 11 || c.fleets.len() > 9 || c.ports.len() > 17;
        let moved = c.armies.iter().any(|x| x.owner != 0 && !x.waypoints.is_empty()) || c.log.len() > 3;
        assert!(ai_built || moved, "AI idle");
    }

    #[test]
    fn malta_can_be_invaded_and_captured() {
        let w = world();
        let mut c = Campaign::new(w, Era::Napoleonic, "Europe & Med");
        let malta = c.ports.iter().find(|p| p.name == "Malta").unwrap().clone();
        assert!(w.is_land(malta.land_lat, malta.land_lon, c.era), "Malta must sit on a real land pixel");

        // Order a French army (near Marseille) to invade Malta even if clicked slightly offshore.
        let aid = c.armies.iter().find(|a| a.owner == 0).unwrap().id;
        let offshore_lat = malta.land_lat - 0.15_f32.to_radians();
        let offshore_lon = malta.land_lon + 0.15_f32.to_radians();
        c.order_army(w, aid, offshore_lat, offshore_lon)
            .expect("French army should find an amphibious route to Malta");
        assert!(c.army(aid).unwrap().waypoints.iter().any(|w| w.2), "Route to Malta should include a sea leg");

        // Place the landed army on Malta with clear seas and tick until Malta flips to France.
        c.fleets.clear();
        {
            let a = c.armies.iter_mut().find(|a| a.id == aid).unwrap();
            a.lat = malta.land_lat;
            a.lon = malta.land_lon;
            a.embarked = false;
            a.waypoints.clear();
        }
        let snap = fake_snapshot(&c);
        for _ in 0..30 {
            c.tick(0.25, w, &snap);
        }
        let malta_after = c.ports.iter().find(|p| p.name == "Malta").unwrap();
        assert_eq!(malta_after.owner, 0, "France should capture Malta");

        // Once Malta belongs to France, the army can embark right back off Malta to Marseille!
        let marseille = c.ports.iter().find(|p| p.name == "Marseille").unwrap().clone();
        c.order_army(w, aid, marseille.land_lat, marseille.land_lon)
            .expect("Army on captured Malta should embark back to mainland");
    }
}
