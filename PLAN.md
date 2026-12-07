# Natural Frontiers — Living Design & Engineering Plan

> Last updated: 2026-12-07 (`main` @ `936a0f9` + Phase 3a, original hex prototype tagged `hex-v1` @ `5e3e70d`).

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

### Phase 1 — Local Manpower, Levies & Real War Costs *(Done)*
Implemented (`src/campaign.rs`, `src/main.rs`, `src/telemetry.rs`, `examples/soak_sim.rs`):
- **Demographic grid:** `manpower_health` (0..1) on the `240×120` snapshot grid; levy capacity `area × land_frac × arability × LEVY_DENSITY` plus city/harbour bonuses. Saved sparsely (`(cell, h×255)` for depleted cells only); Phase 0 saves load at full health.
- **Real troops:** `Army.men_k` (standard corps 25k, min muster 8k, max 45k). Musters, replacements and fleet refits draw from local basins (heartland cells first); drained cells cut harvest labor (`0.35 + 0.65 × health`) and regrow over ~800 days. Upkeep 0.025/k-man/day; casualties tracked as `casualties_k`.
- **No hard caps:** `MAX_ARMIES` / `MAX_FLEETS` removed. Disband (80% of men return home on friendly land) and merge (within 110 km, up to 45k).
- **Naval regime:** 4k-sailor crews from the port's 280 km coastal basin, era-scaled shipyard cooldown (frozen when blockade > 60%, launches refused at ≥ 55%), 0.95/day squadron upkeep, refits only near friendly ports.
- **AI:** fiscal-headroom gating, deepest-basin muster sites, remnant merging, disband when broke, escort-first fleet saving, launch only from open ports with no superior enemy squadron within 220 km, no hunting much stronger fleets.
- **HUD:** troop-count badges, manpower readout, live Raise/Build validation tooltips, Disband/Merge/Decommission buttons (`X`), basin/sailor/shipyard readouts, F9 `manpower_health`.

### Phase 2a — Sea Lanes & Maritime Trade Economy *(Done)*
Implemented (`src/campaign.rs`, `src/continuum.rs`, `src/continuum_globe.rs`, `src/main.rs`, `src/telemetry.rs`, `examples/soak_sim.rs`):
1. **Era single-leg reach (`EraParams::shipping_max_km`):** `Ancient 1,200 km`, `Napoleonic 3,200 km`, `Rail 6,500 km`, `Modern 14,000 km`. Longer voyages relay through waystation ports (Brest → Greenland 2,987 km → St. John's 1,505 km; direct Brest → St. John's is 3,495 km).
2. **Hinterland export wealth (`Port::export_wealth`):** every land cell's labor-weighted harvest (`area × land_frac × arability × labor × share`) plus each City (`0.6 × size × (0.4 + 0.6 × arability)`) is credited to the owner's ports within `PORT_HINTERLAND_KM = 420`. Weights are `w = 1/(1+(d/180)²)`. A cell exports `max w` (the reach of its *nearest* port), split among ports in proportion to `w`. So sister ports divide a basin, and a second harbour only adds the coverage it is genuinely closer to. GPU field: rich hubs land at ~1.8–2.5, Gibraltar at ~0.1, Malta at ~0.01.
3. **Sea-leg graph (`rebuild_lanes`):** route legs to each port's 6 nearest partners (`LANE_MIN_KM ..= shipping_max_km`, or a ≥ 40 km coastal feeder between sister ports within 220 km). Then build a Kruskal spanning forest (relay chains are never dropped), add local legs up to 3 per port (no triangles, no leg "behind" a nearer neighbour on the same heading, no parallel > 600 km long haul from a sister port), and add up to 2 shortcut cross-links where the graph detour is > 1.6× the direct leg.
4. **Trade trunks (`Campaign::trunks`, rebuilt every snapshot):** for port pairs with both `export_wealth ≥ 0.12` and span ≥ 320 km, a hop-limited cheapest path (≤ 4 legs, cost `km / max(thr, 0.1)`, ≤ 3.2 × reach) is priced by `potential = √(w_a w_b) × climate × distance decay × 0.9^(hops−1)`. Each port keeps its top 3 trunks. Each endpoint's budget `TRADE_SHARE (0.55) × w` fills as linear partner wealth × reach accumulates (saturating at 1.2), capped per *sister cluster* so that splitting either basin across harbours mints no extra gold. The budget is then split across trunks by potential, multiplied by the **weakest leg's throughput**, and gets a +15% entrepôt bonus per relay (max 2).
5. **Flows:** `ShippingLane::{cargo_value, trunk_count}` and `Port::{own_trade, transit_cargo}`. `incoming_lane_feed = (own + transit)/0.8 + 0.15` lifeline when any connected lane is open, clamped to 0..2 and smoothed, so relay ports (Malta, Gibraltar, Greenland) light up with land pull and sailors when cargo flows and fade when blockaded.
6. **UI:** lane ribbons scale width (`RibbonPath::width_scale`, 0.55× feeder → 1.85× artery) and brightness with `cargo_value`. The Shipping Lanes panel is sorted by cargo, with `+X/d`, throughput, km and trunk count, plus a top-trunks summary (`Brest > Greenland > St. John's`). The Port inspector shows export wealth, own/transit trade, a Waystation / Entrepôt badge, lane feed, blockade, sailors and shipyard. Hover labels are era-aware for Suez and Panama (`continuum::canal_label`).
7. **AI fiscal headroom:** a new non-existential army needs `net ≥ 0.92/day` (`25k × 0.025 + 0.30`). A fleet needs `net ≥ 1.25/day`, or `≥ 0.45` for an escort. A broke realm (`treasury < 10 && net < −0.35`, or `treasury ≤ 0 && net < 0`) sheds an army (it keeps both of its last two while a site is besieged), or else pays off a docked squadron. If no squadron is docked it sails one home, and with no harbour left it decommissions at sea.
8. **Compatibility & tooling:** all new fields use `#[serde(default)]`, and loads re-plan the lane graph (`lanes_dirty`). Phase 1 saves (including a live day-1856 session) load and trade. Britain's Europe preset gains a Dublin harbour, without which its only rich port was Portsmouth. The soak scorecard adds day-0 trade, a port wealth/trade table, top trunks and a `deficit spiral` warning.

