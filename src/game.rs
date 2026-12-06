use crate::friction::{compute_distance_field, edge_cost_days, DistanceField, Era};
use crate::world::{
    World, EDGE_CANAL_PANAMA, EDGE_CANAL_SUEZ, EDGE_COASTAL_SEA, EDGE_DISEMBARK, EDGE_EMBARK,
    EDGE_OPEN_OCEAN, EDGE_RIVER_DOWN, EDGE_RIVER_UP, EDGE_STRAIT_FERRY, EDGE_STRAIT_WATER,
};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

pub const UNOWNED: u16 = u16::MAX;
pub const DEPOT_COST: f32 = 35.0;
pub const ARMY_COST: f32 = 45.0;
pub const MAX_ARMIES_PER_POLITY: usize = 4;
pub const MAX_DEPOTS_PER_POLITY: usize = 6;

pub const CAMPAIGN_PALETTE: [[f32; 3]; 10] = [
    [0.24, 0.54, 0.88], // Player: Imperial Blue
    [0.80, 0.26, 0.28], // Rival 1: Crimson
    [0.18, 0.66, 0.56], // Rival 2: Teal
    [0.86, 0.64, 0.22], // Rival 3: Amber
    [0.60, 0.34, 0.78], // Rival 4: Plum
    [0.34, 0.70, 0.36], // Rival 5: Jade
    [0.86, 0.44, 0.24], // Rival 6: Sienna
    [0.32, 0.68, 0.84], // Rival 7: Cerulean
    [0.76, 0.34, 0.60], // Rival 8: Rose
    [0.66, 0.70, 0.28], // Rival 9: Olive
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SupplyState {
    Supplied(f32), // days to nearest friendly capital/depot
    Strained(f32), // stretched line — slow attrition & combat penalty
    CutOff,        // severed supply — heavy starvation!
}

#[derive(Clone, Debug)]
pub struct Army {
    pub id: usize,
    pub owner: usize,
    pub cell: usize,
    pub strength: f32, // 0.0..=100.0
    pub target: Option<usize>,
    pub path: Vec<usize>,
    pub supply: SupplyState,
    pub supply_path: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct EconomyBreakdown {
    pub land_cells: u32,
    pub harvest_income: f32,
    pub trade_income: f32,
    pub border_upkeep: f32,
    pub army_upkeep: f32,
    pub net_income: f32,
    pub border_exposure: f32,
    pub efficiency_score: f32,
}

#[derive(Clone, Debug)]
pub struct Polity {
    pub id: usize,
    pub is_player: bool,
    pub color: [f32; 3],
    pub capital: usize,
    pub depots: Vec<usize>,
    pub treasury: f32,
    pub alive: bool,
    pub econ: EconomyBreakdown,
}

#[derive(Clone, Debug)]
pub struct BattleReport {
    pub turn: u32,
    pub cell: usize,
    pub reason: String,
}

pub struct Campaign {
    pub era: Era,
    pub turn: u32,
    pub owner: Vec<u16>,
    pub has_depot: Vec<bool>,
    pub polities: Vec<Polity>,
    pub armies: Vec<Army>,
    pub next_army_id: usize,
    pub selected_army: Option<usize>,
    pub player_field: Option<DistanceField>,
    pub battles: Vec<BattleReport>,
    pub log: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    cost: f32,
    idx: u32,
}
impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.idx == other.idx
    }
}
impl Eq for Node {}
impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Node {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .partial_cmp(&self.cost)
            .unwrap_or(Ordering::Equal)
            .then_with(|| self.idx.cmp(&other.idx))
    }
}

impl Campaign {
    pub fn from_theater(world: &World, era: Era, theater: &str) -> Self {
        let coords: &[(f32, f32)] = match theater {
            "Europe & Med" => &[
                (48.86, 2.35),   // Paris (Player)
                (48.21, 16.37),  // Vienna
                (52.52, 13.41),  // Berlin
                (41.90, 12.50),  // Rome
                (40.42, -3.70),  // Madrid
                (51.51, -0.13),  // London
                (41.01, 28.98),  // Istanbul
                (55.76, 37.62),  // Moscow
            ],
            "Eurasia" => &[
                (41.01, 28.98),  // Istanbul (Player)
                (48.86, 2.35),   // Paris
                (55.76, 37.62),  // Moscow
                (35.69, 51.39),  // Tehran
                (30.04, 31.24),  // Cairo
                (28.61, 77.21),  // Delhi
                (31.23, 121.47), // Shanghai
                (35.68, 139.65), // Tokyo
            ],
            "Americas" => &[
                (29.95, -90.07), // New Orleans (Player — Mississippi basin!)
                (40.71, -74.01), // New York
                (19.43, -99.13), // Mexico City
                (37.77, -122.42),// San Francisco
                (4.71, -74.07),  // Bogota
                (-12.05, -77.04),// Lima
                (-22.91, -43.17),// Rio
                (-34.60, -58.38),// Buenos Aires
            ],
            _ => &[(48.86, 2.35), (48.21, 16.37), (41.90, 12.50), (41.01, 28.98)],
        };

        let mut capitals = Vec::new();
        for &(lat, lon) in coords {
            if let Some(idx) = world.pick_latlon(lat.to_radians(), lon.to_radians()) {
                if world.cells[idx].is_land() && !capitals.contains(&idx) {
                    capitals.push(idx);
                }
            }
        }
        Self::new_with_capitals(world, era, &capitals)
    }

