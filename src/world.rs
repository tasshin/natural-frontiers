use glam::Vec3;
use h3o::{CellIndex, LatLng, Resolution};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const FLAG_LAND: u8 = 1 << 0;
pub const FLAG_COASTAL: u8 = 1 << 1;
pub const FLAG_ARID: u8 = 1 << 4;
pub const FLAG_ICE: u8 = 1 << 5;

pub const BIOME_DEEP_OCEAN: u8 = 0;
pub const BIOME_SHALLOW_SEA: u8 = 1;
pub const BIOME_LAKE: u8 = 2;
pub const BIOME_FERTILE: u8 = 3;
pub const BIOME_TEMPERATE: u8 = 4;
pub const BIOME_STEPPE: u8 = 5;
pub const BIOME_DESERT: u8 = 6;
pub const BIOME_MOUNTAIN: u8 = 7;
pub const BIOME_TUNDRA_ICE: u8 = 8;

pub const EDGE_LAND: u8 = 0;
pub const EDGE_RIVER_DOWN: u8 = 1;
pub const EDGE_RIVER_UP: u8 = 2;
pub const EDGE_COASTAL_SEA: u8 = 3;
pub const EDGE_OPEN_OCEAN: u8 = 4;
pub const EDGE_EMBARK: u8 = 5;
pub const EDGE_DISEMBARK: u8 = 6;
pub const EDGE_STRAIT_WATER: u8 = 7;
pub const EDGE_CANAL_SUEZ: u8 = 8;
pub const EDGE_CANAL_PANAMA: u8 = 9;
pub const EDGE_STRAIT_FERRY: u8 = 10;

pub const EDGE_FLAG_ICE_SEA: u8 = 1 << 0;

#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub h3_index: u64,
    pub lat_rad: f32,
    pub lon_rad: f32,
    pub elev_m: f32,
    pub rugged_m: f32,
    pub arability: f32,
    pub flags: u8,
    pub river_rank: u8,
    pub biome: u8,
}

impl Cell {
    #[inline]
    pub fn is_land(&self) -> bool {
        (self.flags & FLAG_LAND) != 0
    }
    #[inline]
    pub fn is_coastal(&self) -> bool {
        (self.flags & FLAG_COASTAL) != 0
    }
    #[inline]
    pub fn is_arid(&self) -> bool {
        (self.flags & FLAG_ARID) != 0
    }
    #[inline]
    pub fn is_ice(&self) -> bool {
        (self.flags & FLAG_ICE) != 0
    }
    #[inline]
    pub fn unit_pos(&self) -> Vec3 {
        latlon_to_unit(self.lat_rad, self.lon_rad)
    }
    pub fn biome_name(&self) -> &'static str {
        match self.biome {
            BIOME_DEEP_OCEAN => "Deep Ocean",
            BIOME_SHALLOW_SEA => "Coastal Shelf",
            BIOME_LAKE => "Inland Sea / Lake",
            BIOME_FERTILE => "Fertile Basin",
            BIOME_TEMPERATE => "Temperate Plain / Forest",
            BIOME_STEPPE => "Steppe / Savanna",
            BIOME_DESERT => "Arid / Desert",
            BIOME_MOUNTAIN => "Highlands / Mountains",
            BIOME_TUNDRA_ICE => "Tundra / Ice",
            _ => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub to: u32,
    pub distance_km: f32,
    pub climb_m: f32,
    pub kind: u8,
    pub river_rank: u8,
    pub flags: u8,
}

pub struct Polyline {
    pub rank: u8,
    pub points: Vec<(f32, f32)>, // (lat_rad, lon_rad)
}

pub struct City {
    pub name: String,
    pub lat_rad: f32,
    pub lon_rad: f32,
    pub pop_rank: u8,
    pub cell_idx: Option<usize>,
}

pub struct Overlays {
    pub coastlines: Vec<Polyline>,
    pub rivers: Vec<Polyline>,
    pub borders: Vec<Polyline>,
    pub cities: Vec<City>,
}

pub struct World {
    pub cells: Vec<Cell>,
    pub edge_offsets: Vec<u32>,
    pub edges: Vec<Edge>,
    pub h3_to_idx: HashMap<u64, usize>,
    pub overlays: Overlays,
}

impl World {
    pub fn load(world_path: &Path, overlays_path: &Path) -> Result<Self, String> {
        let data = fs::read(world_path)
            .map_err(|e| format!("Failed reading {}: {e}", world_path.display()))?;
        let mut cursor = 0usize;
        let read_bytes = |c: &mut usize, n: usize| -> Result<&[u8], String> {
            if *c + n > data.len() {
                return Err("Unexpected EOF in world.bin".into());
            }
            let s = &data[*c..*c + n];
            *c += n;
            Ok(s)
        };

        let magic = read_bytes(&mut cursor, 8)?;
        if magic != b"NFRW0001" {
            return Err("Invalid magic in world.bin".into());
        }
        let cell_count = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;
        let edge_count = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;

        let mut cells = Vec::with_capacity(cell_count);
        let mut h3_to_idx = HashMap::with_capacity(cell_count);
        for i in 0..cell_count {
            let b = read_bytes(&mut cursor, 32)?;
            let h3_index = u64::from_le_bytes(b[0..8].try_into().unwrap());
            let lat_rad = f32::from_le_bytes(b[8..12].try_into().unwrap());
            let lon_rad = f32::from_le_bytes(b[12..16].try_into().unwrap());
            let elev_m = f32::from_le_bytes(b[16..20].try_into().unwrap());
            let rugged_m = f32::from_le_bytes(b[20..24].try_into().unwrap());
            let arability = f32::from_le_bytes(b[24..28].try_into().unwrap());
            let flags = b[28];
            let river_rank = b[29];
            let biome = b[30];
            h3_to_idx.insert(h3_index, i);
            cells.push(Cell {
                h3_index,
                lat_rad,
                lon_rad,
                elev_m,
                rugged_m,
                arability,
                flags,
                river_rank,
                biome,
            });
        }

        let mut edge_offsets = Vec::with_capacity(cell_count + 1);
        for _ in 0..=cell_count {
            let v = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap());
            edge_offsets.push(v);
        }

