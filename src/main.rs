#[allow(dead_code)]
mod continuum;
#[allow(dead_code)]
mod continuum_globe;
mod friction;
mod game;
mod globe;
#[allow(dead_code)]
mod gpu_sim;
mod world;

use eframe::egui;
use friction::{
    compute_chokepoints, compute_distance_field, evaluate_frontiers, trace_route, DistanceField,
    Era, FrontierStats, RouteSummary,
};
use game::{
    Campaign, SupplyState, ARMY_COST, DEPOT_COST, MAX_ARMIES_PER_POLITY, MAX_DEPOTS_PER_POLITY,
    UNOWNED,
};
use globe::{cell_surface_radius, Camera, GlobeRenderer};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use world::{
    World, BIOME_DEEP_OCEAN, BIOME_DESERT, BIOME_FERTILE, BIOME_LAKE, BIOME_MOUNTAIN,
    BIOME_SHALLOW_SEA, BIOME_STEPPE, BIOME_TEMPERATE, BIOME_TUNDRA_ICE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMode {
    Atlas,
    Campaign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lens {
    Physical,
    Isochrones,
    Chokepoints,
    Frontiers,
}

impl Lens {
    fn label(self) -> &'static str {
        match self {
            Lens::Physical => "1  Physical Relief",
            Lens::Isochrones => "2  Reachability Waves",
            Lens::Chokepoints => "3  Chokepoint Heat",
            Lens::Frontiers => "4  Natural Frontiers",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CampaignTool {
    ClaimAndCommand,
    BuildDepot,
    PickCustomCapital,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CampaignOverlay {
    Realms,
    SupplyReach,
}

const POLITY_PALETTE: [[f32; 3]; 10] = [
    [0.24, 0.48, 0.82],
    [0.78, 0.25, 0.27],
    [0.18, 0.64, 0.56],
    [0.84, 0.62, 0.22],
    [0.58, 0.34, 0.76],
    [0.34, 0.68, 0.34],
    [0.84, 0.42, 0.24],
    [0.30, 0.66, 0.82],
    [0.74, 0.34, 0.58],
    [0.64, 0.68, 0.28],
];

struct App {
    world: Arc<World>,
    renderer: Arc<Mutex<GlobeRenderer>>,
    camera: Camera,

    mode: AppMode,
    era: Era,
    lens: Lens,
    show_coasts: bool,
    show_rivers: bool,
    show_borders: bool,
    show_labels: bool,

    // Atlas state
    origin: Option<usize>,
    target: Option<usize>,
    single_field: Option<DistanceField>,
    active_route: Option<RouteSummary>,
    capitals: Vec<usize>,
    frontier_field: Option<DistanceField>,
    frontier_stats: Vec<FrontierStats>,
    chokepoints_cache: HashMap<Era, Vec<f32>>,
    chokepoint_rx: Option<(Era, Receiver<Vec<f32>>)>,

    // Playable Campaign state
    campaign: Campaign,
    campaign_tool: CampaignTool,
    campaign_overlay: CampaignOverlay,
    auto_play: bool,
    last_auto_step: Instant,
    status_toast: Option<(String, Instant)>,

    hovered_cell: Option<usize>,
    colors_dirty: bool,
    route_dirty: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, world: World) -> Result<Self, String> {
        let gl = cc
            .gl
            .as_ref()
            .ok_or_else(|| "eframe glow context missing".to_string())?;
        let world = Arc::new(world);
        let renderer = GlobeRenderer::new(gl, &world)?;

        let paris = world.pick_latlon(48.86_f32.to_radians(), 2.35_f32.to_radians());
        let era = Era::Napoleonic;
        let campaign = Campaign::from_theater(&world, era, "Europe & Med");

        let mut app = Self {
            world,
            renderer: Arc::new(Mutex::new(renderer)),
            camera: Camera::default(),
            mode: AppMode::Campaign,
            era,
            lens: Lens::Isochrones,
            show_coasts: true,
            show_rivers: true,
            show_borders: false,
            show_labels: false,
            origin: paris,
            target: None,
            single_field: None,
            active_route: None,
            capitals: Vec::new(),
            frontier_field: None,
            frontier_stats: Vec::new(),
            chokepoints_cache: HashMap::new(),
            chokepoint_rx: None,
            campaign,
            campaign_tool: CampaignTool::ClaimAndCommand,
            campaign_overlay: CampaignOverlay::Realms,
            auto_play: false,
            last_auto_step: Instant::now(),
            status_toast: None,
            hovered_cell: None,
            colors_dirty: true,
            route_dirty: true,
        };
        app.recompute_single_field();
        app.seed_frontier_preset("Europe & Med");
        Ok(app)
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    fn focus_camera_on(&mut self, cell_idx: usize, dist: f32) {
        let c = &self.world.cells[cell_idx];
        self.camera.lat = c.lat_rad.clamp(-1.45, 1.45);
        self.camera.lon = c.lon_rad;
        self.camera.distance = dist;
    }

    fn recompute_single_field(&mut self) {
        if let Some(orig) = self.origin {
            let field = compute_distance_field(&self.world, self.era, &[orig]);
            self.active_route = self
                .target
                .and_then(|t| trace_route(&self.world, self.era, &field, orig, t));
            self.single_field = Some(field);
        } else {
            self.single_field = None;
            self.active_route = None;
        }
        self.colors_dirty = true;
        self.route_dirty = true;
    }

    fn recompute_frontiers(&mut self) {
        if self.capitals.is_empty() {
            self.frontier_field = None;
            self.frontier_stats.clear();
        } else {
            let field = compute_distance_field(&self.world, self.era, &self.capitals);
            self.frontier_stats = evaluate_frontiers(&self.world, self.era, &self.capitals, &field);
            self.frontier_field = Some(field);
        }
        self.colors_dirty = true;
    }

    fn ensure_chokepoints(&mut self) {
        if self.chokepoints_cache.contains_key(&self.era) {
            return;
        }
        if let Some((in_flight_era, _)) = &self.chokepoint_rx {
            if *in_flight_era == self.era {
                return;
            }
        }
        let world = Arc::clone(&self.world);
        let era = self.era;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let heat = compute_chokepoints(&world, era);
            let _ = tx.send(heat);
        });
        self.chokepoint_rx = Some((era, rx));
    }

    fn poll_chokepoints(&mut self) {
        if let Some((era, rx)) = &self.chokepoint_rx {
            if let Ok(heat) = rx.try_recv() {
                let done_era = *era;
                self.chokepoints_cache.insert(done_era, heat);
                self.chokepoint_rx = None;
                if self.mode == AppMode::Atlas && self.lens == Lens::Chokepoints && self.era == done_era {
                    self.colors_dirty = true;
                }
            }
        }
    }

    fn seed_frontier_preset(&mut self, name: &str) {
        let coords: &[(f32, f32)] = match name {
            "Europe & Med" => &[
                (48.86, 2.35),
                (51.51, -0.13),
                (40.42, -3.70),
                (41.90, 12.50),
                (48.21, 16.37),
                (52.52, 13.41),
                (55.76, 37.62),
                (41.01, 28.98),
                (30.04, 31.24),
            ],
            "Eurasia" => &[
                (48.86, 2.35),
                (55.76, 37.62),
                (41.01, 28.98),
                (35.69, 51.39),
                (28.61, 77.21),
                (31.23, 121.47),
                (39.90, 116.41),
                (35.68, 139.65),
                (1.35, 103.82),
            ],
            "Americas" => &[
                (40.71, -74.01),
                (29.95, -90.07),
                (37.77, -122.42),
                (19.43, -99.13),
                (4.71, -74.07),
                (-12.05, -77.04),
                (-22.91, -43.17),
                (-34.60, -58.38),
            ],
            _ => &[],
        };
        self.capitals.clear();
        for &(lat, lon) in coords {
            if let Some(idx) = self.world.pick_latlon(lat.to_radians(), lon.to_radians()) {
                self.capitals.push(idx);
            }
        }
        self.recompute_frontiers();
    }

    fn set_era(&mut self, era: Era) {
        if self.era == era {
            return;
        }
        self.era = era;
        self.recompute_single_field();
        self.recompute_frontiers();
        self.campaign.set_era(&self.world, era);
        if self.mode == AppMode::Atlas && self.lens == Lens::Chokepoints {
            self.ensure_chokepoints();
        }
        self.colors_dirty = true;
        self.route_dirty = true;
    }

    fn start_theater(&mut self, name: &str) {
        self.campaign = Campaign::from_theater(&self.world, self.era, name);
        self.campaign_tool = CampaignTool::ClaimAndCommand;
        self.auto_play = false;
        if let Some(p) = self.campaign.player() {
            self.focus_camera_on(p.capital, 1.95);
        }
        self.colors_dirty = true;
        self.route_dirty = true;
    }

    fn step_campaign_turn(&mut self) {
        self.campaign.end_turn(&self.world);
        self.colors_dirty = true;
        self.route_dirty = true;
    }

    fn build_cell_colors(&self) -> Vec<[f32; 3]> {
        let n = self.world.cells.len();
        let mut out = vec![[0.1, 0.1, 0.14]; n];

        if self.mode == AppMode::Campaign {
            for (i, cell) in self.world.cells.iter().enumerate() {
                let base = physical_color(cell);
                let ow = self.campaign.owner[i];

                if self.campaign_overlay == CampaignOverlay::SupplyReach {
                    if let Some(field) = &self.campaign.player_field {
                        let d = field.dist[i];
                        if d.is_finite() {
                            let wave = isochrone_color(d, self.era);
                            let mut col = lerp3(mul3(base, 0.45), wave, if cell.is_land() { 0.72 } else { 0.50 });
                            if ow == 0 {
                                col = lerp3(col, [0.55, 0.85, 1.0], 0.28);
                            }
                            out[i] = col;
                        } else {
                            out[i] = mul3(base, 0.25);
                        }
                    } else {
                        out[i] = base;
                    }
                    continue;
                }

                if ow != UNOWNED {
                    let pid = ow as usize;
                    let pal = self.campaign.polities[pid].color;
                    // Check if on an exposed land frontier against another polity or unowned steppe
                    let mut touches_rival = false;
                    let mut touches_unowned = false;
                    for e in self.world.edges_of(i) {
                        let nb = e.to as usize;
                        if self.world.cells[nb].is_land() {
                            let n_ow = self.campaign.owner[nb];
                            if n_ow == UNOWNED {
                                touches_unowned = true;
                            } else if n_ow != ow {
                                touches_rival = true;
                            }
                        }
                    }
                    let mut col = lerp3(mul3(base, 0.52), pal, 0.62);
                    if touches_rival {
                        col = lerp3(col, [1.0, 0.94, 0.78], 0.34);
                    } else if touches_unowned {
                        col = lerp3(col, pal, 0.22);
                    }
                    if self.campaign.has_depot[i] {
                        col = lerp3(col, [1.0, 0.95, 0.60], 0.45);
                    }
                    out[i] = col;
                } else {
                    // Unowned terrain: subtly highlight claimable player frontier hexes in Claim mode!
                    let mut col = mul3(base, 0.84);
                    if self.campaign_tool == CampaignTool::ClaimAndCommand
                        && cell.is_land()
                        && self.campaign.claim_cost(&self.world, 0, i).is_some()
                    {
                        col = lerp3(col, [0.58, 0.82, 1.0], 0.16);
                    }
                    out[i] = col;
                }
            }

            if let Some(h) = self.hovered_cell {
                out[h] = lerp3(out[h], [1.0, 1.0, 1.0], 0.36);
            }
            return out;
        }

        // Atlas Mode
        for (i, cell) in self.world.cells.iter().enumerate() {
            let base = physical_color(cell);

            out[i] = match self.lens {
                Lens::Physical => base,
                Lens::Isochrones => {
                    if let Some(field) = &self.single_field {
                        let d = field.dist[i];
                        if !d.is_finite() {
                            mul3(base, 0.25)
                        } else {
                            let wave = isochrone_color(d, self.era);
                            let step = match self.era {
                                Era::Ancient | Era::Napoleonic => 5.0,
                                Era::Rail => 3.0,
                                Era::Modern => 2.0,
                            };
                            let phase = (d / step).fract();
                            let ring = if phase < 0.065 || phase > 0.935 { 0.72 } else { 1.0 };
                            let blend = if cell.is_land() { 0.80 } else { 0.64 };
                            mul3(lerp3(mul3(base, 0.42), wave, blend), ring)
                        }
                    } else {
                        base
                    }
                }
                Lens::Chokepoints => {
                    let dim_base = mul3(desaturate(base, 0.65), 0.36);
                    if let Some(heat) = self.chokepoints_cache.get(&self.era) {
                        let h = heat[i];
                        if h > 0.04 {
                            let glow = chokepoint_color(h);
                            lerp3(dim_base, glow, (h * 1.15).clamp(0.0, 1.0))
                        } else {
                            dim_base
                        }
                    } else {
                        dim_base
                    }
                }
                Lens::Frontiers => {
                    if let Some(field) = &self.frontier_field {
                        let ow = field.owner[i] as usize;
                        let d = field.dist[i];
                        if ow < self.capitals.len() && d.is_finite() {
                            let pal = POLITY_PALETTE[ow % POLITY_PALETTE.len()];
                            if !cell.is_land() {
                                let decay = (1.0 - d / 26.0).clamp(0.0, 1.0);
                                lerp3(mul3(base, 0.68), pal, 0.26 * decay)
                            } else {
                                let horizon = match self.era {
                                    Era::Ancient => 40.0,
                                    Era::Napoleonic => 45.0,
                                    Era::Rail => 26.0,
                                    Era::Modern => 16.0,
                                };
                                let control = (1.0 - d / horizon).clamp(0.0, 1.0);
                                let mut on_border = false;
                                for edge in self.world.edges_of(i) {
                                    let j = edge.to as usize;
                                    if self.world.cells[j].is_land()
                                        && field.owner[j] as usize != ow
                                        && field.dist[j] <= horizon
                                    {
                                        on_border = true;
                                        break;
                                    }
                                }
                                let mut col = lerp3(mul3(base, 0.55), pal, 0.16 + 0.64 * control);
                                if on_border && control > 0.05 {
                                    col = lerp3(col, [0.98, 0.96, 0.88], 0.35);
                                }
                                col
                            }
                        } else {
                            mul3(base, 0.50)
                        }
                    } else {
                        base
                    }
                }
            };
        }

        if let Some(h) = self.hovered_cell {
            out[h] = lerp3(out[h], [1.0, 1.0, 1.0], 0.35);
        }
        if self.lens != Lens::Frontiers {
            if let Some(o) = self.origin {
                out[o] = [1.0, 0.96, 0.55];
            }
            if let Some(t) = self.target {
                out[t] = [1.0, 0.40, 0.32];
            }
        } else {
            for &c in &self.capitals {
                out[c] = [1.0, 0.97, 0.72];
            }
        }

        out
    }

    fn flush_gpu_updates(&mut self, gl: &eframe::glow::Context) {
        if self.colors_dirty {
            let colors = self.build_cell_colors();
            if let Ok(mut r) = self.renderer.lock() {
                r.update_cell_colors(gl, &colors);
            }
            self.colors_dirty = false;
        }
        if self.route_dirty {
            if let Ok(mut r) = self.renderer.lock() {
                if self.mode == AppMode::Campaign {
                    let mut paths: Vec<(&[usize], Option<[f32; 4]>)> = Vec::new();
                    for army in &self.campaign.armies {
                        let is_sel = self.campaign.selected_army == Some(army.id);
                        if army.owner == 0 {
                            // Draw live supply line for player's corps
                            if army.supply_path.len() >= 2 {
                                let sc = match army.supply {
                                    SupplyState::Supplied(_) => [0.25, 0.92, 0.55, if is_sel { 0.95 } else { 0.50 }],
                                    SupplyState::Strained(_) => [1.0, 0.68, 0.18, if is_sel { 0.95 } else { 0.55 }],
                                    SupplyState::CutOff => [1.0, 0.24, 0.24, 0.9],
                                };
                                paths.push((army.supply_path.as_slice(), Some(sc)));
                            }
                            if army.path.len() >= 2 {
                                paths.push((army.path.as_slice(), None));
                            }
                        }
                    }
                    r.update_colored_paths(gl, &self.world, &paths);
                } else {
                    let route_cells: &[usize] = if self.lens == Lens::Frontiers {
                        &[]
                    } else {
                        self.active_route
                            .as_ref()
                            .map(|rt| rt.cells.as_slice())
                            .unwrap_or(&[])
                    };
                    r.update_colored_paths(gl, &self.world, &[(route_cells, None)]);
                }
            }
            self.route_dirty = false;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Tab) {
                self.mode = match self.mode {
                    AppMode::Atlas => AppMode::Campaign,
                    AppMode::Campaign => AppMode::Atlas,
                };
                self.colors_dirty = true;
                self.route_dirty = true;
            }
            if i.key_pressed(egui::Key::B) {
                self.show_borders = !self.show_borders;
            }
            if i.key_pressed(egui::Key::L) {
                self.show_labels = !self.show_labels;
            }
            if i.key_pressed(egui::Key::R) {
                self.show_rivers = !self.show_rivers;
            }
            if self.mode == AppMode::Campaign {
                if i.key_pressed(egui::Key::Space) {
                    self.step_campaign_turn();
                }
                if i.key_pressed(egui::Key::C) {
                    self.campaign_tool = CampaignTool::ClaimAndCommand;
                    self.colors_dirty = true;
                }
                if i.key_pressed(egui::Key::F) {
                    self.campaign_tool = CampaignTool::BuildDepot;
                    self.colors_dirty = true;
                }
                if i.key_pressed(egui::Key::Escape) {
                    self.campaign_tool = CampaignTool::ClaimAndCommand;
                    self.auto_play = false;
                    self.colors_dirty = true;
                }
            } else {
                if i.key_pressed(egui::Key::Num1) {
                    self.lens = Lens::Physical;
                    self.colors_dirty = true;
                    self.route_dirty = true;
                }
                if i.key_pressed(egui::Key::Num2) {
                    self.lens = Lens::Isochrones;
                    self.colors_dirty = true;
                    self.route_dirty = true;
                }
                if i.key_pressed(egui::Key::Num3) {
                    self.lens = Lens::Chokepoints;
                    self.ensure_chokepoints();
                    self.colors_dirty = true;
                    self.route_dirty = true;
                }
                if i.key_pressed(egui::Key::Num4) {
                    self.lens = Lens::Frontiers;
                    self.colors_dirty = true;
                    self.route_dirty = true;
                }
                if i.key_pressed(egui::Key::Escape) {
                    self.target = None;
                    self.active_route = None;
                    self.route_dirty = true;
                    self.colors_dirty = true;
                }
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll_chokepoints();
        self.handle_shortcuts(ctx);

        if self.mode == AppMode::Campaign && self.auto_play {
            if self.last_auto_step.elapsed().as_millis() >= 850 {
                self.step_campaign_turn();
                self.last_auto_step = Instant::now();
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        if self.chokepoint_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        if let Some((_, ts)) = &self.status_toast {
            if ts.elapsed().as_secs_f32() > 4.0 {
                self.status_toast = None;
            }
        }

        // Left cartographer & strategy panel
        egui::SidePanel::left("controls")
            .resizable(false)
            .default_width(312.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(egui::Color32::from_rgb(15, 19, 27))
                    .inner_margin(egui::Margin::same(14.0)),
            )
            .show(ctx, |ui| {
                ui.heading(
                    egui::RichText::new("NATURAL FRONTIERS")
                        .color(egui::Color32::from_rgb(235, 224, 196))
                        .strong(),
                );

                // Top Mode Switch: Campaign vs Atlas
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(self.mode == AppMode::Campaign, "  PLAY CAMPAIGN  ")
                        .clicked()
                    {
                        self.mode = AppMode::Campaign;
                        self.colors_dirty = true;
                        self.route_dirty = true;
                    }
                    if ui
                        .selectable_label(self.mode == AppMode::Atlas, "  FRICTION ATLAS  ")
                        .clicked()
                    {
                        self.mode = AppMode::Atlas;
                        self.auto_play = false;
                        self.colors_dirty = true;
                        self.route_dirty = true;
                    }
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Era selector (shared across Campaign and Atlas!)
                ui.label(
                    egui::RichText::new("ERA")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(168, 180, 200)),
                );
                ui.horizontal_wrapped(|ui| {
                    for era in Era::ALL {
                        let short = match era {
                            Era::Ancient => "Ancient",
                            Era::Napoleonic => "Napoleonic",
                            Era::Rail => "Rail",
                            Era::Modern => "Modern",
                        };
                        let resp = ui
                            .selectable_label(self.era == era, short)
                            .on_hover_text(format!("{}: {}", era.label(), era.short_note()));
                        if resp.clicked() {
                            self.set_era(era);
                        }
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.show_rivers, "Rivers [R]");
                    ui.checkbox(&mut self.show_borders, "Borders [B]");
                    ui.checkbox(&mut self.show_labels, "Cities [L]");
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                match self.mode {
                    AppMode::Campaign => self.render_campaign_sidebar(ui),
                    AppMode::Atlas => self.render_atlas_sidebar(ui),
                }

                // Bottom hover inspector
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if let Some((msg, _)) = &self.status_toast {
                        ui.label(
                            egui::RichText::new(msg)
                                .small()
                                .color(egui::Color32::from_rgb(255, 196, 100)),
                        );
                    }
                    if let Some(h) = self.hovered_cell {
                        let c = &self.world.cells[h];
                        ui.separator();
                        let mut header = format!(
                            "{}  ({:.1}°, {:.1}°)",
                            c.biome_name(),
                            c.lat_rad.to_degrees(),
                            c.lon_rad.to_degrees()
                        );
                        if self.show_labels {
                            if let Some((city, dkm)) = self.world.nearest_city(c.lat_rad, c.lon_rad, 220.0) {
                                header = format!("{}  (~{:.0} km from {})", c.biome_name(), dkm, city.name);
                            }
                        }
                        ui.label(egui::RichText::new(header).small().strong());
                        let mut details = format!(
                            "Elev {:.0} m  •  Relief ±{:.0} m  •  Arability {:.0}%",
                            c.elev_m,
                            c.rugged_m,
                            c.arability * 100.0
                        );
                        if c.river_rank > 0 {
                            details.push_str(&format!("  •  River R{}", c.river_rank));
                        }
                        ui.label(
                            egui::RichText::new(details)
                                .small()
                                .color(egui::Color32::from_rgb(165, 178, 198)),
                        );
                        if self.mode == AppMode::Campaign {
                            let ow = self.campaign.owner[h];
                            if ow != UNOWNED {
                                let name = self.campaign.polity_label(&self.world, ow as usize, self.show_labels);
                                let depot_tag = if self.campaign.has_depot[h] { " • Fortified Depot" } else { "" };
                                ui.label(
                                    egui::RichText::new(format!("Held by: {name}{depot_tag}"))
                                        .small()
                                        .color(egui::Color32::from_rgb(205, 220, 240)),
                                );
                            } else if let Some(cost) = self.campaign.claim_cost(&self.world, 0, h) {
                                ui.label(
                                    egui::RichText::new(format!("Click to claim: {cost:.0} supply"))
                                        .small()
                                        .color(egui::Color32::from_rgb(130, 225, 175)),
                                );
                            }
                        } else if let Some(field) = &self.single_field {
                            if self.lens != Lens::Frontiers && field.dist[h].is_finite() {
                                ui.label(
                                    egui::RichText::new(format!("From origin: {:.1} supply-days", field.dist[h]))
                                        .small()
                                        .color(egui::Color32::from_rgb(245, 200, 108)),
                                );
                            }
                        }
                    }
                });
            });

        if let Some(gl) = frame.gl() {
            self.flush_gpu_updates(gl);
        }

        // Central 3D Globe viewport
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(egui::Color32::from_rgb(7, 10, 16)))
            .show(ctx, |ui| {
                let (rect, response) =
                    ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());

                if response.dragged_by(egui::PointerButton::Primary) {
                    let d = response.drag_delta();
                    self.camera.orbit_drag(d.x, d.y, rect.height());
                }
                if response.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        self.camera.zoom(scroll);
                    }
                }

                let aspect = rect.width() / rect.height().max(1.0);
                let mut new_hover = None;
                if let Some(pos) = response.hover_pos() {
                    if rect.contains(pos) {
                        let ndc_x = ((pos.x - rect.left()) / rect.width()) * 2.0 - 1.0;
                        let ndc_y = 1.0 - ((pos.y - rect.top()) / rect.height()) * 2.0;
                        if let Some((lat, lon)) = self.camera.pick_sphere(ndc_x, ndc_y, aspect) {
                            new_hover = self.world.pick_latlon(lat, lon);
                        }
                    }
                }
                if new_hover != self.hovered_cell {
                    self.hovered_cell = new_hover;
                    self.colors_dirty = true;
                }

                let shift_held = ui.input(|i| i.modifiers.shift);
                if response.clicked_by(egui::PointerButton::Primary) {
                    if let Some(cell_idx) = self.hovered_cell {
                        self.handle_primary_click(cell_idx, shift_held);
                    }
                }
                if response.clicked_by(egui::PointerButton::Secondary) {
                    if let Some(cell_idx) = self.hovered_cell {
                        self.handle_secondary_click(cell_idx);
                    }
                }

                let renderer = Arc::clone(&self.renderer);
                let camera = self.camera;
                let show_coasts = self.show_coasts;
                let show_rivers = self.show_rivers;
                let show_borders = self.show_borders;
                let cb = egui::PaintCallback {
                    rect,
                    callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_info, painter| {
                        if let Ok(r) = renderer.lock() {
                            r.paint(
                                painter.gl(),
                                &camera,
                                aspect,
                                show_coasts,
                                show_rivers,
                                show_borders,
                            );
                        }
                    })),
                };
                ui.painter().add(cb);

                let painter = ui.painter_at(rect);
                if self.mode == AppMode::Campaign {
                    self.paint_campaign_markers(&painter, rect);
                } else {
                    self.paint_atlas_markers(&painter, rect);
                }

                if self.show_labels {
                    for city in &self.world.overlays.cities {
                        if self.camera.distance > 2.25 && city.pop_rank < 5 {
                            continue;
                        }
                        let pos3 = world::latlon_to_unit(city.lat_rad, city.lon_rad) * 1.015;
                        if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                            painter.circle_filled(sp, 2.0, egui::Color32::from_rgba_unmultiplied(245, 236, 205, 200));
                            painter.text(
                                sp + egui::vec2(5.0, -5.0),
                                egui::Align2::LEFT_BOTTOM,
                                &city.name,
                                egui::FontId::proportional(11.0),
                                egui::Color32::from_rgba_unmultiplied(240, 236, 224, 215),
                            );
                        }
                    }
                }
            });
    }
}

