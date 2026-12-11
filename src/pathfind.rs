//! Continuous land / sea / amphibious routing directly on the 1440x720
//! continuum raster.
//!
//! * 8-connected A* with antimeridian wrap in `x` and pole clamping in `y`.
//! * Step costs use the true spherical pixel metric (`cos(lat)` east-west).
//! * The heuristic is the chord distance between pixel centres times the
//!   cheapest possible per-km multiplier, which never overestimates the
//!   great-circle cost (chord <= arc), so routes are optimal.
//! * Unreachable queries are rejected up front with cached connected
//!   components ([`ContinuumWorld::land_component`]), and every search has a
//!   node-pop budget.
//! * Raw pixel chains are string-pulled (line of sight, never more expensive
//!   than the raw route) and then Chaikin-smoothed with a line-of-sight guard,
//!   so ribbons and unit motion are smooth instead of staircase-jagged.
//!
//! All public coordinates are `(lat_rad, lon_rad)`.

use crate::continuum::{
    great_circle_km, latlon_to_unit, unit_to_latlon, ContinuumWorld, Era, EARTH_RADIUS_KM, WATER_COASTAL, WATER_LAND, WATER_OPEN_OCEAN,
    WATER_PANAMA, WATER_SEA_ICE, WATER_SUEZ,
};
use crate::tech::RoadSpeedProfile;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::f32::consts::PI;

/// Node pops allowed for an overland search.
pub const LAND_POP_BUDGET: usize = 160_000;
/// Node pops allowed for a sea search (oceans are big, steps are cheap).
pub const SEA_POP_BUDGET: usize = 650_000;

/// Days lost embarking an army at a port.
pub const EMBARK_DAYS: f32 = 1.0;
/// Days lost landing on an unimproved beach.
pub const BEACH_LANDING_DAYS: f32 = 3.0;
/// Days lost disembarking at a friendly port.
pub const PORT_LANDING_DAYS: f32 = 0.4;
/// Troop convoys sail slower than warships.
pub const CONVOY_SPEED_FACTOR: f32 = 0.75;

const RIVER_MIN_RANK: f32 = 0.45;

// ---------------------------------------------------------------------------
// Public route types
// ---------------------------------------------------------------------------

/// A land / sea / land route for an army. `waypoints` are `(lat, lon, is_sea)`;
/// `is_sea` marks points of the embarked convoy leg.
#[derive(Clone, Debug, Default)]
pub struct ArmyRoute {
    pub waypoints: Vec<(f32, f32, bool)>,
    pub land_km: f32,
    pub sea_km: f32,
    /// Estimated travel time in days (terrain-weighted).
    pub est_days: f32,
    pub amphibious: bool,
    /// Index into `friendly_ports` of the embarkation port (if any).
    pub embark_port: Option<usize>,
    /// Index into `friendly_ports` of the landing port (`None` = open beach).
    pub landing_port: Option<usize>,
}

