use crate::world::{latlon_to_unit, unit_to_latlon, Polyline, World};
use bytemuck::{Pod, Zeroable};
use eframe::glow::{self, HasContext};
use glam::{Mat4, Vec3, Vec4};
use h3o::CellIndex;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StaticVertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LineVertex {
    pos: [f32; 3],
    color: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub lat: f32,      // radians, [-1.48, 1.48]
    pub lon: f32,      // radians
    pub distance: f32, // distance from globe center, [1.14, 3.6]
    pub fov_y: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            // Start centered on Europe / Mediterranean / Middle East (Napoleon's theater!)
            lat: 38.0_f32.to_radians(),
            lon: 18.0_f32.to_radians(),
            distance: 2.05,
            fov_y: 42.0_f32.to_radians(),
        }
    }
}

impl Camera {
    pub fn eye(&self) -> Vec3 {
        latlon_to_unit(self.lat, self.lon) * self.distance
    }

    pub fn view_matrix(&self) -> Mat4 {
        let eye = self.eye();
        Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Y)
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_rh_gl(self.fov_y, aspect.max(0.1), 0.02, 20.0)
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.proj_matrix(aspect) * self.view_matrix()
    }

    pub fn orbit_drag(&mut self, dx_px: f32, dy_px: f32, viewport_h: f32) {
        // Scale angular speed with altitude above surface so zooming in stays silky smooth
        let alt = (self.distance - 1.0).max(0.08);
        let sens = (alt * 2.1) / viewport_h.max(200.0);
        self.lon -= dx_px * sens;
        self.lat = (self.lat + dy_px * sens).clamp(-1.48, 1.48);
        if self.lon > std::f32::consts::PI {
            self.lon -= std::f32::consts::TAU;
        } else if self.lon < -std::f32::consts::PI {
            self.lon += std::f32::consts::TAU;
        }
    }

    pub fn zoom(&mut self, scroll_delta: f32) {
        let alt = (self.distance - 1.0).max(0.05);
        let factor = (-scroll_delta * 0.0022).exp();
        let next_alt = (alt * factor).clamp(0.12, 2.8);
        self.distance = 1.0 + next_alt;
    }

    /// Raycast screen NDC `(-1..1, -1..1)` onto the unit sphere and return `(lat_rad, lon_rad)`.
    pub fn pick_sphere(&self, ndc_x: f32, ndc_y: f32, aspect: f32) -> Option<(f32, f32)> {
        let inv_vp = self.view_proj(aspect).inverse();
        let near4 = inv_vp * Vec4::new(ndc_x, ndc_y, -1.0, 1.0);
        let far4 = inv_vp * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
        let near = near4.truncate() / near4.w;
        let far = far4.truncate() / far4.w;
        let dir = (far - near).normalize();
        let orig = self.eye();

        // Intersect ray with sphere of radius 1.005
        let r = 1.005_f32;
        let b = orig.dot(dir);
        let c = orig.dot(orig) - r * r;
        let disc = b * b - c;
        if disc < 0.0 {
            return None;
        }
        let t = -b - disc.sqrt();
        if t < 0.0 {
            return None;
        }
        let hit = orig + dir * t;
        Some(unit_to_latlon(hit))
    }

    /// Project a 3D point on the globe into screen coordinates if facing the camera.
    pub fn project_to_screen(&self, pos: Vec3, rect: eframe::egui::Rect) -> Option<eframe::egui::Pos2> {
        let eye = self.eye();
        // Cull back hemisphere cleanly
        let to_eye = (eye - pos).normalize();
        if pos.normalize().dot(to_eye) < 0.12 {
            return None;
        }
        let aspect = rect.width() / rect.height().max(1.0);
        let clip = self.view_proj(aspect) * Vec4::new(pos.x, pos.y, pos.z, 1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.x < -1.05 || ndc.x > 1.05 || ndc.y < -1.05 || ndc.y > 1.05 {
            return None;
        }
        let sx = rect.left() + (ndc.x * 0.5 + 0.5) * rect.width();
        let sy = rect.top() + (0.5 - ndc.y * 0.5) * rect.height();
        Some(eframe::egui::pos2(sx, sy))
    }
}

