# Natural Frontiers — Geopolitical Strategy & Earth Friction Map

A Rust + OpenGL 3D geodesic hex globe (`H3` res 3, 41,162 equal-area cells) modeling how real topography, navigable rivers, oceans, and maritime chokepoints shape logistics, frontiers, and campaigns.

## Quickstart

```bash
# 1. Bake real Earth data (NOAA ETOPO 2022 + Natural Earth) into data/world.bin & data/overlays.bin
uv run scripts/bake_world.py

# 2. Launch Natural Frontiers
cargo run --release
```

## Controls

- **Tab**: Switch between **Play Campaign** and **Friction Atlas**
- **Left-drag / Scroll**: Orbit and zoom the 3D globe
- **B / L / R**: Toggle Political Borders (off by default), Reference Cities (off by default), and Rivers

### Play Campaign
- **Left-click**: Claim highlighted frontier hexes (`[C]`), select your Corps, or place a Fortified Supply Depot (`[F]`)
- **Right-click / Shift+click**: Order selected Corps to march along the cheapest terrain route
- **Space**: Advance 1 turn (or toggle **Auto** to watch realms grow & clash live)
- **Custom Start**: Click any land hex on Earth to found your own capital with regional AI rivals

### Friction Atlas
- **1–4**: `Physical Relief`, `Reachability Waves`, `Chokepoint Heat`, `Natural Frontiers`
- **Left-click / Right-click**: Set supply origin and trace optimal route (or add/remove capitals in lens `4`)
