# Plan: Online Multiplayer ("Friends Around the Table")

*Status: Implemented (Phases 1–5 complete).*

## Goals & Locked Design Decisions

Build slow-paced real-time online multiplayer for Natural Frontiers shaped like an evening board-game session with friends (2–8+ humans, optionally mixed with AI realms up to Global 64):

1. **Authoritative Listen Server + `iroh` Relay:** One player hosts directly from the desktop app using their existing OpenGL `GpuFieldSim` (`src/gpu_sim.rs`), with encrypted QUIC P2P hole-punching and automatic relay fallback—zero port forwarding and zero dedicated server ops required for v1.
2. **Sharp `1440×720` River Tendrils Without Fog Leaks:** Remote clients run a local visual `GpuFieldSim` seeded from known cities, roads, and fog-visible units, gently reconciled against fog-masked `240×120` `FieldSnapshot` deltas from the host. Rivers, alpine passes, and 4K coastlines stay razor-sharp at 120 FPS without ever sending hidden enemy unit positions over the wire.
3. **Cooperative Quorum Pause/Resume Voting:** Players vote cooperatively to pause (bathroom breaks, intensive backroom negotiations) and vote symmetrically to resume. No single player stalls or ambushes the table uncontested.
4. **Social Backroom Diplomacy:** Public table chat paired with private 1-on-1 and multi-party DM threads, channel-scoped map pings, and interactive human-to-human treaty dispatches.

---

## Why Authoritative Server (Not Lockstep)

In Natural Frontiers, the GPU influence PDE (`src/gpu_sim.rs`) runs inside the gameplay loop rather than solely in the renderer. Every ~0.25 s, `src/main.rs` reads back a `240×120` `FieldSnapshot` that drives supply, combat modifiers, city capture rates, harvest/economy, manpower basins, sea-lane security, and fog vision in `src/campaign.rs`.

Because fp32 fragment shaders (`exp`, `sqrt`, top-4 tie-breaks in `SIM_FRAG_SHADER`) round differently across Apple Metal-backed GL 4.1, NVIDIA, AMD, and Mesa drivers, deterministic lockstep would drift and cascade into RNG/AI desyncs. An authoritative host solves three problems simultaneously:

- **Zero cross-GPU desyncs:** One authoritative `Campaign` + `GpuFieldSim` determines every combat roll, capture, and ledger figure.
- **True server-side fog of war:** Clients never hold hidden enemy armies, fleets, scouts, or unspotted sieges in memory.
- **Clean reconnect, spectator, and future LLM-agent support:** Every participant—human, spectator, or future LLM agent—speaks the exact same `PlayerCommand` / `PolityView` protocol.

---

## Architecture

### 1. Transport & Topology (`iroh` QUIC + Relay)

- **Host authority:** The host steps `Campaign` + `GpuFieldSim` on a fixed simulation tick (e.g., 10 Hz = `0.15` sim-days/tick at `1x`), validates incoming commands, filters outgoing views per peer through `polity_sees_point`, and writes periodic auto-saves (`saves/*.json` + `.field`).
- **NAT traversal & encryption:** `iroh` runs QUIC (`quinn`) with built-in TLS, UDP hole-punching, and automatic encrypted relay fallback.
  - *v1 invite flow:* Host clicks **Host Table** and shares a copyable join ticket.
  - *Optional follow-up:* A tiny stateless broker maps short 6-character room codes (e.g., `ALPS-42`) to `iroh` tickets, plus a self-hosted `iroh-relay` binary if needed.
- **Two QUIC stream classes (zero head-of-line blocking):**
  - *Reliable ordered stream:* lobby handshake, nation claims, `PlayerCommand`s, command acks/rejections, diplomacy proposals, chat/DMs, pause/speed votes, and full join/reconnect snapshots.
  - *Latest-only unidirectional stream / datagrams:* 5–10 Hz fog-filtered entity deltas and 1–2 Hz delta-compressed `FieldSnapshot`s.