#[inline]
pub fn cell_surface_radius(is_land: bool, elev_m: f32) -> f32 {
    if !is_land {
        1.0
    } else {
        1.002 + (elev_m.clamp(0.0, 6500.0) / 6500.0) * 0.028
    }
}

pub struct GlobeRenderer {
    hex_program: glow::Program,
    hex_vao: glow::VertexArray,
    _hex_static_vbo: glow::Buffer,
    hex_color_vbo: glow::Buffer,
    _hex_ebo: glow::Buffer,
    hex_index_count: i32,
    /// Start vertex & vertex count in the hex mesh per cell index, for fast color updates.
    cell_vert_ranges: Vec<(u32, u16)>,
    total_hex_verts: usize,
    color_staging: Vec<[f32; 3]>,

    line_program: glow::Program,
    line_vao: glow::VertexArray,
    coast_vbo: glow::Buffer,
    coast_verts: i32,
    river_vbo: glow::Buffer,
    river_verts: i32,
    border_vbo: glow::Buffer,
    border_verts: i32,
    route_vbo: glow::Buffer,
    route_verts: i32,
    route_capacity: usize,
}

impl GlobeRenderer {
    pub fn new(gl: &glow::Context, world: &World) -> Result<Self, String> {
        let hex_program = compile_program(gl, HEX_VERT_SHADER, HEX_FRAG_SHADER)?;
        let line_program = compile_program(gl, LINE_VERT_SHADER, LINE_FRAG_SHADER)?;

        // Precompute terrain-perturbed cell normals for crisp cartographic hillshading
        let n_cells = world.cells.len();
        let mut cell_radii = vec![1.0_f32; n_cells];
        let mut cell_normals = vec![Vec3::Y; n_cells];

        for (i, c) in world.cells.iter().enumerate() {
            cell_radii[i] = cell_surface_radius(c.is_land(), c.elev_m);
        }

        for (i, c) in world.cells.iter().enumerate() {
            let up = c.unit_pos();
            if !c.is_land() {
                cell_normals[i] = up;
                continue;
            }
            let r_i = cell_radii[i];
            let mut grad = Vec3::ZERO;
            for edge in world.edges_of(i) {
                let j = edge.to as usize;
                let dir = world.cells[j].unit_pos() - up;
                // Project onto tangent plane
                let tang = dir - up * dir.dot(up);
                let len = tang.length();
                if len > 1e-4 {
                    let dr = cell_radii[j] - r_i;
                    grad += (tang / len) * (dr / len);
                }
            }
            // Exaggerate hillshading slightly so mountain ranges read unmistakably
            cell_normals[i] = (up - grad * 1.15).normalize();
        }

        // Build triangulated H3 hex mesh
        let mut static_verts: Vec<StaticVertex> = Vec::with_capacity(n_cells * 7);
        let mut indices: Vec<u32> = Vec::with_capacity(n_cells * 18);
        let mut cell_vert_ranges: Vec<(u32, u16)> = Vec::with_capacity(n_cells);

        for (i, cell) in world.cells.iter().enumerate() {
            let start = static_verts.len() as u32;
            let r = cell_radii[i];
            let normal = cell_normals[i];
            let center = cell.unit_pos() * r;

            static_verts.push(StaticVertex {
                pos: center.to_array(),
                normal: normal.to_array(),
            });

            let h3_cell = CellIndex::try_from(cell.h3_index)
                .map_err(|e| format!("Invalid H3 cell {}: {e}", cell.h3_index))?;
            let boundary = h3_cell.boundary();
            let k = boundary.len();

            // Slight shrink (0.992) keeps subtle crisp cell seams on close zoom without gaps
            for ll in boundary.iter() {
                let p = latlon_to_unit(ll.lat_radians() as f32, ll.lng_radians() as f32) * r;
                let blended = center.lerp(p, 0.996).normalize() * r;
                static_verts.push(StaticVertex {
                    pos: blended.to_array(),
                    normal: normal.to_array(),
                });
            }

            // Ensure outward CCW winding from the outside of the sphere
            let c_idx = start;
            let v1 = Vec3::from_array(static_verts[(start + 1) as usize].pos);
            let v2 = Vec3::from_array(static_verts[(start + 2) as usize].pos);
            let flip = (v1 - center).cross(v2 - center).dot(center) < 0.0;

            for s in 0..k {
                let a = start + 1 + s as u32;
                let b = start + 1 + ((s + 1) % k) as u32;
                if flip {
                    indices.push(c_idx);
                    indices.push(b);
                    indices.push(a);
                } else {
                    indices.push(c_idx);
                    indices.push(a);
                    indices.push(b);
                }
            }

            cell_vert_ranges.push((start, (1 + k) as u16));
        }

        let total_hex_verts = static_verts.len();
        let color_staging = vec![[0.2, 0.25, 0.35]; total_hex_verts];

        // Build static line overlays elevated cleanly above local terrain relief
        let coast_data = build_polyline_verts(world, &world.overlays.coastlines, [0.85, 0.90, 0.96, 0.42], 0.004);
        let river_data = build_polyline_verts(world, &world.overlays.rivers, [0.30, 0.78, 1.00, 0.78], 0.0055);
        let border_data = build_polyline_verts(world, &world.overlays.borders, [0.98, 0.74, 0.32, 0.72], 0.0065);

        unsafe {
            let hex_vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(hex_vao));

            let hex_static_vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(hex_static_vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&static_verts),
                glow::STATIC_DRAW,
            );
            let stride = std::mem::size_of::<StaticVertex>() as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, stride, 12);

            let hex_color_vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(hex_color_vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&color_staging),
                glow::DYNAMIC_DRAW,
            );
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 3, glow::FLOAT, false, 12, 0);

            let hex_ebo = gl.create_buffer()?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(hex_ebo));
            gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                bytemuck::cast_slice(&indices),
                glow::STATIC_DRAW,
            );

            // Line VAO (shared vertex format across line VBOs)
            let line_vao = gl.create_vertex_array()?;
            let coast_vbo = upload_line_buffer(gl, &coast_data)?;
            let river_vbo = upload_line_buffer(gl, &river_data)?;
            let border_vbo = upload_line_buffer(gl, &border_data)?;

            let route_capacity = 4096;
            let route_vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(route_vbo));
            gl.buffer_data_size(
                glow::ARRAY_BUFFER,
                (route_capacity * std::mem::size_of::<LineVertex>()) as i32,
                glow::DYNAMIC_DRAW,
            );

            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            Ok(Self {
                hex_program,
                hex_vao,
                _hex_static_vbo: hex_static_vbo,
                hex_color_vbo,
                _hex_ebo: hex_ebo,
                hex_index_count: indices.len() as i32,
                cell_vert_ranges,
                total_hex_verts,
                color_staging,
                line_program,
                line_vao,
                coast_vbo,
                coast_verts: coast_data.len() as i32,
                river_vbo,
                river_verts: river_data.len() as i32,
                border_vbo,
                border_verts: border_data.len() as i32,
                route_vbo,
                route_verts: 0,
                route_capacity,
            })
        }
    }

    pub fn update_cell_colors(&mut self, gl: &glow::Context, cell_colors: &[[f32; 3]]) {
        for (i, &(start, count)) in self.cell_vert_ranges.iter().enumerate() {
            let col = cell_colors[i];
            let s = start as usize;
            let e = (s + count as usize).min(self.total_hex_verts);
            for dst in &mut self.color_staging[s..e] {
                *dst = col;
            }
        }
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.hex_color_vbo));
            gl.buffer_sub_data_u8_slice(
                glow::ARRAY_BUFFER,
                0,
                bytemuck::cast_slice(&self.color_staging),
            );
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
    }

    pub fn update_colored_paths(
        &mut self,
        gl: &glow::Context,
        world: &World,
        paths: &[(&[usize], Option<[f32; 4]>)],
    ) {
        let total_pts: usize = paths.iter().map(|(p, _)| p.len()).sum();
        if total_pts < 2 {
            self.route_verts = 0;
            return;
        }
        let mut verts: Vec<LineVertex> = Vec::with_capacity(total_pts * 4);
        for &(route_cells, fixed_col) in paths {
            if route_cells.len() < 2 {
                continue;
            }
            for pair in route_cells.windows(2) {
                let a = &world.cells[pair[0]];
                let b = &world.cells[pair[1]];
                let ra = cell_surface_radius(a.is_land(), a.elev_m) + 0.012;
                let rb = cell_surface_radius(b.is_land(), b.elev_m) + 0.012;
                let pa = a.unit_pos() * ra;
                let pb = b.unit_pos() * rb;

                let col = fixed_col.unwrap_or_else(|| {
                    if !a.is_land() && !b.is_land() {
                        [0.25, 0.95, 1.0, 1.0]
                    } else if a.river_rank > 0 && b.river_rank > 0 {
                        [0.50, 1.0, 0.80, 1.0]
                    } else {
                        [1.0, 0.82, 0.25, 1.0]
                    }
                });

                let mid = (pa + pb).normalize() * (0.5 * (ra + rb) + 0.002);
                verts.push(LineVertex { pos: pa.to_array(), color: col });
                verts.push(LineVertex { pos: mid.to_array(), color: col });
                verts.push(LineVertex { pos: mid.to_array(), color: col });
                verts.push(LineVertex { pos: pb.to_array(), color: col });
            }
        }

        if verts.len() > self.route_capacity {
            self.route_capacity = verts.len().next_power_of_two();
            unsafe {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.route_vbo));
                gl.buffer_data_size(
                    glow::ARRAY_BUFFER,
                    (self.route_capacity * std::mem::size_of::<LineVertex>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            }
        }
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.route_vbo));
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytemuck::cast_slice(&verts));
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
        self.route_verts = verts.len() as i32;
    }

    pub fn paint(
        &self,
        gl: &glow::Context,
        camera: &Camera,
        aspect: f32,
        show_coasts: bool,
        show_rivers: bool,
        show_borders: bool,
    ) {
        let vp = camera.view_proj(aspect);
        let eye = camera.eye();
        // Sun slightly offset from viewer so relief hillshading always pops clearly
        let sun_dir = (eye.normalize() + Vec3::new(0.45, 0.55, 0.25)).normalize();

        unsafe {
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::BACK);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);

            // 1. Hex globe surface
            gl.use_program(Some(self.hex_program));
            if let Some(loc) = gl.get_uniform_location(self.hex_program, "u_vp") {
                gl.uniform_matrix_4_f32_slice(Some(&loc), false, vp.as_ref());
            }
            if let Some(loc) = gl.get_uniform_location(self.hex_program, "u_eye") {
                gl.uniform_3_f32(Some(&loc), eye.x, eye.y, eye.z);
            }
            if let Some(loc) = gl.get_uniform_location(self.hex_program, "u_sun") {
                gl.uniform_3_f32(Some(&loc), sun_dir.x, sun_dir.y, sun_dir.z);
            }

            gl.bind_vertex_array(Some(self.hex_vao));
            gl.draw_elements(glow::TRIANGLES, self.hex_index_count, glow::UNSIGNED_INT, 0);

            // 2. Vector line overlays
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(self.line_program));
            if let Some(loc) = gl.get_uniform_location(self.line_program, "u_vp") {
                gl.uniform_matrix_4_f32_slice(Some(&loc), false, vp.as_ref());
            }
            gl.bind_vertex_array(Some(self.line_vao));

            if show_coasts && self.coast_verts > 0 {
                draw_line_vbo(gl, self.coast_vbo, self.coast_verts, 1.0);
            }
            if show_rivers && self.river_verts > 0 {
                draw_line_vbo(gl, self.river_vbo, self.river_verts, 1.5);
            }
            if show_borders && self.border_verts > 0 {
                draw_line_vbo(gl, self.border_vbo, self.border_verts, 1.4);
            }
            if self.route_verts > 0 {
                draw_line_vbo(gl, self.route_vbo, self.route_verts, 2.5);
            }

            // Restore clean GL state for egui
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
        }
    }
}