impl App {
    fn handle_primary_click(&mut self, cell_idx: usize, shift_held: bool) {
        if self.mode == AppMode::Campaign {
            match self.campaign_tool {
                CampaignTool::PickCustomCapital => {
                    if self.world.cells[cell_idx].is_land() {
                        self.campaign = Campaign::from_player_seed(&self.world, self.era, cell_idx, 7);
                        self.campaign_tool = CampaignTool::ClaimAndCommand;
                        self.focus_camera_on(cell_idx, 1.95);
                        self.colors_dirty = true;
                        self.route_dirty = true;
                        self.set_toast("Founded your realm! Expand toward rivers, coasts & mountain rims.");
                    } else {
                        self.set_toast("Pick a land hex for your starting capital.");
                    }
                }
                CampaignTool::BuildDepot => match self.campaign.try_build_depot(&self.world, 0, cell_idx) {
                    Ok(()) => {
                        self.campaign_tool = CampaignTool::ClaimAndCommand;
                        self.colors_dirty = true;
                        self.route_dirty = true;
                        self.set_toast("Fortified supply depot built!");
                    }
                    Err(e) => self.set_toast(e),
                },
                CampaignTool::ClaimAndCommand => {
                    if shift_held {
                        self.handle_secondary_click(cell_idx);
                        return;
                    }
                    // Clicking one of your corps selects it
                    if let Some(a) = self.campaign.armies.iter().find(|a| a.owner == 0 && a.cell == cell_idx) {
                        self.campaign.selected_army = Some(a.id);
                        self.route_dirty = true;
                        return;
                    }
                    // Clicking an unowned frontier hex claims it
                    if self.campaign.owner[cell_idx] == UNOWNED {
                        match self.campaign.try_claim(&self.world, 0, cell_idx) {
                            Ok(()) => {
                                self.colors_dirty = true;
                                self.route_dirty = true;
                            }
                            Err(e) => self.set_toast(e),
                        }
                    }
                }
            }
            return;
        }

        // Atlas mode
        if self.lens == Lens::Frontiers {
            if self.world.cells[cell_idx].is_land() && !self.capitals.contains(&cell_idx) {
                self.capitals.push(cell_idx);
                self.recompute_frontiers();
            }
        } else if shift_held {
            self.target = Some(cell_idx);
            self.recompute_single_field();
        } else {
            self.origin = Some(cell_idx);
            if self.lens == Lens::Physical {
                self.lens = Lens::Isochrones;
            }
            self.recompute_single_field();
        }
    }