impl ArmyRoute {
    pub fn lands_on_beach(&self) -> bool {
        self.amphibious && self.landing_port.is_none()
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Smoothed overland route, or `None` if the goal is on another landmass or
/// beyond the search budget.
pub fn find_land_path(world: &ContinuumWorld, era: Era, start: (f32, f32), goal: (f32, f32)) -> Option<Vec<(f32, f32)>> {
    find_land_path_with_roads(world, era, start, goal, None, RoadSpeedProfile::foot_base())
}

/// Smoothed overland route, discounting travel cost along constructed roads/railways
/// according to the polity's [`RoadSpeedProfile`].
pub fn find_land_path_with_roads(
    world: &ContinuumWorld,
    era: Era,
    start: (f32, f32),
    goal: (f32, f32),
    roads: Option<&[u8]>,
    road_profile: RoadSpeedProfile,
) -> Option<Vec<(f32, f32)>> {
    land_route(world, era, start, goal, roads, road_profile).map(|r| r.points)
}

/// Smoothed sea route between two (near-)water points plus its length in km.
pub fn find_sea_path(world: &ContinuumWorld, era: Era, start: (f32, f32), goal: (f32, f32)) -> Option<(Vec<(f32, f32)>, f32)> {
    sea_route(world, era, start, goal).map(|r| {
        let km = polyline_km(&r.points);
        (r.points, km)
    })
}

/// True when the direct great-circle arc between `a` and `b` stays entirely on
/// navigable water (used for lag-free close-range naval intercept steering).
pub fn sea_arc_clear(world: &ContinuumWorld, era: Era, a: (f32, f32), b: (f32, f32)) -> bool {
    let ua = latlon_to_unit(a.0, a.1);
    let ub = latlon_to_unit(b.0, b.1);
    let km = ua.dot(ub).clamp(-1.0, 1.0).acos() * EARTH_RADIUS_KM;
    let n = ((km / 4.0).ceil() as usize).max(2);
    for k in 0..=n {
        let p = ua.lerp(ub, k as f32 / n as f32);
        let (lat, lon) = unit_to_latlon(p);
        let (x, y) = world.latlon_to_px(lat, lon);
        if !world.is_navigable_water_px(x, y, era) {
            return false;
        }
    }
    true
}

/// True when the direct great-circle arc between `a` and `b` stays on passable
/// land without crossing high mountain barriers (letting A* route around peaks
/// and coastlines when needed).
pub fn land_arc_clear(world: &ContinuumWorld, era: Era, a: (f32, f32), b: (f32, f32)) -> bool {
    let ua = latlon_to_unit(a.0, a.1);
    let ub = latlon_to_unit(b.0, b.1);
    let km = ua.dot(ub).clamp(-1.0, 1.0).acos() * EARTH_RADIUS_KM;
    let n = ((km / 4.0).ceil() as usize).max(2);
    for k in 0..=n {
        let p = ua.lerp(ub, k as f32 / n as f32);
        let (lat, lon) = unit_to_latlon(p);
        let (x, y) = world.latlon_to_px(lat, lon);
        if !world.is_land_px(x, y, era) {
            return false;
        }
        if world.elev_m[world.idx(x, y)] > 1400.0 {
            return false;
        }
    }
    true
}

/// Best army route: direct overland march vs. land -> friendly port ->
/// convoy -> landing (friendly port or open beach) -> land.
///
/// `friendly_ports` entries are `(land_lat, land_lon, water_lat, water_lon)`.
/// If `start` lies at sea (an embarked army), the route starts with a sea leg.
pub fn find_army_route(
    world: &ContinuumWorld,
    era: Era,
    start: (f32, f32),
    goal: (f32, f32),
    friendly_ports: &[(f32, f32, f32, f32)],
) -> Option<ArmyRoute> {
    let p = era.params();
    find_army_route_with_roads(
        world,
        era,
        start,
        goal,
        friendly_ports,
        None,
        RoadSpeedProfile::foot_base(),
        p.army_speed_km_per_day,
        p.fleet_speed_km_per_day * CONVOY_SPEED_FACTOR,
    )
}

/// Road-aware, per-polity-speed army routing.
#[allow(clippy::too_many_arguments)]
pub fn find_army_route_with_roads(
    world: &ContinuumWorld,
    era: Era,
    start: (f32, f32),
    goal: (f32, f32),
    friendly_ports: &[(f32, f32, f32, f32)],
    roads: Option<&[u8]>,
    road_profile: RoadSpeedProfile,
    army_speed_km_per_day: f32,
    convoy_speed_km_per_day: f32,
) -> Option<ArmyRoute> {
    let army_speed = army_speed_km_per_day.max(1.0);
    let convoy_speed = convoy_speed_km_per_day.max(1.0);

    let (raw_gx, raw_gy) = world.latlon_to_px(goal.0, goal.1);
    let goal_land = if world.is_land_px(raw_gx, raw_gy, era) {
        goal
    } else {
        world.nearest_land_near(goal.0, goal.1, era, 3)?
    };
    let (gx, gy) = world.latlon_to_px(goal_land.0, goal_land.1);
    let goal_comp = world.land_component(gx, gy, era);

    let (sx, sy) = world.latlon_to_px(start.0, start.1);
    let start_on_land = world.is_land_px(sx, sy, era);
    let start_at_sea = !start_on_land && world.is_navigable_water_px(sx, sy, era);
    let start_land = if start_on_land {
        Some(start)
    } else if start_at_sea {
        None
    } else {
        world.nearest_land_near(start.0, start.1, era, 2)
    };

    let mut best: Option<ArmyRoute> = None;
    let consider = |r: ArmyRoute, best: &mut Option<ArmyRoute>| {
        if best.as_ref().map_or(true, |b| r.est_days < b.est_days) {
            *best = Some(r);
        }
    };

    // ---- 1. Direct overland march ----
    let start_comp = start_land.map(|s| {
        let (x, y) = world.latlon_to_px(s.0, s.1);
        world.land_component(x, y, era)
    });
    if let Some(s) = start_land {
        if start_comp == Some(goal_comp) {
            if let Some(r) = land_route(world, era, s, goal_land, roads, road_profile) {
                consider(
                    ArmyRoute {
                        waypoints: r.points.iter().map(|&(a, b)| (a, b, false)).collect(),
                        land_km: r.km,
                        sea_km: 0.0,
                        est_days: r.cost_km / army_speed,
                        amphibious: false,
                        embark_port: None,
                        landing_port: None,
                    },
                    &mut best,
                );
            }
        }
    }

    // ---- 2. Amphibious ----
    // Embarkation options: (port index or None when already at sea, land leg, water start).
    let mut embarks: Vec<Embark> = Vec::new();
    if start_at_sea {
        embarks.push((None, None, start));
    } else if let (Some(s), Some(sc)) = (start_land, start_comp) {
        let mut cands: Vec<(usize, f32)> = friendly_ports
            .iter()
            .enumerate()
            .filter(|(_, fp)| {
                let (x, y) = world.latlon_to_px(fp.0, fp.1);
                world.land_component(x, y, era) == sc
            })
            .map(|(i, fp)| (i, great_circle_km(s.0, s.1, fp.0, fp.1)))
            .collect();
        cands.sort_by(|a, b| a.1.total_cmp(&b.1));
        for &(i, d) in cands.iter().take(2) {
            let fp = friendly_ports[i];
            let leg = if d < 30.0 {
                Some(RasterRoute::trivial(s, (fp.0, fp.1)))
            } else {
                land_route(world, era, s, (fp.0, fp.1), roads, road_profile)
            };
            if let Some(leg) = leg {
                embarks.push((Some(i), Some(leg), (fp.2, fp.3)));
            }
        }
    }

    if !embarks.is_empty() {
        // Landing options: (port index or None for a beach, water point, shore point).
        let mut landings: Vec<Landing> = Vec::new();
        let mut port_cands: Vec<(usize, f32)> = friendly_ports
            .iter()
            .enumerate()
            .filter(|(_, fp)| {
                let (x, y) = world.latlon_to_px(fp.0, fp.1);
                world.land_component(x, y, era) == goal_comp
            })
            .map(|(i, fp)| (i, great_circle_km(goal_land.0, goal_land.1, fp.0, fp.1)))
            .filter(|&(_, d)| d < 700.0)
            .collect();
        port_cands.sort_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(&(i, _)) = port_cands.first() {
            let fp = friendly_ports[i];
            landings.push((Some(i), (fp.2, fp.3), (fp.0, fp.1)));
        }
        if let Some(beach) = find_beach(world, era, goal_land, goal_comp) {
            landings.push((None, beach.0, beach.1));
        }

        for (ei, land_leg, water_start) in &embarks {
            for (li, water_end, shore) in &landings {
                if ei.is_some() && ei == li {
                    continue;
                }
                let Some(sea) = sea_route(world, era, *water_start, *water_end) else {
                    continue;
                };
                let sea_km = polyline_km(&sea.points);
                let landing_leg = if great_circle_km(shore.0, shore.1, goal_land.0, goal_land.1) < 30.0 {
                    Some(RasterRoute::trivial(*shore, goal_land))
                } else {
                    land_route(world, era, *shore, goal_land, roads, road_profile)
                };
                let Some(landing_leg) = landing_leg else {
                    continue;
                };
                let mut wps: Vec<(f32, f32, bool)> = Vec::new();
                let mut land_km = landing_leg.km;
                let mut days = sea_km / convoy_speed + landing_leg.cost_km / army_speed;
                if let Some(leg) = land_leg {
                    wps.extend(leg.points.iter().map(|&(a, b)| (a, b, false)));
                    land_km += leg.km;
                    days += leg.cost_km / army_speed + EMBARK_DAYS;
                }
                wps.extend(sea.points.iter().map(|&(a, b)| (a, b, true)));
                wps.extend(landing_leg.points.iter().map(|&(a, b)| (a, b, false)));
                days += if li.is_some() { PORT_LANDING_DAYS } else { BEACH_LANDING_DAYS };
                consider(
                    ArmyRoute {
                        waypoints: wps,
                        land_km,
                        sea_km,
                        est_days: days,
                        amphibious: true,
                        embark_port: *ei,
                        landing_port: *li,
                    },
                    &mut best,
                );
            }
        }
    }

    let mut best = best?;
    // Drop a leading waypoint that coincides with the start.
    if let Some(&(a, b, _)) = best.waypoints.first() {
        if great_circle_km(a, b, start.0, start.1) < 1.0 && best.waypoints.len() > 1 {
            best.waypoints.remove(0);
        }
    }
    Some(best)
}

/// Total great-circle length of a `(lat, lon)` polyline in km.
pub fn polyline_km(points: &[(f32, f32)]) -> f32 {
    points
        .windows(2)
        .map(|w| great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1))
        .sum()
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

/// Embarkation option: (friendly port index or `None` when already at sea,
/// land leg to the port, sea start point).
type Embark = (Option<usize>, Option<RasterRoute>, (f32, f32));
/// Landing option: (friendly port index or `None` for a beach, sea end point, shore point).
type Landing = (Option<usize>, (f32, f32), (f32, f32));
/// Landing beach: (coastal water point, adjacent shore point).
type BeachSite = ((f32, f32), (f32, f32));
/// Raw A* result: pixel chain and cumulative cost per pixel.
type RawPath = (Vec<(usize, usize)>, Vec<f32>);

#[derive(Clone, Debug)]
struct RasterRoute {
    points: Vec<(f32, f32)>,
    /// Terrain-weighted cost in "effective km".
    cost_km: f32,
    km: f32,
}

impl RasterRoute {
    fn trivial(a: (f32, f32), b: (f32, f32)) -> Self {
        let km = great_circle_km(a.0, a.1, b.0, b.1);
        Self {
            points: vec![a, b],
            cost_km: km,
            km,
        }
    }
}

/// Coastal water near `goal` reachable by sea and its adjacent shore pixel on
/// the goal's landmass: `(water, shore)`.
fn find_beach(world: &ContinuumWorld, era: Era, goal: (f32, f32), goal_comp: u32) -> Option<BeachSite> {
    let (gx, gy) = world.latlon_to_px(goal.0, goal.1);
    // (distance to goal, (water, shore))
    let mut best: Option<(f32, BeachSite)> = None;
    let r = 18i32;
    for dy in -r..=r {
        let y = gy as i32 + dy;
        if y < 0 || y >= world.height as i32 {
            continue;
        }
        for dx in -r..=r {
            let (x, y) = world.wrap_px(gx as i32 + dx, y);
            if !world.is_land_px(x, y, era) || world.land_component(x, y, era) != goal_comp {
                continue;
            }
            // A shore pixel: some 8-neighbour is navigable water.
            let mut water = None;
            'n: for ny in -1i32..=1 {
                for nx in -1i32..=1 {
                    let (wx, wy) = world.wrap_px(x as i32 + nx, y as i32 + ny);
                    if world.is_navigable_water_px(wx, wy, era) {
                        water = Some((wx, wy));
                        break 'n;
                    }
                }
            }
            let Some((wx, wy)) = water else { continue };
            let shore = world.px_to_latlon(x, y);
            let d = great_circle_km(shore.0, shore.1, goal.0, goal.1);
            if best.as_ref().map_or(true, |b| d < b.0) {
                best = Some((d, (world.px_to_latlon(wx, wy), shore)));
            }
        }
    }
    best.map(|(_, site)| site)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Land,
    Sea,
}

/// Precomputed spherical tables for one raster.
struct Metric {
    w: usize,
    h: usize,
    px_km: f32,
    /// East-west pixel length per row.
    ew_km: Vec<f32>,
    row_cos: Vec<f32>,
    row_sin: Vec<f32>,
    col_cos: Vec<f32>,
    col_sin: Vec<f32>,
}

impl Metric {
    fn new(w: usize, h: usize) -> Self {
        let px_km = EARTH_RADIUS_KM * PI / h as f32;
        let mut ew_km = Vec::with_capacity(h);
        let mut row_cos = Vec::with_capacity(h);
        let mut row_sin = Vec::with_capacity(h);
        for y in 0..h {
            let lat = PI * 0.5 - (y as f32 + 0.5) / h as f32 * PI;
            ew_km.push(EARTH_RADIUS_KM * 2.0 * PI / w as f32 * lat.cos().max(0.01));
            row_cos.push(lat.cos());
            row_sin.push(lat.sin());
        }
        let mut col_cos = Vec::with_capacity(w);
        let mut col_sin = Vec::with_capacity(w);
        for x in 0..w {
            let lon = (x as f32 + 0.5) / w as f32 * 2.0 * PI - PI;
            col_cos.push(lon.cos());
            col_sin.push(lon.sin());
        }
        Self {
            w,
            h,
            px_km,
            ew_km,
            row_cos,
            row_sin,
            col_cos,
            col_sin,
        }
    }

