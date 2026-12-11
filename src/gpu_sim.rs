//! OpenGL 3.3 Core GPU fluid-influence simulator.
//!
//! Pure `#version 330 core` fragment-shader ping-pong over 4-attachment MRT
//! framebuffers at the full 1440x720 continuum resolution (no compute shaders,
//! so it runs on macOS' GL 4.1 core profile).
//!
//! Per substep one full-screen pass reads `fields[cur]` and writes
//! `fields[1 - cur]`:
//!
//! * attachment 0/1: land influence for polities 0..3 / 4..7
//! * attachment 2/3: naval sea control for polities 0..3 / 4..7
//!
//! Sources (armies, capitals, ports, fleets) are splatted once per
//! [`GpuFieldSim::set_sources`] into a "source field" MRT with instanced,
//! additively-blended quads, so the PDE pass costs four texel fetches for all
//! sources regardless of their count.
//!
//! Stability: every term is integrated in one semi-implicit (Jacobi-style)
//! update, `L' = (L + dt*(D*sum_k*L_k + S*T)) / (1 + dt*(D*sum_k + S + decay +
//! compete*others))`. For small `dt` this equals forward Euler; for large `dt`
//! it becomes a Jacobi relaxation sweep toward the exact steady state. Every
//! update is a convex combination of the old value, the 3x3 neighbourhood and
//! the source target, so it is positive, bounded and stable for any `dt`, and
//! (unlike a CFL clamp on the diffusion term alone) never shrinks territories
//! when the substep is coarse.

use crate::continuum::{ContinuumWorld, Era, MAX_POLITIES};
use eframe::glow::{self, HasContext};
use std::num::NonZeroU32;

pub const SIM_W: usize = 1440;
pub const SIM_H: usize = 720;
pub const SNAP_W: usize = 240;
pub const SNAP_H: usize = 120;
/// Max sources per kind (land and sea each).
pub const MAX_SOURCES: usize = 512;
/// Field values are clamped to `[0, FIELD_MAX]`.
pub const FIELD_MAX: f32 = 1.5;
/// Below this a polity is considered absent from a location.
pub const MIN_PRESENCE: f32 = 0.02;

const SRC_TEX_W: i32 = (MAX_SOURCES * 2) as i32;
/// Magic of the compact binary [`FieldSnapshot`] sidecar (`*.field`).
pub const FIELD_SNAPSHOT_MAGIC: &[u8; 8] = b"NFRS0001";
const SEA_SRC_BASE: i32 = MAX_SOURCES as i32;

// ---------------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldSource {
    pub lat_rad: f32,
    pub lon_rad: f32,
    /// Gaussian e-folding radius in radians (`g = exp(-(d / r)^2)`).
    pub radius_rad: f32,
    /// Relaxation rate toward the source target (1 / day).
    pub strength: f32,
    pub polity: u8,
}

/// Uniforms for one simulation substep (see [`crate::continuum::EraParams`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuSimParams {
    /// Substep length in days.
    pub dt: f32,
    pub land_diff: f32,
    pub mountain_barrier_m: f32,
    pub river_boost: f32,
    pub river_advect: f32,
    pub coastal_spill: f32,
    pub shelf_land_decay: f32,
    pub land_decay: f32,
    pub compete: f32,
    pub sea_coastal_diff: f32,
    pub sea_ocean_diff: f32,
    /// 0 unless sea ice is passable.
    pub sea_ice_diff: f32,
    pub sea_decay: f32,
    pub sea_compete: f32,
    pub suez_open: bool,
    pub panama_open: bool,
    /// Level the sources relax toward (below `FIELD_MAX`).
    pub source_target: f32,
    /// Per-polity overland diffusion rates (defaults to `[land_diff; 8]`).
    pub polity_land_diff: [f32; MAX_POLITIES],
    /// Per-polity overland decay rates (defaults to `[land_decay; 8]`).
    pub polity_land_decay: [f32; MAX_POLITIES],
    /// Per-polity sea diffusion scale factors (defaults to `[1.0; 8]`).
    pub polity_sea_scale: [f32; MAX_POLITIES],
    /// Per-polity sea decay rates (defaults to `[sea_decay; 8]`).
    pub polity_sea_decay: [f32; MAX_POLITIES],
}

impl GpuSimParams {
    /// Largest substep (days) that keeps the semi-implicit diffusion in its
    /// accurate regime (`dt * D * sum_k <~ 1.5` on open plains), capped at 0.25.
    pub fn max_substep_days(era: Era) -> f32 {
        Self::max_substep_days_for_diff(era.params().land_diff_rate)
    }

    /// Substep cap for an arbitrary peak polity diffusion rate.
    pub fn max_substep_days_for_diff(max_land_diff: f32) -> f32 {
        (1.5 / (11.0 * max_land_diff.max(0.05))).clamp(0.03, 0.25)
    }

    pub fn from_era(era: Era, dt_days: f32) -> Self {
        let p = era.params();
        Self {
            dt: dt_days.max(0.0),
            land_diff: p.land_diff_rate,
            mountain_barrier_m: p.mountain_barrier_m.max(1.0),
            river_boost: p.river_boost,
            river_advect: p.river_advect,
            coastal_spill: p.coastal_spill,
            shelf_land_decay: p.shelf_land_decay,
            land_decay: p.land_decay,
            compete: p.compete,
            sea_coastal_diff: p.sea_coastal_diff,
            sea_ocean_diff: p.sea_ocean_diff,
            sea_ice_diff: if p.sea_ice_passable { 0.25 * p.sea_ocean_diff } else { 0.0 },
            sea_decay: p.sea_decay,
            sea_compete: p.compete * 0.8,
            suez_open: p.suez_open,
            panama_open: p.panama_open,
            source_target: 1.25,
            polity_land_diff: [p.land_diff_rate; MAX_POLITIES],
            polity_land_decay: [p.land_decay; MAX_POLITIES],
            polity_sea_scale: [1.0; MAX_POLITIES],
            polity_sea_decay: [p.sea_decay; MAX_POLITIES],
        }
    }
}

/// CPU cache of the fields at 240x120 (1.5 deg), row 0 = north edge.
#[derive(Clone, Debug)]
pub struct FieldSnapshot {
    pub width: usize,
    pub height: usize,
    pub land: Vec<[f32; MAX_POLITIES]>,
    pub sea: Vec<[f32; MAX_POLITIES]>,
    /// Simulated days at the time of readback.
    pub sim_days: f64,
}

impl Default for FieldSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl FieldSnapshot {
    pub fn new() -> Self {
        Self {
            width: SNAP_W,
            height: SNAP_H,
            land: vec![[0.0; MAX_POLITIES]; SNAP_W * SNAP_H],
            sea: vec![[0.0; MAX_POLITIES]; SNAP_W * SNAP_H],
            sim_days: 0.0,
        }
    }

    fn bilinear(&self, data: &[[f32; MAX_POLITIES]], lat_rad: f32, lon_rad: f32) -> [f32; MAX_POLITIES] {
        let (u, v) = crate::continuum::latlon_to_uv(lat_rad, lon_rad);
        let (w, h) = (self.width as i32, self.height as i32);
        let fx = u * w as f32 - 0.5;
        let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let xa = (x0 as i32).rem_euclid(w) as usize;
        let xb = (x0 as i32 + 1).rem_euclid(w) as usize;
        let ya = y0 as usize;
        let yb = (y0 as i32 + 1).min(h - 1) as usize;
        let at = |x: usize, y: usize| &data[y * self.width + x];
        let (a, b, c, d) = (at(xa, ya), at(xb, ya), at(xa, yb), at(xb, yb));
        let mut out = [0.0; MAX_POLITIES];
        for i in 0..MAX_POLITIES {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bot = c[i] + (d[i] - c[i]) * tx;
            out[i] = top + (bot - top) * ty;
        }
        out
    }

    pub fn sample_land(&self, lat_rad: f32, lon_rad: f32) -> [f32; MAX_POLITIES] {
        self.bilinear(&self.land, lat_rad, lon_rad)
    }