- **Future dedicated-server seam:** Isolate networking and fluid stepping behind clean `NetTransport` and `FieldBackend` boundaries so adding a headless VPS server (`CpuPdeBackend` porting `SIM_FRAG_SHADER` to multi-threaded Rust via `rayon`) later requires zero gameplay or UI rewrites.

### 2. Client Visual Fluid & Sharp River Tendrils

Measured on `saves/20261211_160404_global_64_d0828.field`, a full `240×120` sparse top-4 `FieldSnapshot` (`NFRS0002`, `450 KB` raw) compresses to **30.2 KB** with zlib. `src/gpu_sim.rs` already maintains persistent `SNAP_W × SNAP_H` `seed_tex` textures and a `seed_program` that uploads a snapshot in ~0.3 ms.

1. **Join / Reconnect:** Client receives its fog-masked `FieldSnapshot` plus public cities, roads, and visible units, then runs `seed_from_snapshot` + `seed_burst(..., LOAD_SETTLE_SUBSTEPS)` to restore full `1440×720` river and valley shapes immediately.
2. **Continuous 120 FPS Local Stepping:** Client constructs GPU sources strictly from information it legitimately holds—all cities/ports (shown as dimmed rumor outside fog), all roads (`infra_tex`), and **only fog-visible** armies and fleets—and steps its local `GpuFieldSim` in sync with the host's `sim_days`.
3. **Fog-Honest Low-Frequency Reconciliation (`nudge_from_snapshot`):**
   - Host maintains a per-viewer fog-masked `FieldSnapshot`: cells inside live vision update normally; cells outside vision stay frozen at last-seen values so unseen enemy armies never create telltale fluid bulges in the mist.
   - Host sends delta-compressed snapshot updates at 1–2 Hz (~5–15 KB/s per peer).
   - Client uploads the incoming `240×120` snapshot into `seed_tex` and runs one lightweight reconciliation pass (`nudge_from_snapshot`) that gently blends (`alpha ~ 0.15–0.25`) local `1440×720` texels toward the upsampled host snapshot only where coarse disagreement exceeds a deadband (`~0.06`). Hard overwriting would blur rivers down to `240×120` every second; deadband nudging preserves `1440×720` river tendrils and mountain walls while preventing drift and snapping newly revealed fronts to truth.
4. **Authoritative UI Readouts:** Supply status, founding legality, harvest, lane throughput, siege progress, and F9 probes read strictly from the host's `PolityView` and host `FieldSnapshot`, never from the client's local visual GPU textures.

### 3. Board-Game Session Rules & Quorum Pause/Resume

- **Start Screen & Lobby Globe:**
  - Add **Host Table** and **Join Table** options alongside single-player and Observer.
  - Connected friends view the live 3D globe in the lobby, claim nations by clicking capitals (displaying player name tags), inspect lobby settings (scenario, era, fog, speed cap, pause quorum, AI backfill), and toggle **Ready**.
  - For **Custom Start** and **Global 64**, run a **Simultaneous Capital Placement** phase: each player drops a secret pin on the globe and clicks Ready; pins reveal simultaneously (with automatic minimum-distance nudge on collisions), then bots fill remaining realms.
- **Clock & Speed Control:**
  - Slow real-time presets (`0.5x`, `1x` = `1.5` days/s, `2x`). Speed follows either the host or the lowest requested speed across connected players so intense fronts never outrun anyone.
- **Quorum Pause / Resume Voting:**
  - Every connected human holds one vote, toggled with `Space` or the top-bar clock button.
  - Lobby configures quorum `Q` (default **Majority**: `floor(N / 2) + 1`, or **Unanimous**: `N`; for 2 players, both equal 2).
  - **Pausing (while running):** Pressing `Space` toggles the player's **Pause vote**. Top bar shows a subtle live tally (`Pause 1/3`, highlighting who asked so friends see a break or parley request). Once `pause_votes >= Q`, the host pauses the simulation clock and clears the vote set.
  - **Resuming (inverse operation, while paused):** Pressing `Space` toggles the player's **Resume vote**. Top bar shows `Resume 2/3` and who still holds the table paused. Once `resume_votes >= Q`, the host runs a short 3-second countdown (`Resuming in 3… 2… 1…`, cancelable if a player pulls their vote) and unpauses, clearing the vote set.
  - **Disconnect interaction:** If a player drops, the table automatically enters a brief 30 s grace pause. If they stay disconnected, the host can assign **AI Caretaker** to their realm; while under AI Caretaker, that slot drops out of the active human denominator `N` so quorum never deadlocks.