unsafe fn draw_line_vbo(gl: &glow::Context, vbo: glow::Buffer, count: i32, width: f32) {
    gl.line_width(width);
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    let stride = std::mem::size_of::<LineVertex>() as i32;
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
    gl.enable_vertex_attrib_array(1);
    gl.vertex_attrib_pointer_f32(1, 4, glow::FLOAT, false, stride, 12);
    gl.draw_arrays(glow::LINES, 0, count);
}

unsafe fn upload_line_buffer(gl: &glow::Context, data: &[LineVertex]) -> Result<glow::Buffer, String> {
    let vbo = gl.create_buffer()?;
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(data), glow::STATIC_DRAW);
    Ok(vbo)
}

fn build_polyline_verts(
    world: &World,
    lines: &[Polyline],
    base_color: [f32; 4],
    lift: f32,
) -> Vec<LineVertex> {
    let mut out = Vec::new();
    for line in lines {
        let alpha_scale = (0.55 + 0.10 * (line.rank as f32)).min(1.0);
        let col = [base_color[0], base_color[1], base_color[2], base_color[3] * alpha_scale];
        let mut pts3 = Vec::with_capacity(line.points.len());
        for &(lat, lon) in &line.points {
            let r = world
                .pick_latlon(lat, lon)
                .map(|idx| {
                    let c = &world.cells[idx];
                    cell_surface_radius(c.is_land(), c.elev_m)
                })
                .unwrap_or(1.003);
            pts3.push(latlon_to_unit(lat, lon) * (r + lift));
        }
        for pair in pts3.windows(2) {
            // Skip antimeridian wrap artifacts if any segment spans huge chord
            if pair[0].distance_squared(pair[1]) > 0.25 {
                continue;
            }
            out.push(LineVertex { pos: pair[0].to_array(), color: col });
            out.push(LineVertex { pos: pair[1].to_array(), color: col });
        }
    }
    out
}

