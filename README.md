# Natural Frontiers

A pausable real-time geopolitical campaign on a continuous 0.25° Earth. In this game, **influence is a fluid**: every City, Port, Army and Fleet pumps its power into a GPU-simulated influence field. That field flows across fertile plains, races down great rivers, stalls against the Alps, Himalaya and Sahara, squeezes through Gibraltar and the Bosporus, and collides with rival powers in soft, contested marchlands. There are no hard borders.

Rust + `eframe`/`egui` + OpenGL 3.3 core (runs on macOS' GL 4.1 profile; no compute shaders).

## Quickstart

```bash
# 1. Download & bake real Earth data (NOAA ETOPO 2022 + Natural Earth).
uv run scripts/bake_world.py        # raw datasets in data/raw/ + data/overlays.bin
uv run scripts/bake_continuum.py    # data/continuum.bin (1440x720 sim), data/visual_4k.bin (4K relief), data/places.bin (1,402 places)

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
| **Left-click** | Select a unit / city / port (Shift-click, Shift/Cmd-drag box, or double-click to multi-select), or use the active build tool |
| **Right-click** | March / sail selected unit(s) (snaps cleanly into hovered City or Port centers), or right-click a visible enemy unit to **Pursue** |
| **1 – 6** | Command Dock: Command, Found City (55), Build Port (60), Raise Army (50), Build Fleet (75), Raise Scout (20) |
| **S / M / H / X** | Split army (`S`), Combine / rally-merge selected armies (`M`), Hold (`H`), Disband / decommission (`X`) |
| **D / L / O** | Diplomacy tab (`D`), Imperial Ledger (`L`), collapsible Outliner (`O`) |
| **F12 / F9** | Save bug-report bundle to `runs/latest/reports/` (`F12`), live GPU pixel debug inspector (`F9`) |
| **Esc** | Back to Command, close modals, or clear selection |

The app opens on a **Start Screen** with a live 3D globe preview where you pick a scenario (**Europe & Med**, **Eurasia**, **Americas**, **Ancient Med**, **World Powers**, **Global 64**, or **Custom Start**), a starting epoch, and **Play a Nation** (from the list or directly on the globe) or **Watch Bots (Observer)** for an AI-only battle, or load a saved campaign. Playable games begin **paused** at Day 0 so you can survey your frontier and issue opening orders before pressing `Space` or clicking `▶`; Observer games start live at `2x` with full map visibility, speeds up to `16x` (keys `1`–`5`), live world standings, a **Next Front** battle jumper, and one-click mid-game **Take Command** (or **Switch to Observer Mode** from the Menu).

The top bar holds your realm crest, Era badge, Treasury & Manpower pills (with budget/levy breakdowns on hover), clickable Siege/Choke/Dispatch alerts, clock controls, Ledger (`L`), and the Menu dropdown (Scenario & Nation Select, Theater, Era, Restart, Save/Load, F12 Report, F9 Debug). The bottom-right strip toggles Fog, Sea Control, Shipping Lanes, Roads, Place Names, Map lines, and the Chronicle ticker. In **Custom Start**, click any land on Earth to found your capital; regional AI rivals rise around it.

## How it plays

- **Cities** radiate land influence according to their size and the arability around them. They grow slowly on fertile, well-held land.
- **Ports** anchor a harbour on land and project naval control into the adjacent waters and straits.
- **Shipping Lanes** link a power's ports by real sea routes (via Suez from the Rail era, Panama in the Modern era). Trade flowing along a lane pumps its ports' land influence and earns maritime income. Where hostile sea control dominates a lane it throttles; the ribbon dims to amber or red and the choke point is reported. Blockading Gibraltar or the Bosporus with a fleet strangles a rival's overseas ports.
- **Armies** are mobile power-projection bubbles. They bend frontiers around themselves and leave a wake as they march. Supply comes from friendly influence where the army stands: **Supplied** (≥ 25%, reinforces), **Strained**, or **Cut off** (starving). Orders automatically choose between marching overland and an amphibious route via a friendly port. Embarked convoys are vulnerable to enemy fleets, and landing on an open beach costs days.
- **Manpower**: every land cell holds levy-eligible men in proportion to its arable area (plus a bonus for cities and harbours). Raising an army drafts up to 25k men from the 350 km basin around the muster City/Port (minimum 8k); replacements come out of the basin around the army. Drained basins farm less (harvest labor falls to 35% when fully drained) and regrow over ~800 days. There is no army or fleet cap: gold and manpower are the limits. Disbanding on friendly land sends 80% of the men home; armies within 110 km can merge (up to 45k).
- **Fleets** crew 4k sailors from the port's 280 km coastal basin, occupy its shipyard for 30–45 days (frozen while the port is heavily blockaded), cost ~0.95/day upkeep, and refit only within 300 km of a friendly port.
- **Combat** is continuous attrition between rival armies within ~130 km and fleets within ~175 km, weighted by men (or hull strength), supply, terrain and nearby cities. Casualties are tallied as war dead.
- **Morale & routs**: fighting wears down an army's morale, faster when it is outnumbered, flanked or cut off. An army that breaks routs for 8 days, ignoring orders and taking heavy losses in the pursuit; one that breaks with no line of retreat surrenders.
- **Capture**: an enemy army that overwhelms local influence, or holds an undefended City or Port for ~4 days, takes it. If a capital falls, the capital moves.
- **Occupation unrest**: captured cities start restless. They pay little, cannot build or recruit, and settle over ~240 days (2.5x faster with a full garrison nearby). Leave one restless and under-garrisoned for 30 days and it rises to rejoin its old realm.
- **City slots**: a Village holds 1 building, a Town 2, a City 3 and a Metropolis 4 (capitals get 1 more, and some techs add slots). Demolish a building to make room.
- **Economy**: harvest is the arable land under your fluid, integrated from the GPU field; add maritime trade, subtract upkeep. Governing costs take a growing share of a large realm's income, buildings and units cost more as your income grows, and graft eats into an idle hoard.
- **Technology (`T`)**: 36 techs in 6 branches, two steps per tier, paid for with universities and research patronage.
- **Peace terms**: a running war score (cities taken, armies routed, losses) decides what a beaten realm will sign away. Offer any mix of cities and gold in either direction from the **Terms…** button in Diplomacy.
- **Supremacy**: from day 365, a realm with 45% of world power (30% with more than 12 realms, 60% in a duel) and a clear lead over the next strongest claims supremacy. If it holds on for 240 days it wins. Everyone sees the countdown, rivals turn on the claimant, and it runs backwards while the claimant is below the mark. Conquering every rival still wins outright.
- **Military Fog of War & Scouts**: relief and coastlines stay legible like an atlas, while enemy armies, fleets, scouts, sieges, and blockades hide outside live vision until spotted (leaving fading 45-day last-seen intel ghosts). Sight scales with elevation (+35% horizon at 2,000 m) and shadows behind mountain ridges. AI realms obey the exact same per-polity LOS fog and intel memory. Fast Scouts (`[6]`) ride overland or launch dispatch boats from any coast.
- **Diplomacy & Alliances (`D`)**: campaigns open at Peace (`Peace`, `War`, `Alliance`), with border friction, decaying goodwill, defensive/coalition calls to arms, shared allied vision/supply/trade lanes, Allied War Target beacons, proactive gold subsidies, graduated subsidy demands from strained allies, and endgame balance-of-power pact breaks.
- **Adaptive score**: a timeless orchestral soundtrack follows your strategic situation, crossfading between Atlas (start screen), Peacetime (two rotating cues), Tension (hostile borders or a quiet war), War (combat near your cities or forces, sieges, fresh declarations), Crisis (multi-front pressure or your cities besieged), Supremacy (≥ 40% of all cities), and Victory / Defeat stings. It escalates after ~5 s of sustained fighting, relaxes only after ~35 s of calm, and ducks while paused. Volume & mute live under the 🔊 button in the top bar (saved to `saves/audio.json`).
- **Regional AI**: multi-order theater turns (up to 6 routes/turn) with tactical retreats, siege defense, frontier staging, rally-merging, wartime mobilization, naval wolfpacks, convoy hunting, and symmetric fog-of-war scouting.

## Code map

| File | Role |
| --- | --- |
| `src/continuum.rs` | Loads `NFRC0001` (`continuum.bin`) + overlays; era parameters; spherical math; cached land / sea connectivity |
| `src/gpu_sim.rs` | Influence PDE as a 4-attachment MRT fragment-shader ping-pong (fp32 fields), source splatting, 240x120 readback |
| `src/continuum_globe.rs` | Displaced-relief globe, live influence wash, sea-control sheen, coast / river / border lines, lane and route ribbons |
| `src/pathfind.rs` | 8-connected A* on the raster (antimeridian wrap, great-circle heuristic), string pulling + Chaikin smoothing, amphibious army routes |
| `src/campaign.rs` | Entities, GPU source construction, sea lanes & trade trunks, movement, supply, combat, fog/LOS & scouts, diplomacy, economy, AI, theater presets |
| `src/stakes.rs` | Supremacy, peace terms & war score, occupation unrest, morale & routs, governing costs & graft, building slots |
| `src/tech.rs` | The 36-tech tree and its effects |
| `src/music.rs` | Mood signals, hysteresis director and the crossfading `rodio` playback thread for `assets/music/` (generated by `scripts/gen_music.py`) |
| `src/telemetry.rs` | Session event log (`runs/latest/events.jsonl`), periodic snapshots, save/load with `.field` sidecars, F12 bug-report bundles |
| `src/main.rs` | The `egui` application: real-time loop, full-bleed grand-strategy HUD, markers, outliner, ledger, input |

## Development

```bash
cargo test --release                                # unit & integration tests
cargo run --release --example soak_sim -- --days 500 # headless multi-power balance soak (~125 days/s)
cargo run --release --example continuum_smoke       # real-GPU PDE calibration + geography checks + screenshot
```

`continuum_smoke` measures how far influence blooms on open plains in every era, down the Nile, Danube and Mississippi, and against the Alps, Himalaya and Sahara. It then runs the Europe & Med preset for 200 days, checks who holds which capital and sea, and writes `continuum_smoke.ppm`.

To capture the running app headlessly, set `NF_SCREENSHOT=out.png`. Optional companions: `NF_SCREENSHOT_AFTER=<seconds>` (default 8), `NF_START_SCREEN=1`, `NF_OBSERVER=1`, `NF_SPEED=8`, `NF_THEATER=Eurasia`, `NF_NATION=Ottomans`, `NF_ERA=rail`, `NF_CAMERA=lat,lon,dist`, `NF_SELECT_ARMY=1`, `NF_OPEN_TECH=1`, `NF_DEMO_STAKES=treaty|city|army|claim` (stages a war, an occupied city and a supremacy bid), and `NF_DEMO_SCOUT=lat,lon`. Set `NF_MUSIC=0` to start without music (automated captures are always silent). See `PLAN.md` for the full living roadmap and phase notes.

## License

MIT — see [LICENSE](LICENSE).