    pub fn sample_sea(&self, lat_rad: f32, lon_rad: f32) -> [f32; MAX_POLITIES] {
        self.bilinear(&self.sea, lat_rad, lon_rad)
    }

    /// `(winner_polity, winner_val, runner_up_val)`; `None` if nobody is present.
    pub fn dominant(vals: &[f32; MAX_POLITIES]) -> Option<(usize, f32, f32)> {
        let mut best = (0usize, f32::MIN);
        let mut second = 0.0f32;
        for (i, &v) in vals.iter().enumerate() {
            if v > best.1 {
                second = second.max(best.1);
                best = (i, v);
            } else {
                second = second.max(v);
            }
        }
        (best.1 >= MIN_PRESENCE).then_some((best.0, best.1, second.max(0.0)))
    }

    pub fn dominant_land(&self, lat_rad: f32, lon_rad: f32) -> Option<(usize, f32, f32)> {
        Self::dominant(&self.sample_land(lat_rad, lon_rad))
    }

    pub fn dominant_sea(&self, lat_rad: f32, lon_rad: f32) -> Option<(usize, f32, f32)> {
        Self::dominant(&self.sample_sea(lat_rad, lon_rad))
    }

    /// Compact binary sidecar: `NFRS0001`, `width: u32`, `height: u32`,
    /// `sim_days: f64` (all little-endian), then `width*height*8` land bytes and
    /// as many sea bytes, each `round(value / FIELD_MAX * 255)`. A 240x120
    /// snapshot is ~460 KB. Quantization error is at most `FIELD_MAX / 510`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let n = self.width * self.height;
        let mut out = Vec::with_capacity(24 + n * MAX_POLITIES * 2);
        out.extend_from_slice(FIELD_SNAPSHOT_MAGIC);
        out.extend_from_slice(&(self.width as u32).to_le_bytes());
        out.extend_from_slice(&(self.height as u32).to_le_bytes());
        out.extend_from_slice(&self.sim_days.to_le_bytes());
        let q = |v: f32| (v / FIELD_MAX * 255.0).round().clamp(0.0, 255.0) as u8;
        for data in [&self.land, &self.sea] {
            for i in 0..n {
                let px = data.get(i).copied().unwrap_or([0.0; MAX_POLITIES]);
                out.extend(px.iter().map(|&v| q(v)));
            }
        }
        out
    }

    /// Inverse of [`FieldSnapshot::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 24 || &bytes[..8] != FIELD_SNAPSHOT_MAGIC {
            return Err("not a field snapshot (bad magic)".into());
        }
        let width = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let height = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let sim_days = f64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let n = width
            .checked_mul(height)
            .filter(|&n| n > 0 && n <= SIM_W * SIM_H)
            .ok_or_else(|| format!("field snapshot has invalid size {width}x{height}"))?;
        let body = &bytes[24..];
        if body.len() != n * MAX_POLITIES * 2 {
            return Err(format!(
                "field snapshot body is {} bytes, expected {} for {width}x{height}",
                body.len(),
                n * MAX_POLITIES * 2
            ));
        }
        let scale = FIELD_MAX / 255.0;
        let decode = |chunk: &[u8]| -> Vec<[f32; MAX_POLITIES]> {
            chunk
                .chunks_exact(MAX_POLITIES)
                .map(|c| std::array::from_fn(|k| c[k] as f32 * scale))
                .collect()
        };
        let (land, sea) = body.split_at(n * MAX_POLITIES);
        Ok(Self {
            width,
            height,
            land: decode(land),
            sea: decode(sea),
            sim_days,
        })
    }

    /// RGBA8 texel data for the four field attachments (land 0..3, land 4..7,
    /// sea 0..3, sea 4..7), `value / FIELD_MAX` quantized, row 0 = north.
    pub fn attachment_bytes(&self) -> [Vec<u8>; 4] {
        let n = self.width * self.height;
        let q = |v: f32| (v / FIELD_MAX * 255.0).round().clamp(0.0, 255.0) as u8;
        std::array::from_fn(|att| {
            let data = if att < 2 { &self.land } else { &self.sea };
            let off = (att % 2) * 4;
            let mut out = Vec::with_capacity(n * 4);
            for i in 0..n {
                let px = data.get(i).copied().unwrap_or([0.0; MAX_POLITIES]);
                out.extend((0..4).map(|c| q(px[off + c])));
            }
            out
        })
    }
}

// ---------------------------------------------------------------------------
// Shared GL helpers
// ---------------------------------------------------------------------------

pub(crate) fn compile_program(gl: &glow::Context, vert_src: &str, frag_src: &str) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let mut shaders = Vec::with_capacity(2);
        for (kind, src, label) in [
            (glow::VERTEX_SHADER, vert_src, "vertex"),
            (glow::FRAGMENT_SHADER, frag_src, "fragment"),
        ] {
            let sh = gl.create_shader(kind)?;
            gl.shader_source(sh, src);
            gl.compile_shader(sh);
            if !gl.get_shader_compile_status(sh) {
                let log = gl.get_shader_info_log(sh);
                gl.delete_shader(sh);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(program);
                return Err(format!("{label} shader error: {log}"));
            }
            gl.attach_shader(program, sh);
            shaders.push(sh);
        }
        gl.link_program(program);
        let ok = gl.get_program_link_status(program);
        let log = if ok { String::new() } else { gl.get_program_info_log(program) };
        for sh in shaders {
            gl.detach_shader(program, sh);
            gl.delete_shader(sh);
        }
        if !ok {
            gl.delete_program(program);
            return Err(format!("shader link error: {log}"));
        }
        Ok(program)
    }
}

/// Create a 2D texture, `REPEAT` in S (longitude wraps) and `CLAMP_TO_EDGE` in T.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn create_texture(
    gl: &glow::Context,
    width: usize,
    height: usize,
    internal: u32,
    format: u32,
    ty: u32,
    filter: u32,
    data: Option<&[u8]>,
) -> Result<glow::Texture, String> {
    let tex = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        internal as i32,
        width as i32,
        height as i32,
        0,
        format,
        ty,
        data,
    );
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
    gl.bind_texture(glow::TEXTURE_2D, None);
    Ok(tex)
}

pub(crate) unsafe fn set_sampler(gl: &glow::Context, program: glow::Program, name: &str, unit: i32) {
    if let Some(loc) = gl.get_uniform_location(program, name) {
        gl.uniform_1_i32(Some(&loc), unit);
    }
}

pub(crate) unsafe fn set_f32(gl: &glow::Context, program: glow::Program, name: &str, v: f32) {
    if let Some(loc) = gl.get_uniform_location(program, name) {
        gl.uniform_1_f32(Some(&loc), v);
    }
}

pub(crate) unsafe fn set_vec4(gl: &glow::Context, program: glow::Program, name: &str, v: [f32; 4]) {
    if let Some(loc) = gl.get_uniform_location(program, name) {
        gl.uniform_4_f32(Some(&loc), v[0], v[1], v[2], v[3]);
    }
}

pub(crate) unsafe fn set_i32(gl: &glow::Context, program: glow::Program, name: &str, v: i32) {
    if let Some(loc) = gl.get_uniform_location(program, name) {
        gl.uniform_1_i32(Some(&loc), v);
    }
}

pub(crate) unsafe fn bind_tex(gl: &glow::Context, unit: u32, tex: Option<glow::Texture>) {
    gl.active_texture(glow::TEXTURE0 + unit);
    gl.bind_texture(glow::TEXTURE_2D, tex);
}

fn framebuffer_from_id(id: i32) -> Option<glow::Framebuffer> {
    NonZeroU32::new(id as u32).map(glow::NativeFramebuffer)
}

/// Snapshot of the GL state the simulator touches, so egui never sees a change.
pub(crate) struct SavedGlState {
    draw_fbo: i32,
    read_fbo: i32,
    viewport: [i32; 4],
    active_texture: i32,
    scissor: bool,
    blend: bool,
    depth: bool,
    cull: bool,
}