- **Table Chat, Secret DMs & Map Pings:**
  - Collapsible obsidian/brass **Table & Dispatches** drawer featuring a public **Table** channel plus private 1-on-1 and multi-party **Secret Threads** (routed exclusively to thread members, never leaked to the room).
  - Channel-scoped **Map Pings** drop temporary pulsing beacons visible only to participants in that channel.
  - Human-to-human Alliance, Peace, Coalition, and Subsidy proposals enqueue timed `DipProposal` cards on the recipient's top bar rather than resolving immediately against AI opinion math.
- **Save & Resume Across Evenings:**
  - Host saves using the existing `.json` + `.field` pipeline (`src/telemetry.rs`) extended with `player_slots` (polity-to-player-name/token mapping). Loading a save in **Host Table** lets friends reconnect, reclaim their realms, and continue on another night.

---

## Phased Implementation Roadmap

Every phase preserves single-player parity—local play runs the exact same `PlayerCommand` execution path in-process.

### Phase 1 — Typed `PlayerCommand` Bus & Fixed-Step Core *(Done)*
*Scope:* `src/command.rs` (new), `src/campaign.rs`, `src/main.rs`

1. Define serializable `PlayerCommand { actor: usize, seq: u32, action: CommandAction }` covering every player mutation currently called directly in `src/main.rs`:
   - Units: move / overland move, pursue / overland pursue, halt, posture (`Engage` / `Hold`), split, merge, combine, disband.
   - Sites & logistics: found city, raise army, pause/deploy/cancel army muster, build fleet, raise scout, queue/cancel city upgrades, build/cancel roads.
   - Realm & diplomacy: set active tech, set research funding, set/clear allied war target, declare war, propose alliance, offer peace, break alliance, send subsidy, accept/decline proposal, resign.
2. Add `Campaign::apply_command(&mut self, world, snap, cmd) -> Result<CommandAck, String>` enforcing:
   - Strict ownership (`unit.owner == actor`, `city.owner == actor`, `prop.to == actor`).
   - Fog-honest validation (reject pursuit targeting an entity outside `polity_sees_point(actor)`).
   - Input sanitization (reject NaN/Inf coordinates and out-of-range indices).
3. Route all UI input handlers in `src/main.rs` through `PlayerCommand` -> `Campaign::apply_command`.
4. Switch `src/main.rs` simulation stepping to a fixed-timestep accumulator (`FIXED_TICK_DAYS`), decoupling `Campaign::tick` from render FPS.

*Verification:*
- Unit tests for ownership rejection, fog-honest pursuit rejection, and serde round-trips across all `CommandAction` variants.
- Full `cargo test --release` and `soak_sim` parity.

### Phase 2 — Multi-Human `Campaign` Refactor *(Done)*
*Scope:* `src/campaign.rs`, `src/alerts.rs`, `src/main.rs`, `src/telemetry.rs`

1. Replace `Polity::is_player: bool` with `Controller::{Ai, Human(PlayerId)}` (keeping `#[serde(default)]` backwards compatibility with existing single-player saves).
2. Remove singular-player assumptions (`player_id()`, `live_player()`, single-player `outcome`/`game_over` triggers, `resign()` -> `resign(actor)`).
3. Unify `Campaign::intel` and `Campaign::ai_intel` into a single symmetric `intel_by_polity: Vec<Vec<IntelContact>>`.
4. Extract `alerts` and `alert_watch` (`src/alerts.rs`) into a client-owned `AlertTracker` driven strictly from the local player's view.
5. Update `propose_alliance` and `offer_peace` (`src/campaign.rs`): when `target` uses `Controller::Human(_)`, enqueue a timed `DipProposal` (with expiry, outgoing visibility, and cancellation) instead of running `will_accept_*` AI math.
6. Replace `awaiting_capital: bool` with a multi-player `PlacementState` supporting simultaneous blind capital selection and minimum-distance conflict resolution.

