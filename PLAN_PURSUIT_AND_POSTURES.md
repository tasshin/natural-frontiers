# Plan: Pursuit Intercepts, Unit Postures & Army Entrenchment

*Status: Implemented.*

## Why This Matters

Right now fleet (and army) following feels sluggish and forces manual intercept micro-management:

1. **Pure tail-chase on a flat 2-day timer:** `update_pursuits` (`src/campaign.rs`) routes pursuers to the quarry's current `(lat, lon)` at most every `PURSUIT_REPATH_DAYS = 2.0` once the quarry drifts `> 75 km`. At naval speeds (`160 km/day` Napoleonic, `380` Rail, `650` Modern), two days of lag puts the waypoint `320–1,300 km` behind the target — wider than `FLEET_ENGAGE_KM` (`175 km`) and, from Rail onward, wider than `FLEET_VISION_KM` (`380 km`). Pursuers sail into empty wake and drop lock into fog.
2. **Equal speeds + zero combat drag:** Two supplied fleets sail at identical speed, and `in_combat` imposes no movement penalty. A dog-curve pursuit behind the stern never closes on a moving equal, and crossing fleets can trade one tick of fire and glide straight past each other.
3. **Manual intercepts drop tracking:** `order_fleet` clears `pursue`, so a manually plotted intercept course ends at the clicked water pixel while the rival continues out of range.
4. **Amplified by the incoming tech overhaul (`src/tech.rs`):** Per-polity `PolityTechEffects` introduces differentiated `fleet_speed_km_per_day`, `army_speed_km_per_day`, `vision_mult` (Optics), and `order_cooldown_days` (Signaling). Once players face multi-day command cooldowns and uneven unit speeds/sight radii, manual intercept micro becomes impossible — local command needs real intercept geometry and autonomous engagement rules.

---

## Design

### 1. Lead-Intercept Geometry & Adaptive Steering

Replace dumb tail-chasing in `update_pursuits` with honest, velocity-based interception:

- **Observed velocity (fog-honest):** Record each unit's transient (`#[serde(skip)]`) position delta / smoothed velocity vector `(vel_lat, vel_lon)` or `(speed_km_per_day, bearing)` during `move_units` / `move_scouts`. Pursuers solve intercepts strictly from observed motion — never peeking at hidden enemy waypoints.
- **Bounded lead-intercept solver:** Given pursuer effective speed $v_p$ (pulling from `PolityTechEffects` + supply + damage modifiers) and quarry observed velocity $\vec{v}_q$:
  - Solve the standard quadratic intercept time $t$ on the local tangent plane; if no positive real solution exists (quarry faster and opening), aim along a capped lead projection so the pursuer cuts corners rather than aiming backward.
  - Clamp lookahead to a sensible horizon (e.g. `t_lead <= min(2.5 days, dist / v_p)`) so a sharp enemy turn doesn't send the pursuer far off course.
  - Validate the lead point against navigable water (fleets) or passable land (armies); if land/impassable terrain blocks the lead point, fall back to the quarry's current position.
- **Speed- and distance-scaled repath cadence:** Replace the flat `PURSUIT_REPATH_DAYS = 2.0` cooldown with a dynamic interval scaled to quarry/pursuer speed and separation — roughly targeting `~45–60 km` of quarry travel between A* re-plots, clamped to e.g. `[0.25, 2.0]` days.
- **Direct close-range steering (no A* lag):** When separation falls inside a close-range band (e.g. `<= 450 km` for fleets, `<= 220 km` for armies) and the direct great-circle segment to the intercept/quarry point crosses strictly navigable water (fleets) or passable land without steep obstacles (armies), update the single steering waypoint directly each tick. This eliminates close-quarters lag while keeping land/strait avoidance intact via A* whenever geography intervenes.
- **Symmetric fog rules preserved:** Both player and AI pursuers use the exact same `update_pursuits` path. When a quarry exits live vision, pursuit still drops cleanly and heads to the last-seen position (no omniscient tracking).

### 2. Combat Friction & Damage Speed Scaling

