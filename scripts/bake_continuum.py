#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "numpy>=1.26",
#   "pillow>=10.0",
#   "pyshp>=2.3",
#   "scipy>=1.11",
# ]
# ///
"""
Bake a continuous 1440x720 (0.25 deg) Earth raster for Natural Frontiers
(`data/continuum.bin`) straight from the raw GIS datasets cached in `data/raw/`
by `scripts/bake_world.py` (NOAA ETOPO 2022 + Natural Earth).

Binary layout (little-endian):
    magic  b"NFRC0001"  | width u32 | height u32
    elev_m       f32[N]      5x5 block mean of etopo_7200x3600.f32
    ruggedness   u8[N]       clip(std_m / 600, 0, 1) * 255 (same 5x5 block)
    arability    u8[N]       0..255, 0 on water
    land_cond    u8[N]       0..255 overland conductance, 0 on water
    water_class  u8[N]       0 land, 1 lake, 2 shelf/strait, 3 ocean, 4 sea ice,
                             5 Suez canal, 6 Panama canal
    river_flow   i8[N*2]     interleaved (vx, vy) downstream unit tangent * 127
                             in raster space (+x east, +y south)
    river_rank   u8[N]       0..255 river importance
    albedo_rgb   u8[N*3]     display colour
Pixel (x, y) centre: lon = -180 + (x + 0.5) * 360 / W, lat = 90 - (y + 0.5) * 180 / H.

Companion assets (Phase 5a, render-only; the simulation never reads them):

`data/visual_4k.bin` (gitignored, 50,331,664 bytes), same pixel convention:
    magic  b"NFRV0001"  | width u32 = 4096 | height u32 = 2048
    albedo_land_rgba  u8[N*4]   RGB 4K relief / bathymetry colour, A anti-aliased
                                land mask (ne_50m_land minus scalerank <= 4 lakes,
                                2x supersampled)
    elev_i16          i16[N]    metres, clamped -11000..=9000, bilinear from ETOPO

`data/places.bin` (tracked, tiny): real place names for city / port founding:
    magic  b"NFRP0001"  | count u32
    count x { lat_rad f32 | lon_rad f32 | pop_rank u8 (0..=10) | name_len u8 | name utf8 }

Usage:
    uv run scripts/bake_continuum.py                # bake continuum + visual_4k + places, verify
    uv run scripts/bake_continuum.py --verify       # verify existing files only
    uv run scripts/bake_continuum.py --no-verify    # bake only
    uv run scripts/bake_continuum.py --visual-only  # (re)bake visual_4k.bin + places.bin only
    uv run scripts/bake_continuum.py --preview DIR  # also dump debug PNGs
"""

from __future__ import annotations

import argparse
import struct
import sys
import time
from pathlib import Path

import numpy as np
import shapefile
from PIL import Image, ImageDraw
from scipy import ndimage
from scipy.sparse import coo_matrix
from scipy.sparse.csgraph import dijkstra

Image.MAX_IMAGE_PIXELS = None

ROOT = Path(__file__).resolve().parent.parent
RAW_DIR = ROOT / "data" / "raw"
OUT_PATH = ROOT / "data" / "continuum.bin"
VISUAL_PATH = ROOT / "data" / "visual_4k.bin"
PLACES_PATH = ROOT / "data" / "places.bin"

MAGIC = b"NFRC0001"
W, H = 1440, 720
N = W * H
DEG = 360.0 / W  # 0.25 deg per pixel (square in degrees)
ETOPO_W, ETOPO_H = 7200, 3600
BLOCK = ETOPO_W // W  # 5
SS = 4  # polygon supersampling factor
EXPECTED_SIZE = 16 + N * 14

WC_LAND, WC_LAKE, WC_SHELF, WC_OCEAN, WC_ICE, WC_SUEZ, WC_PANAMA = range(7)

# Strategic straits narrower than (or close to) one 0.25 deg pixel. Each is a
# waypoint polyline (lat, lon) running through real water, from open sea to
# open sea, carved as a 4-connected 1 px water_class=2 channel.
STRAITS: list[tuple[str, list[tuple[float, float]]]] = [
    ("Gibraltar", [(35.95, -6.70), (35.96, -5.75), (36.00, -5.35), (36.15, -4.70)]),
    ("Dardanelles", [(39.95, 25.95), (40.05, 26.20), (40.15, 26.40), (40.40, 26.68), (40.62, 27.10)]),
    ("Marmara", [(40.62, 27.10), (40.80, 28.30), (40.92, 28.90)]),
    ("Bosporus", [(40.92, 28.90), (41.03, 29.00), (41.12, 29.06), (41.22, 29.12), (41.40, 29.20)]),
    ("Kerch", [(44.85, 36.40), (45.15, 36.55), (45.35, 36.62), (45.55, 36.65), (45.75, 36.65)]),
    ("Messina", [(38.45, 15.55), (38.25, 15.63), (38.05, 15.60), (37.80, 15.45)]),
    ("Dover", [(50.30, 0.60), (50.95, 1.45), (51.30, 1.85), (51.70, 2.40)]),
    ("Oresund", [(56.70, 11.70), (56.25, 12.40), (56.03, 12.65), (55.70, 12.80), (55.40, 12.80), (55.05, 13.10)]),
    ("Great Belt", [(56.30, 11.10), (55.80, 10.95), (55.35, 11.00), (54.90, 11.00), (54.55, 11.40)]),
    ("Bab-el-Mandeb", [(13.20, 42.80), (12.80, 43.20), (12.55, 43.40), (12.30, 43.80), (12.10, 44.40)]),
    ("Hormuz", [(26.20, 55.50), (26.50, 56.10), (26.55, 56.40), (26.25, 56.70), (25.70, 57.10)]),
    ("Malacca", [(5.50, 98.40), (3.80, 99.90), (2.60, 101.20), (1.70, 102.40), (1.25, 103.50)]),
    ("Singapore", [(1.25, 103.50), (1.20, 103.85), (1.25, 104.20), (1.50, 104.70), (2.00, 105.20)]),
    ("Sunda", [(-6.80, 105.10), (-6.30, 105.60), (-5.95, 105.85), (-5.70, 106.10), (-5.40, 106.40)]),
    ("Tsushima", [(33.70, 128.60), (34.30, 129.10), (34.80, 129.60), (35.40, 130.10)]),
    ("Tsugaru", [(41.25, 139.80), (41.40, 140.20), (41.50, 140.60), (41.50, 141.10), (41.45, 141.70)]),
    ("Taiwan Strait", [(22.80, 118.80), (24.00, 119.50), (25.20, 120.20), (25.90, 120.80)]),
    ("La Perouse", [(45.70, 141.20), (45.72, 141.70), (45.70, 142.20), (45.65, 142.70), (45.80, 143.30)]),
    # Gulf of Suez: real sea, but too narrow for 50% polygon coverage at 0.25 deg.
    ("Gulf of Suez", [(29.90, 32.56), (29.55, 32.62), (29.05, 32.82), (28.55, 33.15), (28.00, 33.55)]),
    ("Magellan", [(-52.70, -74.70), (-53.15, -73.60), (-53.55, -72.60), (-53.85, -71.50),
                  (-53.60, -70.95), (-53.10, -70.80), (-52.75, -70.30), (-52.55, -69.60),
                  (-52.45, -68.80), (-52.40, -68.10)]),
]

CANALS = [
    ("Suez", WC_SUEZ, (31.30, 32.30), (29.90, 32.55)),
    ("Panama", WC_PANAMA, (9.38, -79.92), (8.90, -79.55)),
]


# --------------------------------------------------------------------------
# Geometry helpers
# --------------------------------------------------------------------------

def lat_to_v(lat):
    return (90.0 - np.asarray(lat, dtype=np.float64)) / DEG


def lon_to_u(lon):
    return (np.asarray(lon, dtype=np.float64) + 180.0) / DEG


def latlon_to_px(lat: float, lon: float) -> tuple[int, int]:
    x = int(np.floor(lon_to_u(lon))) % W
    y = int(np.clip(np.floor(lat_to_v(lat)), 0, H - 1))
    return x, y


def pixel_lat_lon() -> tuple[np.ndarray, np.ndarray]:
    lat = 90.0 - (np.arange(H) + 0.5) * (180.0 / H)
    lon = -180.0 + (np.arange(W) + 0.5) * (360.0 / W)
    return lat, lon


def densify_px(u: np.ndarray, v: np.ndarray, step: float = 0.25) -> tuple[np.ndarray, np.ndarray]:
    """Resample a polyline given in fractional pixel coords at `step` px spacing."""
    seg = np.hypot(np.diff(u), np.diff(v))
    cum = np.concatenate([[0.0], np.cumsum(seg)])
    total = cum[-1]
    if total <= 0:
        return u[:1].copy(), v[:1].copy()
    n = max(2, int(np.ceil(total / step)) + 1)
    s = np.linspace(0.0, total, n)
    return np.interp(s, cum, u), np.interp(s, cum, v)


