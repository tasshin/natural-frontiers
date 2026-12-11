//! City/Port upgrades, per-polity technology tree, organic era evolution,
//! signaling cooldowns, optics LoS, and city-to-city roads/railways.

use crate::continuum::{great_circle_km, Era};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// City & Port Upgrades
// ---------------------------------------------------------------------------

/// An active construction project inside a City or Port.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Construction<T> {
    pub item: T,
    pub remaining_days: f32,
    pub total_days: f32,
}

impl<T> Construction<T> {
    pub fn new(item: T, total_days: f32) -> Self {
        let d = total_days.max(1.0);
        Self {
            item,
            remaining_days: d,
            total_days: d,
        }
    }

    /// Completion fraction in `0.0..=1.0`.
    pub fn progress(&self) -> f32 {
        if self.total_days <= 0.0 {
            1.0
        } else {
            (1.0 - self.remaining_days / self.total_days).clamp(0.0, 1.0)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CityBuilding {
    /// Agrarian works: boosts local harvest, urban levies, and regional manpower recovery.
    Granary,
    /// Center of learning: generates Research/day and slight cultural authority.
    University,
    /// Stone walls & keep: doubles siege duration, boosts local defense & garrison fire.
    Fortress,
    /// Star-fort / concrete citadel (requires Artillery): upgrades Fortress defenses further.
    Bastion,
    /// Military depot & barracks: faster local reinforcement, recovery, and supply anchor.
    Depot,
    /// Guildhall / urban exchange (requires Cartography): direct tax + export wealth boost.
    Market,
}

impl CityBuilding {
    pub const ALL: [CityBuilding; 6] = [
        CityBuilding::Granary,
        CityBuilding::University,
        CityBuilding::Depot,
        CityBuilding::Fortress,
        CityBuilding::Bastion,
        CityBuilding::Market,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Granary => "Granary",
            Self::University => "University",
            Self::Fortress => "Fortress",
            Self::Bastion => "Bastion Citadel",
            Self::Depot => "Supply Depot",
            Self::Market => "Grand Market",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Granary => "GRN",
            Self::University => "UNI",
            Self::Fortress => "FRT",
            Self::Bastion => "CIT",
            Self::Depot => "DEP",
            Self::Market => "MKT",
        }
    }

    pub fn cost(self) -> f32 {
        match self {
            Self::Granary => 45.0,
            Self::University => 80.0,
            Self::Fortress => 60.0,
            Self::Bastion => 95.0,
            Self::Depot => 55.0,
            Self::Market => 70.0,
        }
    }

    pub fn upkeep(self) -> f32 {
        match self {
            Self::Granary => 0.06,
            Self::University => 0.22,
            Self::Fortress => 0.10,
            Self::Bastion => 0.18,
            Self::Depot => 0.10,
            Self::Market => 0.05,
        }
    }

    /// Sim-days required to complete this city upgrade.
    pub fn build_days(self) -> f32 {
        match self {
            Self::Granary => 20.0,
            Self::Depot => 24.0,
            Self::Market => 25.0,
            Self::Fortress => 30.0,
            Self::University => 35.0,
            Self::Bastion => 45.0,
        }
    }

    /// Technology required to construct this upgrade (`None` = available from Ancient).
    pub fn required_tech(self) -> Option<TechId> {
        match self {
            Self::Bastion => Some(TechId::Artillery),
            Self::Market => Some(TechId::Cartography),
            _ => None,
        }
    }

    /// Prerequisite building in the same city (e.g. Bastion upgrades a Fortress).
    pub fn requires_building(self) -> Option<CityBuilding> {
        match self {
            Self::Bastion => Some(CityBuilding::Fortress),
            _ => None,
        }
    }

    /// Minimum settlement size required to construct this building.
    /// Military/frontier works (`Fortress`, `Bastion`, `Depot`) can stand even
    /// in small villages; civic works require an established town or city.
    pub fn min_city_size(self) -> f32 {
        match self {
            Self::Fortress | Self::Bastion | Self::Depot => 0.0,
            Self::Granary => 0.90,
            Self::Market => 1.10,
            Self::University => 1.45,
        }
    }

    /// Human-readable tier label for [`Self::min_city_size`], if gated.
    pub fn min_tier_label(self) -> Option<&'static str> {
        match self {
            Self::Granary => Some("Town"),
            Self::Market => Some("Town"),
            Self::University => Some("City"),
            Self::Fortress | Self::Bastion | Self::Depot => None,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Granary => "Town (0.90+): scaled urban levies, +60% local levy recovery, +30% city exports",
            Self::University => "City (1.45+): scaled RP/day (base 0.65, 0.85 w/ Telegraph; diminishing per extra), +8% authority",
            Self::Fortress => "2x siege hold, +0.55 local defense, +0.45 garrison fire",
            Self::Bastion => "3.2x siege hold, +1.15 local defense, +0.95 garrison fire",
            Self::Depot => "+50% nearby reinforce, +25% levy recovery, +20% authority",
            Self::Market => "Town (1.10+): scaled urban tax, +40% city exports, +15% basin pull",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PortBuilding {
    /// Expands slipways: -35% shipyard cooldown, +60% fleet refit speed, +3k harbour sailors.
    Drydock,
    /// Coastal battery: 2.2x port siege resistance, -35% blockade pressure, fires on blockaders.
    HarbourFort,
    /// Maritime exchange (requires Cartography): +35% export wealth & +25% port trade bonus.
    CustomHouse,
}

impl PortBuilding {
    pub const ALL: [PortBuilding; 3] = [
        PortBuilding::Drydock,
        PortBuilding::HarbourFort,
        PortBuilding::CustomHouse,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Drydock => "Naval Drydock",
            Self::HarbourFort => "Coastal Battery",
            Self::CustomHouse => "Custom House",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Drydock => "DCK",
            Self::HarbourFort => "BAT",
            Self::CustomHouse => "EXG",
        }
    }

    pub fn cost(self) -> f32 {
        match self {
            Self::Drydock => 65.0,
            Self::HarbourFort => 60.0,
            Self::CustomHouse => 75.0,
        }
    }

    pub fn upkeep(self) -> f32 {
        match self {
            Self::Drydock => 0.10,
            Self::HarbourFort => 0.10,
            Self::CustomHouse => 0.05,
        }
    }

    /// Sim-days required to complete this port upgrade.
    pub fn build_days(self) -> f32 {
        match self {
            Self::CustomHouse => 24.0,
            Self::Drydock => 28.0,
            Self::HarbourFort => 30.0,
        }
    }

    pub fn required_tech(self) -> Option<TechId> {
        match self {
            Self::CustomHouse => Some(TechId::Cartography),
            _ => None,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Drydock => "-35% shipyard days, +60% refit speed, +3k sailors",
            Self::HarbourFort => "2.2x siege hold, -35% blockade, fires on blockading fleets",
            Self::CustomHouse => "+35% export wealth, +25% port trade income",
        }
    }
}

// ---------------------------------------------------------------------------
// Technology Tree (5 branches x 3 tiers = 15 techs)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TechBranch {
    Logistics,
    Signaling,
    Optics,
    Warfare,
    Maritime,
}

impl TechBranch {
    pub const ALL: [TechBranch; 5] = [
        TechBranch::Logistics,
        TechBranch::Signaling,
        TechBranch::Optics,
        TechBranch::Warfare,
        TechBranch::Maritime,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Logistics => "Logistics & Roads",
            Self::Signaling => "Signaling & Command",
            Self::Optics => "Optics & Recon",
            Self::Warfare => "Warfare & Siege",
            Self::Maritime => "Maritime & Trade",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TechId {
    // Logistics & Roads
    ImperialRoads,
    Railways,
    Motorization,
    // Signaling & Command
    Semaphore,
    Telegraph,
    Radio,
    // Optics & Recon
    Spyglass,
    Rangefinders,
    AerialRecon,
    // Warfare & Fortification
    Artillery,
    Rifling,
    CombinedArms,
    // Maritime & Economy
    Cartography,
    Steamships,
    BlueWater,
}

impl TechId {
    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }

    pub const TIER_1_MASK: u32 = Self::ImperialRoads.bit()
        | Self::Semaphore.bit()
        | Self::Spyglass.bit()
        | Self::Artillery.bit()
        | Self::Cartography.bit();

    pub const TIER_2_MASK: u32 = Self::Railways.bit()
        | Self::Telegraph.bit()
        | Self::Rangefinders.bit()
        | Self::Rifling.bit()
        | Self::Steamships.bit();

    pub const TIER_3_MASK: u32 = Self::Motorization.bit()
        | Self::Radio.bit()
        | Self::AerialRecon.bit()
        | Self::CombinedArms.bit()
        | Self::BlueWater.bit();

    pub const ALL: [TechId; 15] = [
        Self::ImperialRoads,
        Self::Railways,
        Self::Motorization,
        Self::Semaphore,
        Self::Telegraph,
        Self::Radio,
        Self::Spyglass,
        Self::Rangefinders,
        Self::AerialRecon,
        Self::Artillery,
        Self::Rifling,
        Self::CombinedArms,
        Self::Cartography,
        Self::Steamships,
        Self::BlueWater,
    ];

    pub const TIER_1: [TechId; 5] = [
        Self::ImperialRoads,
        Self::Semaphore,
        Self::Spyglass,
        Self::Artillery,
        Self::Cartography,
    ];

    pub const TIER_2: [TechId; 5] = [
        Self::Railways,
        Self::Telegraph,
        Self::Rangefinders,
        Self::Rifling,
        Self::Steamships,
    ];

    pub const TIER_3: [TechId; 5] = [
        Self::Motorization,
        Self::Radio,
        Self::AerialRecon,
        Self::CombinedArms,
        Self::BlueWater,
    ];

    pub fn by_branch(branch: TechBranch) -> [TechId; 3] {
        match branch {
            TechBranch::Logistics => [Self::ImperialRoads, Self::Railways, Self::Motorization],
            TechBranch::Signaling => [Self::Semaphore, Self::Telegraph, Self::Radio],
            TechBranch::Optics => [Self::Spyglass, Self::Rangefinders, Self::AerialRecon],
            TechBranch::Warfare => [Self::Artillery, Self::Rifling, Self::CombinedArms],
            TechBranch::Maritime => [Self::Cartography, Self::Steamships, Self::BlueWater],
        }
    }

    pub fn branch(self) -> TechBranch {
        match self {
            Self::ImperialRoads | Self::Railways | Self::Motorization => TechBranch::Logistics,
            Self::Semaphore | Self::Telegraph | Self::Radio => TechBranch::Signaling,
            Self::Spyglass | Self::Rangefinders | Self::AerialRecon => TechBranch::Optics,
            Self::Artillery | Self::Rifling | Self::CombinedArms => TechBranch::Warfare,
            Self::Cartography | Self::Steamships | Self::BlueWater => TechBranch::Maritime,
        }
    }

    /// 1 = Gunpowder/Classical, 2 = Railway/Industrial, 3 = Modern.
    pub fn tier(self) -> u8 {
        match self {
            Self::ImperialRoads | Self::Semaphore | Self::Spyglass | Self::Artillery | Self::Cartography => 1,
            Self::Railways | Self::Telegraph | Self::Rangefinders | Self::Rifling | Self::Steamships => 2,
            Self::Motorization | Self::Radio | Self::AerialRecon | Self::CombinedArms | Self::BlueWater => 3,
        }
    }

    pub fn prereq(self) -> Option<TechId> {
        match self {
            Self::Railways => Some(Self::ImperialRoads),
            Self::Motorization => Some(Self::Railways),
            Self::Telegraph => Some(Self::Semaphore),
            Self::Radio => Some(Self::Telegraph),
            Self::Rangefinders => Some(Self::Spyglass),
            Self::AerialRecon => Some(Self::Rangefinders),
            Self::Rifling => Some(Self::Artillery),
            Self::CombinedArms => Some(Self::Rifling),
            Self::Steamships => Some(Self::Cartography),
            Self::BlueWater => Some(Self::Steamships),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ImperialRoads => "Imperial Highways",
            Self::Railways => "Steam Railways",
            Self::Motorization => "Mechanized Logistics",
            Self::Semaphore => "Optical Semaphore",
            Self::Telegraph => "Electric Telegraph",
            Self::Radio => "Wireless Radio",
            Self::Spyglass => "Field Optics",
            Self::Rangefinders => "Telemeters",
            Self::AerialRecon => "Aerial Recon",
            Self::Artillery => "Field Artillery",
            Self::Rifling => "Rifled Arms",
            Self::CombinedArms => "Combined Arms",
            Self::Cartography => "Oceanic Navigation",
            Self::Steamships => "Steam & Ironclads",
            Self::BlueWater => "Blue-Water Fleet",
        }
    }

    /// Research points needed to unlock this tech.
    pub fn cost_rp(self) -> f32 {
        match self {
            Self::Spyglass => 110.0,
            Self::ImperialRoads | Self::Semaphore => 120.0,
            Self::Artillery | Self::Cartography => 130.0,
            Self::Rangefinders => 280.0,
            Self::Telegraph => 290.0,
            Self::Railways => 310.0,
            Self::Rifling | Self::Steamships => 320.0,
            Self::Radio => 560.0,
            Self::AerialRecon => 580.0,
            Self::Motorization => 600.0,
            Self::BlueWater => 620.0,
            Self::CombinedArms => 640.0,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::ImperialRoads => "Unlocks Stone Highways (2x march on roads for all realms) & land reach",
            Self::Railways => "Build & run Railways (7.5x march on track; tech needed to operate)",
            Self::Motorization => "2x off-road, 126 km/d on roads, 216 km/d on rail; low authority decay",
            Self::Semaphore => "Order cooldown 10d -> 5d (scouts 4d -> 2d); +15% authority spread",
            Self::Telegraph => "Order cooldown 5d -> 2d; +25% spread; Universities +0.20 base RP/d",
            Self::Radio => "Order cooldown 2d -> 0.5d (scouts instant); +30% fleet/land C2",
            Self::Spyglass => "+25% sight radius for all units, cities, ports & scouts",
            Self::Rangefinders => "+30% sight radius; +18% naval gunnery & fleet combat",
            Self::AerialRecon => "+35% sight radius; cuts mountain ridge LoS shadow by 50%",
            Self::Artillery => "+25% army firepower; unlocks Bastion Citadel; field redoubts (+0.45 entrench)",
            Self::Rifling => "+30% army firepower; +20% garrison; +25% reinforce; deep trenches (+0.85 entrench)",
            Self::CombinedArms => "+35% army firepower; +35% siege speed; pierces 55% of enemy entrenchment",
            Self::Cartography => "Sea reach 1,200 -> 3,200 km; +90% fleet speed; unlocks Market & Custom House",
            Self::Steamships => "Sea reach 3,200 -> 6,500 km; +120% fleet speed; +25% naval combat",
            Self::BlueWater => "Sea reach 6,500 -> 14,000 km; +70% fleet speed; polar sea-ice lanes",
        }
    }
}

/// Optional treasury-to-research patronage tier: turns surplus cash into RP/day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResearchFunding {
    #[default]
    None,
    Modest,
    Generous,
    Crash,
}

impl ResearchFunding {
    pub const ALL: [ResearchFunding; 4] = [
        Self::None,
        Self::Modest,
        Self::Generous,
        Self::Crash,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "0g/d",
            Self::Modest => "1.5g/d",
            Self::Generous => "3.0g/d",
            Self::Crash => "6.0g/d",
        }
    }

    pub fn gold_per_day(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Modest => 1.5,
            Self::Generous => 3.0,
            Self::Crash => 6.0,
        }
    }