    fn handle_secondary_click(&mut self, cell_idx: usize) {
        if self.mode == AppMode::Campaign {
            if let Some(aid) = self.campaign.selected_army {
                if self.campaign.order_army(&self.world, aid, cell_idx) {
                    self.route_dirty = true;
                    self.set_toast("March orders issued — press Space to advance turn.");
                } else {
                    self.set_toast("Destination unreachable in this era.");
                }
            } else {
                self.set_toast("Raise or select a corps first.");
            }
            return;
        }

        // Atlas mode
        if self.lens == Lens::Frontiers {
            let p = self.world.cells[cell_idx].unit_pos();
            if let Some((pos_i, _)) = self.capitals.iter().enumerate().min_by(|(_, &a), (_, &b)| {
                let da = self.world.cells[a].unit_pos().distance_squared(p);
                let db = self.world.cells[b].unit_pos().distance_squared(p);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            }) {
                let d = self.world.cells[self.capitals[pos_i]]
                    .unit_pos()
                    .dot(p)
                    .clamp(-1.0, 1.0)
                    .acos()
                    * 6371.0;
                if d < 500.0 {
                    self.capitals.remove(pos_i);
                    self.recompute_frontiers();
                }
            }
        } else {
            self.target = Some(cell_idx);
            self.recompute_single_field();
        }
    }