impl SavedGlState {
    pub(crate) unsafe fn capture(gl: &glow::Context) -> Self {
        let mut viewport = [0i32; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        Self {
            draw_fbo: gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING),
            read_fbo: gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING),
            viewport,
            active_texture: gl.get_parameter_i32(glow::ACTIVE_TEXTURE),
            scissor: gl.is_enabled(glow::SCISSOR_TEST),
            blend: gl.is_enabled(glow::BLEND),
            depth: gl.is_enabled(glow::DEPTH_TEST),
            cull: gl.is_enabled(glow::CULL_FACE),
        }
    }

    pub(crate) unsafe fn restore(&self, gl: &glow::Context) {
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, framebuffer_from_id(self.draw_fbo));
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, framebuffer_from_id(self.read_fbo));
        let [x, y, w, h] = self.viewport;
        gl.viewport(x, y, w, h);
        let toggle = |cap: u32, on: bool| {
            if on {
                gl.enable(cap)
            } else {
                gl.disable(cap)
            }
        };
        toggle(glow::SCISSOR_TEST, self.scissor);
        toggle(glow::BLEND, self.blend);
        toggle(glow::DEPTH_TEST, self.depth);
        toggle(glow::CULL_FACE, self.cull);
        gl.bind_vertex_array(None);
        gl.use_program(None);
        gl.active_texture(self.active_texture as u32);
    }
}

/// A framebuffer with four same-format color attachments.
struct MrtTarget {
    fbo: glow::Framebuffer,
    tex: [glow::Texture; 4],
    width: usize,
    height: usize,
}

const DRAW_BUFFERS: [u32; 4] = [
    glow::COLOR_ATTACHMENT0,
    glow::COLOR_ATTACHMENT1,
    glow::COLOR_ATTACHMENT2,
    glow::COLOR_ATTACHMENT3,
];

impl MrtTarget {
    unsafe fn new(
        gl: &glow::Context,
        width: usize,
        height: usize,
        internal: u32,
        ty: u32,
        filter: u32,
        label: &str,
    ) -> Result<Self, String> {
        let mut tex = Vec::with_capacity(4);
        for _ in 0..4 {
            tex.push(create_texture(gl, width, height, internal, glow::RGBA, ty, filter, None)?);
        }
        let tex: [glow::Texture; 4] = [tex[0], tex[1], tex[2], tex[3]];
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        for (i, &t) in tex.iter().enumerate() {
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, DRAW_BUFFERS[i], glow::TEXTURE_2D, Some(t), 0);
        }
        gl.draw_buffers(&DRAW_BUFFERS);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            for t in tex {
                gl.delete_texture(t);
            }
            return Err(format!("{label} framebuffer incomplete: 0x{status:04X}"));
        }
        Ok(Self {
            fbo,
            tex,
            width,
            height,
        })
    }

    /// Bind as draw target (viewport + all four draw buffers).
    unsafe fn bind_draw(&self, gl: &glow::Context) {
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.fbo));
        gl.draw_buffers(&DRAW_BUFFERS);
        gl.viewport(0, 0, self.width as i32, self.height as i32);
    }

    unsafe fn clear(&self, gl: &glow::Context) {
        self.bind_draw(gl);
        for i in 0..4 {
            gl.clear_buffer_f32_slice(glow::COLOR, i, &[0.0; 4]);
        }
    }

    unsafe fn destroy(&self, gl: &glow::Context) {
        gl.delete_framebuffer(self.fbo);
        for &t in &self.tex {
            gl.delete_texture(t);
        }
    }
}

// ---------------------------------------------------------------------------
// GpuFieldSim
// ---------------------------------------------------------------------------

pub struct GpuFieldSim {
    terrain_tex: glow::Texture,
    meta_tex: glow::Texture,
    albedo_tex: glow::Texture,
    infra_tex: glow::Texture,
    src_data_tex: glow::Texture,
    src_field: MrtTarget,
    fields: [MrtTarget; 2],
    cur: usize,
    readback: MrtTarget,
    sim_program: glow::Program,
    splat_program: glow::Program,
    down_program: glow::Program,
    seed_program: glow::Program,
    vao: glow::VertexArray,
    land_src_count: usize,
    sea_src_count: usize,
    sim_days: f64,
    readback_buf: Vec<u8>,
}

impl GpuFieldSim {
    pub fn new(gl: &glow::Context, world: &ContinuumWorld) -> Result<Self, String> {
        if world.width != SIM_W || world.height != SIM_H {
            return Err(format!(
                "GpuFieldSim expects a {SIM_W}x{SIM_H} continuum, got {}x{}",
                world.width, world.height
            ));
        }
        let n = SIM_W * SIM_H;

        // Static terrain: R elev/6000, G arability, B land_cond, A ruggedness.
        let mut terrain = Vec::with_capacity(n * 4);
        for i in 0..n {
            terrain.extend_from_slice(&[
                world.elev_m[i] / 6000.0,
                world.arability[i] as f32 / 255.0,
                world.land_cond[i] as f32 / 255.0,
                world.ruggedness[i] as f32 / 255.0,
            ]);
        }
        // Meta (NEAREST): R water_class, G river_rank, B/A flow + 127 (decode b*255-127).
        let mut meta = Vec::with_capacity(n * 4);
        for i in 0..n {
            let [fx, fy] = world.river_flow[i];
            meta.extend_from_slice(&[
                world.water_class[i],
                world.river_rank[i],
                (fx as i16 + 127).clamp(0, 254) as u8,
                (fy as i16 + 127).clamp(0, 254) as u8,
            ]);
        }
        let mut albedo = Vec::with_capacity(n * 4);
        for rgb in &world.albedo_rgb {
            albedo.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }

        unsafe {
            let saved = SavedGlState::capture(gl);
            let terrain_tex = create_texture(
                gl,
                SIM_W,
                SIM_H,
                glow::RGBA16F,
                glow::RGBA,
                glow::FLOAT,
                glow::LINEAR,
                Some(bytemuck::cast_slice(&terrain)),
            )?;
            let meta_tex = create_texture(
                gl,
                SIM_W,
                SIM_H,
                glow::RGBA8,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::NEAREST,
                Some(&meta),
            )?;
            let albedo_tex = create_texture(
                gl,
                SIM_W,
                SIM_H,
                glow::RGBA8,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::LINEAR,
                Some(&albedo),
            )?;
            let infra_tex = create_texture(
                gl,
                SIM_W,
                SIM_H,
                glow::R8,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::NEAREST,
                Some(&vec![0u8; n]),
            )?;
            let src_data_tex = create_texture(
                gl,
                SRC_TEX_W as usize,
                2,
                glow::RGBA32F,
                glow::RGBA,
                glow::FLOAT,
                glow::NEAREST,
                Some(bytemuck::cast_slice(&vec![0.0f32; SRC_TEX_W as usize * 2 * 4])),
            )?;

            let f16 = |label: &str| {
                MrtTarget::new(gl, SIM_W, SIM_H, glow::RGBA16F, glow::HALF_FLOAT, glow::LINEAR, label)
            };
            // The fields themselves are fp32: in the far tail of a bloom the
            // per-substep increments (~1e-4) are below half an fp16 ulp, which
            // would freeze the fluid edge long before it reaches steady state.
            let f32_target = |label: &str| {
                MrtTarget::new(gl, SIM_W, SIM_H, glow::RGBA32F, glow::FLOAT, glow::LINEAR, label)
            };
            let src_field = f16("source field")?;
            let fields = [f32_target("field ping")?, f32_target("field pong")?];
            let readback = MrtTarget::new(
                gl,
                SNAP_W,
                SNAP_H,
                glow::RGBA8,
                glow::UNSIGNED_BYTE,
                glow::NEAREST,
                "readback",
            )?;

            let sim_program = compile_program(gl, FULLSCREEN_VERT_SHADER, SIM_FRAG_SHADER)
                .map_err(|e| format!("sim program: {e}"))?;
            let splat_program = compile_program(gl, SPLAT_VERT_SHADER, SPLAT_FRAG_SHADER)
                .map_err(|e| format!("splat program: {e}"))?;
            let down_program = compile_program(gl, FULLSCREEN_VERT_SHADER, DOWNSAMPLE_FRAG_SHADER)
                .map_err(|e| format!("downsample program: {e}"))?;
            let seed_program = compile_program(gl, FULLSCREEN_VERT_SHADER, SEED_FRAG_SHADER)
                .map_err(|e| format!("seed program: {e}"))?;

            gl.use_program(Some(sim_program));
            for (name, unit) in [
                ("u_terrain", 0),
                ("u_meta", 1),
                ("u_land03", 2),
                ("u_land47", 3),
                ("u_sea03", 4),
                ("u_sea47", 5),
                ("u_srcL03", 6),
                ("u_srcL47", 7),
                ("u_srcS03", 8),
                ("u_srcS47", 9),
                ("u_infra", 10),
            ] {
                set_sampler(gl, sim_program, name, unit);
            }
            gl.use_program(Some(splat_program));
            set_sampler(gl, splat_program, "u_src", 0);
            gl.use_program(Some(down_program));
            for (i, name) in ["u_f0", "u_f1", "u_f2", "u_f3"].iter().enumerate() {
                set_sampler(gl, down_program, name, i as i32);
            }
            gl.use_program(Some(seed_program));
            for (i, name) in ["u_s0", "u_s1", "u_s2", "u_s3", "u_meta"].iter().enumerate() {
                set_sampler(gl, seed_program, name, i as i32);
            }

            let vao = gl.create_vertex_array()?;

            let mut sim = Self {
                terrain_tex,
                meta_tex,
                albedo_tex,
                infra_tex,
                src_data_tex,
                src_field,
                fields,
                cur: 0,
                readback,
                sim_program,
                splat_program,
                down_program,
                seed_program,
                vao,
                land_src_count: 0,
                sea_src_count: 0,
                sim_days: 0.0,
                readback_buf: vec![0u8; SNAP_W * SNAP_H * 4],
            };
            gl.disable(glow::SCISSOR_TEST);
            sim.src_field.clear(gl);
            sim.fields[0].clear(gl);
            sim.fields[1].clear(gl);
            saved.restore(gl);
            sim.cur = 0;
            Ok(sim)
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            for t in [self.terrain_tex, self.meta_tex, self.albedo_tex, self.infra_tex, self.src_data_tex] {
                gl.delete_texture(t);
            }
            self.src_field.destroy(gl);
            self.fields[0].destroy(gl);
            self.fields[1].destroy(gl);
            self.readback.destroy(gl);
            gl.delete_program(self.sim_program);
            gl.delete_program(self.splat_program);
            gl.delete_program(self.down_program);
            gl.delete_program(self.seed_program);
            gl.delete_vertex_array(self.vao);
        }
    }

