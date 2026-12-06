use crate::world::{
    Cell, Edge, World, EDGE_CANAL_PANAMA, EDGE_CANAL_SUEZ, EDGE_COASTAL_SEA, EDGE_DISEMBARK,
    EDGE_EMBARK, EDGE_FLAG_ICE_SEA, EDGE_LAND, EDGE_OPEN_OCEAN, EDGE_RIVER_DOWN, EDGE_RIVER_UP,
    EDGE_STRAIT_FERRY, EDGE_STRAIT_WATER,
};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Era {
    Ancient,
    Napoleonic,
    Rail,
    Modern,
}

impl Era {
    pub const ALL: [Era; 4] = [Era::Ancient, Era::Napoleonic, Era::Rail, Era::Modern];

    pub fn label(self) -> &'static str {
        match self {
            Era::Ancient => "Ancient / Classical",
            Era::Napoleonic => "Napoleonic (Age of Sail)",
            Era::Rail => "Rail & Steam (1900)",
            Era::Modern => "Modern Globalized",
        }
    }

    pub fn short_note(self) -> &'static str {
        match self {
            Era::Ancient => "Coastal galleys & rivers bind empires; open ocean & mountains divide.",
            Era::Napoleonic => "Blue-water navies link continents; armies march on valleys, passes & rivers.",
            Era::Rail => "Rail shrinks flat interiors (Mackinder's Heartland) & Suez opens.",
            Era::Modern => "Container shipping + Suez & Panama make maritime straits razor-sharp.",
        }
    }

    pub fn params(self) -> EraParams {
        // Speeds in effective supply km/day (bulk logistics / army sustainment, not a lone horseman)
        match self {
            Era::Ancient => EraParams {
                land_kpd: 20.0,
                river_down_kpd: 95.0,
                river_up_kpd: 38.0,
                coastal_sea_kpd: 140.0,
                open_ocean_kpd: 52.0, // risky open-ocean navigation
                embark_days: 1.6,
                ferry_days: 1.4,
                climb_penalty_per_1000m: 3.4,
                arid_mult: 3.2,
                ice_land_mult: 7.0,
                ice_sea_blocked: true,
                ice_sea_mult: 100.0,
                suez_open: false,
                panama_open: false,
            },
            Era::Napoleonic => EraParams {
                land_kpd: 26.0,
                river_down_kpd: 120.0,
                river_up_kpd: 50.0,
                coastal_sea_kpd: 220.0,
                open_ocean_kpd: 210.0, // blue-water sail unlocked
                embark_days: 1.3,
                ferry_days: 1.0,
                climb_penalty_per_1000m: 3.0,
                arid_mult: 2.8,
                ice_land_mult: 6.0,
                ice_sea_blocked: true,
                ice_sea_mult: 100.0,
                suez_open: false,
                panama_open: false,
            },
            Era::Rail => EraParams {
                land_kpd: 185.0, // railways transform flat plains!
                river_down_kpd: 210.0,
                river_up_kpd: 150.0,
                coastal_sea_kpd: 420.0,
                open_ocean_kpd: 460.0,
                embark_days: 0.9,
                ferry_days: 0.6,
                climb_penalty_per_1000m: 2.2, // mountains still brutal to grade rails over
                arid_mult: 2.2,
                ice_land_mult: 4.5,
                ice_sea_blocked: true,
                ice_sea_mult: 12.0,
                suez_open: true,
                panama_open: false,
            },
            Era::Modern => EraParams {
                land_kpd: 320.0,
                river_down_kpd: 340.0,
                river_up_kpd: 280.0,
                coastal_sea_kpd: 780.0, // container ships move immense tonnage cheaply
                open_ocean_kpd: 860.0,
                embark_days: 0.65,
                ferry_days: 0.4,
                climb_penalty_per_1000m: 1.55,
                arid_mult: 1.85,
                ice_land_mult: 4.0,
                ice_sea_blocked: false,
                ice_sea_mult: 6.5, // icebreakers still slow & costly
                suez_open: true,
                panama_open: true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EraParams {
    pub land_kpd: f32,
    pub river_down_kpd: f32,
    pub river_up_kpd: f32,
    pub coastal_sea_kpd: f32,
    pub open_ocean_kpd: f32,
    pub embark_days: f32,
    pub ferry_days: f32,
    pub climb_penalty_per_1000m: f32,
    pub arid_mult: f32,
    pub ice_land_mult: f32,
    pub ice_sea_blocked: bool,
    pub ice_sea_mult: f32,
    pub suez_open: bool,
    pub panama_open: bool,
}

/// Edge travel cost in effective logistics-days. Returns `None` if impassable in this era.
#[inline]
pub fn edge_cost_days(u_cell: &Cell, v_cell: &Cell, edge: &Edge, p: &EraParams) -> Option<f32> {
    if (edge.flags & EDGE_FLAG_ICE_SEA) != 0 && p.ice_sea_blocked {
        return None;
    }

    let d = edge.distance_km.max(1.0);

    match edge.kind {
        EDGE_LAND => {
            let mut mult = 1.0_f32;
            // Nonlinear mountain barrier: gentle hills manageable, Alpine/Himalayan crests bite hard
            let climb_k = (edge.climb_m / 1000.0).max(0.0);
            mult += p.climb_penalty_per_1000m * (climb_k + 0.65 * climb_k * climb_k);
            // High altitude attrition (Tibetan plateau, Andes altiplano)
            let mean_el = 0.5 * (u_cell.elev_m + v_cell.elev_m);
            if mean_el > 2500.0 {
                mult += (mean_el - 2500.0) / 1400.0;
            }
            if u_cell.is_arid() || v_cell.is_arid() {
                mult *= p.arid_mult;
            }
            if u_cell.is_ice() || v_cell.is_ice() {
                mult *= p.ice_land_mult;
            }
            Some((d / p.land_kpd) * mult)
        }
        EDGE_RIVER_DOWN | EDGE_RIVER_UP => {
            let base_kpd = if edge.kind == EDGE_RIVER_DOWN {
                p.river_down_kpd
            } else {
                p.river_up_kpd
            };
            // Bigger rivers carry more tonnage cleanly; smaller tributaries blend toward overland
            let rank_t = (edge.river_rank as f32 / 5.0).clamp(0.2, 1.0);
            let eff_kpd = p.land_kpd + (base_kpd - p.land_kpd) * rank_t;
            let climb_k = (edge.climb_m / 1000.0).max(0.0);
            let mult = 1.0 + 0.8 * p.climb_penalty_per_1000m * climb_k;
            let ice_mult = if u_cell.is_ice() || v_cell.is_ice() {
                p.ice_land_mult * 0.6
            } else {
                1.0
            };
            Some((d / eff_kpd) * mult * ice_mult)
        }
        EDGE_COASTAL_SEA => {
            let ice_m = if (edge.flags & EDGE_FLAG_ICE_SEA) != 0 {
                p.ice_sea_mult
            } else {
                1.0
            };
            Some((d / p.coastal_sea_kpd) * ice_m)
        }
        EDGE_OPEN_OCEAN => {
            let ice_m = if (edge.flags & EDGE_FLAG_ICE_SEA) != 0 {
                p.ice_sea_mult
            } else {
                1.0
            };
            Some((d / p.open_ocean_kpd) * ice_m)
        }
        EDGE_STRAIT_WATER => Some((d / p.coastal_sea_kpd) * 1.15),
        EDGE_CANAL_SUEZ => {
            if p.suez_open {
                Some((d / p.coastal_sea_kpd) * 1.3 + 0.25)
            } else {
                None
            }
        }
        EDGE_CANAL_PANAMA => {
            if p.panama_open {
                Some((d / p.coastal_sea_kpd) * 1.4 + 0.35)
            } else {
                None
            }
        }
        EDGE_EMBARK | EDGE_DISEMBARK => {
            // Transshipping grain/guns onto or off ships costs real port delay; steep cliffs cost more
            let cliff = (edge.climb_m / 800.0).max(0.0);
            let ice_m = if u_cell.is_ice() || v_cell.is_ice() {
                3.0
            } else {
                1.0
            };
            Some((p.embark_days + d / p.coastal_sea_kpd + cliff * 0.8) * ice_m)
        }
        EDGE_STRAIT_FERRY => Some(p.ferry_days + d / p.coastal_sea_kpd),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct HeapNode {
    cost: f32,
    idx: u32,
}

impl PartialEq for HeapNode {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.idx == other.idx
    }
}
impl Eq for HeapNode {}
impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by cost
        other
            .cost
            .partial_cmp(&self.cost)
            .unwrap_or(Ordering::Equal)
            .then_with(|| self.idx.cmp(&other.idx))
    }
}

pub struct DistanceField {
    pub dist: Vec<f32>,
    pub prev: Vec<u32>,
    pub owner: Vec<u16>,
    pub max_finite: f32,
}

pub fn compute_distance_field(world: &World, era: Era, origins: &[usize]) -> DistanceField {
    let n = world.cells.len();
    let mut dist = vec![f32::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut owner = vec![u16::MAX; n];
    let mut heap = BinaryHeap::with_capacity(n / 2);
    let params = era.params();

    for (k, &orig) in origins.iter().enumerate() {
        if orig < n {
            dist[orig] = 0.0;
            owner[orig] = k as u16;
            heap.push(HeapNode {
                cost: 0.0,
                idx: orig as u32,
            });
        }
    }

    let mut max_finite = 0.0_f32;

    while let Some(HeapNode { cost, idx }) = heap.pop() {
        let u = idx as usize;
        if cost > dist[u] {
            continue;
        }
        if cost > max_finite {
            max_finite = cost;
        }
        let u_cell = &world.cells[u];
        let u_owner = owner[u];
        for edge in world.edges_of(u) {
            let v = edge.to as usize;
            let Some(ec) = edge_cost_days(u_cell, &world.cells[v], edge, &params) else {
                continue;
            };
            let next_cost = cost + ec;
            if next_cost < dist[v] {
                dist[v] = next_cost;
                prev[v] = idx;
                owner[v] = u_owner;
                heap.push(HeapNode {
                    cost: next_cost,
                    idx: v as u32,
                });
            }
        }
    }

    DistanceField {
        dist,
        prev,
        owner,
        max_finite,
    }
}

#[derive(Clone, Debug, Default)]
pub struct RouteSummary {
    pub cells: Vec<usize>,
    pub total_days: f32,
    pub total_km: f32,
    pub sea_km: f32,
    pub river_km: f32,
    pub land_km: f32,
    pub mountain_climb_m: f32,
    pub port_transitions: u32,
}

pub fn trace_route(
    world: &World,
    era: Era,
    field: &DistanceField,
    origin: usize,
    target: usize,
) -> Option<RouteSummary> {
    if !field.dist[target].is_finite() {
        return None;
    }
    let mut rev = Vec::new();
    let mut cur = target;
    let mut guard = 0;
    while cur != origin {
        rev.push(cur);
        let p = field.prev[cur];
        if p == u32::MAX || guard > world.cells.len() {
            return None;
        }
        cur = p as usize;
        guard += 1;
    }
    rev.push(origin);
    rev.reverse();

    let params = era.params();
    let mut summary = RouteSummary {
        total_days: field.dist[target],
        ..Default::default()
    };

    for pair in rev.windows(2) {
        let u = pair[0];
        let v = pair[1];
        if let Some(edge) = world.edges_of(u).iter().find(|e| e.to as usize == v) {
            summary.total_km += edge.distance_km;
            match edge.kind {
                EDGE_COASTAL_SEA | EDGE_OPEN_OCEAN | EDGE_STRAIT_WATER | EDGE_CANAL_SUEZ
                | EDGE_CANAL_PANAMA => {
                    summary.sea_km += edge.distance_km;
                }
                EDGE_RIVER_DOWN | EDGE_RIVER_UP => {
                    summary.river_km += edge.distance_km;
                }
                EDGE_EMBARK | EDGE_DISEMBARK | EDGE_STRAIT_FERRY => {
                    summary.port_transitions += 1;
                    summary.sea_km += edge.distance_km * 0.5;
                    summary.land_km += edge.distance_km * 0.5;
                }
                _ => {
                    summary.land_km += edge.distance_km;
                    summary.mountain_climb_m += edge.climb_m;
                }
            }
            let _ = edge_cost_days(&world.cells[u], &world.cells[v], edge, &params);
        }
    }
    summary.cells = rev;
    Some(summary)
}

#[derive(Clone, Debug)]
pub struct FrontierStats {
    pub capital_idx: usize,
    pub land_cells: u32,
    pub arability_sum: f32,
    pub border_exposure: f32, // Sum of frontier permeability (open plains high, mountains/coasts low)
    pub frontier_ratio: f32,  // exposure / arability (lower = more naturally defensible realm!)
}

/// Evaluate each capital's Natural Frontiers metrics from a multi-source distance field.
pub fn evaluate_frontiers(world: &World, era: Era, origins: &[usize], field: &DistanceField) -> Vec<FrontierStats> {
    let k = origins.len();
    let params = era.params();
    let mut stats: Vec<FrontierStats> = origins
        .iter()
        .map(|&c| FrontierStats {
            capital_idx: c,
            land_cells: 0,
            arability_sum: 0.0,
            border_exposure: 0.0,
            frontier_ratio: 0.0,
        })
        .collect();

    for u in 0..world.cells.len() {
        let cell = &world.cells[u];
        if !cell.is_land() {
            continue;
        }
        let ow = field.owner[u] as usize;
        if ow >= k {
            continue;
        }
        // Only count land within realistic projection horizon (45 days)
        if field.dist[u] > 45.0 {
            continue;
        }
        stats[ow].land_cells += 1;
        stats[ow].arability_sum += cell.arability;

        for edge in world.edges_of(u) {
            let v = edge.to as usize;
            if !world.cells[v].is_land() {
                continue;
            }
            let v_ow = field.owner[v] as usize;
            if v_ow != ow {
                // Frontier permeability = inverse of travel cost across that land border!
                // Open steppe border -> small cost -> huge exposure; Alpine ridge -> high cost -> tiny exposure.
                if let Some(cost) = edge_cost_days(cell, &world.cells[v], edge, &params) {
                    stats[ow].border_exposure += 1.0 / cost.max(0.25);
                }
            }
        }
    }

    for s in &mut stats {
        s.frontier_ratio = s.border_exposure / s.arability_sum.max(1.0);
    }
    stats
}

/// Select well-spaced productive land basins across all continents purely from physical arability.
fn select_arable_hubs(world: &World, target_count: usize) -> Vec<(usize, f32)> {
    let mut candidates: Vec<(usize, f32)> = world
        .cells
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_land() && c.arability > 0.28)
        .map(|(i, c)| {
            // Boost coastal & major river basins slightly (historical trade anchors)
            let bonus = 1.0 + (c.river_rank as f32) * 0.12 + if c.is_coastal() { 0.18 } else { 0.0 };
            (i, c.arability * bonus)
        })
        .collect();
    candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));

    // Greedy farthest-spaced selection so we sample Europe, Asia, Africa, Americas evenly
    let min_sep_cos = (460.0_f32 / 6371.0).cos();
    let mut hubs: Vec<(usize, f32)> = Vec::with_capacity(target_count);
    let mut hub_pos = Vec::with_capacity(target_count);

    for (idx, w) in candidates {
        let p = world.cells[idx].unit_pos();
        if hub_pos.iter().all(|&hp: &glam::Vec3| p.dot(hp) < min_sep_cos) {
            hubs.push((idx, w));
            hub_pos.push(p);
            if hubs.len() >= target_count {
                break;
            }
        }
    }
    hubs
}