    #[inline]
    fn unit(&self, x: usize, y: usize) -> [f32; 3] {
        let c = self.row_cos[y];
        [c * self.col_sin[x], self.row_sin[y], c * self.col_cos[x]]
    }

    /// Chord length in km (always <= great-circle distance).
    #[inline]
    fn chord_km(&self, a: [f32; 3], b: [f32; 3]) -> f32 {
        let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() * EARTH_RADIUS_KM
    }

    #[inline]
    fn step_km(&self, y0: usize, y1: usize, dx: i32, dy: i32) -> f32 {
        let ew = 0.5 * (self.ew_km[y0] + self.ew_km[y1]) * dx.abs() as f32;
        let ns = self.px_km * dy.abs() as f32;
        (ew * ew + ns * ns).sqrt()
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

#[derive(Default)]
struct Scratch {
    metric: Option<Metric>,
    gen: u32,
    stamp: Vec<u32>,
    closed: Vec<u32>,
    g: Vec<f32>,
    parent: Vec<u32>,
}

impl Scratch {
    fn prepare(&mut self, w: usize, h: usize) {
        if self.metric.as_ref().map_or(true, |m| m.w != w || m.h != h) {
            self.metric = Some(Metric::new(w, h));
            self.stamp = vec![0; w * h];
            self.closed = vec![0; w * h];
            self.g = vec![0.0; w * h];
            self.parent = vec![0; w * h];
            self.gen = 0;
        }
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.stamp.iter_mut().for_each(|s| *s = 0);
            self.closed.iter_mut().for_each(|s| *s = 0);
            self.gen = 1;
        }
    }
}

#[derive(Clone, Copy)]
struct HeapItem {
    f: f32,
    node: u32,
}
impl PartialEq for HeapItem {
    fn eq(&self, o: &Self) -> bool {
        self.f == o.f
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, o: &Self) -> Ordering {
        // Min-heap on f.
        o.f.total_cmp(&self.f)
    }
}

/// Per-pixel cost model for one mode / era.
struct CostModel<'a> {
    world: &'a ContinuumWorld,
    era: Era,
    mode: Mode,
    open_ocean_mult: f32,
    roads: Option<&'a [u8]>,
    road_profile: RoadSpeedProfile,
}

impl<'a> CostModel<'a> {
    fn new(world: &'a ContinuumWorld, era: Era, mode: Mode, roads: Option<&'a [u8]>, road_profile: RoadSpeedProfile) -> Self {
        Self {
            world,
            era,
            mode,
            open_ocean_mult: if era == Era::Ancient { 2.6 } else { 1.0 },
            roads,
            road_profile,
        }
    }