    // ---- Texture getters (zero-copy sampling by the globe renderer) --------

    pub fn terrain_tex(&self) -> glow::Texture {
        self.terrain_tex
    }
    pub fn meta_tex(&self) -> glow::Texture {
        self.meta_tex
    }
    pub fn albedo_tex(&self) -> glow::Texture {
        self.albedo_tex
    }
    /// `[land_0_3, land_4_7]` of the most recently written state.
    pub fn current_land_textures(&self) -> [glow::Texture; 2] {
        let t = &self.fields[self.cur].tex;
        [t[0], t[1]]
    }
    /// `[sea_0_3, sea_4_7]` of the most recently written state.
    pub fn current_sea_textures(&self) -> [glow::Texture; 2] {
        let t = &self.fields[self.cur].tex;
        [t[2], t[3]]
    }
    pub fn sim_days(&self) -> f64 {
        self.sim_days
    }
    pub fn source_counts(&self) -> (usize, usize) {
        (self.land_src_count, self.sea_src_count)
    }

    // ---- Control ----------------------------------------------------------

    /// Zero both ping-pong states (sources are kept).
    pub fn reset(&mut self, gl: &glow::Context) {
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.disable(glow::SCISSOR_TEST);
            self.fields[0].clear(gl);
            self.fields[1].clear(gl);
            saved.restore(gl);
        }
        self.cur = 0;
        self.sim_days = 0.0;
    }

    /// Upload sources (truncated to [`MAX_SOURCES`] per kind; polities >= 8 are
    /// dropped) and rebuild the splatted source field.
    pub fn set_sources(&mut self, gl: &glow::Context, land: &[FieldSource], sea: &[FieldSource]) {
        let mut data = vec![0.0f32; SRC_TEX_W as usize * 2 * 4];
        let mut fill = |list: &[FieldSource], base: usize| -> usize {
            let mut n = 0;
            for s in list
                .iter()
                .filter(|s| (s.polity as usize) < MAX_POLITIES && s.strength > 0.0 && s.radius_rad > 0.0)
                .take(MAX_SOURCES)
            {
                let p = crate::continuum::latlon_to_unit(s.lat_rad, s.lon_rad);
                let i0 = (base + n) * 4;
                data[i0..i0 + 4].copy_from_slice(&[p.x, p.y, p.z, s.radius_rad]);
                let i1 = (SRC_TEX_W as usize + base + n) * 4;
                data[i1..i1 + 4].copy_from_slice(&[s.strength, s.polity as f32, 0.0, 0.0]);
                n += 1;
            }
            n
        };
        self.land_src_count = fill(land, 0);
        self.sea_src_count = fill(sea, SEA_SRC_BASE as usize);

        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.src_data_tex));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                SRC_TEX_W,
                2,
                glow::RGBA,
                glow::FLOAT,
                glow::PixelUnpackData::Slice(bytemuck::cast_slice(&data)),
            );

            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            self.src_field.clear(gl);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE);
            gl.use_program(Some(self.splat_program));
            gl.bind_vertex_array(Some(self.vao));
            bind_tex(gl, 0, Some(self.src_data_tex));
            for (kind, base, count) in [
                (0, 0, self.land_src_count),
                (1, SEA_SRC_BASE, self.sea_src_count),
            ] {
                if count == 0 {
                    continue;
                }
                set_i32(gl, self.splat_program, "u_kind", kind);
                set_i32(gl, self.splat_program, "u_base", base);
                // 3 instances per source: copies shifted by -1, 0, +1 in u for wrap.
                gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, (count * 3) as i32);
            }
            bind_tex(gl, 0, None);
            saved.restore(gl);
        }
    }

    /// Upload the `1440 x 720` `R8` infrastructure raster (`0` = wilderness,
    /// `~115` = stone highway, `255` = railway) into `u_infra`.
    pub fn set_infra(&mut self, gl: &glow::Context, road_grid: &[u8]) {
        if road_grid.len() != SIM_W * SIM_H {
            return;
        }
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.infra_tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                SIM_W as i32,
                SIM_H as i32,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(road_grid),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.bind_texture(glow::TEXTURE_2D, None);
            saved.restore(gl);
        }
    }

    /// Advance the PDE by `substeps` steps of `params.dt` days each.
    pub fn step(&mut self, gl: &glow::Context, params: &GpuSimParams, substeps: u32) {
        if substeps == 0 {
            return;
        }
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            let p = self.sim_program;
            gl.use_program(Some(p));
            gl.bind_vertex_array(Some(self.vao));
            set_f32(gl, p, "u_dt", params.dt);
            set_vec4(gl, p, "u_land_diffA", params.polity_land_diff[0..4].try_into().unwrap());
            set_vec4(gl, p, "u_land_diffB", params.polity_land_diff[4..8].try_into().unwrap());
            set_f32(gl, p, "u_barrier", params.mountain_barrier_m.max(1.0));
            set_f32(gl, p, "u_river_boost", params.river_boost);
            set_f32(gl, p, "u_river_advect", params.river_advect);
            set_f32(gl, p, "u_coastal_spill", params.coastal_spill);
            set_f32(gl, p, "u_shelf_decay", params.shelf_land_decay);
            set_vec4(gl, p, "u_land_decayA", params.polity_land_decay[0..4].try_into().unwrap());
            set_vec4(gl, p, "u_land_decayB", params.polity_land_decay[4..8].try_into().unwrap());
            set_f32(gl, p, "u_compete", params.compete);
            set_f32(gl, p, "u_sea_coast_diff", params.sea_coastal_diff);
            set_f32(gl, p, "u_sea_ocean_diff", params.sea_ocean_diff);
            set_f32(gl, p, "u_sea_ice_diff", params.sea_ice_diff);
            set_vec4(gl, p, "u_sea_scaleA", params.polity_sea_scale[0..4].try_into().unwrap());
            set_vec4(gl, p, "u_sea_scaleB", params.polity_sea_scale[4..8].try_into().unwrap());
            set_vec4(gl, p, "u_sea_decayA", params.polity_sea_decay[0..4].try_into().unwrap());
            set_vec4(gl, p, "u_sea_decayB", params.polity_sea_decay[4..8].try_into().unwrap());
            set_f32(gl, p, "u_sea_compete", params.sea_compete);
            set_f32(gl, p, "u_src_target", params.source_target.min(FIELD_MAX));
            set_i32(gl, p, "u_suez_open", params.suez_open as i32);
            set_i32(gl, p, "u_panama_open", params.panama_open as i32);

            bind_tex(gl, 0, Some(self.terrain_tex));
            bind_tex(gl, 1, Some(self.meta_tex));
            for i in 0..4 {
                bind_tex(gl, 6 + i as u32, Some(self.src_field.tex[i]));
            }
            bind_tex(gl, 10, Some(self.infra_tex));

            for _ in 0..substeps {
                let next = 1 - self.cur;
                self.fields[next].bind_draw(gl);
                for i in 0..4 {
                    bind_tex(gl, 2 + i as u32, Some(self.fields[self.cur].tex[i]));
                }
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                self.cur = next;
                self.sim_days += params.dt as f64;
            }

            for unit in 0..11 {
                bind_tex(gl, unit, None);
            }
            saved.restore(gl);
        }
    }

    /// Restore both ping-pong states from a saved [`FieldSnapshot`] (typically
    /// the 240x120 readback stored in a `.field` sidecar): the snapshot is
    /// uploaded into temporary `GL_LINEAR` textures and drawn, bilinearly
    /// upsampled and masked to land / navigable water, into both 1440x720
    /// fp32 targets. Follow with a short [`GpuFieldSim::seed_burst`] settle so
    /// the terrain-shaped edges re-sharpen (the snapshot is max-pooled).
    pub fn seed_from_snapshot(&mut self, gl: &glow::Context, snap: &FieldSnapshot) -> Result<(), String> {
        let n = snap.width * snap.height;
        if n == 0 || snap.land.len() != n || snap.sea.len() != n {
            return Err(format!(
                "snapshot {}x{} has {} land / {} sea cells",
                snap.width,
                snap.height,
                snap.land.len(),
                snap.sea.len()
            ));
        }
        let planes = snap.attachment_bytes();
        unsafe {
            let saved = SavedGlState::capture(gl);
            let mut tex = Vec::with_capacity(4);
            for plane in &planes {
                match create_texture(
                    gl,
                    snap.width,
                    snap.height,
                    glow::RGBA8,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::LINEAR,
                    Some(plane),
                ) {
                    Ok(t) => tex.push(t),
                    Err(e) => {
                        for t in tex {
                            gl.delete_texture(t);
                        }
                        saved.restore(gl);
                        return Err(e);
                    }
                }
            }
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(self.seed_program));
            gl.bind_vertex_array(Some(self.vao));
            set_f32(gl, self.seed_program, "u_max", FIELD_MAX);
            for (i, &t) in tex.iter().enumerate() {
                bind_tex(gl, i as u32, Some(t));
            }
            bind_tex(gl, 4, Some(self.meta_tex));
            for target in &self.fields {
                target.bind_draw(gl);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            for unit in 0..5 {
                bind_tex(gl, unit, None);
            }
            for t in tex {
                gl.delete_texture(t);
            }
            saved.restore(gl);
        }
        self.cur = 0;
        self.sim_days = snap.sim_days;
        Ok(())
    }

    /// Bloom starting territories: `substeps` steps at a coarse `dt`.
    pub fn seed_burst(&mut self, gl: &glow::Context, params: &GpuSimParams, substeps: u32) {
        let mut burst = *params;
        burst.dt = params.dt.max(0.5);
        let days = self.sim_days;
        self.step(gl, &burst, substeps);
        self.sim_days = days;
    }

    /// Downsample the current fields to 240x120 and read them back to `out`.
    /// Synchronous (`glReadPixels` stalls on the GPU queue): call at a few Hz.
    pub fn readback_snapshot(&mut self, gl: &glow::Context, out: &mut FieldSnapshot) {
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            self.readback.bind_draw(gl);
            gl.use_program(Some(self.down_program));
            gl.bind_vertex_array(Some(self.vao));
            set_f32(gl, self.down_program, "u_inv_max", 1.0 / FIELD_MAX);
            for i in 0..4 {
                bind_tex(gl, i as u32, Some(self.fields[self.cur].tex[i]));
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            for i in 0..4 {
                bind_tex(gl, i, None);
            }

            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.readback.fbo));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            out.width = SNAP_W;
            out.height = SNAP_H;
            out.land.resize(SNAP_W * SNAP_H, [0.0; MAX_POLITIES]);
            out.sea.resize(SNAP_W * SNAP_H, [0.0; MAX_POLITIES]);
            let scale = FIELD_MAX / 255.0;
            for (att, &attachment) in DRAW_BUFFERS.iter().enumerate() {
                gl.read_buffer(attachment);
                gl.read_pixels(
                    0,
                    0,
                    SNAP_W as i32,
                    SNAP_H as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(&mut self.readback_buf),
                );
                let dst = if att < 2 { &mut out.land } else { &mut out.sea };
                let off = (att % 2) * 4;
                for (px, rgba) in dst.iter_mut().zip(self.readback_buf.chunks_exact(4)) {
                    for c in 0..4 {
                        px[off + c] = rgba[c] as f32 * scale;
                    }
                }
            }
            out.sim_days = self.sim_days;
            saved.restore(gl);
        }
    }

    /// Exact fp32 `(land, sea)` field values of raster pixel `(x, y)` (row 0 =
    /// north). Four 1-texel reads: cheap, but they sync the GPU queue, so call
    /// at a few Hz (debug inspector), not per substep.
    pub fn read_pixel(&self, gl: &glow::Context, x: usize, y: usize) -> ([f32; MAX_POLITIES], [f32; MAX_POLITIES]) {
        let (x, y) = (x.min(SIM_W - 1) as i32, y.min(SIM_H - 1) as i32);
        let mut land = [0.0; MAX_POLITIES];
        let mut sea = [0.0; MAX_POLITIES];
        let mut px = [0.0f32; 4];
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fields[self.cur].fbo));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            for (att, &attachment) in DRAW_BUFFERS.iter().enumerate() {
                gl.read_buffer(attachment);
                gl.read_pixels(
                    x,
                    y,
                    1,
                    1,
                    glow::RGBA,
                    glow::FLOAT,
                    glow::PixelPackData::Slice(bytemuck::cast_slice_mut(&mut px)),
                );
                let dst = if att < 2 { &mut land } else { &mut sea };
                let off = (att % 2) * 4;
                dst[off..off + 4].copy_from_slice(&px);
            }
            saved.restore(gl);
        }
        (land, sea)
    }

    /// Read the current fields back at full 1440x720 resolution (slow: for
    /// calibration and tests, not per frame).
    pub fn readback_full(&self, gl: &glow::Context) -> FieldSnapshot {
        let n = SIM_W * SIM_H;
        let mut out = FieldSnapshot {
            width: SIM_W,
            height: SIM_H,
            land: vec![[0.0; MAX_POLITIES]; n],
            sea: vec![[0.0; MAX_POLITIES]; n],
            sim_days: self.sim_days,
        };
        let mut buf = vec![0.0f32; n * 4];
        unsafe {
            let saved = SavedGlState::capture(gl);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fields[self.cur].fbo));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            for (att, &attachment) in DRAW_BUFFERS.iter().enumerate() {
                gl.read_buffer(attachment);
                gl.read_pixels(
                    0,
                    0,
                    SIM_W as i32,
                    SIM_H as i32,
                    glow::RGBA,
                    glow::FLOAT,
                    glow::PixelPackData::Slice(bytemuck::cast_slice_mut(&mut buf)),
                );
                let dst = if att < 2 { &mut out.land } else { &mut out.sea };
                let off = (att % 2) * 4;
                for (px, rgba) in dst.iter_mut().zip(buf.chunks_exact(4)) {
                    px[off..off + 4].copy_from_slice(rgba);
                }
            }
            saved.restore(gl);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Shaders