### Phase 2b — Economy, Infrastructure (Roads & Walls) & Tech Sinks
Give surplus treasury meaningful long-term strategic tradeoffs:
- **Dynamic GPU infrastructure layer (`infra_tex`):**
  - **Roads / Railways:** Paint high-conductance corridors directly into the GPU terrain fluid, boosting influence flow, supply, and march speed along funded routes.
  - **Walls / Fortified Lines:** Paint directional low-conductance barriers that dam rival influence and multiply local defense.
- **City investments & research:** Granaries/markets, shipyards, administrative reach, and era/tech research (logistics, artillery, naval range, telegraphy/command).

### Phase 3a — Military Fog of War, Scouts & Pursuit *(Done)*
Implemented (`src/campaign.rs`, `src/continuum_globe.rs`, `src/main.rs`, `src/telemetry.rs`, `examples/soak_sim.rs`):
1. **Military fog, not a blackout:** relief, coastlines and rivers always read like an atlas. Outside live vision the globe shader (`u_vision` R8 `240×120` mask, `GlobePaintOptions::fog_enabled`) desaturates and cools the terrain, scales the land wash to ~0.42× and sea sheen to ~0.28×, and lays a slow parchment / sea-haze mist (`fog × 0.32–0.40`) with a faint luminous rim where sight meets mist. Rival territory and cities stay as dimmed rumor; **rival Armies, Fleets, Scouts, lane stretches, battle pulses, sieges and blockade rings are hidden** until seen. Top-bar `Fog` toggle (on by default, logged as `fog_toggle`).
2. **Live vision (`Campaign::vision`, derived, never saved):** the snapshot base `max(smoothstep(0.05, 0.14, land[me]), smoothstep(0.06, 0.16, sea[me]))`, maxed with smooth sight discs (1.0 inside `0.78 r`, 0 at `r`): Cities 360 km, Ports 380, Armies 340, Fleets 520, Scouts 620, busy lane samples (throughput > 0.15) 180. Rebuilt every snapshot and refreshed every tick (discs rasterized over bounding boxes, negligible cost), so units push the mist back between readbacks. `vision_at` (bilinear) / `is_visible_to_player` (`>= 0.35`); 1.0 everywhere with fog off or no living player.
3. **Intel & last-seen ghosts (`Campaign::intel: Vec<IntelContact>`):** each tick rival units in sight upsert a live contact; when one slips out of sight its contact stays at the **last-seen spot** as a fading ghost badge (`~25k · 12d`, alpha 0.65 → 0.15 over 45 days). Ghosts are removed after 45 days, when their realm falls, or when live vision `>= 0.45` sweeps the spot and the unit is gone or > 100 km away. Ghosts are hoverable and clickable (`Last seen 14d ago — ~25k (Austria)`).
4. **Scouts (`Campaign::scouts`, `[6] Raise Scout (20)`):** 20 gold, 1k riders from the muster basin, 0.08/day upkeep, 620 km sight, 1.85× army speed on the same ground, and 1.35× convoy speed at sea. They can **take to dispatch boats from any coast**: a virtual embark point at the nearest shore feeds `find_army_route`, and open-water targets get a land-to-coast leg plus a sea path. Scouts emit no influence and capture nothing. An enemy army (on land, < 95 km), enemy fleet (scouts at sea, < 130 km) or enemy scouts (< 75 km) harries them at 35 health/day. At 0 they dissolve (`Your 1st Scouts were intercepted and lost!`, +1k dead). They recover 8/day in friendly influence. Recall on friendly land returns 0.8k men. AI realms keep about one detachment watching rival cities from a 220 km standoff, with at most one new detachment per 90 days.
5. **Pursuit / intercept (`PursuitTarget`, `pursue` on Army / Fleet / Scout):** right-click a visible rival unit with one of yours selected. Fleets lock onto squadrons or embarked convoys (army or scouts), armies onto armies or scouts ashore, and scouts shadow anything. Pursuers re-plot every 2 days once the quarry has drifted > 75 km from their route's end. The chase drops cleanly when the quarry is destroyed, changes element (lands or puts to sea), or (player units) leaves live vision. In that last case the unit re-plots to the **last-seen** position, never the hidden live one, and logs `lost sight of …; heading to last known position.` Plain orders cancel pursuit. HUD: pulsing target reticle on the quarry, `Pursuing <name>` in the inspector, dashed live-sight circle around the selected unit.
6. **HUD hygiene under fog:** stack chips, hover tooltips and the city / port inspectors never leak hidden units or sieges (`Beyond your sight`). A selected rival unit that slips into the fog is deselected. Missing-glyph `→` replaced with `>`.
7. **Compatibility & tooling:** every new field uses `#[serde(default)]` (`fog_enabled` defaults true), so Phase 2a saves load with no scouts, intel or pursuit, and vision is rebuilt on load. `summary.txt` reports scouts per realm plus fog / intel counts. The soak scorecard counts scouts raised. `raise_scout`, `disband_scout`, `order_scout`, `pursue` and `fog_toggle` are logged to `events.jsonl`. Dev hook `NF_DEMO_SCOUT=lat,lon` places and selects a player scout, and `NF_SCREENSHOT=*.png` now writes PNG directly.