    /// Extra RP/day earned when treasury can pay the daily patronage.
    pub fn bonus_rp_per_day(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Modest => 0.6,
            Self::Generous => 1.1,
            Self::Crash => 2.0,
        }
    }
}

/// Per-polity technology state (serialized on `Polity` with `#[serde(default)]`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TechState {
    #[serde(default)]
    pub unlocked: Vec<TechId>,
    #[serde(default)]
    pub active: Option<TechId>,
    #[serde(default)]
    pub progress_rp: f32,
    #[serde(default)]
    pub funding: ResearchFunding,
    /// Last computed research output (RP/day), for UI display.
    #[serde(skip)]
    pub rp_per_day: f32,
}

impl TechState {
    /// Pre-seed technologies corresponding to a campaign starting epoch.
    pub fn for_start_era(era: Era) -> Self {
        let mut unlocked = Vec::new();
        match era {
            Era::Ancient => {}
            Era::Napoleonic => unlocked.extend_from_slice(&TechId::TIER_1),
            Era::Rail => {
                unlocked.extend_from_slice(&TechId::TIER_1);
                unlocked.extend_from_slice(&TechId::TIER_2);
            }
            Era::Modern => {
                unlocked.extend_from_slice(&TechId::TIER_1);
                unlocked.extend_from_slice(&TechId::TIER_2);
                unlocked.extend_from_slice(&TechId::TIER_3);
            }
        }
        let mut st = Self {
            unlocked,
            active: None,
            progress_rp: 0.0,
            funding: ResearchFunding::None,
            rp_per_day: 0.0,
        };
        st.active = st.next_default_tech();
        st
    }