    /// Cheapest possible per-km multiplier (heuristic scale).
    fn min_mult(&self) -> f32 {
        match self.mode {
            Mode::Land => {
                if self.roads.is_some() {
                    0.65 / self.road_profile.max_mult()
                } else {
                    0.65
                }
            }
            Mode::Sea => 1.0,
        }
    }

    #[inline]
    fn passable(&self, x: usize, y: usize) -> bool {
        match self.mode {
            Mode::Land => self.world.is_land_px(x, y, self.era),
            Mode::Sea => self.world.is_navigable_water_px(x, y, self.era),
        }
    }

    #[inline]
    fn river(&self, i: usize) -> f32 {
        let r = self.world.river_rank[i] as f32 / 255.0;
        ((r - RIVER_MIN_RANK) / (0.95 - RIVER_MIN_RANK)).clamp(0.0, 1.0)
    }

    #[inline]
    fn px_mult(&self, x: usize, y: usize) -> f32 {
        let i = self.world.idx(x, y);
        match self.mode {
            Mode::Land => {
                let mut cond = match self.world.water_class[i] {
                    WATER_LAND => self.world.land_cond[i] as f32 / 255.0,
                    _ => 0.55, // closed canal isthmus
                };
                let road_byte = self.roads.and_then(|g| g.get(i).copied()).unwrap_or(0);
                let (road_mult, min_cond) = self.road_profile.for_byte(road_byte);
                cond = cond.max(min_cond);
                let base = 1.0 / cond.max(0.06);
                (base * (1.0 - 0.35 * self.river(i))) / road_mult
            }
            Mode::Sea => match self.world.water_class[i] {
                WATER_OPEN_OCEAN => self.open_ocean_mult,
                WATER_SEA_ICE => 1.8,
                WATER_COASTAL | WATER_SUEZ | WATER_PANAMA => 1.0,
                _ => 1.0,
            },
        }
    }