// ---------------------------------------------------------------------------

/// Attributeless full-screen triangle.
const FULLSCREEN_VERT_SHADER: &str = r#"#version 330 core
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

/// Instanced source splat: one quad per (source, u-shift) covering the 3-sigma
/// footprint in uv space; FB row 0 == v 0 == north.
const SPLAT_VERT_SHADER: &str = r#"#version 330 core
uniform sampler2D u_src;   // (2*MAX_SOURCES)x2: row0 (dir.xyz, radius), row1 (strength, polity, 0, 0)
uniform int u_base;

flat out vec4 v_src;
flat out vec4 v_meta;
out vec2 v_uv;

const float PI = 3.14159265358979;
const float TAU = 6.28318530717959;

void main() {
    int si = gl_InstanceID / 3;
    int shift = gl_InstanceID - si * 3 - 1;
    vec4 s = texelFetch(u_src, ivec2(u_base + si, 0), 0);
    vec4 m = texelFetch(u_src, ivec2(u_base + si, 1), 0);
    v_src = s;
    v_meta = m;

    vec3 d = normalize(s.xyz);
    float lat = asin(clamp(d.y, -1.0, 1.0));
    float lon = atan(d.x, d.z);
    float cu = (lon + PI) / TAU;
    float cv = (0.5 * PI - lat) / PI;
    float reach = 3.0 * s.w;                 // exp(-9) ~ 1e-4 at the quad edge
    float ev = reach / PI;
    float lat_hi = min(abs(lat) + reach, 0.5 * PI);
    float eu = reach / (TAU * max(cos(lat_hi), 1e-3));

    vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1)) * 2.0 - 1.0;
    vec2 uv;
    if (lat_hi > 1.45 || eu > 0.49) {
        // Polar cap / huge source: one full-longitude band, drawn once.
        if (shift != 0) {
            gl_Position = vec4(-4.0, -4.0, 0.0, 1.0);
            v_uv = vec2(0.0);
            return;
        }
        uv = vec2(corner.x * 0.5 + 0.5, cv + corner.y * ev);
    } else {
        uv = vec2(cu + float(shift) + corner.x * eu, cv + corner.y * ev);
    }
    v_uv = uv;
    gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const SPLAT_FRAG_SHADER: &str = r#"#version 330 core