    #[inline]
    pub fn bitmask(&self) -> u32 {
        let mut mask = 0u32;
        for &t in &self.unlocked {
            mask |= t.bit();
        }
        mask
    }

    #[inline]
    pub fn has(&self, id: TechId) -> bool {
        self.unlocked.contains(&id)
    }

    pub fn can_research(&self, id: TechId) -> bool {
        !self.has(id) && id.prereq().map_or(true, |p| self.has(p))
    }

    pub fn available(&self) -> Vec<TechId> {
        TechId::ALL.into_iter().filter(|&t| self.can_research(t)).collect()
    }

    /// Pick a sensible default research target if none is currently selected.
    pub fn next_default_tech(&self) -> Option<TechId> {
        // Prefer lowest tier first, balancing logistics/signaling/optics/warfare/maritime.
        let order = [
            TechId::ImperialRoads,
            TechId::Semaphore,
            TechId::Spyglass,
            TechId::Artillery,
            TechId::Cartography,
            TechId::Railways,
            TechId::Telegraph,
            TechId::Rifling,
            TechId::Steamships,
            TechId::Rangefinders,
            TechId::Motorization,
            TechId::Radio,
            TechId::CombinedArms,
            TechId::AerialRecon,
            TechId::BlueWater,
        ];
        order.into_iter().find(|&t| self.can_research(t))
    }