def path_pixels_4(u: np.ndarray, v: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Dense fractional-pixel samples -> 4-connected pixel path.

    Returns (ix, iy, src) where src indexes the sample each pixel came from."""
    ix = np.floor(u).astype(np.int64)
    iy = np.floor(v).astype(np.int64)
    keep = np.ones(len(ix), dtype=bool)
    keep[1:] = (ix[1:] != ix[:-1]) | (iy[1:] != iy[:-1])
    src = np.nonzero(keep)[0]
    ix, iy = ix[keep], iy[keep]
    if len(ix) > 1:
        diag = (ix[1:] != ix[:-1]) & (iy[1:] != iy[:-1])
        if diag.any():
            k = np.nonzero(diag)[0]
            # insert filler (x_next, y_prev) between k and k+1
            ix = np.insert(ix, k + 1, ix[k + 1])
            iy = np.insert(iy, k + 1, iy[k])
            src = np.insert(src, k + 1, src[k + 1])
    return ix, iy, src


def polyline_pixels(latlon: list[tuple[float, float]]) -> tuple[np.ndarray, np.ndarray]:
    lat = np.array([p[0] for p in latlon])
    lon = np.array([p[1] for p in latlon])
    u, v = densify_px(lon_to_u(lon), lat_to_v(lat))
    ix, iy, _ = path_pixels_4(u, v)
    return ix % W, np.clip(iy, 0, H - 1)


def read_shapes(folder: str):
    shps = sorted((RAW_DIR / folder).rglob("*.shp"))
    if not shps:
        raise FileNotFoundError(f"No .shp in {RAW_DIR / folder}")
    sf = shapefile.Reader(str(shps[0]))
    fields = [f[0] for f in sf.fields[1:]]
    for sr in sf.iterShapeRecords():
        yield sr.shape, dict(zip(fields, sr.record))


def shape_parts(shp) -> list[np.ndarray]:
    pts = np.asarray(shp.points, dtype=np.float64)
    if len(pts) == 0:
        return []
    idx = list(shp.parts) + [len(pts)]
    return [pts[idx[i]: idx[i + 1]] for i in range(len(idx) - 1) if idx[i + 1] - idx[i] >= 2]


def rasterize_rings_hi(rings: list[np.ndarray], hw: int = W * SS, hh: int = H * SS) -> np.ndarray:
    """Even-odd rasterize polygon rings into an `hw x hh` boolean mask (by
    default the SS x supersampled continuum grid)."""
    hi = np.zeros((hh, hw), dtype=bool)
    for ring in rings:
        if len(ring) < 3:
            continue
        px = (ring[:, 0] + 180.0) / 360.0 * hw - 0.5
        py = (90.0 - ring[:, 1]) / 180.0 * hh - 0.5
        x0 = max(0, int(np.floor(px.min())) - 1)
        x1 = min(hw, int(np.ceil(px.max())) + 2)
        y0 = max(0, int(np.floor(py.min())) - 1)
        y1 = min(hh, int(np.ceil(py.max())) + 2)
        if x1 <= x0 or y1 <= y0:
            continue
        img = Image.new("1", (x1 - x0, y1 - y0), 0)
        ImageDraw.Draw(img).polygon(list(zip((px - x0).tolist(), (py - y0).tolist())), fill=1)
        hi[y0:y1, x0:x1] ^= np.asarray(img, dtype=bool)
    return hi


def coverage(hi: np.ndarray) -> np.ndarray:
    return hi.reshape(H, SS, W, SS).mean(axis=(1, 3))


def dilate_cheb(mask: np.ndarray, r: int) -> np.ndarray:
    """Chebyshev dilation, wrapping in x, clamped in y."""
    p = np.pad(mask, ((r, r), (0, 0)), mode="edge")
    p = np.pad(p, ((0, 0), (r, r)), mode="wrap")
    out = ndimage.maximum_filter(p.astype(np.uint8), size=2 * r + 1)
    return out[r:-r, r:-r].astype(bool)


def label_wrap(mask: np.ndarray) -> tuple[np.ndarray, int]:
    """4-connected component labelling with east-west wrap."""
    lab, n = ndimage.label(mask)
    parent = np.arange(n + 1)

    def find(a: int) -> int:
        while parent[a] != a:
            parent[a] = parent[parent[a]]
            a = parent[a]
        return a

    a, b = lab[:, 0], lab[:, -1]
    for la, lb in zip(a[(a > 0) & (b > 0)], b[(a > 0) & (b > 0)]):
        ra, rb = find(int(la)), find(int(lb))
        if ra != rb:
            parent[max(ra, rb)] = min(ra, rb)
    roots = np.array([find(i) for i in range(n + 1)])
    return roots[lab], n


def smoothstep(e0: float, e1: float, x: np.ndarray) -> np.ndarray:
    t = np.clip((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


# --------------------------------------------------------------------------
# Bake
# --------------------------------------------------------------------------

def bake(preview_dir: Path | None = None) -> None:
    t0 = time.perf_counter()
    lat_1d, lon_1d = pixel_lat_lon()
    lat = np.repeat(lat_1d[:, None], W, axis=1)
    lon = np.repeat(lon_1d[None, :], H, axis=0)
    abs_lat = np.abs(lat)

    # ---- Elevation & ruggedness: exact 5x5 block statistics ----------------
    etopo_path = RAW_DIR / f"etopo_{ETOPO_W}x{ETOPO_H}.f32"
    if not etopo_path.exists():
        sys.exit(f"missing {etopo_path}; run scripts/bake_world.py once to fetch/resample ETOPO")
    fine = np.fromfile(etopo_path, dtype=np.float32).reshape(ETOPO_H, ETOPO_W)
    blocks = fine.reshape(H, BLOCK, W, BLOCK).astype(np.float64)
    elev64 = blocks.mean(axis=(1, 3))
    std_m = blocks.std(axis=(1, 3))
    elev = elev64.astype(np.float32)
    rugged_u8 = np.round(np.clip(std_m / 600.0, 0.0, 1.0) * 255.0).astype(np.uint8)
    print(f"[elev] 5x5 block stats  ({time.perf_counter() - t0:.2f}s)")

    # ---- Land / lake polygons --------------------------------------------
    land_rings = [r for shp, _ in read_shapes("ne_50m_land") for r in shape_parts(shp)]
    land_hi = rasterize_rings_hi(land_rings)
    land_poly = coverage(land_hi) >= 0.5
    lake_rings = [
        r for shp, rec in read_shapes("ne_50m_lakes")
        if (rec.get("scalerank") if rec.get("scalerank") is not None else 99) <= 4
        for r in shape_parts(shp)
    ]
    lake_poly = coverage(rasterize_rings_hi(lake_rings)) >= 0.5
    print(f"[land] rasterized {len(land_rings)} land rings, {len(lake_rings)} lake rings "
          f"({time.perf_counter() - t0:.2f}s)")

    land = land_poly & ~lake_poly
    # Preserve key strategic islands smaller than half a 0.25 deg pixel (e.g. Malta)
    # so armies can actually land on and contest them.
    for is_name, is_lat, is_lon in [("Malta", 35.90, 14.51)]:
        ix, iy = latlon_to_px(is_lat, is_lon)
        if not land[iy, ix]:
            land[iy, ix] = True
            elev[iy, ix] = max(float(elev[iy, ix]), 65.0)
            print(f"  [island] {is_name:14s} preserved as land at ({ix}, {iy})")
    water = ~land

    # ---- Carve strategic straits -----------------------------------------
    carved = np.zeros((H, W), dtype=bool)
    for name, pts in STRAITS:
        ix, iy = polyline_pixels(pts)
        n_land = int(land[iy, ix].sum())
        carved[iy, ix] = True
        if n_land:
            print(f"  [strait] {name:14s} carved {len(ix):3d} px ({n_land} were land)")
    land &= ~carved
    water = ~land
    lake = lake_poly & ~carved

    # ---- Ocean connectivity: landlocked water bodies become lakes ---------
    sea_cand = water & ~lake
    comp, _ = label_wrap(sea_cand)
    seed_x, seed_y = latlon_to_px(0.0, -150.0)  # central Pacific
    ocean_label = comp[seed_y, seed_x]
    ocean = sea_cand & (comp == ocean_label)
    landlocked = sea_cand & ~ocean
    if landlocked.any():
        ids, counts = np.unique(comp[landlocked], return_counts=True)
        big = [(c, i) for i, c in zip(ids, counts) if c >= 25]
        for c, i in sorted(big, reverse=True)[:8]:
            yy, xx = np.nonzero(comp == i)
            print(f"  [lake] landlocked water body {c:5d} px near "
                  f"({lat_1d[int(yy.mean())]:.1f}, {lon_1d[int(xx.mean())]:.1f})")
    lake |= landlocked

    # ---- Water classes ----------------------------------------------------
    wc = np.zeros((H, W), dtype=np.uint8)
    near_land = dilate_cheb(land, 2)
    wc[ocean] = WC_OCEAN
    wc[ocean & ((elev > -300.0) | near_land | carved)] = WC_SHELF
    gulf_stream = (lon >= -25.0) & (lon <= 35.0) & (lat > 0.0) & (lat < 75.0)
    polar = ocean & ((lat > 72.0) | (lat < -65.0)) & ~gulf_stream & ~carved
    wc[polar] = WC_ICE
    wc[lake] = WC_LAKE
    wc[land] = WC_LAND

    # ---- Canals -------------------------------------------------------------
    for name, cls, a, b in CANALS:
        ix, iy = polyline_pixels([a, b])
        wc[iy, ix] = cls
        # guarantee each end is 4-adjacent to sea (2/3); extend toward the nearest sea pixel
        for ex, ey in ((ix[0], iy[0]), (ix[-1], iy[-1])):
            if _touches(wc, ex, ey, (WC_SHELF, WC_OCEAN)):
                continue
            r = 8
            ys, xs = np.mgrid[max(0, ey - r): ey + r + 1, ex - r: ex + r + 1]
            xs_w = xs % W
            sea = np.isin(wc[ys, xs_w], (WC_SHELF, WC_OCEAN))
            if not sea.any():
                print(f"  [warn] canal {name}: no sea near end ({ey},{ex})")
                continue
            d = np.where(sea, (xs - ex) ** 2 + (ys - ey) ** 2, 10 ** 9)
            k = np.unravel_index(np.argmin(d), d.shape)
            tx, ty = xs[k], ys[k]
            u, v = densify_px(np.array([ex + 0.5, tx + 0.5]), np.array([ey + 0.5, ty + 0.5]))
            px, py, _ = path_pixels_4(u, v)
            px, py = px[:-1] % W, py[:-1]  # stop before the sea pixel itself
            wc[py, px] = cls
        print(f"  [canal] {name}: {int((wc == cls).sum())} px")

    land = wc == WC_LAND
    is_ocean_like = np.isin(wc, (WC_SHELF, WC_OCEAN, WC_ICE))
    print(f"[water] classes done ({time.perf_counter() - t0:.2f}s)")

    # ---- Rivers -------------------------------------------------------------
    river_rank = np.zeros((H, W), dtype=np.uint8)
    flow_x = np.zeros((H, W), dtype=np.float32)
    flow_y = np.zeros((H, W), dtype=np.float32)
    valley = ndimage.minimum_filter(fine, size=3)  # valley-floor elevation for direction
    near_sea = dilate_cheb(is_ocean_like, 2)
    rank_by_sr = {0: 255, 1: 255, 2: 240, 3: 225, 4: 210, 5: 190, 6: 140, 7: 110, 8: 80, 9: 60}
    raw_parts = []
    for shp, rec in read_shapes("ne_10m_rivers"):
        sr = rec.get("scalerank")
        if sr is None or sr > 9:
            continue
        rank = rank_by_sr[int(sr)]
        if "Intermittent" in str(rec.get("featurecla", "")):
            rank = rank // 2
        for part in shape_parts(shp):
            raw_parts.append((rank, int(sr), part))
    pieces, n_rev, n_mouth = orient_river_network(raw_parts, near_sea, valley)
    jobs = []
    for rank, sr, pts in pieces:
        u, v = densify_px(lon_to_u(pts[:, 0]), lat_to_v(pts[:, 1]))
        if len(u) >= 2:
            jobs.append((rank, sr, u, v))
    jobs.sort(key=lambda j: j[0])  # higher ranks drawn last (win)
    k_tan = 6  # +-1.5 px tangent window
    for rank, sr, u, v in jobs:
        n = len(u)
        i0 = np.clip(np.arange(n) - k_tan, 0, n - 1)
        i1 = np.clip(np.arange(n) + k_tan, 0, n - 1)
        tu, tv = u[i1] - u[i0], v[i1] - v[i0]
        ln = np.hypot(tu, tv)
        ln[ln == 0] = 1.0
        tu, tv = tu / ln, tv / ln
        ix, iy, src = path_pixels_4(u, v)
        ix, iy = ix % W, np.clip(iy, 0, H - 1)
        tx, ty = tu[src], tv[src]
        if sr <= 4:  # 2 px wide trunks
            horiz = np.abs(tx) >= np.abs(ty)
            ix2 = np.where(horiz, ix, (ix + 1) % W)
            iy2 = np.where(horiz, np.clip(iy + 1, 0, H - 1), iy)
            ix, iy = np.concatenate([ix2, ix]), np.concatenate([iy2, iy])
            tx, ty = np.concatenate([tx, tx]), np.concatenate([ty, ty])
        river_rank[iy, ix] = np.maximum(river_rank[iy, ix], rank)
        flow_x[iy, ix] = tx
        flow_y[iy, ix] = ty
    river_rank[~land] = 0
    flow_x[river_rank == 0] = 0.0
    flow_y[river_rank == 0] = 0.0
    flow = np.empty((H, W, 2), dtype=np.int8)
    flow[..., 0] = np.round(np.clip(flow_x, -1, 1) * 127).astype(np.int8)
    flow[..., 1] = np.round(np.clip(flow_y, -1, 1) * 127).astype(np.int8)
    print(f"[rivers] {len(jobs)} pieces, {n_mouth} mouths, {n_rev} pieces reversed to flow downstream, "
          f"{int((river_rank > 0).sum())} river px ({time.perf_counter() - t0:.2f}s)")

    # ---- Surface colour from NE1_50M_SR (land-masked so coasts stay clean) -
    sr_tifs = sorted((RAW_DIR / "NE1_50M_SR").rglob("*.tif"))
    sr_img = Image.open(sr_tifs[0]).convert("RGB").resize((W * SS, H * SS), Image.Resampling.BOX)
    sr_hi = np.asarray(sr_img, dtype=np.float32) / 255.0
    m_hi = land_hi
    wsum = m_hi.reshape(H, SS, W, SS).sum(axis=(1, 3)).astype(np.float32)
    csum = (sr_hi * m_hi[..., None]).reshape(H, SS, W, SS, 3).sum(axis=(1, 3))
    cplain = sr_hi.reshape(H, SS, W, SS, 3).mean(axis=(1, 3))
    rgb = np.where(wsum[..., None] > 0, csum / np.maximum(wsum, 1)[..., None], cplain)
    r_ch, g_ch, b_ch = rgb[..., 0], rgb[..., 1], rgb[..., 2]
    print(f"[color] NE1_50M_SR sampled ({time.perf_counter() - t0:.2f}s)")

    brightness = (r_ch + g_ch + b_ch) / 3.0
    warmth = r_ch - b_ch
    yellow = 0.5 * (r_ch + g_ch) - b_ch
    green_raw = (g_ch - 0.5 * (r_ch + b_ch)) * 5.0 + 0.35
    green01 = np.clip((green_raw - 0.35) / 0.45, 0.0, 1.0)

    iceness = np.clip((brightness - 0.84) / 0.06, 0, 1) * np.clip((0.04 - warmth) / 0.05, 0, 1)
    iceness *= ((abs_lat > 58.0) | (elev > 3000.0)).astype(np.float32)
    iceness = np.maximum(iceness, (lat < -60.0).astype(np.float32))
    reddish = np.clip((r_ch - g_ch - 0.015) / 0.05, 0, 1) * 0.9
    pale = (np.clip((b_ch - 0.76) / 0.06, 0, 1) * np.clip((0.13 - yellow) / 0.05, 0, 1)
            * np.clip((brightness - 0.70) / 0.10, 0, 1))
    aridity = np.maximum(reddish, pale) * smoothstep(58.0, 50.0, abs_lat) * (1.0 - iceness)
    jungle = np.clip((0.72 - r_ch) / 0.06, 0, 1) * np.clip((18.0 - abs_lat) / 8.0, 0, 1)

    # River proximity (nearest river pixel distance & its rank)
    major = river_rank >= 140
    dist, (ny, nx) = ndimage.distance_transform_edt(~major, return_indices=True)
    near_rank = river_rank[ny, nx].astype(np.float32) / 255.0
    river_near = np.exp(-dist / 1.5) * near_rank
    trunk = river_rank >= 175
    dist_t, (ty_i, tx_i) = ndimage.distance_transform_edt(~trunk, return_indices=True)
    trunk_near = np.exp(-dist_t / 1.2) * (river_rank[ty_i, tx_i].astype(np.float32) / 255.0)
    arid_eff = aridity * (1.0 - 0.9 * np.clip(river_near * 1.4, 0, 1))

    # ---- Slope (m/km) on land, ocean flattened to sea level ----------------
    z = np.where(is_ocean_like | np.isin(wc, (WC_SUEZ, WC_PANAMA)), 0.0, np.maximum(elev64, -500.0))
    dx_km = DEG * 111.32 * np.maximum(np.cos(np.radians(lat)), 0.15)
    dy_km = DEG * 111.32
    gx = (np.roll(z, -1, axis=1) - np.roll(z, 1, axis=1)) / (2.0 * dx_km)
    zp = np.pad(z, ((1, 1), (0, 0)), mode="edge")
    gy = (zp[2:] - zp[:-2]) / (2.0 * dy_km)
    slope = np.hypot(gx, gy)

    # ---- Arability ----------------------------------------------------------
    temp_f = np.where(abs_lat < 20.0, 0.75 + 0.25 * abs_lat / 20.0, 1.0)
    temp_f = temp_f * np.clip((64.0 - abs_lat) / 18.0, 0.0, 1.0)
    elev_f = np.clip(1.0 - (elev64 - 800.0) / 3000.0, 0.0, 1.0)
    rug_f = np.clip(1.0 - std_m / 600.0, 0.05, 1.0)
    slope_f = 1.0 / (1.0 + (slope / 12.0) ** 2)
    veg_f = np.clip(0.2 + 0.8 * green01, 0.0, 1.0) * (1.0 - 0.92 * arid_eff)
    arab = temp_f * elev_f * rug_f * slope_f * veg_f * (1.0 - 0.45 * jungle)
    arab += 0.45 * river_near * elev_f * np.maximum(temp_f, 0.3)
    coastal = land & dilate_cheb(is_ocean_like, 1)
    arab += 0.05 * coastal * (1.0 - aridity)
    arab *= 1.0 - iceness
    arab = np.clip(arab, 0.0, 1.0)
    arability_u8 = np.where(land, np.round(arab * 255.0), 0).astype(np.uint8)

    # ---- Land conductance ---------------------------------------------------
    pen = (slope / 15.0) ** 1.4 + (std_m / 230.0) ** 1.4
    pen *= 1.0 - 0.3 * np.clip(trunk_near * 1.3, 0, 1)  # river valleys cut corridors
    terrain_f = np.exp(-pen)
    alt_f = (1.0 - 0.15 * np.clip((elev64 - 1000.0) / 1200.0, 0, 1)) * \
            (1.0 - 0.80 * np.clip((elev64 - 2200.0) / 1300.0, 0, 1))
    veg_c = 0.78 + 0.22 * green01
    arid_c = 1.0 - 0.80 * arid_eff
    cold_c = 1.0 - 0.85 * np.clip((abs_lat - 58.0) / 12.0, 0, 1)
    ice_c = 1.0 - 0.95 * iceness
    jungle_c = 1.0 - 0.35 * jungle
    c01 = terrain_f * alt_f * veg_c * arid_c * cold_c * ice_c * jungle_c
    c01 = c01 + 0.10 * trunk_near * terrain_f * (1.0 - c01)
    cond = 15.0 + 240.0 * np.clip(c01, 0.0, 1.0)
    land_cond_u8 = np.where(land, np.round(cond), 0).astype(np.uint8)

    # ---- Albedo -------------------------------------------------------------
    gray = brightness[..., None]
    land_rgb = gray + (rgb - gray) * 1.3          # gentle saturation boost
    land_rgb = np.clip((land_rgb - 0.5) * 1.12 + 0.49, 0, 1) ** 1.25  # contrast + depth
    depth = np.maximum(-elev64, 0.0)
    stops_d = np.array([0.0, 50.0, 200.0, 1000.0, 3000.0, 6000.0])
    stops_c = np.array([
        [96, 168, 172], [76, 148, 162], [52, 114, 150],
        [32, 77, 126], [18, 45, 92], [9, 22, 56],
    ], dtype=np.float32) / 255.0
    ocean_rgb = np.stack([np.interp(depth, stops_d, stops_c[:, c]) for c in range(3)], axis=-1)
    lake_rgb = np.stack([np.interp(np.clip(depth, 0, 400), [0, 400], [c0, c1])
                         for c0, c1 in ((88 / 255, 40 / 255), (150 / 255, 92 / 255), (168 / 255, 140 / 255))], axis=-1)
    ice_rgb = np.array([214, 226, 234], dtype=np.float32) / 255.0
    alb = np.where(land[..., None], land_rgb, ocean_rgb)
    alb = np.where((wc == WC_LAKE)[..., None], lake_rgb, alb)
    # sea ice: bright pack ice inside class 4, feathered over ~3 px into open water
    ice_d = ndimage.distance_transform_edt(wc != WC_ICE)
    ice_a = np.where(wc == WC_ICE, 0.82, 0.82 * np.exp(-ice_d / 2.5) * is_ocean_like)
    alb = alb * (1.0 - ice_a[..., None]) + ice_rgb * ice_a[..., None]
    alb = np.where(np.isin(wc, (WC_SUEZ, WC_PANAMA))[..., None], stops_c[1], alb)
    albedo_u8 = np.round(np.clip(alb, 0, 1) * 255.0).astype(np.uint8)

    # ---- Write --------------------------------------------------------------
    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    with open(OUT_PATH, "wb") as f:
        f.write(struct.pack("<8sII", MAGIC, W, H))
        f.write(elev.astype("<f4").tobytes())
        f.write(rugged_u8.tobytes())
        f.write(arability_u8.tobytes())
        f.write(land_cond_u8.tobytes())
        f.write(wc.tobytes())
        f.write(flow.tobytes())
        f.write(river_rank.tobytes())
        f.write(albedo_u8.tobytes())
    size = OUT_PATH.stat().st_size
    dt = time.perf_counter() - t0
    counts = np.bincount(wc.ravel(), minlength=7)
    print(f"[write] {OUT_PATH} {size:,} bytes (expected {EXPECTED_SIZE:,}) in {dt:.2f}s")
    print("        water_class counts: " + ", ".join(f"{i}:{c}" for i, c in enumerate(counts)))
    if size != EXPECTED_SIZE:
        sys.exit("size mismatch!")

    if preview_dir is not None:
        preview_dir.mkdir(parents=True, exist_ok=True)
        Image.fromarray(albedo_u8).save(preview_dir / "albedo.png")
        Image.fromarray(land_cond_u8).save(preview_dir / "land_cond.png")
        Image.fromarray(arability_u8).save(preview_dir / "arability.png")
        pal = np.array([[60, 60, 60], [80, 160, 255], [80, 200, 200], [20, 40, 120],
                        [240, 240, 255], [255, 0, 0], [255, 0, 255]], dtype=np.uint8)
        wimg = pal[wc]
        wimg[river_rank > 0] = [255, 220, 0]
        Image.fromarray(wimg).save(preview_dir / "water_class.png")
        print(f"[preview] wrote PNGs to {preview_dir}")


def orient_river_network(raw_parts, near_sea, valley, snap_deg: float = 0.02):
    """Orient Natural Earth river polylines downstream using network topology.

    Parts are split wherever another part's endpoint touches one of their
    interior vertices (tributary junctions); endpoints within `snap_deg` are
    merged into one node (NE segments often have ~1 km gaps). Each connected
    network's mouths are its terminal nodes next to the sea, or, for networks
    that stop short of the coast / drain endorheically, its lowest terminal.
    A multi-source Dijkstra from the mouths orients every piece toward them;
    valley-floor ETOPO elevation breaks any remaining ties."""
    import heapq

    from scipy.spatial import cKDTree

    # 1. split parts at tributary junctions
    ends = np.array([p[k] for _, _, p in raw_parts for k in (0, -1)])
    owner = np.repeat(np.arange(len(raw_parts)), 2)
    tree = cKDTree(ends)
    pieces = []  # (rank, sr, pts)
    for i, (rank, sr, pts) in enumerate(raw_parts):
        cuts = []
        if len(pts) > 2:
            hits = tree.query_ball_point(pts[1:-1], r=snap_deg * 0.75)
            cuts = [j + 1 for j, h in enumerate(hits) if any(owner[q] != i for q in h)]
        bounds = [0] + cuts + [len(pts) - 1]
        for a, b in zip(bounds[:-1], bounds[1:]):
            if b > a:
                pieces.append((rank, sr, pts[a: b + 1]))

    # 2. merge nearby piece endpoints into nodes (union-find)
    pe = np.array([p[k] for _, _, p in pieces for k in (0, -1)])
    parent = np.arange(len(pe))

    def find(a: int) -> int:
        while parent[a] != a:
            parent[a] = parent[parent[a]]
            a = parent[a]
        return a

    for a, b in cKDTree(pe).query_pairs(r=snap_deg):
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[max(ra, rb)] = min(ra, rb)
    node = np.array([find(i) for i in range(len(pe))])

    def node_px(n):
        x = int(np.floor((pe[n, 0] + 180.0) / DEG)) % W
        y = int(np.clip(np.floor((90.0 - pe[n, 1]) / DEG), 0, H - 1))
        return x, y

    def node_z(n):
        fx = int(np.clip((pe[n, 0] + 180.0) / DEG * BLOCK, 0, ETOPO_W - 1))
        fy = int(np.clip((90.0 - pe[n, 1]) / DEG * BLOCK, 0, ETOPO_H - 1))
        return float(valley[fy, fx])

    adj: dict[int, list[tuple[int, float]]] = {}
    piece_ends = []
    for i, (_, _, pts) in enumerate(pieces):
        a, b = int(node[2 * i]), int(node[2 * i + 1])
        ln = float(np.hypot(np.diff(pts[:, 0]), np.diff(pts[:, 1])).sum()) + 1e-6
        piece_ends.append((a, b))
        adj.setdefault(a, []).append((b, ln))
        adj.setdefault(b, []).append((a, ln))

    # 3. mouths per connected network
    seen: set[int] = set()
    mouths: list[int] = []
    for start in adj:
        if start in seen:
            continue
        stack, members = [start], []
        seen.add(start)
        while stack:
            n = stack.pop()
            members.append(n)
            for m, _ in adj[n]:
                if m not in seen:
                    seen.add(m)
                    stack.append(m)
        terminals = [n for n in members if len(adj[n]) == 1] or members
        zt = {n: node_z(n) for n in terminals}
        sea_t = [n for n in terminals if near_sea[node_px(n)[1], node_px(n)[0]]]
        if sea_t:
            zmin = min(zt[n] for n in sea_t)
            mouths.extend(n for n in sea_t if zt[n] <= zmin + 150.0)
        else:
            mouths.append(min(terminals, key=lambda n: zt[n]))

    # 4. multi-source Dijkstra, orient pieces toward the nearest mouth
    dist = {m: 0.0 for m in mouths}
    heap = [(0.0, m) for m in mouths]
    heapq.heapify(heap)
    while heap:
        dcur, n = heapq.heappop(heap)
        if dcur > dist.get(n, np.inf):
            continue
        for m, ln in adj[n]:
            nd = dcur + ln
            if nd < dist.get(m, np.inf):
                dist[m] = nd
                heapq.heappush(heap, (nd, m))

    out, n_rev = [], 0
    for (rank, sr, pts), (a, b) in zip(pieces, piece_ends):
        da, db = dist.get(a, np.inf), dist.get(b, np.inf)
        if da == db:  # tie (loop / isolated): fall back to valley elevation
            reverse = node_z(b) > node_z(a) + 5.0
        else:
            reverse = db > da  # downstream end is the one closer to a mouth
        if reverse:
            pts = pts[::-1]
            n_rev += 1
        out.append((rank, sr, pts))
    return out, n_rev, len(mouths)


def _touches(wc: np.ndarray, x: int, y: int, classes: tuple[int, ...]) -> bool:
    for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)):
        yy = y + dy
        if 0 <= yy < H and wc[yy, (x + dx) % W] in classes:
            return True
    return False


# --------------------------------------------------------------------------
# Verification
# --------------------------------------------------------------------------

def load_continuum(path: Path = OUT_PATH) -> dict[str, np.ndarray]:
    buf = path.read_bytes()
    magic, w, h = struct.unpack_from("<8sII", buf, 0)
    assert magic == MAGIC, f"bad magic {magic!r}"
    assert (w, h) == (W, H), f"bad dims {w}x{h}"
    n = w * h
    off = 16
    out: dict[str, np.ndarray] = {}
    for name, dt, count, shape in (
        ("elev_m", "<f4", n, (h, w)),
        ("ruggedness", "u1", n, (h, w)),
        ("arability", "u1", n, (h, w)),
        ("land_cond", "u1", n, (h, w)),
        ("water_class", "u1", n, (h, w)),
        ("river_flow", "i1", n * 2, (h, w, 2)),
        ("river_rank", "u1", n, (h, w)),
        ("albedo_rgb", "u1", n * 3, (h, w, 3)),
    ):
        arr = np.frombuffer(buf, dtype=dt, count=count, offset=off)
        off += arr.nbytes
        out[name] = arr.reshape(shape)
    assert off == len(buf), f"trailing bytes: parsed {off}, file {len(buf)}"
    return out


def grid_graph(mask: np.ndarray):
    """Undirected 4-connected (x-wrapping) graph over masked pixels."""
    idx = np.arange(N).reshape(H, W)
    right = mask & np.roll(mask, -1, axis=1)
    down = np.zeros_like(mask)
    down[:-1] = mask[:-1] & mask[1:]
    a = np.concatenate([idx[right], idx[down]])
    b = np.concatenate([np.roll(idx, -1, axis=1)[right], idx[1:][down[:-1]]])
    data = np.ones(len(a), dtype=np.float32)
    return coo_matrix((data, (a, b)), shape=(N, N)).tocsr()


def snap(wc: np.ndarray, lat: float, lon: float, classes, radius: int = 6) -> tuple[int, int] | None:
    x0, y0 = latlon_to_px(lat, lon)
    ys, xs = np.mgrid[max(0, y0 - radius): min(H, y0 + radius + 1), x0 - radius: x0 + radius + 1]
    ok = np.isin(wc[ys, xs % W], classes)
    if not ok.any():
        return None
    d = np.where(ok, (xs - x0) ** 2 + (ys - y0) ** 2, 10 ** 9)
    k = np.unravel_index(np.argmin(d), d.shape)
    return int(xs[k]) % W, int(ys[k])


def bfs_dist(graph, src: tuple[int, int]) -> np.ndarray:
    d = dijkstra(graph, directed=False, unweighted=True, indices=src[1] * W + src[0])
    return d.reshape(H, W)


def verify(path: Path = OUT_PATH) -> bool:
    t0 = time.perf_counter()
    ok_all = True

    def check(cond: bool, msg: str) -> None:
        nonlocal ok_all
        ok_all &= bool(cond)
        print(f"  [{'PASS' if cond else 'FAIL'}] {msg}")

    size = path.stat().st_size
    print(f"[verify] {path}")
    check(size == EXPECTED_SIZE, f"file size {size:,} == {EXPECTED_SIZE:,}")
    d = load_continuum(path)
    wc = d["water_class"]
    check(set(np.unique(wc).tolist()) <= set(range(7)), f"water_class values {sorted(np.unique(wc).tolist())}")
    land = wc == 0
    check(not np.any(d["arability"][~land]) and not np.any(d["land_cond"][~land]),
          "arability & land_cond are 0 on water")
    check(int(d["land_cond"][land].min()) > 0, f"land_cond > 0 on land (min {d['land_cond'][land].min()})")
    fine = np.fromfile(RAW_DIR / f"etopo_{ETOPO_W}x{ETOPO_H}.f32", dtype=np.float32).reshape(ETOPO_H, ETOPO_W)
    ref = fine[5 * 123: 5 * 124, 5 * 456: 5 * 457].astype(np.float64).mean()
    check(abs(float(d["elev_m"][123, 456]) - ref) < 1e-3, f"elev_m is exact 5x5 block mean ({ref:.3f})")

    # --- Maritime connectivity -------------------------------------------
    print("[verify] maritime connectivity (4-connected, water_class in {2,3})")
    sea = np.isin(wc, (WC_SHELF, WC_OCEAN))
    g_sea = grid_graph(sea)
    ports = [
        ("Marseille", 43.3, 5.4), ("Alexandria", 31.2, 29.9), ("Odessa", 46.5, 30.7),
        ("Lisbon", 38.7, -9.1), ("London", 51.5, -0.1), ("Stockholm", 59.3, 18.1),
        ("Mumbai", 19.1, 72.9), ("Singapore", 1.3, 103.8), ("Shanghai", 31.2, 121.5),
        ("Tokyo", 35.7, 139.7), ("Basra/Persian Gulf", 29.5, 48.5), ("Jeddah/Red Sea", 21.5, 39.2),
        ("Sea of Azov", 46.0, 36.8), ("Sea of Marmara", 40.75, 28.0), ("Gulf of Bothnia", 63.0, 20.5),
        ("Sea of Japan", 40.0, 134.0), ("Java Sea", -5.0, 110.0), ("Sea of Okhotsk", 52.0, 148.0),
    ]
    snapped = {}
    for name, la, lo in ports:
        p = snap(wc, la, lo, (WC_SHELF, WC_OCEAN))
        check(p is not None, f"{name:20s} snaps to sea pixel {p}")
        snapped[name] = p
    origin = snapped["Marseille"]
    dist = bfs_dist(g_sea, origin)
    for name, _, _ in ports[1:]:
        p = snapped[name]
        if p is None:
            continue
        dd = dist[p[1], p[0]]
        check(np.isfinite(dd), f"Marseille -> {name:20s} reachable ({'inf' if not np.isfinite(dd) else int(dd)} px)")

    print("[verify] strait shortcuts (path through each strait is short)")
    for name, pts in STRAITS:
        a = snap(wc, *pts[0], (WC_SHELF, WC_OCEAN), 3)
        b = snap(wc, *pts[-1], (WC_SHELF, WC_OCEAN), 3)
        if a is None or b is None:
            check(False, f"{name}: endpoints not on sea ({a}, {b})")
            continue
        ix, _ = polyline_pixels(pts)
        lim = 1.5 * len(ix) + 6
        dd = bfs_dist(g_sea, a)[b[1], b[0]]
        check(dd <= lim, f"{name:14s} {int(dd) if np.isfinite(dd) else 'inf':>5} px <= {lim:.0f}")

    print("[verify] canals")
    for name, cls, a_ll, b_ll in CANALS:
        a = snap(wc, *a_ll, (WC_SHELF, WC_OCEAN), 4)
        b = snap(wc, *b_ll, (WC_SHELF, WC_OCEAN), 4)
        if name == "Suez":  # Port Said roadstead -> Gulf of Suez
            a = snap(wc, 31.45, 32.30, (WC_SHELF, WC_OCEAN), 3)
            b = snap(wc, 29.55, 32.62, (WC_SHELF, WC_OCEAN), 3)
        check(a is not None and b is not None, f"{name} ends snap: {a} {b}")
        if a is None or b is None:
            continue
        d_closed = bfs_dist(g_sea, a)[b[1], b[0]]
        g_open = grid_graph(np.isin(wc, (WC_SHELF, WC_OCEAN, cls)))
        d_open = bfs_dist(g_open, a)[b[1], b[0]]
        fmt = lambda v: "inf" if not np.isfinite(v) else str(int(v))
        check(np.isfinite(d_open) and d_open <= 25, f"{name} open: {fmt(d_open)} px (short)")
        check((not np.isfinite(d_closed)) or d_closed >= 250,
              f"{name} closed: {fmt(d_closed)} px (no direct link)")

    # --- Terrain barriers ------------------------------------------------
    print("[verify] land conductance barriers vs corridors (3x3 mean)")
    cond = d["land_cond"].astype(np.float32)

    def c3(la, lo):
        x, y = latlon_to_px(la, lo)
        return float(cond[y - 1: y + 2, [(x - 1) % W, x, (x + 1) % W]].mean())

    mtn = {"Alps": c3(46.5, 8.5), "Himalayas": c3(28.5, 86.0)}
    pln = {"Paris Basin": c3(48.8, 2.3), "N. European Plain": c3(52.5, 13.4)}
    extra = {"Pyrenees": c3(42.7, 0.5), "Andes": c3(-16.0, -69.0), "Caucasus": c3(43.0, 43.5),
             "Zagros": c3(32.5, 50.0), "Rockies": c3(40.0, -106.0), "Po Valley": c3(45.1, 10.5),
             "Danube (Hungary)": c3(46.5, 19.5), "Mississippi Basin": c3(38.0, -90.5),
             "Nile Valley": c3(26.0, 32.6), "Belfort Gap": c3(47.6, 6.9), "Sahara": c3(24.0, 10.0),
             "Kazakh steppe": c3(48.0, 68.0)}
    for k, v in {**mtn, **pln, **extra}.items():
        print(f"    {k:18s} land_cond {v:6.1f}")
    check(max(mtn.values()) < 0.4 * min(pln.values()),
          f"mountains max {max(mtn.values()):.0f} << plains min {min(pln.values()):.0f}")

    # --- Rivers -------------------------------------------------------------
    print("[verify] rivers (rank > 0, flow roughly downstream)")
    rr = d["river_rank"]
    fl = d["river_flow"].astype(np.float32) / 127.0
    rivers = [
        ("Nile @ Luxor", 25.7, 32.65, (0.0, -1.0)),
        ("Nile @ Asyut", 27.2, 31.2, (0.0, -1.0)),
        ("Rhine @ Karlsruhe", 49.0, 8.3, (-0.2, -1.0)),
        ("Rhine @ Cologne", 50.9, 6.95, (-0.6, -1.0)),
        ("Danube @ Budapest", 47.2, 18.95, (0.0, 1.0)),
        ("Danube @ Ruse", 43.75, 25.5, (1.0, 0.0)),
        ("Mississippi @ Memphis", 35.1, -90.1, (0.0, 1.0)),
        ("Mississippi @ St.Louis", 38.0, -90.2, (0.2, 1.0)),
        ("Yangtze @ Wuhan", 30.6, 114.3, (1.0, -0.6)),
        ("Yangtze @ Anqing", 30.5, 117.0, (1.0, -0.6)),
    ]
    for name, la, lo, exp in rivers:
        x0, y0 = latlon_to_px(la, lo)
        best = None
        for dy in range(-2, 3):
            for dx in range(-2, 3):
                y, x = y0 + dy, (x0 + dx) % W
                if rr[y, x] and (best is None or (rr[y, x], -abs(dx) - abs(dy)) > best[0]):
                    best = ((int(rr[y, x]), -abs(dx) - abs(dy)), x, y)
        if best is None:
            check(False, f"{name}: no river pixel within 2 px")
            continue
        _, x, y = best
        # average flow over the river pixels in a 5x5 window for robustness
        win = (slice(max(0, y - 2), y + 3), np.arange(x - 2, x + 3) % W)
        m = rr[win] > 0
        fx, fy = fl[win][..., 0][m].mean(), fl[win][..., 1][m].mean()
        e = np.array(exp) / np.hypot(*exp)
        dot = (fx * e[0] + fy * e[1]) / max(1e-6, np.hypot(fx, fy))
        check(rr[y, x] > 0 and dot > 0.3,
              f"{name:24s} rank {rr[y, x]:3d} flow ({fx:+.2f},{fy:+.2f}) . downstream = {dot:+.2f}")

    print(f"[verify] {'ALL CHECKS PASSED' if ok_all else 'SOME CHECKS FAILED'} ({time.perf_counter() - t0:.2f}s)")
    return ok_all


# --------------------------------------------------------------------------
# Phase 5a: 4K visual atlas (render-only) & real-world place names
# --------------------------------------------------------------------------

VISUAL_MAGIC = b"NFRV0001"
VW, VH = 4096, 2048
VN = VW * VH
VSS = 4  # land-mask supersampling (16 coverage levels per 4K texel edge)
VISUAL_EXPECTED_SIZE = 16 + VN * 6

PLACES_MAGIC = b"NFRP0001"
PLACE_DEDUPE_KM = 20.0

# Strategic / historic ports and cities that ne_50m_populated_places_simple
# lacks (it is sparse in Germany, the Low Countries and the Med). Added only
# when no Natural Earth place lies within PLACE_DEDUPE_KM. (name, lat, lon, pop_rank)
EXTRA_PLACES: list[tuple[str, float, float, int]] = [
    ("Cologne", 50.9375, 6.9603, 6), ("Rotterdam", 51.9244, 4.4777, 6), ("Antwerp", 51.2194, 4.4025, 5),
    ("Bremen", 53.0793, 8.8017, 5), ("Lübeck", 53.8655, 10.6866, 4), ("Kiel", 54.3233, 10.1228, 4),
    ("Hanover", 52.3759, 9.7320, 5), ("Leipzig", 51.3397, 12.3731, 5), ("Nuremberg", 49.4521, 11.0767, 5),
    ("Stuttgart", 48.7758, 9.1829, 5), ("Düsseldorf", 51.2277, 6.7735, 5), ("Mainz", 49.9929, 8.2473, 4),
    ("Aachen", 50.7753, 6.0839, 4), ("Magdeburg", 52.1205, 11.6276, 4), ("Szczecin", 53.4285, 14.5528, 4),
    ("Wrocław", 51.1079, 17.0385, 5), ("Poznań", 52.4064, 16.9252, 5), ("Klaipėda", 55.7033, 21.1443, 3),
    ("Riga", 56.9496, 24.1052, 5), ("Tallinn", 59.4370, 24.7536, 4), ("Turku", 60.4518, 22.2666, 3),
    ("Visby", 57.6348, 18.2948, 2), ("Kalmar", 56.6634, 16.3568, 2), ("Malmö", 55.6050, 13.0038, 4),
    ("Gothenburg", 57.7089, 11.9746, 5), ("Bergen", 60.3913, 5.3221, 4), ("Trondheim", 63.4305, 10.3951, 3),
    ("Utrecht", 52.0907, 5.1214, 4), ("Groningen", 53.2194, 6.5665, 3), ("Ghent", 51.0543, 3.7174, 4),
    ("Bruges", 51.2093, 3.2247, 3), ("Ostend", 51.2154, 2.9286, 2), ("Dunkirk", 51.0343, 2.3768, 3),
    ("Calais", 50.9513, 1.8587, 3), ("Cherbourg", 49.6337, -1.6222, 3), ("Brest", 48.3904, -4.4861, 4),
    ("La Rochelle", 46.1603, -1.1511, 3), ("Bayonne", 43.4929, -1.4748, 3), ("Toulon", 43.1242, 5.9280, 4),
    ("Nice", 43.7102, 7.2620, 4), ("Livorno", 43.5485, 10.3106, 3), ("Pisa", 43.7228, 10.4017, 3),
    ("Taranto", 40.4644, 17.2470, 3), ("Brindisi", 40.6327, 17.9418, 3), ("Messina", 38.1938, 15.5540, 3),
    ("Syracuse", 37.0755, 15.2866, 3), ("Corfu", 39.6243, 19.9217, 2), ("Split", 43.5081, 16.4402, 3),
    ("Dubrovnik", 42.6507, 18.0944, 3), ("Heraklion", 35.3387, 25.1442, 3), ("Rhodes", 36.4341, 28.2176, 2),
    ("Famagusta", 35.1149, 33.9192, 2), ("Acre", 32.9281, 35.0818, 2), ("Varna", 43.2141, 27.9147, 4),
    ("Constanța", 44.1598, 28.6348, 4), ("Kherson", 46.6354, 32.6169, 4), ("Kerch", 45.3566, 36.4734, 3),
    ("Trabzon", 41.0027, 39.7168, 4), ("Sinop", 42.0231, 35.1531, 2), ("Cádiz", 36.5271, -6.2886, 4),
    ("Cartagena", 37.6257, -0.9966, 3), ("Málaga", 36.7213, -4.4214, 4), ("Porto", 41.1579, -8.6291, 5),
    ("A Coruña", 43.3623, -8.4115, 3), ("Ceuta", 35.8894, -5.3213, 2), ("Tangier", 35.7595, -5.8340, 4),
    ("Plymouth", 50.3755, -4.1427, 4), ("Portsmouth", 50.8198, -1.0880, 4), ("Bristol", 51.4545, -2.5879, 5),
    ("Liverpool", 53.4084, -2.9916, 5), ("Newcastle", 54.9783, -1.6178, 5), ("Aberdeen", 57.1497, -2.0943, 4),
    ("Cork", 51.8985, -8.4756, 4),
    # Iberia
    ("Toledo", 39.8628, -4.0273, 4), ("Salamanca", 40.9701, -5.6635, 4), ("Burgos", 42.3439, -3.6969, 4),
    ("León", 42.5987, -5.5671, 3), ("Granada", 37.1773, -3.5986, 5), ("Murcia", 37.9922, -1.1307, 4),
    ("Alicante", 38.3452, -0.4810, 4), ("Badajoz", 38.8794, -6.9707, 3), ("Pamplona", 42.8125, -1.6458, 4),
    ("Santander", 43.4623, -3.8100, 3), ("Oviedo", 43.3614, -5.8494, 3), ("Segovia", 40.9429, -4.1088, 2),
    ("Cuenca", 40.0704, -2.1374, 2), ("Albacete", 38.9943, -1.8585, 3), ("Mérida", 38.9161, -6.3437, 2),
    ("Guadalajara", 40.6328, -3.1669, 2), ("Teruel", 40.3456, -1.1065, 2), ("Soria", 41.7636, -2.4649, 2),
    ("Logroño", 42.4627, -2.4450, 3), ("Huesca", 42.1401, -0.4089, 2), ("Lleida", 41.6176, 0.6200, 3),
    ("Tarragona", 41.1189, 1.2445, 3), ("Girona", 41.9794, 2.8214, 3), ("Almería", 36.8340, -2.4637, 3),
    ("Jaén", 37.7796, -3.7849, 3), ("Cáceres", 39.4753, -6.3724, 2), ("Ciudad Real", 38.9848, -3.9274, 2),
    ("Zamora", 41.5034, -5.7467, 2), ("Coimbra", 40.2033, -8.4103, 3), ("Braga", 41.5454, -8.4265, 3),
    ("Évora", 38.5714, -7.9135, 2), ("Faro", 37.0194, -7.9304, 2),
    # France
    ("Grenoble", 45.1885, 5.7245, 4), ("Avignon", 43.9493, 4.8055, 3), ("Metz", 49.1193, 6.1757, 4),
    ("Tours", 47.3941, 0.6848, 4), ("Le Mans", 48.0061, 0.1996, 3), ("Angers", 47.4784, -0.5632, 3),
    ("Pau", 43.2951, -0.3708, 3), ("Perpignan", 42.6887, 2.8948, 3), ("Troyes", 48.2973, 4.0744, 3),
    # Italy
    ("Verona", 45.4384, 10.9916, 4), ("Padua", 45.4064, 11.8768, 4), ("Parma", 44.8015, 10.3279, 3),
    ("Ravenna", 44.4184, 12.2035, 3), ("Pescara", 42.4618, 14.2161, 3), ("Foggia", 41.4622, 15.5446, 3),
    ("Salerno", 40.6824, 14.7681, 3), ("Reggio Calabria", 38.1113, 15.6473, 3), ("Brescia", 45.5416, 10.2118, 3),
    ("Bergamo", 45.6983, 9.6773, 3), ("Siena", 43.3188, 11.3308, 2),
    # Germany & Central Europe
    ("Würzburg", 49.7913, 9.9534, 3), ("Augsburg", 48.3705, 10.8978, 4), ("Regensburg", 49.0134, 12.1016, 3),
    ("Kassel", 51.3127, 9.4797, 3), ("Erfurt", 50.9848, 11.0299, 3), ("Münster", 51.9607, 7.6261, 4),
    ("Brunswick", 52.2689, 10.5268, 3), ("Rostock", 54.0924, 12.0991, 3), ("Freiburg", 47.9990, 7.8421, 3),
    ("Karlsruhe", 49.0069, 8.4037, 3), ("Mannheim", 49.4875, 8.4660, 4), ("Dortmund", 51.5136, 7.4653, 5),
    ("Essen", 51.4556, 7.0116, 5), ("Graz", 47.0707, 15.4395, 4), ("Linz", 48.3069, 14.2858, 3),
    ("Salzburg", 47.8095, 13.0550, 3), ("Innsbruck", 47.2692, 11.4041, 3), ("Brno", 49.1951, 16.6068, 4),
    ("Košice", 48.7164, 21.2611, 3), ("Debrecen", 47.5316, 21.6273, 3), ("Szeged", 46.2530, 20.1414, 3),
    ("Pécs", 46.0727, 18.2323, 3), ("Cluj", 46.7712, 23.6236, 4), ("Timisoara", 45.7489, 21.2087, 4),
    ("Lublin", 51.2465, 22.5684, 4), ("Łódź", 51.7592, 19.4560, 5), ("Toruń", 53.0138, 18.5984, 3),
    ("Białystok", 53.1325, 23.1688, 3), ("Kaunas", 54.8985, 23.9036, 4),
    # Balkans & Anatolia
    ("Niš", 43.3209, 21.8958, 3), ("Mostar", 43.3438, 17.8078, 2), ("Zadar", 44.1194, 15.2314, 3),
    ("Rijeka", 45.3271, 14.4422, 3), ("Plovdiv", 42.1354, 24.7453, 4), ("Edirne", 41.6771, 26.5557, 3),
    ("Ioannina", 39.6650, 20.8537, 3), ("Patras", 38.2466, 21.7346, 3), ("Larissa", 39.6390, 22.4191, 3),
    ("Erzurum", 39.9055, 41.2658, 4), ("Sivas", 39.7477, 37.0179, 3), ("Kayseri", 38.7205, 35.4826, 4),
    ("Antalya", 36.8969, 30.7133, 4), ("Eskisehir", 39.7767, 30.5206, 4),
    # Britain & Ireland
    ("York", 53.9600, -1.0873, 3), ("Leeds", 53.8008, -1.5491, 5), ("Norwich", 52.6309, 1.2974, 3),
    ("Southampton", 50.9097, -1.4044, 4), ("Dover", 51.1279, 1.3134, 2), ("Exeter", 50.7184, -3.5339, 3),
    ("Inverness", 57.4778, -4.2247, 2), ("Dundee", 56.4620, -2.9707, 3), ("Limerick", 52.6638, -8.6267, 3),
    ("Galway", 53.2707, -9.0568, 3), ("Waterford", 52.2593, -7.1101, 2), ("Swansea", 51.6214, -3.9436, 3),
    # Scandinavia & the Baltic
    ("Uppsala", 59.8586, 17.6389, 3), ("Aarhus", 56.1629, 10.2039, 4), ("Aalborg", 57.0488, 9.9217, 3),
    ("Odense", 55.4038, 10.4024, 3), ("Stavanger", 58.9700, 5.7331, 3), ("Kristiansand", 58.1599, 8.0182, 2),
    ("Luleå", 65.5848, 22.1547, 2), ("Umeå", 63.8258, 20.2630, 2), ("Sundsvall", 62.3908, 17.3069, 2),
    ("Vaasa", 63.0951, 21.6165, 2), ("Oulu", 65.0121, 25.4651, 3), ("Tampere", 61.4978, 23.7610, 3),
    ("Vyborg", 60.7096, 28.7490, 3),
    # Russia, Belarus & Ukraine
    ("Novgorod", 58.5228, 31.2699, 3), ("Tula", 54.1931, 37.6177, 4), ("Kaluga", 54.5293, 36.2754, 3),
    ("Kursk", 51.7304, 36.1926, 4), ("Oryol", 52.9671, 36.0696, 3), ("Poltava", 49.5883, 34.5514, 3),
    ("Vinnytsia", 49.2331, 28.4682, 3), ("Chernihiv", 51.4982, 31.2893, 3), ("Mykolaiv", 46.9750, 31.9946, 4),
    ("Simferopol", 44.9521, 34.1024, 3), ("Taganrog", 47.2362, 38.8969, 3), ("Azov", 47.1078, 39.4165, 2),
    ("Vitebsk", 55.1904, 30.2049, 3), ("Mogilev", 53.9007, 30.3314, 3), ("Gomel", 52.4345, 30.9754, 4),
    ("Grodno", 53.6694, 23.8131, 3), ("Brest-Litovsk", 52.0976, 23.7341, 3),
    # Maghreb
    ("Bizerte", 37.2744, 9.8739, 3), ("Sousse", 35.8256, 10.6084, 3), ("Annaba", 36.9000, 7.7667, 3),
    ("Béjaïa", 36.7509, 5.0567, 3), ("Tétouan", 35.5785, -5.3684, 3),
]


def resample_bilinear(src: np.ndarray, out_w: int, out_h: int) -> np.ndarray:
    """Pixel-centre bilinear resample of a full-globe raster (x wraps, y clamps)."""
    sh, sw = src.shape[:2]
    fx = (np.arange(out_w) + 0.5) * (sw / out_w) - 0.5
    fy = np.clip((np.arange(out_h) + 0.5) * (sh / out_h) - 0.5, 0.0, sh - 1.0)
    x0 = np.floor(fx).astype(np.int64)
    tx = (fx - x0).astype(np.float32)
    y0 = np.floor(fy).astype(np.int64)
    ty = (fy - y0).astype(np.float32)
    xa, xb = x0 % sw, (x0 + 1) % sw
    ya, yb = y0, np.minimum(y0 + 1, sh - 1)
    src = src.astype(np.float32, copy=False)
    rows = src[:, xa] * (1.0 - tx) + src[:, xb] * tx
    return rows[ya] * (1.0 - ty)[:, None] + rows[yb] * ty[:, None]


def bake_visual(preview_dir: Path | None = None) -> None:
    """Bake `data/visual_4k.bin` (render-only 4K relief, land mask, elevation)."""
    t0 = time.perf_counter()
    etopo_path = RAW_DIR / f"etopo_{ETOPO_W}x{ETOPO_H}.f32"
    fine = np.fromfile(etopo_path, dtype=np.float32).reshape(ETOPO_H, ETOPO_W)
    elev4 = resample_bilinear(fine, VW, VH)
    del fine
    elev_i16 = np.clip(np.round(elev4), -11000, 9000).astype("<i2")
    print(f"[visual] ETOPO -> {VW}x{VH} bilinear ({time.perf_counter() - t0:.2f}s)")

    # ---- Anti-aliased land mask: ne_50m_land minus major lakes -------------
    hw, hh = VW * VSS, VH * VSS
    land_rings = [r for shp, _ in read_shapes("ne_50m_land") for r in shape_parts(shp)]
    lake_rings = [
        r for shp, rec in read_shapes("ne_50m_lakes")
        if (rec.get("scalerank") if rec.get("scalerank") is not None else 99) <= 4
        for r in shape_parts(shp)
    ]
    hi = rasterize_rings_hi(land_rings, hw, hh)
    lake_hi = rasterize_rings_hi(lake_rings, hw, hh)
    hi &= ~lake_hi
    land_cov = hi.reshape(VH, VSS, VW, VSS).mean(axis=(1, 3), dtype=np.float32)
    lake_cov = lake_hi.reshape(VH, VSS, VW, VSS).mean(axis=(1, 3), dtype=np.float32)
    # 2x-supersampled land mask for coast-clean colour sampling.
    c2 = VSS // 2
    m2 = hi.reshape(VH * 2, c2, VW * 2, c2).mean(axis=(1, 3), dtype=np.float32) >= 0.5
    del hi, lake_hi
    print(f"[visual] land mask {hw}x{hh} -> {VW}x{VH} ({len(land_rings)} land, {len(lake_rings)} lake rings) "
          f"({time.perf_counter() - t0:.2f}s)")

    # Strategic islands the 50m polygons render thinner than one texel.
    for is_name, is_lat, is_lon, r_km in [("Malta", 35.90, 14.45, 9.0)]:
        lat_c = 90.0 - (np.arange(VH) + 0.5) * (180.0 / VH)
        lon_c = -180.0 + (np.arange(VW) + 0.5) * (360.0 / VW)
        ys = np.nonzero(np.abs(lat_c - is_lat) < 0.3)[0]
        xs = np.nonzero(np.abs(lon_c - is_lon) < 0.4)[0]
        dy = (lat_c[ys, None] - is_lat) * 111.32
        dx = (lon_c[None, xs] - is_lon) * 111.32 * np.cos(np.radians(is_lat))
        disc = np.clip((r_km - np.hypot(dx, dy)) / 4.0 + 0.5, 0.0, 1.0).astype(np.float32)
        before = float(land_cov[ys[:, None], xs[None, :]].max())
        land_cov[ys[:, None], xs[None, :]] = np.maximum(land_cov[ys[:, None], xs[None, :]], disc)
        print(f"  [island] {is_name}: peak 4K land coverage {before:.2f} -> "
              f"{float(land_cov[ys[:, None], xs[None, :]].max()):.2f}")

    # ---- Relief colour from native NE1_50M_SR, land-masked at 2x -----------
    sr_tifs = sorted((RAW_DIR / "NE1_50M_SR").rglob("*.tif"))
    sr2 = np.asarray(Image.open(sr_tifs[0]).convert("RGB").resize((VW * 2, VH * 2), Image.Resampling.BOX),
                     dtype=np.uint8)
    land_rgb = np.empty((VH, VW, 3), dtype=np.float32)
    rows = 256
    for y in range(0, VH, rows):
        s = sr2[2 * y: 2 * (y + rows)].astype(np.float32) / 255.0
        m = m2[2 * y: 2 * (y + rows)]
        hgt = s.shape[0] // 2
        wsum = m.reshape(hgt, 2, VW, 2).sum(axis=(1, 3)).astype(np.float32)
        csum = (s * m[..., None]).reshape(hgt, 2, VW, 2, 3).sum(axis=(1, 3))
        plain = s.reshape(hgt, 2, VW, 2, 3).mean(axis=(1, 3))
        land_rgb[y: y + hgt] = np.where(wsum[..., None] > 0, csum / np.maximum(wsum, 1.0)[..., None], plain)
    del sr2, m2
    gray = land_rgb.mean(axis=-1, keepdims=True)
    land_rgb = gray + (land_rgb - gray) * 1.3          # same grading as continuum.bin
    land_rgb = np.clip((land_rgb - 0.5) * 1.12 + 0.49, 0, 1) ** 1.25
    print(f"[visual] NE1_50M_SR relief sampled ({time.perf_counter() - t0:.2f}s)")

    # ---- Water colour: depth-graded bathymetry, lakes, polar pack ice ------
    depth = np.maximum(-elev4, 0.0)
    stops_d = np.array([0.0, 50.0, 200.0, 1000.0, 3000.0, 6000.0])
    stops_c = np.array([
        [96, 168, 172], [76, 148, 162], [52, 114, 150],
        [32, 77, 126], [18, 45, 92], [9, 22, 56],
    ], dtype=np.float32) / 255.0
    water_rgb = np.stack([np.interp(depth, stops_d, stops_c[:, c]).astype(np.float32) for c in range(3)], axis=-1)
    lake_rgb = np.stack([np.interp(np.clip(depth, 0, 400), [0, 400], [c0, c1]).astype(np.float32)
                         for c0, c1 in ((88 / 255, 40 / 255), (150 / 255, 92 / 255), (168 / 255, 140 / 255))],
                        axis=-1)
    lake_f = lake_cov
    ice_f = None
    if OUT_PATH.exists():  # harmonise with continuum.bin's landlocked lakes & sea ice
        wc = load_continuum(OUT_PATH)["water_class"]
        lake_src = dilate_cheb(wc == WC_LAKE, 1).astype(np.float32)
        lake_f = np.maximum(lake_f, np.clip(resample_bilinear(lake_src, VW, VH) * 1.6 - 0.3, 0.0, 1.0))
        is_ocean_like = np.isin(wc, (WC_SHELF, WC_OCEAN, WC_ICE))
        ice_d = ndimage.distance_transform_edt(wc != WC_ICE)
        ice_a = np.where(wc == WC_ICE, 0.82, 0.82 * np.exp(-ice_d / 2.5) * is_ocean_like).astype(np.float32)
        ice_f = resample_bilinear(ice_a, VW, VH)
    water_rgb = water_rgb * (1.0 - lake_f[..., None]) + lake_rgb * lake_f[..., None]
    if ice_f is not None:
        ice_rgb = np.array([214, 226, 234], dtype=np.float32) / 255.0
        water_rgb = water_rgb * (1.0 - ice_f[..., None]) + ice_rgb * ice_f[..., None]
    del depth, lake_rgb

    a = land_cov[..., None]
    rgb = land_rgb * a + water_rgb * (1.0 - a)
    rgba = np.empty((VH, VW, 4), dtype=np.uint8)
    rgba[..., :3] = np.round(np.clip(rgb, 0.0, 1.0) * 255.0).astype(np.uint8)
    rgba[..., 3] = np.round(np.clip(land_cov, 0.0, 1.0) * 255.0).astype(np.uint8)
    del rgb, land_rgb, water_rgb

    with open(VISUAL_PATH, "wb") as f:
        f.write(struct.pack("<8sII", VISUAL_MAGIC, VW, VH))
        f.write(rgba.tobytes())
        f.write(elev_i16.tobytes())
    size = VISUAL_PATH.stat().st_size
    print(f"[write] {VISUAL_PATH} {size:,} bytes (expected {VISUAL_EXPECTED_SIZE:,}) "
          f"in {time.perf_counter() - t0:.2f}s")
    if size != VISUAL_EXPECTED_SIZE:
        sys.exit("visual_4k size mismatch!")
    if preview_dir is not None:
        preview_dir.mkdir(parents=True, exist_ok=True)
        Image.fromarray(rgba[..., :3]).save(preview_dir / "visual_4k_albedo.png")
        Image.fromarray(rgba[..., 3]).save(preview_dir / "visual_4k_mask.png")
        # Europe close-up crop (lon -12..32, lat 34..60).
        x0, x1 = int((168 / 360) * VW), int((212 / 360) * VW)
        y0, y1 = int((30 / 180) * VH), int((56 / 180) * VH)
        Image.fromarray(rgba[y0:y1, x0:x1, :3]).save(preview_dir / "visual_4k_europe.png")
        print(f"[preview] wrote 4K PNGs to {preview_dir}")


def clean_place_name(name: str, ascii_name: str) -> str:
    """Prefer the native UTF-8 name when it stays in Latin-1 / Latin Extended-A
    (glyphs egui's default font covers), else Natural Earth's ASCII name."""
    def ok(s: str) -> bool:
        return bool(s) and all(ch.isprintable() and ord(ch) <= 0x17F for ch in s)
    n = " ".join(str(name or "").split())
    a = " ".join(str(ascii_name or "").split())
    return n if ok(n) else a


def bake_places() -> list[tuple[str, float, float, int]]:
    """Bake `data/places.bin` from ne_50m_populated_places_simple (+ EXTRA_PLACES)."""
    t0 = time.perf_counter()
    cands = []  # (scalerank, -pop, name, lat, lon, pop_rank)
    for _, rec in read_shapes("ne_50m_places"):
        name = clean_place_name(rec.get("name"), rec.get("nameascii"))
        if not name or len(name.encode("utf-8")) > 255:
            continue
        lat, lon = float(rec["latitude"]), float(rec["longitude"])
        pop = max(float(rec.get("pop_max") or 0.0), 1.0)
        sr = int(rec.get("scalerank") if rec.get("scalerank") is not None else 10)
        pr = int(np.clip(round((np.log10(pop) - 3.6) * 3.0), 0, 10))
        pr = int(np.clip(max(pr, 7 - sr), 0, 10))
        cands.append((sr, -pop, name, lat, lon, pr))
    cands.sort()
    kept: list[tuple[str, float, float, int]] = []
    kept_xyz = np.zeros((0, 3))

    def xyz(lat: float, lon: float) -> np.ndarray:
        la, lo = np.radians(lat), np.radians(lon)
        return np.array([np.cos(la) * np.sin(lo), np.sin(la), np.cos(la) * np.cos(lo)])

    def near_kept(p: np.ndarray, km: float) -> bool:
        if len(kept_xyz) == 0:
            return False
        chord = 2.0 * np.sin(km / 6371.0 / 2.0)
        return bool((np.linalg.norm(kept_xyz - p, axis=1) < chord).any())

    names: set[str] = set()
    n_dupe = 0
    for _, _, name, lat, lon, pr in cands:
        p = xyz(lat, lon)
        if near_kept(p, PLACE_DEDUPE_KM) or name in names:
            n_dupe += 1
            continue
        kept.append((name, lat, lon, pr))
        kept_xyz = np.vstack([kept_xyz, p])
        names.add(name)
    n_ne = len(kept)
    for name, lat, lon, pr in EXTRA_PLACES:
        p = xyz(lat, lon)
        if near_kept(p, PLACE_DEDUPE_KM) or name in names:
            continue
        kept.append((name, lat, lon, pr))
        kept_xyz = np.vstack([kept_xyz, p])
        names.add(name)
    with open(PLACES_PATH, "wb") as f:
        f.write(struct.pack("<8sI", PLACES_MAGIC, len(kept)))
        for name, lat, lon, pr in kept:
            b = name.encode("utf-8")
            f.write(struct.pack("<ffBB", np.radians(lat), np.radians(lon), pr, len(b)))
            f.write(b)
    print(f"[places] {n_ne} Natural Earth places ({n_dupe} near-duplicates dropped) + "
          f"{len(kept) - n_ne} curated extras -> {PLACES_PATH} {PLACES_PATH.stat().st_size:,} bytes "
          f"({time.perf_counter() - t0:.2f}s)")
    return kept


def load_places(path: Path = PLACES_PATH) -> list[tuple[str, float, float, int]]:
    buf = path.read_bytes()
    magic, count = struct.unpack_from("<8sI", buf, 0)
    assert magic == PLACES_MAGIC, f"bad magic {magic!r}"
    off, out = 12, []
    for _ in range(count):
        la, lo, pr, n = struct.unpack_from("<ffBB", buf, off)
        off += 10
        out.append((buf[off: off + n].decode("utf-8"), float(np.degrees(la)), float(np.degrees(lo)), pr))
        off += n
    assert off == len(buf), f"trailing bytes in places.bin: {off} vs {len(buf)}"
    return out


def verify_visual() -> bool:
    t0 = time.perf_counter()
    ok_all = True

    def check(cond: bool, msg: str) -> None:
        nonlocal ok_all
        ok_all &= bool(cond)
        print(f"  [{'PASS' if cond else 'FAIL'}] {msg}")

    print(f"[verify] {VISUAL_PATH}")
    size = VISUAL_PATH.stat().st_size if VISUAL_PATH.exists() else 0
    check(size == VISUAL_EXPECTED_SIZE, f"file size {size:,} == {VISUAL_EXPECTED_SIZE:,}")
    if size == VISUAL_EXPECTED_SIZE:
        buf = np.memmap(VISUAL_PATH, dtype=np.uint8, mode="r")
        magic, w, h = struct.unpack("<8sII", bytes(buf[:16]))
        check(magic == VISUAL_MAGIC and (w, h) == (VW, VH), f"header {magic!r} {w}x{h}")
        rgba = np.asarray(buf[16: 16 + VN * 4]).reshape(VH, VW, 4)
        elev = np.frombuffer(buf, dtype="<i2", count=VN, offset=16 + VN * 4).reshape(VH, VW)

        def px(lat: float, lon: float) -> tuple[int, int]:
            return (int((lon + 180.0) / 360.0 * VW) % VW, int(np.clip((90.0 - lat) / 180.0 * VH, 0, VH - 1)))

        for name, la, lo, lo_a, hi_a in [("Paris", 48.86, 2.35, 201, 255), ("Mid-Atlantic", 30.0, -40.0, 0, 9),
                                         ("Malta", 35.90, 14.45, 101, 255), ("Moscow", 55.76, 37.62, 201, 255),
                                         ("Lake Superior", 47.7, -87.5, 0, 60)]:
            x, y = px(la, lo)
            a = int(rgba[y, x, 3])
            check(lo_a <= a <= hi_a, f"{name:14s} land mask {a:3d} in [{lo_a}, {hi_a}]")
        for name, la, lo, emin in [("Alps (Jungfrau)", 46.54, 7.96, 2000), ("Everest", 27.99, 86.93, 5500)]:
            x, y = px(la, lo)
            e = int(elev[max(0, y - 1): y + 2, max(0, x - 1): x + 2].max())
            check(e > emin, f"{name:14s} elev {e} m > {emin}")
        x, y = px(11.35, 142.2)
        e = int(elev[y - 3: y + 4, x - 3: x + 4].min())
        check(e < -8000, f"Mariana Trench elev {e} m < -8000")
        partial = int(((rgba[..., 3] > 0) & (rgba[..., 3] < 255)).sum())
        check(partial > 50_000, f"anti-aliased coast texels: {partial:,}")
    if PLACES_PATH.exists():
        places = load_places()
        check(len(places) > 500, f"places.bin: {len(places)} places ({PLACES_PATH.stat().st_size:,} bytes)")
        by_name = {p[0]: p for p in places}
        for name in ("Amsterdam", "Nuuk", "St. John's", "Venice", "Reykjavík", "Hamburg", "Gdańsk", "Cologne",
                     "Lisbon", "Odessa", "Valletta", "Gibraltar"):
            check(name in by_name, f"place {name!r} present")
    else:
        check(False, f"{PLACES_PATH} missing")
    print(f"[verify] visual {'ALL CHECKS PASSED' if ok_all else 'SOME CHECKS FAILED'} "
          f"({time.perf_counter() - t0:.2f}s)")
    return ok_all


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--verify", action="store_true", help="only verify existing baked files")
    ap.add_argument("--no-verify", action="store_true", help="skip post-bake verification")
    ap.add_argument("--visual-only", action="store_true",
                    help="only (re)bake data/visual_4k.bin + data/places.bin (continuum.bin untouched)")
    ap.add_argument("--preview", type=Path, default=None, help="write debug PNGs to this directory")
    args = ap.parse_args()
    if not args.verify:
        t0 = time.perf_counter()
        if not args.visual_only:
            bake(args.preview)
        bake_visual(args.preview)
        bake_places()
        print(f"[bake] total {time.perf_counter() - t0:.2f}s")
    if args.verify or not args.no_verify:
        ok = verify_visual()
        if not args.visual_only:
            ok = verify() and ok
        if not ok:
            sys.exit(1)


if __name__ == "__main__":
    main()
