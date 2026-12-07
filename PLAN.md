# Natural Frontiers — Living Design & Engineering Plan

> Last updated: 2026-12-07 (`main` @ `eb1613b`, original hex prototype tagged `hex-v1` @ `5e3e70d`).

## Core Thesis
Real Earth geography drives power projection, logistics, and conflict on a smooth continuous globe — no hexes, no scripted historical railroads. Cities radiate authority like a terrain-guided fluid (pouring down fertile valleys and rivers, pooling in basins, stalling at mountains and deserts), armies project mobile pressure wakes, ports open shipping-lane pipes across oceans, and fleets project naval sea control that protects or chokes strategic straits.

## Current Baseline (Implemented)
- **Earth raster (`scripts/bake_continuum.py` -> `data/continuum.bin`):** `1440×720` (0.25°) elevation, ruggedness, arability, overland conductance, downstream river vectors, water classes with carved straits, era-gated Suez/Panama canals, preserved strategic islands (Malta), and `NE1_50M_SR` physical relief.
- **GPU fluid simulation (`src/gpu_sim.rs`):** OpenGL 3.3 Core `RGBA32F` MRT ping-pong PDE for 8-polity land influence + 8-polity naval sea control (~1.8 ms/substep, ~120 FPS on Apple Silicon) with downsampled `240×120` readback at ~4 Hz.
- **Smooth 3D globe & HUD (`src/continuum_globe.rs`, `src/main.rs`):** Displaced relief mesh, luminous soft overlapping washes (no hard borders), contested marchland shimmer, sea-control sheen, pulsing/blockaded shipping-lane ribbons, deterministic unit fan-out, siege/contested indicators, and hover/click-cycle inspection.
- **Pausable real-time campaign (`src/pathfind.rs`, `src/campaign.rs`):** Continuous `(lat, lon)` Cities, Ports, Armies (with automatic port embarkation & beach landings), Fleets, 4 eras (`Ancient`, `Napoleonic`, `Rail`, `Modern`), 3 regional theaters + Custom Start, and regional AI.

---

## Roadmap

### Phase 0 — Iteration, Telemetry & Bug-Report Foundation *(Done)*
Implemented (`src/telemetry.rs`, `examples/soak_sim.rs`, `src/main.rs`, `src/gpu_sim.rs`):
1. **Live session logs (`runs/latest/`):** Append-only `events.jsonl` + periodic atomic `state.json` (every 5 sim-days, on pause, on exit).
2. **One-key bug report bundle (`F12` / HUD `Report` button):** Saves `screenshot.png`, frozen `state.json`, `state.field`, `recent_events.jsonl`, and `summary.txt` into `runs/latest/reports/day_XXXX_YY/`.
3. **Full Save / Load (`saves/*.json` + `--load` / HUD `Load` menu):** Complete `serde_json` state plus 450 KB `.field` sidecar with ~2 ms GPU fluid restore via `seed_from_snapshot`.
4. **Debug pixel inspector (`F9`):** Live exact GPU pixel readout (`px`, `water_class`, `land_component`, `land_cond`, `arability`, `river_rank`, raw 8-polity land/sea values) + frame timing.
5. **Headless balance soak runner (`examples/soak_sim.rs`):** Fast AI-vs-AI multi-hundred-day balance scorecard (`~120 days/s`).