flat in vec4 v_src;
flat in vec4 v_meta;
in vec2 v_uv;
uniform int u_kind;   // 0 land, 1 sea

layout(location = 0) out vec4 o_l03;
layout(location = 1) out vec4 o_l47;
layout(location = 2) out vec4 o_s03;
layout(location = 3) out vec4 o_s47;

const float PI = 3.14159265358979;
const float TAU = 6.28318530717959;

void main() {
    float lat = 0.5 * PI - v_uv.y * PI;
    float lon = v_uv.x * TAU - PI;            // unwrapped u is fine: sin/cos are periodic
    vec3 p = vec3(cos(lat) * sin(lon), sin(lat), cos(lat) * cos(lon));
    vec3 dd = p - normalize(v_src.xyz);       // chord: exact, no polar/antimeridian distortion
    float r = max(v_src.w, 1e-5);
    float g = exp(-dot(dd, dd) / (r * r)) * v_meta.x;
    if (g < 1e-5) discard;

    int pol = int(v_meta.y + 0.5);
    vec4 a = vec4(0.0);
    vec4 b = vec4(0.0);
    if (pol < 4) a[pol] = g; else b[pol - 4] = g;
    vec4 z = vec4(0.0);
    if (u_kind == 0) { o_l03 = a; o_l47 = b; o_s03 = z; o_s47 = z; }
    else             { o_l03 = z; o_l47 = z; o_s03 = a; o_s47 = b; }
}
"#;

/// The influence PDE. One invocation per 0.25 deg pixel.
const SIM_FRAG_SHADER: &str = r#"#version 330 core
uniform sampler2D u_terrain;   // R elev/6000, G arability, B land_cond, A ruggedness
uniform sampler2D u_meta;      // R water_class, G river_rank, BA flow (+127)/255 (NEAREST)
uniform sampler2D u_land03;
uniform sampler2D u_land47;
uniform sampler2D u_sea03;
uniform sampler2D u_sea47;
uniform sampler2D u_srcL03;
uniform sampler2D u_srcL47;
uniform sampler2D u_srcS03;
uniform sampler2D u_srcS47;
uniform sampler2D u_infra;     // R road/rail conductance weight (0..1)

uniform float u_dt;
uniform vec4 u_land_diffA;
uniform vec4 u_land_diffB;
uniform float u_barrier;
uniform float u_river_boost;
uniform float u_river_advect;
uniform float u_coastal_spill;
uniform float u_shelf_decay;
uniform vec4 u_land_decayA;
uniform vec4 u_land_decayB;
uniform float u_compete;
uniform float u_sea_coast_diff;
uniform float u_sea_ocean_diff;
uniform float u_sea_ice_diff;
uniform vec4 u_sea_scaleA;
uniform vec4 u_sea_scaleB;
uniform vec4 u_sea_decayA;
uniform vec4 u_sea_decayB;
uniform float u_sea_compete;
uniform float u_src_target;
uniform int u_suez_open;
uniform int u_panama_open;

layout(location = 0) out vec4 o_land03;
layout(location = 1) out vec4 o_land47;
layout(location = 2) out vec4 o_sea03;
layout(location = 3) out vec4 o_sea47;

const float PI = 3.14159265358979;
const float FIELD_MAX = 1.5;

// Effective classes (era-resolved): 0 land (incl. closed canal), 1 lake,
// 2 shelf/strait, 3 open ocean, 4 sea ice, 5 open canal.
struct Px {
    int cls;
    float elev;
    float arab;
    float cond;
    float rank;
    vec2 flow;
    float road;
};

Px fetch_px(ivec2 c) {
    vec4 t = texelFetch(u_terrain, c, 0);
    vec4 m = texelFetch(u_meta, c, 0);
    int wc = int(m.r * 255.0 + 0.5);
    Px p;
    p.elev = t.r * 6000.0;
    p.arab = t.g;
    p.cond = t.b;
    p.rank = m.g;
    p.flow = (m.ba * 255.0 - 127.0) / 127.0;
    p.road = texelFetch(u_infra, c, 0).r;
    p.cls = wc;
    if (wc == 5 || wc == 6) {
        bool open_ = (wc == 5) ? (u_suez_open != 0) : (u_panama_open != 0);
        if (open_) {
            p.cls = 5;
        } else {
            // A closed canal is an isthmus: ordinary passable lowland.
            p.cls = 0;
            p.cond = 0.55;
            p.arab = 0.25;
            p.elev = max(p.elev, 0.0);
        }
    }
    return p;
}

bool land_like(int cls) { return cls == 0; }
// 1 on desert / tundra, 0 on farmland.
float barren(float arab) { return 1.0 - smoothstep(0.02, 0.35, arab); }
bool shelf_like(int cls) { return cls == 2 || cls == 5; }