    /// Organic epoch derived from unlocked technologies.
    #[inline]
    pub fn derived_era(&self) -> Era {
        let mask = self.bitmask();
        let t3 = (mask & TechId::TIER_3_MASK).count_ones();
        if t3 >= 2 {
            return Era::Modern;
        }
        let t2 = (mask & TechId::TIER_2_MASK).count_ones();
        if t2 >= 3 || t3 >= 1 {
            return Era::Rail;
        }
        let t1 = (mask & TechId::TIER_1_MASK).count_ones();
        if t1 >= 3 || t2 >= 1 {
            Era::Napoleonic
        } else {
            Era::Ancient
        }
    }

    /// Derived simulation multipliers & limits for this polity.
    #[inline]
    pub fn effects(&self) -> PolityTechEffects {
        let mut e = PolityTechEffects::ancient_base();
        let mask = self.bitmask();
        if mask == 0 {
            return e;
        }
        let has = |id: TechId| (mask & id.bit()) != 0;

        // Logistics & Roads
        // ImperialRoads and Railways unlock infrastructure without speeding up off-road foot marches:
        // Stone Highways boost any army symmetrically, while Railways require the Railways tech to operate.
        if has(TechId::ImperialRoads) {
            e.land_diff_rate *= 1.25;
            e.land_decay *= 0.85;
            e.max_road_tier = Some(RoadTier::Road);
        }
        if has(TechId::Railways) {
            e.land_diff_rate *= 1.50;
            e.land_decay *= 0.85;
            e.max_road_tier = Some(RoadTier::Rail);
            e.road_profile.rail_mult = RoadTier::Rail.speed_mult();
            e.road_profile.can_use_rail = true;
        }
        if has(TechId::Motorization) {
            e.army_speed_km_per_day = 36.0; // Motorized cross-country; 126 km/d on roads, 216 km/d on rail.
            e.land_diff_rate *= 1.40;
            e.land_decay *= 0.82;
            e.road_profile.road_mult = 3.5;
            e.road_profile.rail_mult = 6.0;
            e.road_profile.can_use_rail = true;
        }

        // Signaling & Command
        if has(TechId::Semaphore) {
            e.order_cooldown_days = 5.0;
            e.scout_order_cooldown_days = 2.0;
            e.land_diff_rate *= 1.15;
        }
        if has(TechId::Telegraph) {
            e.order_cooldown_days = 2.0;
            e.scout_order_cooldown_days = 1.0;
            e.land_diff_rate *= 1.20;
            e.university_rp = 0.85;
        }
        if has(TechId::Radio) {
            e.order_cooldown_days = 0.5;
            e.scout_order_cooldown_days = 0.0;
            e.land_diff_rate *= 1.15;
            e.sea_diff_scale *= 1.25;
        }

        // Optics & Recon
        if has(TechId::Spyglass) {
            e.vision_mult *= 1.25;
        }
        if has(TechId::Rangefinders) {
            e.vision_mult *= 1.30;
            e.fleet_combat_mult *= 1.18;
        }
        if has(TechId::AerialRecon) {
            e.vision_mult *= 1.35;
            e.ridge_shadow_mult = 0.50;
        }

        // Warfare & Siege
        if has(TechId::Artillery) {
            e.army_combat_mult *= 1.25;
            e.entrench_cap_def = 0.45;
        }
        if has(TechId::Rifling) {
            e.army_combat_mult *= 1.30;
            e.garrison_mult *= 1.20;
            e.reinforce_mult *= 1.25;
            e.entrench_cap_def = 0.85;
        }
        if has(TechId::CombinedArms) {
            e.army_combat_mult *= 1.35;
            e.siege_speed_mult *= 1.35;
            e.entrench_pierce = 0.55;
        }

        // Maritime & Trade
        if has(TechId::Cartography) {
            e.shipping_max_km = 3200.0;
            e.fleet_speed_km_per_day = 160.0;
            e.sea_diff_scale *= 1.55;
            e.sea_decay *= 0.80;
            e.shipyard_days = 45.0;
        }
        if has(TechId::Steamships) {
            e.shipping_max_km = 6500.0;
            e.fleet_speed_km_per_day = 380.0;
            e.sea_diff_scale *= 1.50;
            e.sea_decay *= 0.85;
            e.fleet_combat_mult *= 1.25;
            e.shipyard_days = 35.0;
        }
        if has(TechId::BlueWater) {
            e.shipping_max_km = 14000.0;
            e.fleet_speed_km_per_day = 650.0;
            e.sea_diff_scale *= 1.35;
            e.sea_decay *= 0.82;
            e.shipyard_days = 30.0;
            e.sea_ice_passable = true;
        }

        e
    }
}

