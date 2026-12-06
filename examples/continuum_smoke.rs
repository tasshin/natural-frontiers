//! Real-GPU smoke test for the continuum modules: compiles every shader, runs
//! the influence PDE on a Napoleonic-era scenario, reads the fields back,
//! checks geographic sanity, times the substeps, screenshots the globe and exits.
//!
//!     cargo run --release --example continuum_smoke [-- out.ppm]

#[allow(dead_code)]
#[path = "../src/continuum.rs"]
mod continuum;
#[allow(dead_code)]
#[path = "../src/continuum_globe.rs"]
mod continuum_globe;
#[allow(dead_code)]
#[path = "../src/gpu_sim.rs"]
mod gpu_sim;

use continuum::{latlon_to_unit, ContinuumWorld, Era};
use continuum_globe::{Camera, ContinuumGlobeRenderer, GlobePaintOptions, RibbonPath};
use eframe::egui;
use eframe::glow::{self, HasContext};
use gpu_sim::{FieldSnapshot, FieldSource, GpuFieldSim, GpuSimParams};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Gpu {
    sim: GpuFieldSim,
    globe: ContinuumGlobeRenderer,
}

struct Smoke {
    world: ContinuumWorld,
    gpu: Option<Arc<Mutex<Gpu>>>,
    frame: u32,
    start: Instant,
    shot: Arc<Mutex<Option<(usize, usize, Vec<u8>)>>>,
    out_path: String,
    failures: u32,
}

fn src(lat: f32, lon: f32, radius_deg: f32, strength: f32, polity: u8) -> FieldSource {
    FieldSource {
        lat_rad: lat.to_radians(),
        lon_rad: lon.to_radians(),
        radius_rad: radius_deg.to_radians(),
        strength,
        polity,
    }
}

impl Smoke {
    fn check(&mut self, ok: bool, msg: String) {
        println!("  [{}] {msg}", if ok { " ok " } else { "FAIL" });
        if !ok {
            self.failures += 1;
        }
    }

    fn run_checks(&mut self, gl: &glow::Context) {
        let gpu = self.gpu.clone().unwrap();
        let mut g = gpu.lock().unwrap();
        let era = Era::Napoleonic;
        let params = GpuSimParams::from_era(era, 0.25);

        // Timing: 40 substeps, fenced with glFinish.
        unsafe { gl.finish() };
        let t = Instant::now();
        g.sim.step(gl, &params, 40);
        unsafe { gl.finish() };
        let per = t.elapsed().as_secs_f64() * 1000.0 / 40.0;
        println!("PDE substep (1440x720, 4 MRT): {per:.3} ms");

        let t = Instant::now();
        let mut snap = FieldSnapshot::new();
        g.sim.readback_snapshot(gl, &mut snap);
        println!("readback 240x120 x4: {:.3} ms", t.elapsed().as_secs_f64() * 1000.0);
        drop(g);

        let finite = snap
            .land
            .iter()
            .chain(snap.sea.iter())
            .all(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.5).contains(v)));
        self.check(finite, "all fields finite and within [0, 1.5]".into());

        let names = ["France", "Austria", "Ottomans", "Britain", "Egypt", "-", "-", "-"];
        for &(place, lat, lon, want) in &[
            ("Paris", 48.86f32, 2.35f32, 0usize),
            ("Lyon", 45.76, 4.84, 0),
            ("Vienna", 48.21, 16.37, 1),
            ("Istanbul (Europe)", 41.02, 28.95, 2),
            ("London", 51.51, -0.13, 3),
            ("Cairo", 30.04, 31.24, 4),
        ] {
            let d = snap.dominant_land(lat.to_radians(), lon.to_radians());
            let ok = d.map(|(w, _, _)| w) == Some(want);
            self.check(
                ok,
                format!(
                    "{place:18} land winner {:?} (want {})",
                    d.map(|(w, v, r)| format!("{} {:.2} vs {:.2}", names[w], v, r)),
                    names[want]
                ),
            );
        }
        for &(place, lat, lon) in &[("Mid-Atlantic", 30.0f32, -40.0f32), ("Central Med", 35.5, 18.0)] {
            let l = snap.sample_land(lat.to_radians(), lon.to_radians());
            let m = l.iter().cloned().fold(0.0, f32::max);
            self.check(m < 0.01, format!("{place:18} land influence {m:.3} (open sea must be ~0)"));
        }
        let s = snap.sample_sea(47.0f32.to_radians(), 10.0f32.to_radians());
        let m = s.iter().cloned().fold(0.0, f32::max);
        self.check(m < 0.01, format!("{:18} sea control {m:.3} (inland must be 0)", "Bavaria"));
        for &(place, lat, lon, want) in &[
            ("English Channel", 50.2f32, -1.0f32, 3usize),
            ("Gulf of Lion", 42.6, 5.0, 0),
            ("Aegean", 38.5, 25.0, 2),
        ] {
            let d = snap.dominant_sea(lat.to_radians(), lon.to_radians());
            let ok = d.map(|(w, _, _)| w) == Some(want);
            self.check(
                ok,
                format!(
                    "{place:18} sea winner {:?} (want {})",
                    d.map(|(w, v, r)| format!("{} {:.2} vs {:.2}", names[w], v, r)),
                    names[want]
                ),
            );
        }
        // Alps hold a frontier: influence on the Po plain from France should be weak.
        let po = snap.sample_land(45.1f32.to_radians(), 9.5f32.to_radians());
        println!("  [info] Po plain land field: {:?}", po.map(|v| (v * 100.0).round() / 100.0));
    }
}