    /// Cost of moving between two adjacent pixels.
    #[inline]
    fn step_cost(&self, m: &Metric, (x0, y0): (usize, usize), (x1, y1): (usize, usize), (dx, dy): (i32, i32)) -> f32 {
        let km = m.step_km(y0, y1, dx, dy);
        let mult = 0.5 * (self.px_mult(x0, y0) + self.px_mult(x1, y1));
        let mut c = km * mult;
        if self.mode == Mode::Land {
            let i0 = self.world.idx(x0, y0);
            let i1 = self.world.idx(x1, y1);
            let e0 = self.world.elev_m[i0].max(0.0);
            let e1 = self.world.elev_m[i1].max(0.0);
            let climb = e1 - e0;
            // Climbing is slow, descending steep slopes is a bit slow too.
            // Graded roads/railways ease elevation grades alongside speed.
            let rb0 = self.roads.and_then(|g| g.get(i0).copied()).unwrap_or(0);
            let rb1 = self.roads.and_then(|g| g.get(i1).copied()).unwrap_or(0);
            let grade_div = self.road_profile.for_byte(rb0.min(rb1)).0;
            c += (climb.max(0.0) / 40.0 + (-climb).max(0.0) / 160.0) / grade_div;
        }
        c
    }
}

const NEIGH: [(i32, i32); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, 1), (1, -1), (-1, -1)];

/// Raw A*; returns the pixel chain from start to goal (inclusive) and the
/// cumulative cost at each pixel.
fn astar(model: &CostModel, start: (usize, usize), goal: (usize, usize), budget: usize) -> Option<RawPath> {
    let world = model.world;
    let (w, h) = (world.width, world.height);
    SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.prepare(w, h);
        let sc = &mut *sc;
        let gen = sc.gen;
        let m = sc.metric.as_ref().unwrap();
        let hmul = model.min_mult();
        let goal_u = m.unit(goal.0, goal.1);
        let si = (start.1 * w + start.0) as u32;
        let gi = (goal.1 * w + goal.0) as u32;

        let mut heap = BinaryHeap::with_capacity(4096);
        sc.stamp[si as usize] = gen;
        sc.g[si as usize] = 0.0;
        sc.parent[si as usize] = si;
        heap.push(HeapItem {
            f: m.chord_km(m.unit(start.0, start.1), goal_u) * hmul,
            node: si,
        });
        let mut pops = 0usize;
        let mut found = false;
        while let Some(HeapItem { node, .. }) = heap.pop() {
            let ni = node as usize;
            if sc.closed[ni] == gen {
                continue;
            }
            sc.closed[ni] = gen;
            if node == gi {
                found = true;
                break;
            }
            pops += 1;
            if pops > budget {
                break;
            }
            let (x, y) = (ni % w, ni / w);
            let g0 = sc.g[ni];
            for &(dx, dy) in &NEIGH {
                let ny = y as i32 + dy;
                if ny < 0 || ny >= h as i32 {
                    continue;
                }
                let nx = (x as i32 + dx).rem_euclid(w as i32) as usize;
                let ny = ny as usize;
                let nn = ny * w + nx;
                if sc.closed[nn] == gen || !model.passable(nx, ny) {
                    continue;
                }
                let g1 = g0 + model.step_cost(m, (x, y), (nx, ny), (dx, dy));
                if sc.stamp[nn] != gen || g1 < sc.g[nn] {
                    sc.stamp[nn] = gen;
                    sc.g[nn] = g1;
                    sc.parent[nn] = node;
                    let f = g1 + m.chord_km(m.unit(nx, ny), goal_u) * hmul;
                    heap.push(HeapItem { f, node: nn as u32 });
                }
            }
        }
        if !found {
            return None;
        }
        let mut chain = Vec::new();
        let mut cost = Vec::new();
        let mut cur = gi;
        loop {
            let c = cur as usize;
            chain.push((c % w, c / w));
            cost.push(sc.g[c]);
            if cur == si {
                break;
            }
            cur = sc.parent[c];
        }
        chain.reverse();
        cost.reverse();
        Some((chain, cost))
    })
}

/// Unwrapped continuous pixel coordinates (x may leave `[0, W)` so that the
/// chain never jumps across the antimeridian).
fn unwrap_chain(chain: &[(usize, usize)], w: usize) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(chain.len());
    let mut offset = 0i64;
    let mut prev_x: Option<i64> = None;
    for &(x, y) in chain {
        let x = x as i64;
        if let Some(px) = prev_x {
            let d = x - px;
            if d > w as i64 / 2 {
                offset -= w as i64;
            } else if d < -(w as i64) / 2 {
                offset += w as i64;
            }
        }
        prev_x = Some(x);
        out.push(((x + offset) as f32 + 0.5, y as f32 + 0.5));
    }
    out
}