/// Effective simulation modifiers derived from a polity's unlocked technologies.
#[derive(Clone, Copy, Debug)]
pub struct PolityTechEffects {
    pub land_diff_rate: f32,
    pub land_decay: f32,
    /// Scale factor applied to the GPU's base sea diffusion for this polity.
    pub sea_diff_scale: f32,
    pub sea_decay: f32,
    pub army_speed_km_per_day: f32,
    pub fleet_speed_km_per_day: f32,
    pub shipping_max_km: f32,
    pub shipyard_days: f32,
    pub sea_ice_passable: bool,
    /// Per-unit command cooldown (sim-days) for armies and fleets.
    pub order_cooldown_days: f32,
    /// Per-unit command cooldown (sim-days) for scout detachments.
    pub scout_order_cooldown_days: f32,
    /// Multiplier on base sight radii (Optics).
    pub vision_mult: f32,
    /// Multiplier on mountain-ridge LoS blocking (`1.0` full shadow, `0.5` Aerial Recon).
    pub ridge_shadow_mult: f32,
    pub scout_speed_mult: f32,
    pub army_combat_mult: f32,
    pub fleet_combat_mult: f32,
    pub garrison_mult: f32,
    pub reinforce_mult: f32,
    pub siege_speed_mult: f32,
    /// Maximum additive defense bonus from full (`1.0`) field entrenchment.
    pub entrench_cap_def: f32,
    /// Fraction (`0..1`) of enemy field entrenchment pierced when attacking.
    pub entrench_pierce: f32,
    pub university_rp: f32,
    pub max_road_tier: Option<RoadTier>,
    pub road_profile: RoadSpeedProfile,
}

impl PolityTechEffects {
    pub fn ancient_base() -> Self {
        let a = Era::Ancient.params();
        Self {
            land_diff_rate: a.land_diff_rate,
            land_decay: a.land_decay,
            sea_diff_scale: 1.0,
            sea_decay: a.sea_decay,
            army_speed_km_per_day: a.army_speed_km_per_day,
            fleet_speed_km_per_day: a.fleet_speed_km_per_day,
            shipping_max_km: a.shipping_max_km,
            shipyard_days: 40.0,
            sea_ice_passable: false,
            order_cooldown_days: 10.0,
            scout_order_cooldown_days: 4.0,
            vision_mult: 1.0,
            ridge_shadow_mult: 1.0,
            scout_speed_mult: 1.0,
            army_combat_mult: 1.0,
            fleet_combat_mult: 1.0,
            garrison_mult: 1.0,
            reinforce_mult: 1.0,
            siege_speed_mult: 1.0,
            entrench_cap_def: 0.25,
            entrench_pierce: 0.0,
            university_rp: 0.65,
            max_road_tier: None,
            road_profile: RoadSpeedProfile::foot_base(),
        }
    }
}