*Verification:*
- Multi-human headless simulation tests covering symmetric fog between 2+ humans, human-to-human alliance/peace/subsidy proposals, independent elimination without ending the match for survivors, and simultaneous capital placement.

### Phase 3 — Fog-Filtered `PolityView`, Binary Wire Protocol & Client GPU Reconciliation *(Done)*
*Scope:* `src/net/protocol.rs` (new), `src/net/view.rs` (new), `src/gpu_sim.rs`, `src/main.rs`

*Measured baseline (`saves/20261211_160404_global_64_d0828.json`):* compact JSON totals `3.3 MB` (`420.8 KB` zlib), of which `history` occupies `2.0 MB` and `relations` `637 KB`, while live entities stay small (`armies` 104 KB, `cities` 98 KB, `fleets` 20 KB, `scouts` 12 KB).

1. Add `postcard` + `zstd` (or `lz4_flex`) for compact binary framing; fetch `history` on demand when opening Ledger/Summary charts rather than shipping it on live ticks.
2. Implement `PolityView::from_campaign(campaign, snap, viewer_pid)`:
   - Includes public cities, roads, lanes, relations, own full economy/queues/tech, own `intel_by_polity[viewer_pid]` ghosts, and **only fog-visible** rival armies, fleets, scouts, sieges, blockade rings, and battle pulses.
3. Implement `StateDelta` (5–10 Hz entity/log/proposal diffs) and per-viewer fog-masked `FieldSnapshotDelta` (1–2 Hz changed-cell XOR/RLE diffs).
4. Add `GpuFieldSim::nudge_from_snapshot` in `src/gpu_sim.rs` and smooth client-side unit position interpolation between server ticks.

*Verification:*
- Fog-leak invariant tests asserting zero hidden enemy IDs or coordinates appear anywhere in serialized `PolityView` or `StateDelta` bytes.
- Real-GPU visual calibration test comparing host `1440×720` fluid against reconciled client fluid along the Nile, Danube, and Alps to verify river sharpness and bounded drift.

### Phase 4 — Transport (`iroh` P2P + `nf-relay` + Direct TCP), Lobby & Session Lifecycle *(Done)*
*Scope:* `src/net/transport.rs` (new), `src/net/host.rs` (new), `src/net/client.rs` (new), `src/main.rs`

1. Add `tokio` (background async runtime bridged to `egui` via non-blocking channels) and `iroh`.
2. Implement `HostRuntime` and `ClientRuntime`:
   - Ticket generation and peer handshake with persistent reconnect token.
   - Lobby globe nation claims, ready checks, and simultaneous capital placement.
   - Authoritative fixed-step loop, speed governance, quorum pause/resume state machine (`PauseVote` / `ResumeVote` + 3 s resume countdown), disconnect grace pause, and **AI Caretaker** toggle.
   - Save/load with `player_slots` so hosts can resume multi-evening sessions.

*Verification:*
- Automated loopback integration test (1 host + 3 clients running 100 sim-days): concurrent orders, quorum pause and inverse quorum resume, mid-war disconnect -> AI Caretaker -> reconnect, and save/reload resumption.

### Phase 5 — Table Chat, Secret DMs & Polish *(Done)*
*Scope:* `src/net/chat.rs` (new), `src/main.rs`, `src/music.rs`

1. Build the collapsible **Table & Dispatches** drawer: public Table channel, private 1-on-1 and multi-party DM threads, unread badges, and channel-scoped **Map Pings**.
2. Add optimistic local UI feedback (instant order preview arrow while awaiting host ack, crisp toast on command rejection) and drive `src/music.rs` strictly from the local player's `PolityView`.
3. Optional follow-up: tiny stateless room-code directory (6-char codes -> `iroh` tickets), self-hosted `iroh-relay`, and a thin JSON/WebSocket client adapter so LLM agents can join the same tables.
