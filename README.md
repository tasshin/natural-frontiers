# Natural Frontiers

A pausable real-time geopolitical campaign on a continuous 0.25° Earth. In this game, **influence is a fluid**: every City, Port, Army and Fleet pumps its power into a GPU-simulated influence field. That field flows across fertile plains, races down great rivers, stalls against the Alps, Himalaya and Sahara, squeezes through Gibraltar and the Bosporus, and collides with rival powers in soft, contested marchlands. There are no hard borders.

Rust + `eframe`/`egui` + OpenGL 3.3 core (runs on macOS' GL 4.1 profile; no compute shaders).

## Quickstart

```bash
# 1. Download & bake real Earth data (NOAA ETOPO 2022 + Natural Earth).
uv run scripts/bake_world.py        # raw datasets in data/raw/ + data/overlays.bin
uv run scripts/bake_continuum.py    # data/continuum.bin (1440x720 terrain, rivers, sea classes)

# 2. Play.
cargo run --release
```

The prototype that used an H3 hex grid is preserved at the git tag `hex-v1`.

## Controls

| Input | Action |
| --- | --- |
| **Space** | Pause / resume |
| `1x 2x 4x 8x` | Simulation speed (1x = 1.5 simulated days per second) |
| **Left-drag** | Orbit the globe (a short click never orbits) |
| **Scroll** | Zoom |
| **Left-click** | Select a unit / city / port, or use the active tool |
| **Right-click** | March the selected Army or sail the selected Fleet there |
| **1 – 5** | Tools: Command, Found City (55), Build Port (60), Raise Army (50), Build Fleet (75) |
| **X** | Disband the selected Army / decommission the selected Fleet |
| **Esc** | Back to Command, clear the selection |

The top bar has the Era selector (Ancient, Napoleonic, Rail, Modern), the Theater selector (Europe & Med, Eurasia, Americas, Custom Start) and overlay toggles (Sea Control, Shipping Lanes, Rivers, Coastlines, Ref Borders, Ref Cities). In **Custom Start**, click any land on Earth to found your capital; regional AI rivals rise around it.

## How it plays

- **Cities** radiate land influence according to their size and the arability around them. They grow slowly on fertile, well-held land.
- **Ports** anchor a harbour on land and project naval control into the adjacent waters and straits.
- **Shipping Lanes** link a power's ports by real sea routes (via Suez from the Rail era, Panama in the Modern era). Trade flowing along a lane pumps its ports' land influence and earns maritime income. Where hostile sea control dominates a lane it throttles; the ribbon dims to amber or red and the choke point is reported. Blockading Gibraltar or the Bosporus with a fleet strangles a rival's overseas ports.
- **Armies** are mobile power-projection bubbles. They bend frontiers around themselves and leave a wake as they march. Supply comes from friendly influence where the army stands: **Supplied** (≥ 25%, reinforces), **Strained**, or **Cut off** (starving). Orders automatically choose between marching overland and an amphibious route via a friendly port. Embarked convoys are vulnerable to enemy fleets, and landing on an open beach costs days.
- **Manpower**: every land cell holds levy-eligible men in proportion to its arable area (plus a bonus for cities and harbours). Raising an army drafts up to 25k men from the 350 km basin around the muster City/Port (minimum 8k); replacements come out of the basin around the army. Drained basins farm less (harvest labor falls to 35% when fully drained) and regrow over ~800 days. There is no army or fleet cap: gold and manpower are the limits. Disbanding on friendly land sends 80% of the men home; armies within 110 km can merge (up to 45k).
- **Fleets** crew 4k sailors from the port's 280 km coastal basin, occupy its shipyard for 30–45 days (frozen while the port is heavily blockaded), cost ~0.95/day upkeep, and refit only within 300 km of a friendly port.
- **Combat** is continuous attrition between rival armies within ~130 km and fleets within ~175 km, weighted by men (or hull strength), supply, terrain and nearby cities. Casualties are tallied as war dead.
- **Capture**: an enemy army that overwhelms local influence, or holds an undefended City or Port for ~4 days, takes it. If a capital falls, the capital moves.
- **Economy**: harvest is the arable land under your fluid, integrated from the GPU field; add maritime trade, subtract upkeep.
- **Regional AI** founds frontier cities, builds ports and fleets, defends threatened cities, pushes contested marchlands, raids weakly held sites (including amphibious raids), and patrols or blockades shipping lanes.

## Code map

| File | Role |
| --- | --- |
| `src/continuum.rs` | Loads `NFRC0001` (`continuum.bin`) + overlays; era parameters; spherical math; cached land / sea connectivity |
| `src/gpu_sim.rs` | Influence PDE as a 4-attachment MRT fragment-shader ping-pong (fp32 fields), source splatting, 240x120 readback |
| `src/continuum_globe.rs` | Displaced-relief globe, live influence wash, sea-control sheen, coast / river / border lines, lane and route ribbons |
| `src/pathfind.rs` | 8-connected A* on the raster (antimeridian wrap, great-circle heuristic), string pulling + Chaikin smoothing, amphibious army routes |
| `src/campaign.rs` | Entities, GPU source construction, lanes, movement, supply, combat, capture, economy, AI, theater presets |
| `src/main.rs` | The `egui` application: real-time loop, HUD, markers, input |

## Development

```bash
cargo test                                          # continuum, pathfind, campaign, gpu_sim, globe
cargo run --release --example continuum_smoke      # real-GPU PDE calibration + geography checks + screenshot
```

`continuum_smoke` measures how far influence blooms on open plains in every era, down the Nile, Danube and Mississippi, and against the Alps, Himalaya and Sahara. It then runs the Europe & Med preset for 200 days, checks who holds which capital and sea, and writes `continuum_smoke.ppm`.

To capture the running app headlessly, set `NF_SCREENSHOT=out.ppm`. Optional companions: `NF_SCREENSHOT_AFTER=<seconds>` (default 8), `NF_SPEED=8`, `NF_THEATER=Eurasia`, `NF_ERA=rail` and `NF_SELECT_ARMY=1`.