/// Sample the great-circle arc between two continuous pixel positions (the
/// same arc the renderer and unit movement follow). Returns the
/// terrain-weighted cost, or `None` if it crosses an impassable pixel.
fn segment_cost(model: &CostModel, _m: &Metric, a: (f32, f32), b: (f32, f32)) -> Option<f32> {
    let world = model.world;
    let (la, lo) = px_to_latlon_f(world, a.0, a.1);
    let (lb, lob) = px_to_latlon_f(world, b.0, b.1);
    let ua = latlon_to_unit(la, lo);
    let ub = latlon_to_unit(lb, lob);
    let total_km = ua.dot(ub).clamp(-1.0, 1.0).acos() * EARTH_RADIUS_KM;
    // ~1/10 pixel sampling at mid latitudes.
    let n = ((total_km / 2.5).ceil() as usize).max(1);
    let step_km = total_km / n as f32;
    let mut cost = 0.0;
    let mut prev: Option<(usize, usize)> = None;
    for k in 0..=n {
        let p = ua.lerp(ub, k as f32 / n as f32);
        let (lat, lon) = unit_to_latlon(p);
        let (x, y) = world.latlon_to_px(lat, lon);
        if !model.passable(x, y) {
            return None;
        }
        if k > 0 {
            cost += step_km * model.px_mult(x, y);
            if let (Mode::Land, Some((px, py))) = (model.mode, prev) {
                if (px, py) != (x, y) {
                    let i0 = world.idx(px, py);
                    let i1 = world.idx(x, y);
                    let e0 = world.elev_m[i0].max(0.0);
                    let e1 = world.elev_m[i1].max(0.0);
                    let climb = e1 - e0;
                    let rb0 = model.roads.and_then(|g| g.get(i0).copied()).unwrap_or(0);
                    let rb1 = model.roads.and_then(|g| g.get(i1).copied()).unwrap_or(0);
                    let grade_div = model.road_profile.for_byte(rb0.min(rb1)).0;
                    cost += (climb.max(0.0) / 40.0 + (-climb).max(0.0) / 160.0) / grade_div;
                }
            }
        }
        prev = Some((x, y));
    }
    Some(cost)
}

/// Greedy line-of-sight string pulling that never makes the route costlier
/// than the raw chain by more than a few percent.
fn string_pull(model: &CostModel, m: &Metric, pts: &[(f32, f32)], cum: &[f32]) -> Vec<(f32, f32)> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    let mut i = 0;
    while i < pts.len() - 1 {
        let mut best = i + 1;
        let mut j = i + 2;
        let mut misses = 0;
        while j < pts.len() {
            let raw = cum[j] - cum[i];
            match segment_cost(model, m, pts[i], pts[j]) {
                Some(c) if c <= raw * 1.04 + 2.0 => {
                    best = j;
                    misses = 0;
                }
                _ => {
                    misses += 1;
                    if misses > 6 {
                        break;
                    }
                }
            }
            j += 1;
        }
        out.push(pts[best]);
        i = best;
    }
    out
}

/// Chaikin corner cutting; a corner is only cut if the new chord stays on
/// passable ground.
fn chaikin(model: &CostModel, m: &Metric, pts: &[(f32, f32)], iterations: usize) -> Vec<(f32, f32)> {
    let mut cur = pts.to_vec();
    for _ in 0..iterations {
        if cur.len() < 3 {
            break;
        }
        let mut out = Vec::with_capacity(cur.len() * 2);
        out.push(cur[0]);
        for k in 1..cur.len() - 1 {
            let (a, b, c) = (cur[k - 1], cur[k], cur[k + 1]);
            let q = (b.0 + 0.25 * (a.0 - b.0), b.1 + 0.25 * (a.1 - b.1));
            let r = (b.0 + 0.25 * (c.0 - b.0), b.1 + 0.25 * (c.1 - b.1));
            if segment_cost(model, m, q, r).is_some() {
                out.push(q);
                out.push(r);
            } else {
                out.push(b);
            }
        }
        out.push(*cur.last().unwrap());
        cur = out;
    }
    cur
}

fn px_to_latlon_f(world: &ContinuumWorld, fx: f32, fy: f32) -> (f32, f32) {
    let u = fx / world.width as f32;
    let v = fy / world.height as f32;
    crate::continuum::uv_to_latlon(u, v)
}

fn route(
    world: &ContinuumWorld,
    era: Era,
    mode: Mode,
    start: (f32, f32),
    goal: (f32, f32),
    roads: Option<&[u8]>,
    road_profile: RoadSpeedProfile,
) -> Option<RasterRoute> {
    let model = CostModel::new(world, era, mode, roads, road_profile);
    let snap = |p: (f32, f32), r: i32| -> Option<(f32, f32)> {
        match mode {
            Mode::Land => world.nearest_land_near(p.0, p.1, era, r),
            Mode::Sea => world.nearest_water_near(p.0, p.1, era, r),
        }
    };
    let s = snap(start, if mode == Mode::Sea { 6 } else { 3 })?;
    let g = snap(goal, if mode == Mode::Sea { 6 } else { 3 })?;
    let (sx, sy) = world.latlon_to_px(s.0, s.1);
    let (gx, gy) = world.latlon_to_px(g.0, g.1);
    let (cs, cg) = match mode {
        Mode::Land => (world.land_component(sx, sy, era), world.land_component(gx, gy, era)),
        Mode::Sea => (world.sea_component(sx, sy, era), world.sea_component(gx, gy, era)),
    };
    if cs == 0 || cs != cg {
        return None;
    }
    // Keep the exact endpoints when they are themselves passable.
    let exact_start = if world.latlon_to_px(start.0, start.1) == (sx, sy) { start } else { s };
    let exact_goal = if world.latlon_to_px(goal.0, goal.1) == (gx, gy) { goal } else { g };
    if (sx, sy) == (gx, gy) {
        return Some(RasterRoute::trivial(exact_start, exact_goal));
    }

    let budget = match mode {
        Mode::Land => LAND_POP_BUDGET,
        Mode::Sea => SEA_POP_BUDGET,
    };
    let (chain, cum) = astar(&model, (sx, sy), (gx, gy), budget)?;
    let total_cost = *cum.last().unwrap_or(&0.0);

    let smoothed = SCRATCH.with(|cell| {
        let sc = cell.borrow();
        let m = sc.metric.as_ref().unwrap();
        let pts = unwrap_chain(&chain, world.width);
        let pulled = string_pull(&model, m, &pts, &cum);
        chaikin(&model, m, &pulled, 2)
    });

    let mut points: Vec<(f32, f32)> = smoothed.iter().map(|&(fx, fy)| px_to_latlon_f(world, fx, fy)).collect();
    if let Some(p) = points.first_mut() {
        *p = exact_start;
    }
    if let Some(p) = points.last_mut() {
        *p = exact_goal;
    }
    let km = polyline_km(&points);
    Some(RasterRoute {
        points,
        cost_km: total_cost.max(km * model.min_mult()),
        km,
    })
}