### Phase 1 — Local Manpower, Levies & Real War Costs *(Done, uncommitted)*
Implemented (`src/campaign.rs`, `src/main.rs`, `src/telemetry.rs`, `examples/soak_sim.rs`):
- **Demographic grid:** `manpower_health` (0..1) on the `240×120` snapshot grid; levy capacity `area × land_frac × arability × LEVY_DENSITY` plus city/harbour bonuses. Saved sparsely (`(cell, h×255)` for depleted cells only); Phase 0 saves load at full health.
- **Real troops:** `Army.men_k` (standard corps 25k, min muster 8k, max 45k). Musters, replacements and fleet refits draw from local basins (heartland cells first); drained cells cut harvest labor (`0.35 + 0.65 × health`) and regrow over ~800 days. Upkeep 0.025/k-man/day; casualties tracked as `casualties_k`.
- **No hard caps:** `MAX_ARMIES` / `MAX_FLEETS` removed. Disband (80% of men return home on friendly land) and merge (within 110 km, up to 45k).
- **Naval regime:** 4k-sailor crews from the port's 280 km coastal basin, era-scaled shipyard cooldown (frozen when blockade > 60%, launches refused at ≥ 55%), 0.95/day squadron upkeep, refits only near friendly ports.
- **AI:** fiscal-headroom gating, deepest-basin muster sites, remnant merging, disband when broke, escort-first fleet saving, launch only from open ports with no superior enemy squadron within 220 km, no hunting much stronger fleets.
- **HUD:** troop-count badges, manpower readout, live Raise/Build validation tooltips, Disband/Merge/Decommission buttons (`X`), basin/sailor/shipyard readouts, F9 `manpower_health`.

### Phase 2 — Economy, Infrastructure (Roads & Walls) & Tech Sinks
Give surplus treasury meaningful long-term strategic tradeoffs:
- **Dynamic GPU infrastructure layer (`infra_tex`):**
  - **Roads / Railways:** Paint high-conductance corridors directly into the GPU terrain fluid, boosting influence flow, supply, and march speed along funded routes.
  - **Walls / Fortified Lines:** Paint directional low-conductance barriers that dam rival influence and multiply local defense.
- **City investments & research:** Granaries/markets, shipyards, administrative reach, and era/tech research (logistics, artillery, naval range, telegraphy/command).

### Phase 3 — Fog of War, Scouting & OODA Command Cadence
Replace omniscient certainty with genuine operational risk:
- **Fog of War:** Veil distant rival lands in parchment/mist; retain dated intelligence markers ("Last seen 80 days ago") instead of live enemy positions.
- **Probing the fog:** Scouts / light cavalry, patrol frigates, merchant shipping lanes, and spy networks lift mist and refresh intel.
- **OODA / Command latency (design fork to settle when starting Phase 3):**
  - *Geographic courier delay:* Orders travel physically from capital to armies/fleets along roads, rivers, and sea lanes (and intel returns the same way), shrinking dramatically with telegraphy/radio.
  - *WEGO campaign seasons:* Issue orders during a planning council, then watch a technology-scaled campaign window play out (e.g. 6–12 months in Ancient → 3 months Napoleonic → 1 month Rail → real-time Modern).
  - Possibly combine both (toggleable campaign mode).

### Phase 4 — Political Settlements & Borders Layer
Keep raw fluid influence as the living substrate; add diplomacy on top:
- Treaties and peace settlements crystallize formal borders (snapping to rivers, ridges, or equilibrium contours).
- Tension and claims build organically whenever real fluid influence drifts across a settled diplomatic border.

### Phase 5 — Visual & Cartographic Polish
- **4K visual relief (`4096×2048`)** + coast/ridge-masked fluid shader (sharper fjords, Greek islands, and Alpine valleys with zero PDE slowdown) and optional zoomed high-res regional theater grids (~5 km/px).
- **Real world place names** pulled from `data/raw/ne_50m_places` (replacing procedural `"Gate Berlin"` / `"Burg London Harbour"` fallbacks).

---

## Known Quirks & Open Notes
- Nile corridor reads softer than Mississippi/Danube/Ganges due to smoothed desert-edge arability in `bake_continuum.py`.
- AI early amphibious raids hit undefended coastal ports aggressively (less churn after Phase 1, but still worth watching).
- Americas soak still stalls (no captures in the second half), and Peru runs a deficit on thin Andean harvest. Both predate Phase 1.
- Soak scores use the CPU field approximation, where harvest runs lower than on the GPU field (France: ~1.2–2 vs ~4 gold/day).
- Keep `runs/` and `saves/` gitignored so local telemetry and saves never pollute commits.