/// How a polity's land forces utilize constructed Stone Highways and Railways.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadSpeedProfile {
    /// Speed multiplier on Stone Highways (and on Railways walked on foot without rail tech).
    pub road_mult: f32,
    /// Speed multiplier when operating trains on Railways (`can_use_rail == true`).
    pub rail_mult: f32,
    /// Whether this polity can operate rail traffic (requires [`TechId::Railways`]).
    pub can_use_rail: bool,
}

impl RoadSpeedProfile {
    /// Base profile for polities without `Railways` or `Motorization`:
    /// Stone Highways work symmetrically for everyone; Railways can only be walked as roads.
    pub fn foot_base() -> Self {
        let rm = RoadTier::Road.speed_mult();
        Self {
            road_mult: rm,
            rail_mult: rm,
            can_use_rail: false,
        }
    }

    /// Decode a `road_grid` byte (`0..255`) into `(speed_mult, min_land_cond)` for this polity.
    #[inline]
    pub fn for_byte(self, v: u8) -> (f32, f32) {
        if v >= 200 {
            if self.can_use_rail {
                (self.rail_mult, 0.88)
            } else {
                (self.road_mult, 0.65)
            }
        } else if v >= 60 {
            (self.road_mult, 0.65)
        } else {
            (1.0, 0.0)
        }
    }

    /// Highest possible speed multiplier on any cell (for admissible A* heuristics).
    #[inline]
    pub fn max_mult(self) -> f32 {
        let rail = if self.can_use_rail { self.rail_mult } else { self.road_mult };
        self.road_mult.max(rail).max(1.0)
    }

    /// Mask rail capability off when no railways exist on the map, keeping A* heuristics tight.
    #[inline]
    pub fn for_map(self, has_any_rail: bool) -> Self {
        if has_any_rail {
            self
        } else {
            Self {
                can_use_rail: false,
                ..self
            }
        }
    }
}

// ---------------------------------------------------------------------------
// City-to-City Roads & Railways
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RoadTier {
    /// Stone highway (ImperialRoads): 2.0x march speed for all realms, +0.45 GPU infra weight.
    Road,
    /// Steam railway (Railways): 7.5x march speed for rail-capable realms, +1.0 GPU infra weight.
    Rail,
}

impl RoadTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Road => "Stone Highway",
            Self::Rail => "Railway",
        }
    }

    pub fn required_tech(self) -> TechId {
        match self {
            Self::Road => TechId::ImperialRoads,
            Self::Rail => TechId::Railways,
        }
    }

    /// Max direct great-circle / land corridor span between connected sites (km).
    pub fn max_length_km(self) -> f32 {
        match self {
            Self::Road => 1100.0,
            Self::Rail => 2200.0,
        }
    }

    /// Gold cost to lay a fresh corridor of `length_km`.
    pub fn build_cost(self, length_km: f32) -> f32 {
        let km = length_km.max(60.0);
        match self {
            Self::Road => (24.0 + 0.065 * km).round(),
            Self::Rail => (44.0 + 0.115 * km).round(),
        }
    }

    /// Sim-days required to lay a fresh corridor of `length_km` from origin to destination.
    pub fn build_days(self, length_km: f32) -> f32 {
        let km = length_km.max(60.0);
        match self {
            Self::Road => (10.0 + km / 35.0).round(),
            Self::Rail => (16.0 + km / 28.0).round(),
        }
    }

    /// Sim-days required to upgrade an existing Stone Highway to this tier.
    pub fn upgrade_days(self, length_km: f32) -> f32 {
        let km = length_km.max(60.0);
        match self {
            Self::Road => self.build_days(km),
            Self::Rail => (10.0 + km / 40.0).round(),
        }
    }

    /// Daily maintenance upkeep.
    pub fn upkeep(self) -> f32 {
        match self {
            Self::Road => 0.04,
            Self::Rail => 0.09,
        }
    }

    /// Encoded value in the 1440x720 `road_grid` / `infra_tex` R channel (`0..255`).
    pub fn raster_value(self) -> u8 {
        match self {
            Self::Road => 115, // ~0.45
            Self::Rail => 255, // 1.00
        }
    }

    /// Base foot-army speed multiplier on a pixel of this tier.
    pub fn speed_mult(self) -> f32 {
        match self {
            Self::Road => 2.0,
            Self::Rail => 7.5,
        }
    }
}

/// Reference to a land site endpoint (City or Port) for road/rail networks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SiteRef {
    City(u32),
    Port(u32),
}

fn default_road_throughput() -> f32 {
    1.0
}

fn default_road_built_frac() -> f32 {
    1.0
}