    /// Start a custom campaign from any player-clicked land hex, spawning regional AI rivals on fertile basins.
    pub fn from_player_seed(world: &World, era: Era, player_cap: usize, rival_count: usize) -> Self {
        let mut capitals = vec![player_cap];
        let p_pos = world.cells[player_cap].unit_pos();

        // Pick fertile regional neighbors (between 750 km and 4200 km from player, spaced >= 700 km apart)
        let mut candidates: Vec<(usize, f32)> = world
            .cells
            .iter()
            .enumerate()
            .filter(|&(i, c)| {
                if !c.is_land() || c.arability < 0.34 || i == player_cap {
                    return false;
                }
                let d_km = c.unit_pos().dot(p_pos).clamp(-1.0, 1.0).acos() * 6371.0;
                (750.0..=4400.0).contains(&d_km)
            })
            .map(|(i, c)| {
                let d_km = c.unit_pos().dot(p_pos).clamp(-1.0, 1.0).acos() * 6371.0;
                let dist_pref = 1.0 - ((d_km - 1650.0).abs() / 3200.0).clamp(0.0, 0.85);
                let river_bonus = 1.0 + 0.12 * c.river_rank as f32;
                (i, c.arability * river_bonus * dist_pref)
            })
            .collect();
        candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));

        let min_sep_cos = (720.0_f32 / 6371.0).cos();
        for (idx, _) in candidates {
            let pos = world.cells[idx].unit_pos();
            if capitals
                .iter()
                .all(|&c| world.cells[c].unit_pos().dot(pos) < min_sep_cos)
            {
                capitals.push(idx);
                if capitals.len() >= rival_count + 1 {
                    break;
                }
            }
        }
        Self::new_with_capitals(world, era, &capitals)
    }

    pub fn new_with_capitals(world: &World, era: Era, capitals: &[usize]) -> Self {
        let n = world.cells.len();
        let mut owner = vec![UNOWNED; n];
        let has_depot = vec![false; n];
        let mut polities = Vec::with_capacity(capitals.len());
        let mut armies = Vec::with_capacity(capitals.len());

        for (id, &cap) in capitals.iter().enumerate() {
            owner[cap] = id as u16;
            // Seed immediate low-friction home basin (direct easy land neighbors, max 5 cells)
            let mut home_nbs: Vec<(usize, f32)> = world
                .edges_of(cap)
                .iter()
                .filter_map(|e| {
                    let v = e.to as usize;
                    if !world.cells[v].is_land() || owner[v] != UNOWNED {
                        return None;
                    }
                    let c = edge_cost_days(&world.cells[cap], &world.cells[v], e, &era.params())?;
                    if c < 5.5 {
                        Some((v, c))
                    } else {
                        None
                    }
                })
                .collect();
            home_nbs.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));
            for (nb, _) in home_nbs.into_iter().take(4) {
                owner[nb] = id as u16;
            }

            polities.push(Polity {
                id,
                is_player: id == 0,
                color: CAMPAIGN_PALETTE[id % CAMPAIGN_PALETTE.len()],
                capital: cap,
                depots: Vec::new(),
                treasury: 60.0,
                alive: true,
                econ: EconomyBreakdown::default(),
            });

            armies.push(Army {
                id,
                owner: id,
                cell: cap,
                strength: 100.0,
                target: None,
                path: Vec::new(),
                supply: SupplyState::Supplied(0.0),
                supply_path: vec![cap],
            });
        }

        let mut camp = Self {
            era,
            turn: 1,
            owner,
            has_depot,
            polities,
            armies,
            next_army_id: capitals.len(),
            selected_army: if capitals.is_empty() { None } else { Some(0) },
            player_field: None,
            battles: Vec::new(),
            log: vec![
                "Claim fertile valleys, lock borders onto mountains & coasts, and guard your supply lines.".into(),
            ],
        };
        camp.refresh_all_derived(world);
        camp
    }

    pub fn set_era(&mut self, world: &World, era: Era) {
        self.era = era;
        self.refresh_all_derived(world);
    }

    pub fn polity_anchors(&self, pid: usize) -> Vec<usize> {
        let p = &self.polities[pid];
        let mut out = Vec::with_capacity(1 + p.depots.len());
        out.push(p.capital);
        out.extend_from_slice(&p.depots);
        out
    }

    pub fn player(&self) -> Option<&Polity> {
        self.polities.first()
    }

    pub fn polity_label(&self, world: &World, pid: usize, show_labels: bool) -> String {
        if pid >= self.polities.len() {
            return "Unknown".into();
        }
        let p = &self.polities[pid];
        let prefix = if p.is_player { "You" } else { "Rival" };
        if show_labels {
            let cap = &world.cells[p.capital];
            if let Some((city, _)) = world.nearest_city(cap.lat_rad, cap.lon_rad, 320.0) {
                return if p.is_player {
                    format!("{} (You)", city.name)
                } else {
                    city.name.clone()
                };
            }
        }
        if p.is_player {
            "Your Realm".into()
        } else {
            format!("{prefix} {}", pid)
        }
    }

    /// Cost in supply points for `pid` to claim an unowned land hex adjacent to its territory (or reachable by short sea hop).
    pub fn claim_cost(&self, world: &World, pid: usize, cell_idx: usize) -> Option<f32> {
        if cell_idx >= world.cells.len()
            || !world.cells[cell_idx].is_land()
            || self.owner[cell_idx] != UNOWNED
        {
            return None;
        }
        let params = self.era.params();
        // Must touch owned land OR be a coastal hex within short sea range of an owned coastal hex
        let mut best_step: Option<f32> = None;
        for e in world.edges_of(cell_idx) {
            let nb = e.to as usize;
            if self.owner[nb] == pid as u16 {
                if let Some(c) = edge_cost_days(&world.cells[nb], &world.cells[cell_idx], e, &params) {
                    best_step = Some(best_step.map_or(c, |b| b.min(c)));
                }
            }
        }
        // Allow claiming coastal landing hexes across narrow sea / short naval reach from owned coasts
        if best_step.is_none() && world.cells[cell_idx].is_coastal() {
            // Check 2-hop water reach to an owned coastal hex
            'outer: for e1 in world.edges_of(cell_idx) {
                let w1 = e1.to as usize;
                if world.cells[w1].is_land() {
                    continue;
                }
                for e2 in world.edges_of(w1) {
                    let nb2 = e2.to as usize;
                    if self.owner[nb2] == pid as u16 {
                        best_step = Some(3.8);
                        break 'outer;
                    }
                    if !world.cells[nb2].is_land() {
                        for e3 in world.edges_of(nb2) {
                            let nb3 = e3.to as usize;
                            if self.owner[nb3] == pid as u16 {
                                best_step = Some(5.2);
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        let step = best_step?;

        // Scale claim cost by travel-time distance from the polity's nearest supply anchor
        let dist_days = if pid == 0 {
            self.player_field
                .as_ref()
                .map(|f| f.dist[cell_idx])
                .unwrap_or(10.0)
        } else {
            // Cheap approximation for AI using great-circle + step
            let p_cell = &world.cells[cell_idx];
            let min_ang = self
                .polity_anchors(pid)
                .iter()
                .map(|&a| {
                    world.cells[a]
                        .unit_pos()
                        .dot(p_cell.unit_pos())
                        .clamp(-1.0, 1.0)
                        .acos()
                })
                .fold(f32::INFINITY, f32::min);
            (min_ang * 6371.0) / 85.0
        };
        if !dist_days.is_finite() {
            return None;
        }
        let base = 4.5 + step * 1.9 + dist_days * 0.45;
        Some(base.clamp(5.0, 55.0))
    }

    pub fn try_claim(&mut self, world: &World, pid: usize, cell_idx: usize) -> Result<(), String> {
        let cost = self
            .claim_cost(world, pid, cell_idx)
            .ok_or_else(|| "Hex must border your realm (or sit across a coastal sea lane).".to_string())?;
        if self.polities[pid].treasury < cost {
            return Err(format!("Need {:.0} supply (have {:.0}).", cost, self.polities[pid].treasury));
        }
        self.polities[pid].treasury -= cost;
        self.owner[cell_idx] = pid as u16;
        self.refresh_all_derived(world);
        Ok(())
    }

    pub fn try_build_depot(&mut self, world: &World, pid: usize, cell_idx: usize) -> Result<(), String> {
        if self.owner[cell_idx] != pid as u16 || !world.cells[cell_idx].is_land() {
            return Err("Depots must sit on land you control.".into());
        }
        if self.polities[pid].capital == cell_idx || self.has_depot[cell_idx] {
            return Err("Already fortified with a capital or depot.".into());
        }
        if self.polities[pid].depots.len() >= MAX_DEPOTS_PER_POLITY {
            return Err(format!("Depot cap ({MAX_DEPOTS_PER_POLITY}) reached."));
        }
        if self.polities[pid].treasury < DEPOT_COST {
            return Err(format!("Need {DEPOT_COST:.0} supply to fortify a depot."));
        }
        self.polities[pid].treasury -= DEPOT_COST;
        self.has_depot[cell_idx] = true;
        self.polities[pid].depots.push(cell_idx);
        self.refresh_all_derived(world);
        if pid == 0 {
            self.push_log("Fortified supply depot built — extends logistics reach & cuts local border exposure 75%.");
        }
        Ok(())
    }

    pub fn try_raise_army(&mut self, world: &World, pid: usize, spawn_cell: usize) -> Result<usize, String> {
        if self.owner[spawn_cell] != pid as u16 {
            return Err("Must raise corps at your capital or a depot.".into());
        }
        if spawn_cell != self.polities[pid].capital && !self.has_depot[spawn_cell] {
            return Err("Must raise corps at your capital or a fortified depot.".into());
        }
        let cur_count = self.armies.iter().filter(|a| a.owner == pid).count();
        if cur_count >= MAX_ARMIES_PER_POLITY {
            return Err(format!("Corps cap ({MAX_ARMIES_PER_POLITY}) reached."));
        }
        if self.polities[pid].treasury < ARMY_COST {
            return Err(format!("Need {ARMY_COST:.0} supply to raise a corps."));
        }
        self.polities[pid].treasury -= ARMY_COST;
        let id = self.next_army_id;
        self.next_army_id += 1;
        self.armies.push(Army {
            id,
            owner: pid,
            cell: spawn_cell,
            strength: 100.0,
            target: None,
            path: Vec::new(),
            supply: SupplyState::Supplied(0.0),
            supply_path: vec![spawn_cell],
        });
        if pid == 0 {
            self.selected_army = Some(id);
            self.push_log("Raised a fresh field corps (100 strength). Right-click any hex to issue march orders.");
        }
        self.refresh_all_derived(world);
        Ok(id)
    }

    pub fn order_army(&mut self, world: &World, army_id: usize, target_cell: usize) -> bool {
        let Some(pos) = self.armies.iter().position(|a| a.id == army_id) else {
            return false;
        };
        let start = self.armies[pos].cell;
        if start == target_cell {
            self.armies[pos].target = None;
            self.armies[pos].path.clear();
            return true;
        }
        if let Some(path) = shortest_path_between(world, self.era, start, target_cell) {
            self.armies[pos].target = Some(target_cell);
            self.armies[pos].path = path;
            true
        } else {
            false
        }
    }

    /// Advance one strategic turn: march corps, resolve terrain battles, update supply & attrition, run AI, collect treasury.
    pub fn end_turn(&mut self, world: &World) {
        self.turn += 1;
        let params = self.era.params();

        // 1. AI decisions before marching so rivals react dynamically
        self.run_ai_decisions(world);

        // 2. Move all armies along their Friction paths (budget per turn scales by era!)
        let turn_days_budget = match self.era {
            Era::Ancient => 4.2,
            Era::Napoleonic => 4.8,
            Era::Rail => 4.2,
            Era::Modern => 3.8,
        };

        let army_ids: Vec<usize> = self.armies.iter().map(|a| a.id).collect();
        for aid in army_ids {
            let Some(idx) = self.armies.iter().position(|a| a.id == aid) else {
                continue;
            };
            if self.armies[idx].strength <= 0.0 {
                continue;
            }
            let pid = self.armies[idx].owner;
            let mut rem = turn_days_budget;

            while rem > 0.0 {
                let cur_cell = self.armies[idx].cell;
                if self.armies[idx].path.len() < 2 {
                    self.armies[idx].target = None;
                    self.armies[idx].path.clear();
                    break;
                }
                let next_cell = self.armies[idx].path[1];
                let step_cost = world
                    .edges_of(cur_cell)
                    .iter()
                    .find(|e| e.to as usize == next_cell)
                    .and_then(|e| edge_cost_days(&world.cells[cur_cell], &world.cells[next_cell], e, &params));
                let Some(cost) = step_cost else {
                    self.armies[idx].path.clear();
                    self.armies[idx].target = None;
                    break;
                };

                // Allow stepping at least one hex per turn unless absurdly impassable
                if cost > rem && rem < turn_days_budget - 0.01 {
                    break;
                }
                rem -= cost;

                // Check for enemy army blocking next_cell!
                if let Some(def_idx) = self
                    .armies
                    .iter()
                    .position(|a| a.cell == next_cell && a.owner != pid && a.strength > 0.0)
                {
                    let won = self.resolve_battle(world, idx, def_idx, cur_cell, next_cell);
                    if !won {
                        // Attacker repulsed or shattered — stop advancing
                        if idx < self.armies.len() {
                            self.armies[idx].path.clear();
                            self.armies[idx].target = None;
                        }
                        break;
                    }
                    // Attacker broke through! Continue into next_cell
                }

                // Move into next_cell
                let Some(idx2) = self.armies.iter().position(|a| a.id == aid) else {
                    break;
                };
                if self.armies[idx2].strength <= 0.0 {
                    break;
                }
                self.armies[idx2].cell = next_cell;
                self.armies[idx2].path.remove(0);

                // Capture land hexes as the corps marches through (unless starving / cut off? Even strained armies take ground)
                if world.cells[next_cell].is_land() {
                    let prev_owner = self.owner[next_cell];
                    if prev_owner != pid as u16 {
                        self.capture_hex(next_cell, pid, prev_owner);
                    }
                }
            }
        }

        // Remove destroyed armies
        self.armies.retain(|a| a.strength > 1.0);
        if let Some(sel) = self.selected_army {
            if !self.armies.iter().any(|a| a.id == sel) {
                self.selected_army = self.armies.iter().find(|a| a.owner == 0).map(|a| a.id);
            }
        }

        // 3. Recompute supply lines & apply attrition / reinforcement
        self.update_army_supply_and_attrition(world);
        self.armies.retain(|a| a.strength > 1.0);

        // 4. Recompute economy & apply net treasury changes
        self.refresh_all_derived(world);
        for p in &mut self.polities {
            if !p.alive {
                continue;
            }
            p.treasury = (p.treasury + p.econ.net_income).clamp(-40.0, 999.0);
        }
    }

    fn capture_hex(&mut self, cell_idx: usize, new_owner: usize, prev_owner: u16) {
        self.owner[cell_idx] = new_owner as u16;
        if prev_owner != UNOWNED {
            let prev_id = prev_owner as usize;
            if prev_id < self.polities.len() {
                if self.has_depot[cell_idx] {
                    self.polities[prev_id].depots.retain(|&d| d != cell_idx);
                    if self.polities[new_owner].depots.len() < MAX_DEPOTS_PER_POLITY {
                        self.polities[new_owner].depots.push(cell_idx);
                    } else {
                        self.has_depot[cell_idx] = false;
                    }
                }
                if self.polities[prev_id].capital == cell_idx {
                    // Capital fell! Relocate to a depot or richest remaining hex, or collapse realm
                    if let Some(new_cap) = self.polities[prev_id].depots.pop() {
                        self.has_depot[new_cap] = false;
                        self.polities[prev_id].capital = new_cap;
                    } else if let Some(fallback) = self
                        .owner
                        .iter()
                        .enumerate()
                        .find(|&(_, &o)| o == prev_owner)
                        .map(|(i, _)| i)
                    {
                        self.polities[prev_id].capital = fallback;
                    } else {
                        self.polities[prev_id].alive = false;
                    }
                    if new_owner == 0 || prev_id == 0 {
                        self.push_log(format!(
                            "Turn {}: A capital fell! Supply lines disrupted.",
                            self.turn
                        ));
                    }
                }
            }
        }
    }

    fn resolve_battle(
        &mut self,
        world: &World,
        att_idx: usize,
        def_idx: usize,
        from_cell: usize,
        to_cell: usize,
    ) -> bool {
        let att_owner = self.armies[att_idx].owner;
        let def_owner = self.armies[def_idx].owner;
        let att_str = self.armies[att_idx].strength;
        let def_str = self.armies[def_idx].strength;

        let supply_mult = |s: SupplyState| match s {
            SupplyState::Supplied(_) => 1.0,
            SupplyState::Strained(_) => 0.78,
            SupplyState::CutOff => 0.45,
        };
        let att_sup = supply_mult(self.armies[att_idx].supply);
        let def_sup = supply_mult(self.armies[def_idx].supply);

        // Compute real terrain defense advantage on the contested edge!
        let mut def_terrain_mult = 1.0_f32;
        let mut reasons: Vec<&'static str> = Vec::new();
        if let Some(edge) = world.edges_of(from_cell).iter().find(|e| e.to as usize == to_cell) {
            if edge.climb_m > 450.0 {
                def_terrain_mult += 0.40;
                reasons.push("mountain pass defense");
            } else if edge.climb_m > 180.0 {
                def_terrain_mult += 0.18;
                reasons.push("highland defense");
            }
            if edge.kind == EDGE_DISEMBARK || edge.kind == EDGE_STRAIT_FERRY {
                def_terrain_mult += 0.25;
                reasons.push("contested landing");
            }
        }
        if self.has_depot[to_cell] || self.polities[def_owner].capital == to_cell {
            def_terrain_mult += 0.30;
            reasons.push("fortified depot");
        }
        if matches!(self.armies[att_idx].supply, SupplyState::CutOff) {
            reasons.push("attacker cut off");
        }
        if matches!(self.armies[def_idx].supply, SupplyState::CutOff) {
            reasons.push("defender cut off");
        }

        let att_power = att_str * att_sup;
        let def_power = def_str * def_sup * def_terrain_mult;

        let att_wins = att_power > def_power;
        if att_wins {
            let ratio = (def_power / att_power.max(1.0)).clamp(0.1, 0.95);
            self.armies[att_idx].strength = (att_str * (1.0 - 0.55 * ratio)).max(5.0);
            self.armies[def_idx].strength = 0.0;
        } else {
            let ratio = (att_power / def_power.max(1.0)).clamp(0.1, 0.95);
            self.armies[def_idx].strength = (def_str * (1.0 - 0.50 * ratio)).max(5.0);
            self.armies[att_idx].strength = (att_str * 0.45).max(0.0);
        }

        let reason = if reasons.is_empty() {
            "open-plain clash".to_string()
        } else {
            reasons.join(" + ")
        };
        let winner = if att_wins { att_owner } else { def_owner };
        self.battles.push(BattleReport {
            turn: self.turn,
            cell: to_cell,
            reason: reason.clone(),
        });
        if self.battles.len() > 8 {
            self.battles.remove(0);
        }
        if att_owner == 0 || def_owner == 0 {
            let outcome = if winner == 0 { "Victory" } else { "Repulsed" };
            self.push_log(format!("Turn {}: {outcome} ({reason}).", self.turn));
        }
        att_wins
    }

    fn update_army_supply_and_attrition(&mut self, world: &World) {
        let strained_days = match self.era {
            Era::Ancient => 14.0,
            Era::Napoleonic => 15.0,
            Era::Rail => 10.0,
            Era::Modern => 8.0,
        };
        let max_supply_days = strained_days * 2.1;

        for i in 0..self.armies.len() {
            let pid = self.armies[i].owner;
            let cell = self.armies[i].cell;
            let anchors = self.polity_anchors(pid);
            let (state, path) = trace_supply_line(world, self.era, &self.owner, pid as u16, cell, &anchors, strained_days, max_supply_days);
            self.armies[i].supply = state;
            self.armies[i].supply_path = path;

            match state {
                SupplyState::Supplied(_) => {
                    // Reinforce on friendly land or depot
                    if self.owner[cell] == pid as u16 && self.polities[pid].treasury > 0.0 {
                        let heal = if self.has_depot[cell] || cell == self.polities[pid].capital {
                            18.0
                        } else {
                            8.0
                        };
                        self.armies[i].strength = (self.armies[i].strength + heal).min(100.0);
                    }
                }
                SupplyState::Strained(_) => {
                    self.armies[i].strength -= 5.5;
                }
                SupplyState::CutOff => {
                    self.armies[i].strength -= 22.0;
                    if pid == 0 {
                        self.push_log(format!(
                            "Turn {}: Your corps is cut off from supply and starving!",
                            self.turn
                        ));
                    }
                }
            }
        }
    }

    fn run_ai_decisions(&mut self, world: &World) {
        let n_pol = self.polities.len();
        let params = self.era.params();

        for pid in 1..n_pol {
            if !self.polities[pid].alive {
                continue;
            }
            // 1. Expand 1-2 best frontier hexes by (arability + river + coast bonus) / claim_cost,
            //    preferring hexes that tighten borders onto mountains/coasts rather than opening flat fronts!
            for _ in 0..2 {
                if self.polities[pid].treasury < 14.0 {
                    break;
                }
                let mut best: Option<(usize, f32)> = None;
                // Scan edges of owned cells
                for u in 0..world.cells.len() {
                    if self.owner[u] != pid as u16 {
                        continue;
                    }
                    for e in world.edges_of(u) {
                        let v = e.to as usize;
                        if self.owner[v] != UNOWNED || !world.cells[v].is_land() {
                            continue;
                        }
                        let Some(cost) = self.claim_cost(world, pid, v) else {
                            continue;
                        };
                        if cost > self.polities[pid].treasury {
                            continue;
                        }
                        let c = &world.cells[v];
                        // Count natural walls around v (water or high mountain neighbors = great frontier!)
                        let mut natural_walls = 0.0_f32;
                        for ne in world.edges_of(v) {
                            let nb = ne.to as usize;
                            if !world.cells[nb].is_land() || ne.climb_m > 550.0 {
                                natural_walls += 0.35;
                            }
                        }
                        let value = 0.25 + c.arability * 2.6 + (c.river_rank as f32) * 0.25 + natural_walls;
                        let score = value / cost;
                        if best.map_or(true, |(_, bs)| score > bs) {
                            best = Some((v, score));
                        }
                    }
                }
                if let Some((v, _)) = best {
                    let _ = self.try_claim(world, pid, v);
                } else {
                    break;
                }
            }

            // 2. Fortify the single highest-exposure border hex if treasury is healthy
            if self.polities[pid].treasury > DEPOT_COST + 30.0
                && self.polities[pid].depots.len() < 3
            {
                let mut worst_hex: Option<(usize, f32)> = None;
                for u in 0..world.cells.len() {
                    if self.owner[u] != pid as u16 || self.has_depot[u] || u == self.polities[pid].capital {
                        continue;
                    }
                    let mut exp = 0.0_f32;
                    for e in world.edges_of(u) {
                        let v = e.to as usize;
                        if world.cells[v].is_land() && self.owner[v] != pid as u16 && self.owner[v] != UNOWNED {
                            if let Some(c) = edge_cost_days(&world.cells[u], &world.cells[v], e, &params) {
                                exp += 1.0 / c.max(0.3);
                            }
                        }
                    }
                    if exp > 0.6 && worst_hex.map_or(true, |(_, w)| exp > w) {
                        worst_hex = Some((u, exp));
                    }
                }
                if let Some((h, _)) = worst_hex {
                    let _ = self.try_build_depot(world, pid, h);
                }
            }

            // 3. Raise a 2nd corps if wealthy
            let army_cnt = self.armies.iter().filter(|a| a.owner == pid).count();
            if army_cnt < 2 && self.polities[pid].treasury > ARMY_COST + 35.0 {
                let cap = self.polities[pid].capital;
                let _ = self.try_raise_army(world, pid, cap);
            }

            // 4. Give idle AI armies strategic objectives (rich border hexes or threatened frontier)
            let idle_ids: Vec<usize> = self
                .armies
                .iter()
                .filter(|a| a.owner == pid && a.target.is_none() && a.strength > 55.0)
                .map(|a| a.id)
                .collect();
            for aid in idle_ids {
                let cap = self.polities[pid].capital;
                let cap_pos = world.cells[cap].unit_pos();
                // Pick an interesting border target within ~1600 km
                let mut best_t: Option<(usize, f32)> = None;
                for u in 0..world.cells.len() {
                    if self.owner[u] != pid as u16 {
                        continue;
                    }
                    for e in world.edges_of(u) {
                        let v = e.to as usize;
                        let ow = self.owner[v];
                        if !world.cells[v].is_land() || ow == pid as u16 {
                            continue;
                        }
                        let dist_km = world.cells[v].unit_pos().dot(cap_pos).clamp(-1.0, 1.0).acos() * 6371.0;
                        if dist_km > 1500.0 {
                            continue;
                        }
                        let c = &world.cells[v];
                        let rival_bonus = if ow != UNOWNED { 0.35 } else { 0.55 };
                        let sc = (c.arability + 0.15 * c.river_rank as f32 + rival_bonus)
                            / (1.0 + dist_km / 600.0);
                        if best_t.map_or(true, |(_, bs)| sc > bs) {
                            best_t = Some((v, sc));
                        }
                    }
                }
                if let Some((target, _)) = best_t {
                    self.order_army(world, aid, target);
                }
            }
        }
    }

    pub fn refresh_all_derived(&mut self, world: &World) {
        let params = self.era.params();
        if !self.polities.is_empty() && self.polities[0].alive {
            let anchors = self.polity_anchors(0);
            self.player_field = Some(compute_distance_field(world, self.era, &anchors));
        }

        // Compute economy breakdown for every polity
        for p in &mut self.polities {
            p.econ = EconomyBreakdown::default();
        }

        // Track coastal hubs per polity for maritime trade bonus
        let mut coastal_richness = vec![0.0_f32; self.polities.len()];
        let mut river_hub_bonus = vec![0.0_f32; self.polities.len()];

        for u in 0..world.cells.len() {
            let ow = self.owner[u];
            if ow == UNOWNED {
                continue;
            }
            let pid = ow as usize;
            if pid >= self.polities.len() || !self.polities[pid].alive {
                continue;
            }
            let cell = &world.cells[u];
            self.polities[pid].econ.land_cells += 1;

            // Harvest decays smoothly with distance from nearest anchor (markets & governance reach!)
            let reach_factor = if pid == 0 {
                let d = self
                    .player_field
                    .as_ref()
                    .map(|f| f.dist[u])
                    .unwrap_or(10.0);
                1.0 / (1.0 + (d / 18.0).powf(1.2))
            } else {
                let p_pos = cell.unit_pos();
                let min_km = self
                    .polity_anchors(pid)
                    .iter()
                    .map(|&a| world.cells[a].unit_pos().dot(p_pos).clamp(-1.0, 1.0).acos() * 6371.0)
                    .fold(f32::INFINITY, f32::min);
                1.0 / (1.0 + (min_km / 1100.0).powf(1.15))
            };

            let harvest = (0.28 + cell.arability * 2.1) * reach_factor;
            self.polities[pid].econ.harvest_income += harvest;

            if cell.is_coastal() {
                coastal_richness[pid] += 0.35 + cell.arability * 0.8;
            }
            if cell.river_rank > 0 {
                river_hub_bonus[pid] += (cell.river_rank as f32) * 0.16 * reach_factor;
            }

            // Border upkeep: exposed land borders bleed treasury; mountains/oceans/depots shield you!
            let fort_shield = if self.has_depot[u] || u == self.polities[pid].capital {
                0.25
            } else {
                1.0
            };
            for edge in world.edges_of(u) {
                let v = edge.to as usize;
                if !world.cells[v].is_land() {
                    continue;
                }
                let v_ow = self.owner[v];
                if v_ow != ow {
                    if let Some(cost) = edge_cost_days(cell, &world.cells[v], edge, &params) {
                        // Rival border costs full defense; open unowned steppe costs 35%
                        let threat = if v_ow == UNOWNED { 0.35 } else { 1.0 };
                        let perm = (1.0 / cost.max(0.35)) * threat * fort_shield;
                        self.polities[pid].econ.border_exposure += perm;
                    }
                }
            }
        }

        // Maritime trade scales with coastal presence & era naval leverage
        let naval_mult = match self.era {
            Era::Ancient => 0.45,
            Era::Napoleonic => 0.72,
            Era::Rail => 0.78,
            Era::Modern => 0.95,
        };

        for pid in 0..self.polities.len() {
            if !self.polities[pid].alive {
                continue;
            }
            let army_cnt = self.armies.iter().filter(|a| a.owner == pid).count() as f32;
            let depot_cnt = self.polities[pid].depots.len() as f32;
            let trade = coastal_richness[pid].sqrt() * 2.8 * naval_mult + river_hub_bonus[pid];
            let border_upkeep = self.polities[pid].econ.border_exposure * 0.62;
            let army_upkeep = army_cnt * 3.2 + depot_cnt * 1.1;

            let e = &mut self.polities[pid].econ;
            e.trade_income = trade;
            e.border_upkeep = border_upkeep;
            e.army_upkeep = army_upkeep;
            e.net_income = e.harvest_income + e.trade_income - e.border_upkeep - e.army_upkeep;
            e.efficiency_score =
                (e.harvest_income + e.trade_income) / (1.0 + e.border_exposure * 0.25);
        }

        // Refresh army supply preview paths without applying attrition
        let strained_days = match self.era {
            Era::Ancient => 14.0,
            Era::Napoleonic => 15.0,
            Era::Rail => 10.0,
            Era::Modern => 8.0,
        };
        let max_days = strained_days * 2.1;
        for i in 0..self.armies.len() {
            let pid = self.armies[i].owner;
            let anchors = self.polity_anchors(pid);
            let (st, path) = trace_supply_line(
                world,
                self.era,
                &self.owner,
                pid as u16,
                self.armies[i].cell,
                &anchors,
                strained_days,
                max_days,
            );
            self.armies[i].supply = st;
            self.armies[i].supply_path = path;
        }
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        self.log.push(msg.into());
        if self.log.len() > 8 {
            self.log.remove(0);
        }
    }
}

/// Find shortest path between `start` and `goal` using real era terrain friction.
fn shortest_path_between(world: &World, era: Era, start: usize, goal: usize) -> Option<Vec<usize>> {
    let n = world.cells.len();
    let params = era.params();
    let mut dist = vec![f32::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut heap = BinaryHeap::new();

    dist[start] = 0.0;
    heap.push(Node {
        cost: 0.0,
        idx: start as u32,
    });

    while let Some(Node { cost, idx }) = heap.pop() {
        let u = idx as usize;
        if u == goal {
            break;
        }
        if cost > dist[u] {
            continue;
        }
        let u_cell = &world.cells[u];
        for e in world.edges_of(u) {
            let v = e.to as usize;
            let Some(ec) = edge_cost_days(u_cell, &world.cells[v], e, &params) else {
                continue;
            };
            let nc = cost + ec;
            if nc < dist[v] {
                dist[v] = nc;
                prev[v] = idx;
                heap.push(Node {
                    cost: nc,
                    idx: v as u32,
                });
            }
        }
    }

    if !dist[goal].is_finite() {
        return None;
    }
    let mut path = Vec::new();
    let mut cur = goal;
    while cur != start {
        path.push(cur);
        let p = prev[cur];
        if p == u32::MAX {
            return None;
        }
        cur = p as usize;
    }
    path.push(start);
    path.reverse();
    Some(path)
}

/// Trace an uninterrupted supply line from `army_cell` back to any anchor in `anchors`
/// moving ONLY through friendly land + navigable water!
fn trace_supply_line(
    world: &World,
    era: Era,
    owner: &[u16],
    pid: u16,
    army_cell: usize,
    anchors: &[usize],
    strained_days: f32,
    max_days: f32,
) -> (SupplyState, Vec<usize>) {
    if anchors.contains(&army_cell) {
        return (SupplyState::Supplied(0.0), vec![army_cell]);
    }
    let n = world.cells.len();
    let params = era.params();
    let mut dist = vec![f32::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut heap = BinaryHeap::new();

    dist[army_cell] = 0.0;
    heap.push(Node {
        cost: 0.0,
        idx: army_cell as u32,
    });

    let mut reached_anchor: Option<usize> = None;

    while let Some(Node { cost, idx }) = heap.pop() {
        let u = idx as usize;
        if cost > max_days {
            break;
        }
        if cost > dist[u] {
            continue;
        }
        if anchors.contains(&u) {
            reached_anchor = Some(u);
            break;
        }
        let u_cell = &world.cells[u];
        for e in world.edges_of(u) {
            let v = e.to as usize;
            let v_cell = &world.cells[v];
            // Supply wagons/ships can cross friendly land or navigable sea/strait water, NOT enemy land!
            if v_cell.is_land() && owner[v] != pid && !anchors.contains(&v) {
                continue;
            }
            let Some(ec) = edge_cost_days(u_cell, v_cell, e, &params) else {
                continue;
            };
            // Encourage supply lines along rivers & coasts naturally
            let mode_bonus = match e.kind {
                EDGE_RIVER_DOWN | EDGE_RIVER_UP | EDGE_COASTAL_SEA | EDGE_OPEN_OCEAN
                | EDGE_STRAIT_WATER | EDGE_CANAL_SUEZ | EDGE_CANAL_PANAMA | EDGE_EMBARK
                | EDGE_DISEMBARK | EDGE_STRAIT_FERRY => 1.0,
                _ => 1.0,
            };
            let nc = cost + ec * mode_bonus;
            if nc < dist[v] && nc <= max_days {
                dist[v] = nc;
                prev[v] = idx;
                heap.push(Node {
                    cost: nc,
                    idx: v as u32,
                });
            }
        }
    }

    let Some(anchor) = reached_anchor else {
        return (SupplyState::CutOff, Vec::new());
    };
    let total_days = dist[anchor];
    let mut path = Vec::new();
    let mut cur = anchor;
    while cur != army_cell {
        path.push(cur);
        let p = prev[cur];
        if p == u32::MAX {
            break;
        }
        cur = p as usize;
    }
    path.push(army_cell);
    path.reverse();

    let state = if total_days <= strained_days {
        SupplyState::Supplied(total_days)
    } else {
        SupplyState::Strained(total_days)
    };
    (state, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn load_world() -> World {
        World::load(Path::new("data/world.bin"), Path::new("data/overlays.bin"))
            .expect("data/world.bin must be baked")
    }

    #[test]
    fn campaign_turns_expand_realms_and_track_supply() {
        let world = load_world();
        let mut camp = Campaign::from_theater(&world, Era::Napoleonic, "Europe & Med");
        assert!(camp.polities.len() >= 6);
        let start_cells: u32 = camp.polities.iter().map(|p| p.econ.land_cells).sum();

        // Advance 6 turns and verify AI expands, armies maintain valid state, and economy computes cleanly
        for _ in 0..6 {
            camp.end_turn(&world);
        }
        let end_cells: u32 = camp.polities.iter().map(|p| p.econ.land_cells).sum();
        assert!(
            end_cells > start_cells,
            "Expected polities to expand over 6 turns (start={start_cells}, end={end_cells})"
        );
        assert!(camp.polities[0].econ.harvest_income > 0.0);
    }

    #[test]
    fn severing_supply_line_marks_army_cut_off() {
        let world = load_world();
        let mut camp = Campaign::from_theater(&world, Era::Napoleonic, "Europe & Med");
        // Place player army deep inside enemy-controlled landlocked central Russia far from Paris
        let deep_inland = world
            .pick_latlon(55.0_f32.to_radians(), 44.0_f32.to_radians())
            .unwrap();
        // Surround deep_inland with rival territory so no friendly land or sea connects back to Paris
        camp.owner[deep_inland] = 1;
        for e in world.edges_of(deep_inland) {
            let v = e.to as usize;
            if world.cells[v].is_land() {
                camp.owner[v] = 1;
            }
        }
        camp.armies[0].cell = deep_inland;
        camp.refresh_all_derived(&world);
        assert_eq!(camp.armies[0].supply, SupplyState::CutOff);
    }
}