Make contact inside engagement distance meaningful and decisive:

- **Combat movement drag:** Apply a maneuver multiplier while `in_combat` (`~0.65–0.70` for fleets, `~0.55–0.65` for armies ashore). Passing squadrons no longer skate through `175 km` in a single tick without a real action.
- **Hull-damage speed scaling (fleets):** Tie fleet top speed modestly to hull integrity, e.g. `0.75 + 0.25 * (strength / 100.0)`. Healthy squadrons can run down crippled raiders; battered fleets pay a real price if caught far from port.

### 3. Fleet & Army Postures (Stances)

Add a persistent tactical posture to both `Fleet` and `Army`:

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnitPosture {
    /// Automatically track and engage visible wartime hostiles within engagement distance.
    #[default]
    Engage,
    /// Strictly obey movement/station orders; never auto-pursue passing hostiles.
    Hold,
}
```

- **Backwards compatibility:** Store `#[serde(default)] pub posture: UnitPosture` on `Army` and `Fleet` (omitted when `Engage` via `skip_serializing_if` or defaulted cleanly so older saves load as `Engage`).
- **Behavior under `Engage` (default):**
  - Runs autonomously each tick (bypasses `order_cooldown_days` since it reflects standing rules of engagement, not a fresh capital courier).
  - **Fleets:** If `pursue.is_none()` and a visible hostile fleet (within `FLEET_ENGAGE_KM`) or embarked convoy (within `CONVOY_INTERCEPT_KM`) lies in range — or slightly wider tactical reaction band when idle on station — automatically latch `pursue` onto the closest/highest-priority target (preferring active combat partners and vulnerable convoys).
  - **Armies (ashore):** If `pursue.is_none()`, not embarked, and not mid-siege on an enemy city, auto-latch onto a visible wartime enemy army entering `ARMY_ENGAGE_KM` (respecting `pursue_overland = true` so land armies don't randomly embark during a local engagement).
  - **Auto-latch guardrails:**
    - Distinguish auto-latched pursuit from player-ordered pursuit (transient `auto_pursue_origin: Option<(f32, f32)>` or flag) so an auto-latch respects a sensible leash (e.g. won't drag a blockading squadron 2,000 km across an ocean away from its strait, or optionally breaks off if hull/men fall critically low unless explicitly ordered).
    - Respect `Hold` strictly for retreats, blockades, sieges, and bypasses.
- **Behavior under `Hold`:**
  - Never auto-latches onto passing hostiles. Still fires back if an enemy closes inside engagement range, but keeps sailing to port / holding a strait / continuing a siege without diverting.
  - Explicit player right-click pursuit still works if commanded directly.
- **AI usage:** AI realms can set `Hold` when pulling damaged fleets (`< 48%`) back to port or holding a critical blockade/siege, and `Engage` for hunter/wolfpack/intercept forces — eliminating the risk of retreating AI fleets turning around to die.
- **Future extension:** Room to add `Evade` later (actively steers clear of superior visible contacts) without breaking saves or mental model.

### 4. Army Entrenchment

Give armies on land the ability to anchor open fronts (river lines, mountain passes, gaps between cities) without requiring a separate button:

- **State (`Army`):** Add `#[serde(default)] pub entrenchment: f32` (`0.0..=1.0`, normalized fraction of the polity's current tech cap; omitted/zero on legacy saves).
- **Digging & movement:**
  - Any stationary, non-embarked, non-landing army on supplied land builds `entrenchment` toward `1.0` over ~12–18 days (slower when `Strained`, paused and slowly eroding when `CutOff` or actively under heavy combat).
  - Moving clears `entrenchment` (immediate reset to `0.0`, or rapid drain per km marched).
  - **Synergy with `UnitPosture`:** Under `Hold`, an army refuses to chase passing rivals and keeps its earthworks; under `Engage`, a rival marching nearby can bait it out of its trenches to intercept.
- **Tech doctrinal arc (`src/tech.rs` Warfare branch):**
  - Base / Ancient: light palisades (`+0.25` max defense bonus).
  - `Artillery`: field redoubts (`+0.45` max defense bonus).
  - `Rifling`: deep trench warfare peak (`+0.85` max defense bonus — industrial stalemate where frontal assaults bleed).
  - `CombinedArms`: attacker bonus that pierces a large share (e.g. `50–60%`) of enemy entrenchment, restoring maneuver warfare in the Modern tier.
- **Stacking & counterplay (`defense_at`):**
  - Avoid unkillable alpine Bastions by taking `max(city_or_port_fort_bonus, entrench_bonus)` (or diminishing overlap), keeping fieldworks for open ground while cities handle urban defense.
  - Flanking and logistics stay the decisive counter: severing supply (`CutOff`) stops digging and erodes earthworks so encirclement cracks lines that frontal attacks cannot.
- **Map & inspector readability:**
  - Subtle chevron/earthwork arc around entrenched army badges on the globe (visible when scouted through fog) and an `Entrenched XX% (+0.xx def)` readout in the Army inspector.

### 5. UI, Controls & Telemetry

- **Inspector & Multi-Select Bar (`src/main.rs`):**
  - Compact `Engage | Hold` toggle in the single `Army` inspector, single `Fleet` inspector, and group action bar (when armies or fleets are selected).
  - Hotkey `[P]` toggles posture for the selected armies/fleets (unused in current bindings: `Space, F9, L, D, O, F12, 1-6, Esc, X, S, M, H`).
  - Show a subtle `HOLD` tag in the Outliner / unit inspector when a unit sits in `Hold` posture (keep `Engage` visually quiet as the default), plus entrenchment progress on stationary armies.
- **Actions & Telemetry (`src/main.rs`, `src/telemetry.rs`):**
  - Add `UnitAction::SetPosture(Vec<PursuitTarget>, UnitPosture)` and `Campaign::set_unit_posture`.
  - Log `set_posture` actions in `events.jsonl` and ensure save/load round-trip tests cover `posture` and `entrenchment` (and backwards-compatible loading of older saves).

---

## Implementation Sequence (Once Overhaul Lands)

1. **Re-read `src/campaign.rs` and `src/tech.rs`** to wire effective unit speeds (`PolityTechEffects::fleet_speed_km_per_day`, `army_speed_km_per_day`), `vision_mult`, and Warfare tech entrenchment caps/piercing cleanly.
2. **Add velocity tracking + direct-segment water/land helper** (`src/pathfind.rs` clear-arc helper + transient velocity on `Army`, `Fleet`, `Scout`).
3. **Upgrade `update_pursuits`** with bounded lead-intercept, speed-scaled repath cadence, and close-range direct steering.
4. **Add combat drag + fleet hull speed scaling** in `move_units`.
5. **Add `UnitPosture`** on `Army` and `Fleet`, local auto-latch pass in `tick()`, and AI retreat/blockade posture integration.
6. **Add `Army::entrenchment`**, tech-scaled cap & `CombinedArms` piercing in `resolve_combat` / `defense_at`, supply-cut erosion, and globe badge tell.
7. **Wire inspector / multi-select UI, `[P]` hotkey, and telemetry logging.**
8. **Add targeted unit tests:**
   - Lead-intercept catches a crossing/fleeing fleet across Napoleonic, Rail, and Modern speeds (and with unequal per-polity tech speeds).
   - Direct close-range steering never cuts across land/peninsulas.
   - Fog-of-war honesty: pursuer never uses hidden future waypoints and drops lock cleanly into fog.
   - Combat drag prevents single-tick pass-through; damaged fleet loses speed to a healthy pursuer.
   - `Engage` auto-latches within engagement range; `Hold` finishes a retreat/blockade order without diverting.
   - Stationary supplied army builds entrenchment up to its Warfare tech cap, resets on movement, erodes when `CutOff`, doesn't double-stack wildly on top of city forts, and yields to `CombinedArms` piercing.
   - Legacy saves without `posture` or `entrenchment` deserialize cleanly (`Engage`, `0.0`).