/// A constructed (or actively growing) overland road or railway linking two sites.
/// Construction grows linearly along `waypoints` from `from` (the builder's site) toward `to`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Road {
    pub id: u32,
    pub owner: usize,
    pub from: SiteRef,
    pub to: SiteRef,
    pub tier: RoadTier,
    /// Smoothed overland waypoints `(lat_rad, lon_rad)` ordered from `from` to `to`.
    pub waypoints: Vec<(f32, f32)>,
    pub length_km: f32,
    /// Overland corridor security / throughput (`0..=1`), choked by war or raiding forces.
    #[serde(default = "default_road_throughput")]
    pub throughput: f32,
    /// Fraction (`0..=1`) of `tier` constructed from `from` toward `to` (`1.0` = finished).
    #[serde(default = "default_road_built_frac")]
    pub built_frac: f32,
    /// Total sim-days for the active construction pass (`0.0` once complete).
    #[serde(default)]
    pub build_total_days: f32,
    /// Previous completed tier when upgrading an existing corridor (e.g. `Some(Road)` while
    /// laying `Rail` over a finished Stone Highway).
    #[serde(default)]
    pub base_tier: Option<RoadTier>,
    /// True when the active construction front is currently paused by war, siege, or hostiles.
    #[serde(skip)]
    pub build_stalled: bool,
    /// Last `built_frac` quantized into `road_grid` (avoids needless GPU re-uploads every frame).
    #[serde(skip)]
    pub last_raster_frac: f32,
    /// Daily overland trade cargo flowing along this corridor (gold/day, derived each snapshot).
    #[serde(skip)]
    pub cargo_value: f32,
    /// Number of active overland trade trunks routed over this leg (derived each snapshot).
    #[serde(skip)]
    pub trunk_count: u16,
    /// Cached 60 km resampled points along `waypoints` for fast snapshot security checks.
    #[serde(skip)]
    pub samples_60km: Vec<(f32, f32)>,
}

impl Road {
    pub fn connects(&self, a: SiteRef, b: SiteRef) -> bool {
        (self.from == a && self.to == b) || (self.from == b && self.to == a)
    }

    pub fn is_complete(&self) -> bool {
        self.built_frac >= 1.0 - 1e-4
    }

    pub fn is_upgrading(&self) -> bool {
        !self.is_complete() && self.base_tier.is_some()
    }

    /// Operational end-to-end tier for trade & basin catchment (`None` while a fresh link
    /// has not yet reached its destination; `Some(Road)` while a finished Road upgrades to Rail).
    pub fn completed_tier(&self) -> Option<RoadTier> {
        if self.is_complete() {
            Some(self.tier)
        } else {
            self.base_tier
        }
    }

    /// Whether any completed Railway track currently sits on the ground along this corridor.
    pub fn has_any_rail_segment(&self) -> bool {
        self.tier == RoadTier::Rail && self.built_frac > 0.01
    }

    pub fn remaining_days(&self) -> f32 {
        if self.is_complete() {
            0.0
        } else {
            ((1.0 - self.built_frac).max(0.0) * self.build_total_days).max(0.0)
        }
    }

    /// Active daily upkeep proportional to completed work on the ground.
    pub fn active_upkeep(&self) -> f32 {
        let f = self.built_frac.clamp(0.0, 1.0);
        if self.is_complete() {
            self.tier.upkeep()
        } else if let Some(base) = self.base_tier {
            base.upkeep() + (self.tier.upkeep() - base.upkeep()) * f
        } else {
            self.tier.upkeep() * f
        }
    }

    /// Split `waypoints` at arc-length fraction `frac` (`0..=1`) into `(built_prefix, planned_suffix)`.
    pub fn split_at_frac(&self, frac: f32) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
        split_polyline_at_frac(&self.waypoints, frac)
    }

    /// Geographic `(lat_rad, lon_rad)` of the active construction head (railhead / roadhead).
    pub fn head_pos(&self) -> Option<(f32, f32)> {
        if self.waypoints.is_empty() {
            return None;
        }
        if self.is_complete() {
            return self.waypoints.last().copied();
        }
        let (built, planned) = self.split_at_frac(self.built_frac);
        built.last().copied().or_else(|| planned.first().copied())
    }
}