### Phase 3b — OODA / Command Latency (design fork still open)
- *Geographic courier delay:* orders travel physically from capital to armies / fleets along roads, rivers and sea lanes (and intel returns the same way, so contacts arrive already stale), shrinking dramatically with telegraphy / radio.
- *WEGO campaign seasons:* issue orders during a planning council, then watch a technology-scaled campaign window play out (6–12 months Ancient → 3 months Napoleonic → 1 month Rail → real-time Modern).
- Possibly combine both (toggleable campaign mode). Also: fog for the AI (today the AI stays omniscient), spy networks, patrol frigates as dedicated pickets.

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
- Soak scores use the CPU field approximation, where harvest runs lower than on the GPU field (France: ~1.2–2 vs ~4 gold/day). Export wealth and trade also come out ~2× lower there (Brest W 0.41 CPU vs ~1.0 GPU).
- Russia (Kronstadt ↔ Sevastopol) and Egypt's Red Sea port (Suez) have no intra-realm trunk before the Railway Age: the leg exceeds 3,200 km or the canal is closed. Foreign-port trade waits for the Phase 4 diplomacy hook.
- Peru's CPU-field harvest (~0.09) still leaves it broke in the Americas soak. It now pays off its squadron, so the deficit is far shallower (min −152 vs −339 at `b0b6d94`).
- The AI is still omniscient under fog: it neither respects the player's fog nor keeps its own intel (Phase 3b).
- Keep `runs/` and `saves/` gitignored so local telemetry and saves never pollute commits.