// Land-influence conductance from centre c to neighbour n (offset `off` in px,
// +x east, +y south).
float land_k(Px c, Px n, vec2 off) {
    if (land_like(c.cls) && land_like(n.cls)) {
        float step_m = abs(n.elev - c.elev);
        float k = min(c.cond, n.cond) * exp(-max(step_m - 140.0, 0.0) / u_barrier);
        // Only real arteries (rank >~ 0.45) act as highways; gorges still slow them.
        float rc = smoothstep(0.42, 0.95, c.rank);
        float rn = smoothstep(0.42, 0.95, n.rank);
        // A river oasis leaks little authority into the barren land beside it
        // (the Nile is a corridor, not a lamp in the Sahara).
        k *= 1.0 - 0.7 * abs(rc - rn) * barren(min(c.arab, n.arab));
        float rw = min(rc, rn);
        if (rw > 0.0) {
            float gorge = exp(-max(step_m - 140.0, 0.0) / (2.0 * u_barrier));
            k += u_river_boost * rw * gorge;
            // Upstream neighbour whose current points at us pours in faster.
            float along = dot(normalize(-off), n.flow);
            k += u_river_advect * smoothstep(0.42, 0.95, n.rank) * max(along, 0.0) * gorge;
        }
        // Built stone highways and railways carve high-conductance corridors across plains and passes.
        float road_w = min(c.road, n.road);
        if (road_w > 0.05) {
            float pass = exp(-max(step_m - 140.0, 0.0) / (u_barrier * (1.0 + 1.8 * road_w)));
            k += (1.1 + 1.4 * road_w) * road_w * pass;
        }
        return k;
    }
    bool c_ok = land_like(c.cls) || shelf_like(c.cls);
    bool n_ok = land_like(n.cls) || shelf_like(n.cls);
    if (c_ok && n_ok) {
        float cc = land_like(c.cls) ? c.cond : 1.0;
        float nc = land_like(n.cls) ? n.cond : 1.0;
        return u_coastal_spill * min(cc, nc);
    }
    return 0.0;   // ocean, lakes, ice: hard wall for land influence
}

float sea_d(int cls) {
    if (cls == 2 || cls == 5) return u_sea_coast_diff;
    if (cls == 3) return u_sea_ocean_diff;
    if (cls == 4) return u_sea_ice_diff;
    if (cls == 1) return 0.6 * u_sea_coast_diff;   // lakes: local flotillas
    return 0.0;
}

void main() {
    ivec2 size = textureSize(u_meta, 0);
    ivec2 c = ivec2(gl_FragCoord.xy);
    Px C = fetch_px(c);

    vec4 LA = texelFetch(u_land03, c, 0);
    vec4 LB = texelFetch(u_land47, c, 0);
    vec4 SA = texelFetch(u_sea03, c, 0);
    vec4 SB = texelFetch(u_sea47, c, 0);

    // Spherical metric: E-W pixel spacing shrinks with cos(lat).
    float lat = 0.5 * PI - (float(c.y) + 0.5) / float(size.y) * PI;
    float cl = max(cos(lat), 0.35);
    float w_ew = 1.0 / (cl * cl);
    float w_ns = 1.0;
    float w_dg = 1.41421356 / (cl * cl + 1.0);   // 0.7071 at the equator

    float sea_c = sea_d(C.cls);

    // Weighted neighbour sums (sum_j k_j * L_j) and total conductance.
    vec4 nbLA = vec4(0.0), nbLB = vec4(0.0), nbSA = vec4(0.0), nbSB = vec4(0.0);
    float sum_l = 0.0, sum_s = 0.0;

    for (int i = 0; i < 8; ++i) {
        ivec2 o;
        float wg;
        if (i == 0)      { o = ivec2( 1,  0); wg = w_ew; }
        else if (i == 1) { o = ivec2(-1,  0); wg = w_ew; }
        else if (i == 2) { o = ivec2( 0,  1); wg = w_ns; }
        else if (i == 3) { o = ivec2( 0, -1); wg = w_ns; }
        else if (i == 4) { o = ivec2( 1,  1); wg = w_dg; }
        else if (i == 5) { o = ivec2(-1,  1); wg = w_dg; }
        else if (i == 6) { o = ivec2( 1, -1); wg = w_dg; }
        else             { o = ivec2(-1, -1); wg = w_dg; }

        int ny = c.y + o.y;
        if (ny < 0 || ny >= size.y) continue;           // pole: no-flux
        ivec2 q = ivec2((c.x + o.x + size.x) % size.x, ny);
        Px N = fetch_px(q);

        float kl = wg * land_k(C, N, vec2(o));
        if (kl > 0.0) {
            nbLA += kl * texelFetch(u_land03, q, 0);
            nbLB += kl * texelFetch(u_land47, q, 0);
            sum_l += kl;
        }
        float ks = (sea_c > 0.0) ? wg * sqrt(sea_c * sea_d(N.cls)) : 0.0;
        if (ks > 0.0) {
            nbSA += ks * texelFetch(u_sea03, q, 0);
            nbSB += ks * texelFetch(u_sea47, q, 0);
            sum_s += ks;
        }
    }

    // ---- Land: diffusion + sources + decay + rivals, one semi-implicit update. ----
    bool is_land = land_like(C.cls);
    bool is_shelf = shelf_like(C.cls);
    if (is_land || is_shelf) {
        vec4 srcA = vec4(0.0), srcB = vec4(0.0);
        vec4 decA, decB;
        if (is_land) {
            srcA = texelFetch(u_srcL03, c, 0);
            srcB = texelFetch(u_srcL47, c, 0);
            // Barren, rough ground cannot sustain authority; fertile plains,
            // great rivers and built highways/railways can.
            float decay_fac = (0.45 + 2.4 * barren(C.arab)) * (1.45 - 0.6 * C.cond);
            decay_fac *= 1.0 - 0.6 * smoothstep(0.42, 0.95, C.rank);
            decay_fac *= 1.0 - 0.35 * C.road;
            decA = u_land_decayA * decay_fac;
            decB = u_land_decayB * decay_fac;
        } else {
            decA = vec4(u_shelf_decay);   // fades within 1-3 px offshore
            decB = vec4(u_shelf_decay);
        }
        vec4 dlA = u_land_diffA * sum_l;
        vec4 dlB = u_land_diffB * sum_l;
        float total = dot(LA, vec4(1.0)) + dot(LB, vec4(1.0));
        vec4 denA = 1.0 + u_dt * (dlA + srcA + decA + u_compete * (vec4(total) - LA));
        vec4 denB = 1.0 + u_dt * (dlB + srcB + decB + u_compete * (vec4(total) - LB));
        LA = (LA + u_dt * (u_land_diffA * nbLA + srcA * u_src_target)) / denA;
        LB = (LB + u_dt * (u_land_diffB * nbLB + srcB * u_src_target)) / denB;
        LA = clamp(LA, 0.0, FIELD_MAX);
        LB = clamp(LB, 0.0, FIELD_MAX);
    } else {
        LA = vec4(0.0);
        LB = vec4(0.0);
    }

    // ---- Sea control on navigable water. ----
    if (sea_c > 0.0) {
        vec4 srcA = texelFetch(u_srcS03, c, 0);
        vec4 srcB = texelFetch(u_srcS47, c, 0);
        float sea_fac = (C.cls == 3 ? 1.25 : 1.0);
        vec4 decA = u_sea_decayA * sea_fac;
        vec4 decB = u_sea_decayB * sea_fac;
        vec4 dsA = u_sea_scaleA * sum_s;
        vec4 dsB = u_sea_scaleB * sum_s;
        float total = dot(SA, vec4(1.0)) + dot(SB, vec4(1.0));
        vec4 denA = 1.0 + u_dt * (dsA + srcA + decA + u_sea_compete * (vec4(total) - SA));
        vec4 denB = 1.0 + u_dt * (dsB + srcB + decB + u_sea_compete * (vec4(total) - SB));
        SA = clamp((SA + u_dt * (u_sea_scaleA * nbSA + srcA * u_src_target)) / denA, 0.0, FIELD_MAX);
        SB = clamp((SB + u_dt * (u_sea_scaleB * nbSB + srcB * u_src_target)) / denB, 0.0, FIELD_MAX);
    } else {
        SA = vec4(0.0);
        SB = vec4(0.0);
    }

    o_land03 = LA;
    o_land47 = LB;
    o_sea03 = SA;
    o_sea47 = SB;
}
"#;