    fn render_campaign_sidebar(&mut self, ui: &mut egui::Ui) {
        // Turn & Theater Controls
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("TURN {}", self.campaign.turn))
                    .strong()
                    .color(egui::Color32::from_rgb(245, 222, 160)),
            );
            if ui.button("End Turn  [Space]").clicked() {
                self.step_campaign_turn();
            }
            let auto_lbl = if self.auto_play { "Pause" } else { "Auto" };
            if ui.selectable_label(self.auto_play, auto_lbl).clicked() {
                self.auto_play = !self.auto_play;
                self.last_auto_step = Instant::now();
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for t in ["Europe & Med", "Eurasia", "Americas"] {
                if ui.small_button(t).clicked() {
                    self.start_theater(t);
                }
            }
            let picking = self.campaign_tool == CampaignTool::PickCustomCapital;
            if ui
                .selectable_label(picking, "Custom Start")
                .clicked()
            {
                self.campaign_tool = if picking {
                    CampaignTool::ClaimAndCommand
                } else {
                    CampaignTool::PickCustomCapital
                };
                self.set_toast("Click any land hex on Earth to found your capital!");
            }
        });

        ui.add_space(6.0);
        // Player Economy Readout
        if let Some(p) = self.campaign.player().cloned() {
            let e = &p.econ;
            egui::Frame::none()
                .fill(egui::Color32::from_rgb(22, 28, 39))
                .rounding(4.0)
                .inner_margin(egui::Margin::same(8.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("Supply: {:.0}", p.treasury))
                                .strong()
                                .color(egui::Color32::from_rgb(250, 222, 128)),
                        );
                        let net_col = if e.net_income >= 0.0 {
                            egui::Color32::from_rgb(120, 225, 155)
                        } else {
                            egui::Color32::from_rgb(245, 115, 105)
                        };
                        ui.label(
                            egui::RichText::new(format!("({:+.1}/turn)", e.net_income))
                                .strong()
                                .color(net_col),
                        );
                    });
                    ui.label(
                        egui::RichText::new(format!(
                            "Harvest +{:.1}  •  River/Sea Trade +{:.1}",
                            e.harvest_income, e.trade_income
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(160, 210, 185)),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "Border Defense -{:.1}  •  Corps/Depots -{:.1}",
                            e.border_upkeep, e.army_upkeep
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(225, 162, 145)),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "Frontier Exposure {:.1}  •  Efficiency {:.1}",
                            e.border_exposure, e.efficiency_score
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(175, 186, 206)),
                    );
                });

            ui.add_space(6.0);

            // Action Tool Bar
            let depot_cnt = p.depots.len();
            let army_cnt = self.campaign.armies.iter().filter(|a| a.owner == 0).count();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(
                        self.campaign_tool == CampaignTool::ClaimAndCommand,
                        "Claim / Command [C]",
                    )
                    .clicked()
                {
                    self.campaign_tool = CampaignTool::ClaimAndCommand;
                    self.colors_dirty = true;
                }
                if ui
                    .selectable_label(
                        self.campaign_tool == CampaignTool::BuildDepot,
                        format!("Depot {DEPOT_COST:.0} [F] ({depot_cnt}/{MAX_DEPOTS_PER_POLITY})"),
                    )
                    .clicked()
                {
                    self.campaign_tool = if self.campaign_tool == CampaignTool::BuildDepot {
                        CampaignTool::ClaimAndCommand
                    } else {
                        CampaignTool::BuildDepot
                    };
                    self.colors_dirty = true;
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .button(format!("Raise Corps ({ARMY_COST:.0})  [{army_cnt}/{MAX_ARMIES_PER_POLITY}]"))
                    .clicked()
                {
                    match self.campaign.try_raise_army(&self.world, 0, p.capital) {
                        Ok(_) => {
                            self.colors_dirty = true;
                            self.route_dirty = true;
                        }
                        Err(err) => self.set_toast(err),
                    }
                }
                let is_sup = self.campaign_overlay == CampaignOverlay::SupplyReach;
                if ui.selectable_label(is_sup, "Supply Lens").clicked() {
                    self.campaign_overlay = if is_sup {
                        CampaignOverlay::Realms
                    } else {
                        CampaignOverlay::SupplyReach
                    };
                    self.colors_dirty = true;
                }
            });
        }

        // Selected Corps Status
        if let Some(sel_id) = self.campaign.selected_army {
            if let Some(a) = self.campaign.armies.iter().find(|a| a.id == sel_id) {
                ui.add_space(6.0);
                let (sup_txt, sup_col) = match a.supply {
                    SupplyState::Supplied(d) => (
                        format!("Supplied ({d:.1}d to depot)"),
                        egui::Color32::from_rgb(115, 225, 155),
                    ),
                    SupplyState::Strained(d) => (
                        format!("Strained ({d:.1}d — attrition!)"),
                        egui::Color32::from_rgb(248, 184, 78),
                    ),
                    SupplyState::CutOff => (
                        "CUT OFF — STARVING!".to_string(),
                        egui::Color32::from_rgb(255, 92, 84),
                    ),
                };
                ui.label(
                    egui::RichText::new(format!("CORPS #{}  •  Strength {:.0}/100", a.id + 1, a.strength))
                        .small()
                        .strong(),
                );
                ui.label(egui::RichText::new(sup_txt).small().color(sup_col));
                ui.label(
                    egui::RichText::new("Right-click any hex to march along cheapest terrain.")
                        .small()
                        .color(egui::Color32::from_rgb(155, 168, 188)),
                );
            }
        }

        ui.add_space(6.0);
        ui.separator();
        ui.label(
            egui::RichText::new("REALMS (EFFICIENCY = WEALTH / EXPOSURE)")
                .small()
                .strong()
                .color(egui::Color32::from_rgb(168, 180, 200)),
        );

        let mut ranked: Vec<usize> = (0..self.campaign.polities.len())
            .filter(|&i| self.campaign.polities[i].alive)
            .collect();
        ranked.sort_by(|&a, &b| {
            self.campaign.polities[b]
                .econ
                .efficiency_score
                .partial_cmp(&self.campaign.polities[a].econ.efficiency_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
            for pid in ranked {
                let pol = &self.campaign.polities[pid];
                let c32 = egui::Color32::from_rgb(
                    (pol.color[0] * 255.0) as u8,
                    (pol.color[1] * 255.0) as u8,
                    (pol.color[2] * 255.0) as u8,
                );
                let name = self.campaign.polity_label(&self.world, pid, self.show_labels);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 2.0, c32);
                    ui.label(egui::RichText::new(name).small().strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Eff {:.1}  |  {} hex",
                                pol.econ.efficiency_score, pol.econ.land_cells
                            ))
                            .small()
                            .color(egui::Color32::from_rgb(165, 178, 198)),
                        );
                    });
                });
            }
        });

        // Recent Campaign Log
        if !self.campaign.log.is_empty() {
            ui.add_space(4.0);
            ui.separator();
            egui::ScrollArea::vertical().max_height(78.0).show(ui, |ui| {
                for line in self.campaign.log.iter().rev().take(4) {
                    ui.label(
                        egui::RichText::new(format!("• {line}"))
                            .small()
                            .color(egui::Color32::from_rgb(185, 194, 210)),
                    );
                }
            });
        }
    }

    fn render_atlas_sidebar(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("LENS")
                .small()
                .strong()
                .color(egui::Color32::from_rgb(168, 180, 200)),
        );
        for lens in [Lens::Physical, Lens::Isochrones, Lens::Chokepoints, Lens::Frontiers] {
            if ui.selectable_label(self.lens == lens, lens.label()).clicked() {
                self.lens = lens;
                if lens == Lens::Chokepoints {
                    self.ensure_chokepoints();
                }
                self.colors_dirty = true;
                self.route_dirty = true;
            }
        }

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(self.era.short_note())
                .small()
                .italics()
                .color(egui::Color32::from_rgb(160, 174, 194)),
        );
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        match self.lens {
            Lens::Chokepoints => {
                if self.chokepoint_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Computing global basin traffic...");
                    });
                } else {
                    ui.label(
                        egui::RichText::new(
                            "Shortest-path flow between Earth's top 220 arable basins. \
                             Switch Era to watch Suez, Panama & the Heartland shift live.",
                        )
                        .small()
                        .color(egui::Color32::from_rgb(195, 205, 220)),
                    );
                }
            }
            Lens::Frontiers => {
                ui.label(
                    egui::RichText::new("Left-click land to add a capital; right-click near one to remove.")
                        .small()
                        .color(egui::Color32::from_rgb(170, 182, 200)),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for preset in ["Europe & Med", "Eurasia", "Americas"] {
                        if ui.small_button(preset).clicked() {
                            self.seed_frontier_preset(preset);
                        }
                    }
                    if ui.small_button("Clear").clicked() {
                        self.capitals.clear();
                        self.recompute_frontiers();
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    for (idx, st) in self.frontier_stats.iter().enumerate() {
                        let pal = POLITY_PALETTE[idx % POLITY_PALETTE.len()];
                        let c32 = egui::Color32::from_rgb(
                            (pal[0] * 255.0) as u8,
                            (pal[1] * 255.0) as u8,
                            (pal[2] * 255.0) as u8,
                        );
                        let cap_cell = &self.world.cells[st.capital_idx];
                        let title = if self.show_labels {
                            self.world
                                .nearest_city(cap_cell.lat_rad, cap_cell.lon_rad, 350.0)
                                .map(|(c, _)| c.name.clone())
                                .unwrap_or_else(|| format!("Polity {}", idx + 1))
                        } else {
                            format!(
                                "Polity {} ({:.0}°, {:.0}°)",
                                idx + 1,
                                cap_cell.lat_rad.to_degrees(),
                                cap_cell.lon_rad.to_degrees()
                            )
                        };
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 2.0, c32);
                            ui.label(egui::RichText::new(title).strong().small());
                        });
                        ui.label(
                            egui::RichText::new(format!(
                                "   Wealth {:.1}  |  Exposure {:.1}  |  Cost/Wealth {:.2}",
                                st.arability_sum, st.border_exposure, st.frontier_ratio
                            ))
                            .small()
                            .color(egui::Color32::from_rgb(168, 178, 196)),
                        );
                    }
                });
            }
            Lens::Physical | Lens::Isochrones => {
                ui.label(
                    egui::RichText::new("Left-click: set supply origin\nRight-click (or Shift+click): trace route\nDrag: orbit   Scroll: zoom")
                        .small()
                        .color(egui::Color32::from_rgb(170, 182, 200)),
                );
                if let Some(route) = &self.active_route {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("OPTIMAL SUPPLY ROUTE")
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(245, 205, 105)),
                    );
                    ui.label(format!("Travel time: {:.1} supply-days", route.total_days));
                    ui.label(format!("Distance:    {:.0} km", route.total_km));
                    ui.label(
                        egui::RichText::new(format!(
                            "Sea {:.0} km  •  River {:.0} km  •  Land {:.0} km",
                            route.sea_km, route.river_km, route.land_km
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(140, 212, 232)),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "Mountain climb: {:.0} m  •  Port hops: {}",
                            route.mountain_climb_m, route.port_transitions
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(190, 180, 165)),
                    );
                }
            }
        }
    }

    fn paint_campaign_markers(&self, painter: &egui::Painter, rect: egui::Rect) {
        // Capitals & Depots
        for p in &self.campaign.polities {
            if !p.alive {
                continue;
            }
            let c32 = egui::Color32::from_rgb(
                (p.color[0] * 255.0) as u8,
                (p.color[1] * 255.0) as u8,
                (p.color[2] * 255.0) as u8,
            );
            let cap = &self.world.cells[p.capital];
            let pos3 = cap.unit_pos() * (cell_surface_radius(cap.is_land(), cap.elev_m) + 0.013);
            if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                painter.circle_filled(sp, 6.2, c32);
                painter.circle_stroke(sp, 6.8, egui::Stroke::new(1.8, egui::Color32::from_rgb(255, 235, 145)));
            }
            for &d_idx in &p.depots {
                let dc = &self.world.cells[d_idx];
                let dpos = dc.unit_pos() * (cell_surface_radius(dc.is_land(), dc.elev_m) + 0.013);
                if let Some(sp) = self.camera.project_to_screen(dpos, rect) {
                    let s = 4.6;
                    let pts = vec![
                        sp + egui::vec2(0.0, -s),
                        sp + egui::vec2(s, 0.0),
                        sp + egui::vec2(0.0, s),
                        sp + egui::vec2(-s, 0.0),
                    ];
                    painter.add(egui::Shape::convex_polygon(
                        pts,
                        c32,
                        egui::Stroke::new(1.3, egui::Color32::from_rgb(245, 230, 170)),
                    ));
                }
            }
        }

        // Field Corps badges with strength + supply dot
        for army in &self.campaign.armies {
            let c = &self.world.cells[army.cell];
            let pos3 = c.unit_pos() * (cell_surface_radius(c.is_land(), c.elev_m) + 0.016);
            if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                let pol = &self.campaign.polities[army.owner];
                let fill = egui::Color32::from_rgb(
                    (pol.color[0] * 255.0) as u8,
                    (pol.color[1] * 255.0) as u8,
                    (pol.color[2] * 255.0) as u8,
                );
                let is_sel = self.campaign.selected_army == Some(army.id);
                let badge = egui::Rect::from_center_size(sp + egui::vec2(0.0, -11.0), egui::vec2(26.0, 14.0));
                painter.rect_filled(badge, 3.5, fill);
                painter.rect_stroke(
                    badge,
                    3.5,
                    egui::Stroke::new(
                        if is_sel { 2.0 } else { 1.1 },
                        if is_sel { egui::Color32::WHITE } else { egui::Color32::BLACK },
                    ),
                );
                painter.text(
                    badge.center() + egui::vec2(3.0, 0.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{:.0}", army.strength),
                    egui::FontId::proportional(9.5),
                    egui::Color32::WHITE,
                );
                let sup_dot = match army.supply {
                    SupplyState::Supplied(_) => egui::Color32::from_rgb(80, 235, 130),
                    SupplyState::Strained(_) => egui::Color32::from_rgb(255, 185, 55),
                    SupplyState::CutOff => egui::Color32::from_rgb(255, 65, 65),
                };
                painter.circle_filled(badge.left_center() + egui::vec2(4.5, 0.0), 2.6, sup_dot);
            }
        }

        // Flash marker & terrain-factor tag on battles from the latest turn
        for b in self.campaign.battles.iter().filter(|b| b.turn == self.campaign.turn) {
            let c = &self.world.cells[b.cell];
            let pos3 = c.unit_pos() * (cell_surface_radius(c.is_land(), c.elev_m) + 0.017);
            if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                painter.circle_stroke(sp, 11.0, egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 115, 70)));
                painter.text(
                    sp + egui::vec2(0.0, 14.0),
                    egui::Align2::CENTER_TOP,
                    &b.reason,
                    egui::FontId::proportional(10.0),
                    egui::Color32::from_rgb(255, 196, 130),
                );
            }
        }
    }

    fn paint_atlas_markers(&self, painter: &egui::Painter, rect: egui::Rect) {
        if self.lens == Lens::Frontiers {
            for (idx, &cap_idx) in self.capitals.iter().enumerate() {
                let c = &self.world.cells[cap_idx];
                let pos3 = c.unit_pos() * (cell_surface_radius(c.is_land(), c.elev_m) + 0.012);
                if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                    let pal = POLITY_PALETTE[idx % POLITY_PALETTE.len()];
                    let fill = egui::Color32::from_rgb(
                        (pal[0] * 255.0) as u8,
                        (pal[1] * 255.0) as u8,
                        (pal[2] * 255.0) as u8,
                    );
                    painter.circle_filled(sp, 5.5, fill);
                    painter.circle_stroke(sp, 6.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
                }
            }
        } else {
            if let Some(o) = self.origin {
                let c = &self.world.cells[o];
                let pos3 = c.unit_pos() * (cell_surface_radius(c.is_land(), c.elev_m) + 0.012);
                if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                    painter.circle_filled(sp, 5.5, egui::Color32::from_rgb(255, 224, 92));
                    painter.circle_stroke(sp, 6.5, egui::Stroke::new(1.6, egui::Color32::BLACK));
                }
            }
            if let Some(t) = self.target {
                let c = &self.world.cells[t];
                let pos3 = c.unit_pos() * (cell_surface_radius(c.is_land(), c.elev_m) + 0.012);
                if let Some(sp) = self.camera.project_to_screen(pos3, rect) {
                    painter.circle_filled(sp, 5.5, egui::Color32::from_rgb(255, 92, 74));
                    painter.circle_stroke(sp, 6.5, egui::Stroke::new(1.6, egui::Color32::WHITE));
                }
            }
        }
    }
}