/// Compute global Chokepoint Heat (weighted shortest-path flow between Earth's arable basins).
/// Returns normalized values in `0.0..=1.0` per cell.
pub fn compute_chokepoints(world: &World, era: Era) -> Vec<f32> {
    let n = world.cells.len();
    let hubs = select_arable_hubs(world, 220);
    let mut traffic = vec![0.0_f32; n];
    let params = era.params();

    let mut dist = vec![f32::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut heap = BinaryHeap::with_capacity(n / 2);

    // Precompute hub mask + weight for fast O(N) tree accumulation
    let mut hub_weight = vec![0.0_f32; n];
    for &(h_idx, w) in &hubs {
        hub_weight[h_idx] = w;
    }

    let mut order: Vec<u32> = Vec::with_capacity(n);
    let mut subtree = vec![0.0_f32; n];

    for &(src, src_w) in &hubs {
        dist.fill(f32::INFINITY);
        prev.fill(u32::MAX);
        heap.clear();
        order.clear();

        dist[src] = 0.0;
        heap.push(HeapNode {
            cost: 0.0,
            idx: src as u32,
        });

        while let Some(HeapNode { cost, idx }) = heap.pop() {
            let u = idx as usize;
            if cost > dist[u] {
                continue;
            }
            order.push(idx);
            let u_cell = &world.cells[u];
            for edge in world.edges_of(u) {
                let v = edge.to as usize;
                let Some(ec) = edge_cost_days(u_cell, &world.cells[v], edge, &params) else {
                    continue;
                };
                let nc = cost + ec;
                if nc < dist[v] {
                    dist[v] = nc;
                    prev[v] = idx;
                    heap.push(HeapNode {
                        cost: nc,
                        idx: v as u32,
                    });
                }
            }
        }

        // Accumulate gravity-weighted flow back up the shortest-path tree:
        // pair trade weight ~ (w_src * w_dst) / (1 + (days / 18)^1.35)
        // This captures both regional corridors (Alpine passes, Danube, Rhine) and
        // global maritime throats (Gibraltar, Suez, Malacca, Hormuz, Panama).
        subtree.fill(0.0);
        for &node_u32 in order.iter().rev() {
            let u = node_u32 as usize;
            if u == src {
                continue;
            }
            let dw = hub_weight[u];
            if dw > 0.0 {
                let d = dist[u];
                let decay = 1.0 / (1.0 + (d / 20.0).powf(1.3));
                subtree[u] += src_w * dw * decay;
            }
            let flow = subtree[u];
            if flow > 0.0 {
                traffic[u] += flow;
                let p = prev[u] as usize;
                if p < n {
                    subtree[p] += flow;
                }
            }
        }
    }

    // Log-compress so both Gibraltar/Malacca and regional passes like Brenner/Khyber read clearly
    let mut max_log = 0.0_f32;
    let mut out = vec![0.0_f32; n];
    for i in 0..n {
        let v = (1.0 + traffic[i] * 2.5).ln();
        out[i] = v;
        if v > max_log {
            max_log = v;
        }
    }
    if max_log > 0.0 {
        for v in &mut out {
            *v = (*v / max_log).powf(1.45);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn load_test_world() -> World {
        World::load(Path::new("data/world.bin"), Path::new("data/overlays.bin"))
            .expect("data/world.bin and data/overlays.bin must be baked before running tests")
    }

    #[test]
    fn maritime_routes_beat_overland_and_straits_stay_open() {
        let world = load_test_world();

        // 1. Marseille -> Alexandria in Napoleonic era must go primarily by sea across the Mediterranean
        let marseille = world.pick_latlon(43.30_f32.to_radians(), 5.37_f32.to_radians()).unwrap();
        let alexandria = world.pick_latlon(31.20_f32.to_radians(), 29.92_f32.to_radians()).unwrap();
        let field = compute_distance_field(&world, Era::Napoleonic, &[marseille]);
        let route = trace_route(&world, Era::Napoleonic, &field, marseille, alexandria).unwrap();
        assert!(
            route.sea_km > route.land_km * 2.0,
            "Expected maritime Med route, got sea={} km, land={} km",
            route.sea_km,
            route.land_km
        );

        // 2. London -> Mumbai gets dramatically faster when Suez opens in Rail/Modern vs Napoleonic!
        let london = world.pick_latlon(51.51_f32.to_radians(), -0.13_f32.to_radians()).unwrap();
        let mumbai = world.pick_latlon(19.08_f32.to_radians(), 72.88_f32.to_radians()).unwrap();
        let nap_f = compute_distance_field(&world, Era::Napoleonic, &[london]);
        let mod_f = compute_distance_field(&world, Era::Modern, &[london]);
        let nap_r = trace_route(&world, Era::Napoleonic, &nap_f, london, mumbai).unwrap();
        let mod_r = trace_route(&world, Era::Modern, &mod_f, london, mumbai).unwrap();
        assert!(
            mod_r.total_km < nap_r.total_km * 0.85,
            "Suez canal should shorten London->Mumbai distance: nap={} km, mod={} km",
            nap_r.total_km,
            mod_r.total_km
        );

        // 3. Odessa (Black Sea) -> Lisbon (Atlantic) stays connected via Bosporus + Gibraltar
        let odessa = world.pick_latlon(46.48_f32.to_radians(), 30.72_f32.to_radians()).unwrap();
        let lisbon = world.pick_latlon(38.72_f32.to_radians(), -9.14_f32.to_radians()).unwrap();
        let bs_f = compute_distance_field(&world, Era::Napoleonic, &[odessa]);
        let bs_r = trace_route(&world, Era::Napoleonic, &bs_f, odessa, lisbon).unwrap();
        assert!(
            bs_r.sea_km > 3000.0,
            "Expected Black Sea -> Med -> Atlantic sea passage, got sea={} km",
            bs_r.sea_km
        );
    }

    #[test]
    fn chokepoints_highlight_real_strategic_throats() {
        let world = load_test_world();
        let heat = compute_chokepoints(&world, Era::Modern);
        let max_near = |lat_d: f32, lon_d: f32, radius_km: f32| -> f32 {
            let p = crate::world::latlon_to_unit(lat_d.to_radians(), lon_d.to_radians());
            let cos_r = (radius_km / 6371.0).cos();
            world
                .cells
                .iter()
                .enumerate()
                .filter(|(_, c)| c.unit_pos().dot(p) >= cos_r)
                .map(|(i, _)| heat[i])
                .fold(0.0_f32, f32::max)
        };
        let gibraltar = max_near(36.0, -5.5, 220.0);
        let suez = max_near(30.5, 32.5, 260.0);
        let malacca = max_near(1.8, 102.5, 260.0);
        let antarctica = max_near(-82.0, 40.0, 400.0);
        assert!(gibraltar > 0.55, "Gibraltar heat too low: {gibraltar}");
        assert!(suez > 0.55, "Suez heat too low: {suez}");
        assert!(malacca > 0.55, "Malacca heat too low: {malacca}");
        assert!(antarctica < 0.05, "Antarctica heat too high: {antarctica}");
    }
}