impl eframe::App for Smoke {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let gl = frame.gl().expect("glow backend").clone();
        if self.gpu.is_none() {
            let t = Instant::now();
            let mut sim = GpuFieldSim::new(&gl, &self.world).unwrap_or_else(|e| panic!("sim: {e}"));
            let mut globe = ContinuumGlobeRenderer::new(&gl, &self.world).unwrap_or_else(|e| panic!("globe: {e}"));
            println!("GPU init (textures + FBOs + shaders): {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
            let land = [
                src(48.86, 2.35, 1.6, 1.0, 0),
                src(43.3, 5.4, 1.0, 0.6, 0),
                src(48.21, 16.37, 1.6, 1.0, 1),
                src(41.02, 28.95, 1.4, 1.0, 2),
                src(39.9, 32.85, 1.6, 0.8, 2),
                src(51.51, -0.13, 1.4, 1.0, 3),
                src(30.04, 31.24, 1.2, 1.0, 4),
            ];
            let sea = [
                src(50.3, -1.2, 1.2, 1.2, 3),
                src(43.0, 5.9, 1.0, 1.0, 0),
                src(38.5, 25.5, 1.2, 1.0, 2),
                src(31.6, 30.0, 1.0, 0.8, 4),
            ];
            sim.set_sources(&gl, &land, &sea);
            let params = GpuSimParams::from_era(Era::Napoleonic, 0.25);
            sim.seed_burst(&gl, &params, 400);
            let lanes = vec![(
                vec![latlon_to_unit(0.88, -0.02), latlon_to_unit(0.65, -0.17), latlon_to_unit(0.63, 0.1)],
                [0.4, 0.9, 1.0, 0.9],
                0.9f32,
            ), (
                vec![latlon_to_unit(0.75, 0.10), latlon_to_unit(0.62, 0.40)],
                [0.4, 0.9, 1.0, 0.9],
                0.1f32,
            )];
            globe.update_shipping_lanes(&gl, &lanes);
            globe.update_unit_paths(
                &gl,
                &[RibbonPath {
                    points: vec![latlon_to_unit(0.852, 0.041), latlon_to_unit(0.80, 0.20), latlon_to_unit(0.84, 0.285)],
                    color: [1.0, 0.85, 0.3, 1.0],
                    throughput: 1.0,
                    at_sea: false,
                }],
            );
            self.gpu = Some(Arc::new(Mutex::new(Gpu { sim, globe })));
        }
        self.frame += 1;

        {
            let gpu = self.gpu.clone().unwrap();
            let mut g = gpu.lock().unwrap();
            g.sim.step(&gl, &GpuSimParams::from_era(Era::Napoleonic, 0.25), 4);
        }

        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let rect = ui.max_rect();
            let gpu = self.gpu.clone().unwrap();
            let shot = Arc::clone(&self.shot);
            let want_shot = self.frame == 8;
            let time = self.start.elapsed().as_secs_f32();
            let camera = Camera {
                lat: 44.0f32.to_radians(),
                lon: 12.0f32.to_radians(),
                distance: 1.85,
                ..Camera::default()
            };
            let aspect = rect.width() / rect.height().max(1.0);
            ui.painter().add(egui::PaintCallback {
                rect,
                callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |info, painter| {
                    let g = gpu.lock().unwrap();
                    let opts = GlobePaintOptions {
                        time,
                        ..GlobePaintOptions::default()
                    };
                    g.globe.paint(painter.gl(), &g.sim, &camera, aspect, &opts);
                    if want_shot {
                        let vp = info.viewport_in_pixels();
                        let (w, h) = (vp.width_px as usize, vp.height_px as usize);
                        let mut buf = vec![0u8; w * h * 4];
                        unsafe {
                            painter.gl().read_pixels(
                                vp.left_px,
                                vp.from_bottom_px,
                                w as i32,
                                h as i32,
                                glow::RGBA,
                                glow::UNSIGNED_BYTE,
                                glow::PixelPackData::Slice(&mut buf),
                            );
                        }
                        *shot.lock().unwrap() = Some((w, h, buf));
                    }
                })),
            });
        });

        if self.frame == 10 {
            self.run_checks(&gl);
            if let Some((w, h, buf)) = self.shot.lock().unwrap().take() {
                let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                for y in (0..h).rev() {
                    for x in 0..w {
                        let i = (y * w + x) * 4;
                        ppm.extend_from_slice(&buf[i..i + 3]);
                    }
                }
                std::fs::write(&self.out_path, ppm).expect("write screenshot");
                println!("screenshot: {} ({w}x{h})", self.out_path);
            }
            let err = unsafe { gl.get_error() };
            self.check(err == glow::NO_ERROR, format!("glGetError = 0x{err:04X}"));
            println!("RESULT: {} failure(s)", self.failures);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
    }
}

fn main() -> eframe::Result<()> {
    let out_path = std::env::args().nth(1).unwrap_or_else(|| "continuum_smoke.ppm".into());
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let world = ContinuumWorld::load_dir(&data).expect("load continuum");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 760.0]),
        depth_buffer: 24,
        multisampling: 4,
        ..Default::default()
    };
    eframe::run_native(
        "continuum smoke",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(Smoke {
                world,
                gpu: None,
                frame: 0,
                start: Instant::now(),
                shot: Arc::new(Mutex::new(None)),
                out_path,
                failures: 0,
            }))
        }),
    )
}