        let mut edges = Vec::with_capacity(edge_count);
        for _ in 0..edge_count {
            let b = read_bytes(&mut cursor, 16)?;
            edges.push(Edge {
                to: u32::from_le_bytes(b[0..4].try_into().unwrap()),
                distance_km: f32::from_le_bytes(b[4..8].try_into().unwrap()),
                climb_m: f32::from_le_bytes(b[8..12].try_into().unwrap()),
                kind: b[12],
                river_rank: b[13],
                flags: b[14],
            });
        }

        let overlays = load_overlays(overlays_path, &h3_to_idx)?;
        Ok(Self {
            cells,
            edge_offsets,
            edges,
            h3_to_idx,
            overlays,
        })
    }

    #[inline]
    pub fn edges_of(&self, cell_idx: usize) -> &[Edge] {
        let start = self.edge_offsets[cell_idx] as usize;
        let end = self.edge_offsets[cell_idx + 1] as usize;
        &self.edges[start..end]
    }

    pub fn pick_latlon(&self, lat_rad: f32, lon_rad: f32) -> Option<usize> {
        let ll = LatLng::from_radians(lat_rad as f64, lon_rad as f64).ok()?;
        let cell: CellIndex = ll.to_cell(Resolution::Three);
        self.h3_to_idx.get(&u64::from(cell)).copied()
    }

    pub fn nearest_city(&self, lat_rad: f32, lon_rad: f32, max_km: f32) -> Option<(&City, f32)> {
        let p = latlon_to_unit(lat_rad, lon_rad);
        let mut best: Option<(&City, f32)> = None;
        for city in &self.overlays.cities {
            let cp = latlon_to_unit(city.lat_rad, city.lon_rad);
            let angle = p.dot(cp).clamp(-1.0, 1.0).acos();
            let dist_km = angle * 6371.0;
            if dist_km <= max_km && best.map_or(true, |(_, bd)| dist_km < bd) {
                best = Some((city, dist_km));
            }
        }
        best
    }
}

fn load_overlays(path: &Path, h3_to_idx: &HashMap<u64, usize>) -> Result<Overlays, String> {
    let data = fs::read(path).map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    let mut cursor = 0usize;
    let read_bytes = |c: &mut usize, n: usize| -> Result<&[u8], String> {
        if *c + n > data.len() {
            return Err("Unexpected EOF in overlays.bin".into());
        }
        let s = &data[*c..*c + n];
        *c += n;
        Ok(s)
    };

    if read_bytes(&mut cursor, 8)? != b"NFRO0001" {
        return Err("Invalid magic in overlays.bin".into());
    }
    let coast_n = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;
    let river_n = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;
    let border_n = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;
    let city_n = u32::from_le_bytes(read_bytes(&mut cursor, 4)?.try_into().unwrap()) as usize;

    let read_group = |c: &mut usize, count: usize| -> Result<Vec<Polyline>, String> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let hdr = read_bytes(c, 3)?;
            let rank = hdr[0];
            let pts_n = u16::from_le_bytes([hdr[1], hdr[2]]) as usize;
            let mut points = Vec::with_capacity(pts_n);
            for _ in 0..pts_n {
                let pb = read_bytes(c, 8)?;
                let lat = f32::from_le_bytes(pb[0..4].try_into().unwrap());
                let lon = f32::from_le_bytes(pb[4..8].try_into().unwrap());
                points.push((lat, lon));
            }
            out.push(Polyline { rank, points });
        }
        Ok(out)
    };

    let coastlines = read_group(&mut cursor, coast_n)?;
    let rivers = read_group(&mut cursor, river_n)?;
    let borders = read_group(&mut cursor, border_n)?;

    let mut cities = Vec::with_capacity(city_n);
    for _ in 0..city_n {
        let hdr = read_bytes(&mut cursor, 10)?;
        let lat_rad = f32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let lon_rad = f32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let pop_rank = hdr[8];
        let name_len = hdr[9] as usize;
        let name_bytes = read_bytes(&mut cursor, name_len)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let cell_idx = LatLng::from_radians(lat_rad as f64, lon_rad as f64)
            .ok()
            .and_then(|ll| h3_to_idx.get(&u64::from(ll.to_cell(Resolution::Three))).copied());
        cities.push(City {
            name,
            lat_rad,
            lon_rad,
            pop_rank,
            cell_idx,
        });
    }

    Ok(Overlays {
        coastlines,
        rivers,
        borders,
        cities,
    })
}

/// Convert (lat_rad, lon_rad) to right-handed 3D unit sphere position (Y = North Pole, Z = Prime Meridian).
#[inline]
pub fn latlon_to_unit(lat_rad: f32, lon_rad: f32) -> Vec3 {
    let cl = lat_rad.cos();
    Vec3::new(cl * lon_rad.sin(), lat_rad.sin(), cl * lon_rad.cos())
}

/// Convert 3D unit vector back to (lat_rad, lon_rad).
#[inline]
pub fn unit_to_latlon(p: Vec3) -> (f32, f32) {
    let n = p.normalize();
    let lat = n.y.clamp(-1.0, 1.0).asin();
    let lon = n.x.atan2(n.z);
    (lat, lon)
}