fn compile_program(gl: &glow::Context, vert_src: &str, frag_src: &str) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let vs = gl.create_shader(glow::VERTEX_SHADER)?;
        gl.shader_source(vs, vert_src);
        gl.compile_shader(vs);
        if !gl.get_shader_compile_status(vs) {
            return Err(format!("Vertex shader error: {}", gl.get_shader_info_log(vs)));
        }

        let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
        gl.shader_source(fs, frag_src);
        gl.compile_shader(fs);
        if !gl.get_shader_compile_status(fs) {
            return Err(format!("Fragment shader error: {}", gl.get_shader_info_log(fs)));
        }

        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!("Shader link error: {}", gl.get_program_info_log(program)));
        }

        gl.detach_shader(program, vs);
        gl.detach_shader(program, fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        Ok(program)
    }
}

const HEX_VERT_SHADER: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec3 a_color;

uniform mat4 u_vp;

out vec3 v_pos;
out vec3 v_normal;
out vec3 v_color;

void main() {
    v_pos = a_pos;
    v_normal = a_normal;
    v_color = a_color;
    gl_Position = u_vp * vec4(a_pos, 1.0);
}
"#;

const HEX_FRAG_SHADER: &str = r#"#version 330 core
in vec3 v_pos;
in vec3 v_normal;
in vec3 v_color;

uniform vec3 u_eye;
uniform vec3 u_sun;

out vec4 f_color;

void main() {
    vec3 N = normalize(v_normal);
    vec3 V = normalize(u_eye - v_pos);
    vec3 L = normalize(u_sun);

    float ndl = max(dot(N, L), 0.0);
    float light = 0.42 + 0.68 * ndl;

    // Subtle atmospheric horizon rim glow
    vec3 sphere_n = normalize(v_pos);
    float rim = pow(1.0 - max(dot(sphere_n, V), 0.0), 3.4);
    vec3 atmo = vec3(0.28, 0.56, 0.92) * rim * 0.42;

    vec3 col = v_color * light + atmo;
    f_color = vec4(col, 1.0);
}
"#;

const LINE_VERT_SHADER: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec4 a_color;

uniform mat4 u_vp;

out vec4 v_color;

void main() {
    v_color = a_color;
    gl_Position = u_vp * vec4(a_pos, 1.0);
}
"#;

const LINE_FRAG_SHADER: &str = r#"#version 330 core
in vec4 v_color;
out vec4 f_color;

void main() {
    f_color = v_color;
}
"#;