fn physical_color(c: &world::Cell) -> [f32; 3] {
    match c.biome {
        BIOME_DEEP_OCEAN => {
            let depth = ((-c.elev_m).clamp(250.0, 5800.0) - 250.0) / 5550.0;
            lerp3([0.07, 0.16, 0.28], [0.03, 0.07, 0.15], depth)
        }
        BIOME_SHALLOW_SEA => [0.11, 0.25, 0.38],
        BIOME_LAKE => [0.14, 0.34, 0.48],
        BIOME_FERTILE => [0.27, 0.43, 0.24],
        BIOME_TEMPERATE => [0.34, 0.44, 0.28],
        BIOME_STEPPE => [0.50, 0.48, 0.34],
        BIOME_DESERT => [0.68, 0.59, 0.42],
        BIOME_MOUNTAIN => {
            let t = ((c.elev_m - 1200.0) / 3800.0).clamp(0.0, 1.0);
            lerp3([0.44, 0.39, 0.34], [0.85, 0.86, 0.89], t * t)
        }
        BIOME_TUNDRA_ICE => [0.76, 0.80, 0.84],
        _ => [0.3, 0.3, 0.3],
    }
}

fn isochrone_color(days: f32, era: Era) -> [f32; 3] {
    let scale = match era {
        Era::Ancient => 65.0,
        Era::Napoleonic => 52.0,
        Era::Rail => 28.0,
        Era::Modern => 18.0,
    };
    let t = (days / scale).clamp(0.0, 1.0);
    if t < 0.18 {
        lerp3([1.0, 0.96, 0.65], [0.98, 0.68, 0.22], t / 0.18)
    } else if t < 0.45 {
        lerp3([0.98, 0.68, 0.22], [0.78, 0.20, 0.24], (t - 0.18) / 0.27)
    } else if t < 0.75 {
        lerp3([0.78, 0.20, 0.24], [0.28, 0.14, 0.40], (t - 0.45) / 0.30)
    } else {
        lerp3([0.28, 0.14, 0.40], [0.09, 0.11, 0.20], (t - 0.75) / 0.25)
    }
}