/// 6x6 block -> 1 px. Nine bilinear taps at texel-pair midpoints cover the
/// block exactly; we keep the per-channel max so coasts and thin corridors
/// survive the downsample. Output is `value / FIELD_MAX` in RGBA8.
const DOWNSAMPLE_FRAG_SHADER: &str = r#"#version 330 core
uniform sampler2D u_f0;
uniform sampler2D u_f1;
uniform sampler2D u_f2;
uniform sampler2D u_f3;
uniform float u_inv_max;

layout(location = 0) out vec4 o0;
layout(location = 1) out vec4 o1;
layout(location = 2) out vec4 o2;
layout(location = 3) out vec4 o3;

void main() {
    vec2 src = vec2(textureSize(u_f0, 0));
    vec2 base = floor(gl_FragCoord.xy) * 6.0;
    vec4 m0 = vec4(0.0), m1 = vec4(0.0), m2 = vec4(0.0), m3 = vec4(0.0);
    for (int j = 0; j < 3; ++j) {
        for (int i = 0; i < 3; ++i) {
            vec2 uv = (base + vec2(1.0 + 2.0 * float(i), 1.0 + 2.0 * float(j))) / src;
            m0 = max(m0, texture(u_f0, uv));
            m1 = max(m1, texture(u_f1, uv));
            m2 = max(m2, texture(u_f2, uv));
            m3 = max(m3, texture(u_f3, uv));
        }
    }
    o0 = clamp(m0 * u_inv_max, 0.0, 1.0);
    o1 = clamp(m1 * u_inv_max, 0.0, 1.0);
    o2 = clamp(m2 * u_inv_max, 0.0, 1.0);
    o3 = clamp(m3 * u_inv_max, 0.0, 1.0);
}
"#;

/// Bilinear upsample of a saved snapshot into the full-resolution fields,
/// masked so land influence never starts on open water and sea control never
/// starts on land (the PDE would zero those on its first pass anyway).
const SEED_FRAG_SHADER: &str = r#"#version 330 core
uniform sampler2D u_s0;
uniform sampler2D u_s1;
uniform sampler2D u_s2;
uniform sampler2D u_s3;
uniform sampler2D u_meta;
uniform float u_max;

layout(location = 0) out vec4 o0;
layout(location = 1) out vec4 o1;
layout(location = 2) out vec4 o2;
layout(location = 3) out vec4 o3;

void main() {
    ivec2 c = ivec2(gl_FragCoord.xy);
    vec2 uv = gl_FragCoord.xy / vec2(textureSize(u_meta, 0));
    int wc = int(texelFetch(u_meta, c, 0).r * 255.0 + 0.5);
    float land_ok = (wc == 1 || wc == 3 || wc == 4) ? 0.0 : 1.0;
    float sea_ok = (wc == 0) ? 0.0 : 1.0;
    o0 = texture(u_s0, uv) * u_max * land_ok;
    o1 = texture(u_s1, uv) * u_max * land_ok;
    o2 = texture(u_s2, uv) * u_max * sea_ok;
    o3 = texture(u_s3, uv) * u_max * sea_ok;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_snapshot_binary_round_trip() {
        let mut s = FieldSnapshot::new();
        s.sim_days = 123.25;
        for (i, px) in s.land.iter_mut().enumerate() {
            px[i % MAX_POLITIES] = (i % 97) as f32 / 96.0 * FIELD_MAX;
        }
        for (i, px) in s.sea.iter_mut().enumerate() {
            px[(i + 3) % MAX_POLITIES] = (i % 53) as f32 / 52.0;
        }
        let bytes = s.to_bytes();
        assert_eq!(&bytes[..8], FIELD_SNAPSHOT_MAGIC);
        assert_eq!(bytes.len(), 24 + SNAP_W * SNAP_H * MAX_POLITIES * 2);
        assert!(bytes.len() < 470_000);
        let r = FieldSnapshot::from_bytes(&bytes).unwrap();
        assert_eq!((r.width, r.height, r.sim_days), (SNAP_W, SNAP_H, 123.25));
        let tol = FIELD_MAX / 255.0 * 0.51;
        for (a, b) in s.land.iter().zip(&r.land).chain(s.sea.iter().zip(&r.sea)) {
            for k in 0..MAX_POLITIES {
                assert!((a[k] - b[k]).abs() <= tol, "{} vs {}", a[k], b[k]);
            }
        }
        // Corruption is rejected, not mis-read.
        assert!(FieldSnapshot::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        assert!(FieldSnapshot::from_bytes(b"NFRC0001xxxxxxxxxxxxxxxx").is_err());
    }

    #[test]
    fn seed_attachment_planes_pack_polities() {
        let mut s = FieldSnapshot::new();
        s.land[5][6] = FIELD_MAX;
        s.sea[7][1] = FIELD_MAX * 0.5;
        let planes = s.attachment_bytes();
        assert!(planes.iter().all(|p| p.len() == SNAP_W * SNAP_H * 4));
        assert_eq!(planes[1][5 * 4 + 2], 255); // land polity 6 -> attachment 1, channel 2
        assert_eq!(planes[2][7 * 4 + 1], 128); // sea polity 1 -> attachment 2, channel 1
        assert_eq!(planes[0].iter().map(|&b| b as u32).sum::<u32>(), 0);
    }

    #[test]
    fn params_follow_era_rules() {
        let a = GpuSimParams::from_era(Era::Ancient, 0.25);
        let n = GpuSimParams::from_era(Era::Napoleonic, 0.25);
        let r = GpuSimParams::from_era(Era::Rail, 0.25);
        let m = GpuSimParams::from_era(Era::Modern, 0.25);
        assert!(a.sea_ocean_diff < 0.25 * n.sea_ocean_diff);
        assert!(a.mountain_barrier_m < r.mountain_barrier_m);
        assert!(!n.suez_open && r.suez_open && m.suez_open);
        assert!(!r.panama_open && m.panama_open);
        assert_eq!(r.sea_ice_diff, 0.0);
        assert!(m.sea_ice_diff > 0.0 && m.sea_ice_diff < m.sea_ocean_diff);
        assert!(a.source_target < FIELD_MAX);
    }

    #[test]
    fn snapshot_sampling_and_dominance() {
        let mut s = FieldSnapshot::new();
        // Uniform polity 2 everywhere, polity 5 weaker.
        for px in s.land.iter_mut() {
            px[2] = 0.9;
            px[5] = 0.5;
        }
        let v = s.sample_land(0.3, -2.0);
        assert!((v[2] - 0.9).abs() < 1e-6 && (v[5] - 0.5).abs() < 1e-6);
        let (w, wv, ru) = s.dominant_land(0.3, -2.0).unwrap();
        assert_eq!(w, 2);
        assert!((wv - 0.9).abs() < 1e-6 && (ru - 0.5).abs() < 1e-6);
        assert!(s.dominant_sea(0.3, -2.0).is_none());

        // Bilinear interpolation wraps across the antimeridian.
        let mut s = FieldSnapshot::new();
        let y = SNAP_H / 2;
        s.sea[y * SNAP_W + SNAP_W - 1][0] = 1.0;
        let (lat, _) = crate::continuum::uv_to_latlon(0.5, (y as f32 + 0.5) / SNAP_H as f32);
        let east_edge = s.sample_sea(lat, std::f32::consts::PI - 1e-4)[0];
        let west_edge = s.sample_sea(lat, -std::f32::consts::PI + 1e-4)[0];
        assert!((east_edge - 0.5).abs() < 0.01, "{east_edge}");
        assert!((west_edge - 0.5).abs() < 0.01, "{west_edge}");
    }

    #[test]
    fn dominant_handles_ties_and_absence() {
        assert!(FieldSnapshot::dominant(&[0.0; 8]).is_none());
        let (w, a, b) = FieldSnapshot::dominant(&[0.1, 0.3, 0.3, 0.0, 0.0, 0.0, 0.0, 0.2]).unwrap();
        assert_eq!(w, 1);
        assert_eq!((a, b), (0.3, 0.3));
    }
}