/// Interpolate a `(lat_rad, lon_rad)` polyline at arc-length fraction `frac` (`0..=1`),
/// returning `(prefix, suffix)` joined at the split vertex.
pub fn split_polyline_at_frac(wps: &[(f32, f32)], frac: f32) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    if wps.len() < 2 {
        return (wps.to_vec(), Vec::new());
    }
    let f = frac.clamp(0.0, 1.0);
    if f <= 1e-5 {
        return (Vec::new(), wps.to_vec());
    }
    if f >= 1.0 - 1e-5 {
        return (wps.to_vec(), Vec::new());
    }
    let segs: Vec<f32> = wps.windows(2).map(|w| great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1)).collect();
    let total: f32 = segs.iter().sum();
    if total <= 1e-4 {
        return (wps.to_vec(), Vec::new());
    }
    let target = total * f;
    let mut acc = 0.0f32;
    let mut prefix = Vec::with_capacity(wps.len());
    prefix.push(wps[0]);
    for (i, &seg) in segs.iter().enumerate() {
        let next_acc = acc + seg;
        if next_acc >= target || i + 1 == segs.len() {
            let t = if seg > 1e-5 { ((target - acc) / seg).clamp(0.0, 1.0) } else { 1.0 };
            let a = wps[i];
            let b = wps[i + 1];
            let mut dlon = b.1 - a.1;
            if dlon > std::f32::consts::PI {
                dlon -= std::f32::consts::TAU;
            } else if dlon < -std::f32::consts::PI {
                dlon += std::f32::consts::TAU;
            }
            let mid = (a.0 + (b.0 - a.0) * t, a.1 + dlon * t);
            prefix.push(mid);
            let mut suffix = Vec::with_capacity(wps.len() - i);
            suffix.push(mid);
            suffix.extend_from_slice(&wps[i + 1..]);
            return (prefix, suffix);
        }
        prefix.push(wps[i + 1]);
        acc = next_acc;
    }
    (wps.to_vec(), Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tech_tree_prerequisites_and_era_progression() {
        let mut st = TechState::for_start_era(Era::Ancient);
        assert_eq!(st.derived_era(), Era::Ancient);
        assert!(st.can_research(TechId::ImperialRoads));
        assert!(!st.can_research(TechId::Railways));

        for t in [TechId::ImperialRoads, TechId::Semaphore, TechId::Spyglass] {
            st.unlocked.push(t);
        }
        assert_eq!(st.derived_era(), Era::Napoleonic);
        assert!(st.can_research(TechId::Railways));

        st.unlocked.push(TechId::Railways);
        assert_eq!(st.derived_era(), Era::Napoleonic);
        st.unlocked.push(TechId::Telegraph);
        st.unlocked.push(TechId::Steamships);
        assert_eq!(st.derived_era(), Era::Rail);

        st.unlocked.push(TechId::Motorization);
        st.unlocked.push(TechId::Radio);
        assert_eq!(st.derived_era(), Era::Modern);
    }

    #[test]
    fn signaling_and_optics_scale_monotonically() {
        let mut st = TechState::for_start_era(Era::Ancient);
        let e0 = st.effects();
        assert_eq!(e0.order_cooldown_days, 10.0);
        assert_eq!(e0.vision_mult, 1.0);

        st.unlocked.push(TechId::Semaphore);
        st.unlocked.push(TechId::Spyglass);
        let e1 = st.effects();
        assert!(e1.order_cooldown_days < e0.order_cooldown_days);
        assert!(e1.vision_mult > e0.vision_mult);

        st.unlocked.push(TechId::Telegraph);
        st.unlocked.push(TechId::Rangefinders);
        let e2 = st.effects();
        assert!(e2.order_cooldown_days < e1.order_cooldown_days);
        assert!(e2.vision_mult > e1.vision_mult);

        st.unlocked.push(TechId::Radio);
        st.unlocked.push(TechId::AerialRecon);
        let e3 = st.effects();
        assert!(e3.order_cooldown_days < e2.order_cooldown_days);
        assert!(e3.vision_mult > e2.vision_mult);
        assert!(e3.ridge_shadow_mult < 1.0);
    }

    #[test]
    fn road_and_rail_speed_profiles_enforce_symmetry_and_rail_operation() {
        let ancient = TechState::for_start_era(Era::Ancient).effects();
        let mut st_road = TechState::for_start_era(Era::Ancient);
        st_road.unlocked.push(TechId::ImperialRoads);
        let roads = st_road.effects();

        let mut st_rail = st_road.clone();
        st_rail.unlocked.push(TechId::Railways);
        let rail = st_rail.effects();

        let mut st_mot = st_rail.clone();
        st_mot.unlocked.push(TechId::Motorization);
        let mot = st_mot.effects();

        // Off-road foot speed stays identical across Ancient, ImperialRoads, and Railways.
        assert_eq!(ancient.army_speed_km_per_day, 18.0);
        assert_eq!(roads.army_speed_km_per_day, ancient.army_speed_km_per_day);
        assert_eq!(rail.army_speed_km_per_day, ancient.army_speed_km_per_day);

        // Stone highways work symmetrically for Ancient, ImperialRoads, and Railways realms.
        let road_b = RoadTier::Road.raster_value();
        assert_eq!(ancient.road_profile.for_byte(road_b), (2.0, 0.65));
        assert_eq!(roads.road_profile.for_byte(road_b), (2.0, 0.65));
        assert_eq!(rail.road_profile.for_byte(road_b), (2.0, 0.65));

        // Railways require Railways tech to operate trains; others only walk the graded right-of-way.
        let rail_b = RoadTier::Rail.raster_value();
        assert_eq!(ancient.road_profile.for_byte(rail_b), (2.0, 0.65));
        assert_eq!(roads.road_profile.for_byte(rail_b), (2.0, 0.65));
        assert_eq!(rail.road_profile.for_byte(rail_b), (7.5, 0.88));

        // Motorization boosts cross-country, paved highways, and modern railways.
        assert!(mot.army_speed_km_per_day > ancient.army_speed_km_per_day);
        assert!(mot.army_speed_km_per_day * mot.road_profile.for_byte(road_b).0 > 120.0);
        assert!(mot.army_speed_km_per_day * mot.road_profile.for_byte(rail_b).0 > 200.0);
    }
}