fn chokepoint_color(h: f32) -> [f32; 3] {
    let t = h.clamp(0.0, 1.0);
    if t < 0.35 {
        lerp3([0.16, 0.10, 0.26], [0.68, 0.20, 0.24], t / 0.35)
    } else if t < 0.72 {
        lerp3([0.68, 0.20, 0.24], [0.98, 0.68, 0.18], (t - 0.35) / 0.37)
    } else {
        lerp3([0.98, 0.68, 0.18], [1.0, 0.98, 0.84], (t - 0.72) / 0.28)
    }
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn mul3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn desaturate(c: [f32; 3], amt: f32) -> [f32; 3] {
    let g = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    lerp3(c, [g, g, g], amt)
}

fn main() -> eframe::Result<()> {
    let world_path = Path::new("data/world.bin");
    let overlays_path = Path::new("data/overlays.bin");
    let world = World::load(world_path, overlays_path).unwrap_or_else(|e| {
        eprintln!("Could not load Earth data: {e}");
        eprintln!("Run `uv run scripts/bake_world.py` first to bake data/world.bin.");
        std::process::exit(1);
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Natural Frontiers — Geopolitical Strategy & Earth Friction Map")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 640.0]),
        depth_buffer: 24,
        multisampling: 4,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "Natural Frontiers",
        options,
        Box::new(move |cc| {
            let app = App::new(cc, world).expect("Failed to initialize globe renderer");
            Ok(Box::new(app))
        }),
    )
}