fn land_route(
    world: &ContinuumWorld,
    era: Era,
    start: (f32, f32),
    goal: (f32, f32),
    roads: Option<&[u8]>,
    road_profile: RoadSpeedProfile,
) -> Option<RasterRoute> {
    route(world, era, Mode::Land, start, goal, roads, road_profile)
}

fn sea_route(world: &ContinuumWorld, era: Era, start: (f32, f32), goal: (f32, f32)) -> Option<RasterRoute> {
    route(world, era, Mode::Sea, start, goal, None, RoadSpeedProfile::foot_base())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::time::Instant;

    fn world() -> &'static ContinuumWorld {
        static W: OnceLock<ContinuumWorld> = OnceLock::new();
        W.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
            ContinuumWorld::load_dir(&dir).expect("load continuum + overlays")
        })
    }

    fn ll(lat: f32, lon: f32) -> (f32, f32) {
        (lat.to_radians(), lon.to_radians())
    }

    /// 8-connected one-pixel straits / isthmuses are crossed diagonally
    /// through a shared pixel corner; samples right at such a corner are fine.
    fn at_pixel_corner(w: &ContinuumWorld, lat: f32, lon: f32) -> bool {
        let (u, v) = crate::continuum::latlon_to_uv(lat, lon);
        let fx = u * w.width as f32;
        let fy = v * w.height as f32;
        (fx - fx.round()).abs() < 0.2 && (fy - fy.round()).abs() < 0.2
    }

    fn densified(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
        // Sample every ~5 km along each great-circle segment.
        let mut out = Vec::new();
        for w in points.windows(2) {
            let a = crate::continuum::latlon_to_unit(w[0].0, w[0].1);
            let b = crate::continuum::latlon_to_unit(w[1].0, w[1].1);
            let km = great_circle_km(w[0].0, w[0].1, w[1].0, w[1].1);
            let n = ((km / 1.0).ceil() as usize).max(1);
            for k in 0..=n {
                let p = a.lerp(b, k as f32 / n as f32);
                out.push(crate::continuum::unit_to_latlon(p));
            }
        }
        out
    }

    #[test]
    fn marseille_to_alexandria_stays_at_sea() {
        let w = world();
        let s = w.nearest_water_near(43.30_f32.to_radians(), 5.37_f32.to_radians(), Era::Napoleonic, 6).unwrap();
        let g = w.nearest_water_near(31.20_f32.to_radians(), 29.92_f32.to_radians(), Era::Napoleonic, 6).unwrap();
        let (pts, km) = find_sea_path(w, Era::Napoleonic, s, g).expect("Marseille -> Alexandria");
        assert!(pts.len() >= 2);
        assert!((2400.0..4200.0).contains(&km), "Marseille-Alexandria {km} km");
        for (lat, lon) in densified(&pts) {
            assert!(
                w.is_navigable_water(lat, lon, Era::Napoleonic) || at_pixel_corner(w, lat, lon),
                "land at {:.2},{:.2}",
                lat.to_degrees(),
                lon.to_degrees()
            );
        }
    }

    #[test]
    fn suez_shortens_london_to_mumbai() {
        let w = world();
        let london = ll(51.2, 1.6);
        let mumbai = ll(18.9, 72.6);
        let (_, nap) = find_sea_path(w, Era::Napoleonic, london, mumbai).expect("Napoleonic route around Africa");
        let (_, rail) = find_sea_path(w, Era::Rail, london, mumbai).expect("Rail route via Suez");
        let (_, modern) = find_sea_path(w, Era::Modern, london, mumbai).expect("Modern route via Suez");
        assert!(nap > 17_000.0, "Cape route {nap} km");
        assert!(rail < 13_500.0, "Suez route {rail} km");
        assert!(rail < 0.7 * nap && modern < 0.7 * nap, "nap {nap} rail {rail} modern {modern}");
    }

    #[test]
    fn odessa_to_lisbon_threads_the_straits() {
        let w = world();
        let odessa = w.nearest_water_near(46.48_f32.to_radians(), 30.73_f32.to_radians(), Era::Napoleonic, 6).unwrap();
        let lisbon = w.nearest_water_near(38.72_f32.to_radians(), (-9.14_f32).to_radians(), Era::Napoleonic, 6).unwrap();
        let (pts, km) = find_sea_path(w, Era::Napoleonic, odessa, lisbon).expect("Odessa -> Lisbon");
        assert!((3500.0..6500.0).contains(&km), "Odessa-Lisbon {km} km");
        let near = |lat: f32, lon: f32, r: f32| densified(&pts).iter().any(|&(a, b)| great_circle_km(a, b, lat.to_radians(), lon.to_radians()) < r);
        assert!(near(41.1, 29.05, 60.0), "route misses the Bosporus");
        assert!(near(35.95, -5.6, 60.0), "route misses Gibraltar");
    }

    #[test]
    fn paris_to_milan_marches_overland() {
        let w = world();
        let pts = find_land_path(w, Era::Napoleonic, ll(48.86, 2.35), ll(45.46, 9.19)).expect("Paris -> Milan");
        assert!(pts.len() >= 2);
        for (lat, lon) in densified(&pts) {
            assert!(
                w.is_land(lat, lon, Era::Napoleonic) || at_pixel_corner(w, lat, lon),
                "water at {:.2},{:.2}",
                lat.to_degrees(),
                lon.to_degrees()
            );
        }
        let km = polyline_km(&pts);
        assert!((600.0..1300.0).contains(&km), "Paris-Milan {km} km");
        // Smoothing removes the pixel staircase.
        assert!(pts.len() < 120, "{} waypoints", pts.len());
    }

    #[test]
    fn unreachable_land_query_fails_fast() {
        let w = world();
        let _ = w.land_component(0, 0, Era::Napoleonic); // build the cache
        let t = Instant::now();
        assert!(find_land_path(w, Era::Napoleonic, ll(48.86, 2.35), ll(40.71, -74.0)).is_none());
        assert!(t.elapsed().as_millis() < 50);
    }

    #[test]
    fn army_route_goes_amphibious_across_the_channel() {
        let w = world();
        let era = Era::Napoleonic;
        let calais = ll(50.95, 1.85);
        let water = w.nearest_water_near(calais.0, calais.1, era, 4).unwrap();
        let ports = [(calais.0, calais.1, water.0, water.1)];
        let route = find_army_route(w, era, ll(48.86, 2.35), ll(51.51, -0.13), &ports).expect("Paris -> London");
        assert!(route.amphibious && route.sea_km > 10.0);
        assert!(route.lands_on_beach());
        assert!(route.waypoints.iter().any(|p| p.2) && !route.waypoints.last().unwrap().2);
        // Without a port there is no way across.
        assert!(find_army_route(w, era, ll(48.86, 2.35), ll(51.51, -0.13), &[]).is_none());
        // Overland stays overland.
        let r = find_army_route(w, era, ll(48.86, 2.35), ll(48.21, 16.37), &ports).expect("Paris -> Vienna");
        assert!(!r.amphibious && r.waypoints.iter().all(|p| !p.2));
    }

    #[test]
    fn antimeridian_sea_route_wraps() {
        let w = world();
        // Fiji-ish waters to Samoa-ish waters straddle 180 deg.
        let a = w.nearest_water_near(ll(-17.5, 177.0).0, ll(-17.5, 177.0).1, Era::Modern, 6).unwrap();
        let b = w.nearest_water_near(ll(-14.0, -172.0).0, ll(-14.0, -172.0).1, Era::Modern, 6).unwrap();
        let (pts, km) = find_sea_path(w, Era::Modern, a, b).expect("cross-antimeridian route");
        assert!(km < 1800.0, "{km} km (should not go the long way)");
        assert!(pts.len() >= 2);
    }

    #[test]
    fn rail_route_discounts_only_when_rail_capable() {
        let w = world();
        let paris = ll(48.86, 2.35);
        let lyon = ll(45.76, 4.83);
        let base_pts = find_land_path(w, Era::Ancient, paris, lyon).expect("Paris -> Lyon");
        let mut grid = vec![0u8; w.width * w.height];
        for (la, lo) in densified(&base_pts) {
            let (cx, cy) = w.latlon_to_px(la, lo);
            for dy in -1i32..=1 {
                let ny = (cy as i32 + dy).clamp(0, w.height as i32 - 1) as usize;
                for dx in -1i32..=1 {
                    let nx = (cx as i32 + dx).rem_euclid(w.width as i32) as usize;
                    grid[ny * w.width + nx] = crate::tech::RoadTier::Rail.raster_value();
                }
            }
        }
        let foot = RoadSpeedProfile::foot_base();
        let rail = RoadSpeedProfile {
            road_mult: 2.0,
            rail_mult: 7.5,
            can_use_rail: true,
        };
        let r_none = find_army_route_with_roads(w, Era::Ancient, paris, lyon, &[], None, foot, 18.0, 60.0).unwrap();
        let r_foot_on_rail = find_army_route_with_roads(w, Era::Ancient, paris, lyon, &[], Some(&grid), foot, 18.0, 60.0).unwrap();
        let r_rail_on_rail = find_army_route_with_roads(w, Era::Ancient, paris, lyon, &[], Some(&grid), rail, 18.0, 60.0).unwrap();
        assert!(
            r_foot_on_rail.est_days < r_none.est_days * 0.60,
            "Non-rail realm still gets road-grade speedup along graded track ({:.1}d -> {:.1}d)",
            r_none.est_days,
            r_foot_on_rail.est_days
        );
        assert!(
            r_rail_on_rail.est_days < r_foot_on_rail.est_days * 0.35,
            "Rail-capable realm estimates far faster transit over track ({:.1}d vs {:.1}d)",
            r_rail_on_rail.est_days,
            r_foot_on_rail.est_days
        );
    }
}
