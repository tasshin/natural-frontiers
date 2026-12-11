//! Adaptive orchestral score.
//!
//! * [`MoodSignals::from_campaign`] distils the player's strategic situation
//!   (wars, nearby combat, sieges, border friction, hegemony, outcome).
//! * [`classify`] maps those signals to a target [`Mood`].
//! * [`MoodDirector`] adds hysteresis so the score escalates promptly but only
//!   relaxes after a sustained calm, never flip-flopping on a stray skirmish.
//! * [`MusicPlayer`] runs a small audio thread that crossfades looping cues
//!   from `assets/music/` (see `scripts/gen_music.py`) and ducks while paused.
//!
//! Playback is best-effort: no audio device or missing assets simply leave the
//! game silent.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::campaign::Campaign;
use crate::continuum::great_circle_km;
use crate::summary::CampaignOutcome;

/// Strategic mood the score follows, ordered roughly by intensity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mood {
    /// Start screen / atlas.
    Title,
    Peace,
    /// Hostile borders or a quiet "phony" war.
    Tension,
    /// The player dominates the map and nothing is burning.
    Supremacy,
    /// Active fighting involving the player.
    War,
    /// Multi-front war, the player's cities under siege, or the capital threatened.
    Crisis,
    Victory,
    Defeat,
}

impl Mood {
    pub fn label(self) -> &'static str {
        match self {
            Mood::Title => "Atlas",
            Mood::Peace => "Peacetime",
            Mood::Tension => "Tension",
            Mood::Supremacy => "Supremacy",
            Mood::War => "War",
            Mood::Crisis => "Crisis",
            Mood::Victory => "Victory",
            Mood::Defeat => "Defeat",
        }
    }

    /// Escalation rank used for hysteresis (higher = more intense).
    fn rank(self) -> u8 {
        match self {
            Mood::Title | Mood::Peace => 0,
            Mood::Tension | Mood::Supremacy => 1,
            Mood::War => 2,
            Mood::Crisis => 3,
            Mood::Victory | Mood::Defeat => 4,
        }
    }

    /// Cue names (in `assets/music/manifest.json`) played for this mood, in rotation.
    fn cues(self) -> &'static [&'static str] {
        match self {
            Mood::Title => &["title"],
            Mood::Peace => &["peace_a", "peace_b"],
            Mood::Tension => &["tension"],
            Mood::Supremacy => &["supremacy"],
            Mood::War => &["war"],
            Mood::Crisis => &["crisis"],
            Mood::Victory => &["victory"],
            Mood::Defeat => &["defeat"],
        }
    }

    /// Mood that takes over once a one-shot outcome cue finishes.
    fn after_sting(self) -> Mood {
        match self {
            Mood::Victory => Mood::Supremacy,
            _ => Mood::Title,
        }
    }
}

/// Days a battle pulse counts as "recent combat" for the score.
const COMBAT_RECENT_DAYS: f32 = 2.0;
/// Combat within this distance of the player's cities or forces involves the player.
const COMBAT_NEAR_KM: f32 = 450.0;
/// Border friction (0..100) that makes peace feel tense.
const TENSION_FRICTION: f32 = 45.0;
/// Opinion (-100..100) that makes peace feel tense.
const TENSION_OPINION: f32 = -40.0;
/// City share of the living map that counts as supremacy.
const SUPREMACY_CITY_SHARE: f32 = 0.40;
/// Wars younger than this (sim days) still score as War even before first blood.
const FRESH_WAR_DAYS: f64 = 12.0;

/// Snapshot of everything the score cares about.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoodSignals {
    pub title: bool,
    pub outcome: Option<CampaignOutcome>,
    /// Living realms at war with the player.
    pub wars: usize,
    /// Any of those wars declared within the last [`FRESH_WAR_DAYS`].
    pub fresh_war: bool,
    /// Recent battle pulses near the player's cities or forces.
    pub combat_near: usize,
    /// Player cities currently besieged.
    pub besieged: usize,
    pub capital_besieged: bool,
    /// Enemy cities the player is besieging.
    pub besieging: usize,
    /// Worst border friction / opinion with any living neighbour at peace.
    pub max_friction: f32,
    pub min_opinion: f32,
    /// Player share of all living cities (0..1) and total living cities.
    pub city_share: f32,
    pub total_cities: usize,
}

impl MoodSignals {
    pub fn title() -> Self {
        Self { title: true, ..Self::default() }
    }

    pub fn from_campaign(c: &Campaign) -> Self {
        let mut s = Self { outcome: c.outcome, min_opinion: 100.0, ..Self::default() };
        if c.is_observer() {
            if c.outcome.is_none() && c.game_over.is_some() {
                s.outcome = c.resolved_outcome();
            }
            let n = c.polities.len();
            let alive = |i: usize| c.polities.get(i).is_some_and(|p| p.alive);
            for i in 0..n {
                if !alive(i) {
                    continue;
                }
                for j in (i + 1)..n {
                    if !alive(j) {
                        continue;
                    }
                    if c.are_at_war(i, j) {
                        s.wars += 1;
                        let changed = c.relations.get(i).and_then(|r| r.get(j)).map_or(0.0, |r| r.changed_day);
                        if changed > 0.0 && c.sim_days - changed < FRESH_WAR_DAYS {
                            s.fresh_war = true;
                        }
                    } else {
                        s.max_friction = s.max_friction.max(c.border_friction(i, j));
                        s.min_opinion = s.min_opinion.min(c.opinion(i, j));
                    }
                }
            }
            let mut city_counts = vec![0usize; n];
            for city in &c.cities {
                if !alive(city.owner) {
                    continue;
                }
                s.total_cities += 1;
                city_counts[city.owner] += 1;
                if city.siege_by.is_some_and(|b| b != city.owner) && city.siege > 0.0 {
                    s.besieged += 1;
                    s.capital_besieged |= city.is_capital;
                }
            }
            if s.total_cities > 0 {
                let top = city_counts.into_iter().max().unwrap_or(0);
                s.city_share = top as f32 / s.total_cities as f32;
            }
            if s.wars > 0 {
                s.combat_near = c.pulses.iter().filter(|p| p.age < COMBAT_RECENT_DAYS).count();
            }
            return s;
        }
        let me = c.player_id();
        if c.outcome.is_none() && c.game_over.is_some() {
            let alive = c.polities.get(me).is_some_and(|p| p.alive);
            s.outcome = Some(if alive { CampaignOutcome::Victory } else { CampaignOutcome::Defeat });
        }
        let alive = |i: usize| c.polities.get(i).is_some_and(|p| p.alive);
        for (j, _) in c.polities.iter().enumerate().filter(|&(j, p)| j != me && p.alive) {
            if c.are_at_war(me, j) {
                s.wars += 1;
                let changed = c.relations.get(me).and_then(|r| r.get(j)).map_or(0.0, |r| r.changed_day);
                if changed > 0.0 && c.sim_days - changed < FRESH_WAR_DAYS {
                    s.fresh_war = true;
                }
            } else {
                s.max_friction = s.max_friction.max(c.border_friction(me, j));
                s.min_opinion = s.min_opinion.min(c.opinion(me, j));
            }
        }
        let mut mine = 0usize;
        for city in &c.cities {
            if !alive(city.owner) {
                continue;
            }
            s.total_cities += 1;
            if city.owner == me {
                mine += 1;
                if city.siege_by.is_some_and(|b| b != me) && city.siege > 0.0 {
                    s.besieged += 1;
                    s.capital_besieged |= city.is_capital;
                }
            } else if city.siege_by == Some(me) && city.siege > 0.0 {
                s.besieging += 1;
            }
        }
        if s.total_cities > 0 {
            s.city_share = mine as f32 / s.total_cities as f32;
        }
        if s.wars > 0 {
            let mut anchors: Vec<(f32, f32)> = Vec::new();
            anchors.extend(c.cities.iter().filter(|x| x.owner == me).map(|x| (x.lat, x.lon)));
            anchors.extend(c.armies.iter().filter(|x| x.owner == me).map(|x| (x.lat, x.lon)));
            anchors.extend(c.fleets.iter().filter(|x| x.owner == me).map(|x| (x.lat, x.lon)));
            s.combat_near = c
                .pulses
                .iter()
                .filter(|p| p.age < COMBAT_RECENT_DAYS)
                .filter(|p| anchors.iter().any(|&(la, lo)| great_circle_km(p.lat, p.lon, la, lo) < COMBAT_NEAR_KM))
                .count();
        }
        s
    }
}

/// Instantaneous target mood for a set of signals.
pub fn classify(s: &MoodSignals) -> Mood {
    if s.title {
        return Mood::Title;
    }
    match s.outcome {
        Some(CampaignOutcome::Victory) => return Mood::Victory,
        Some(CampaignOutcome::Defeat) | Some(CampaignOutcome::Resigned) => return Mood::Defeat,
        None => {}
    }
    let fighting = s.combat_near > 0 || s.besieged > 0 || s.besieging > 0;
    if s.wars > 0 {
        let pressed = s.besieged > 0 || s.combat_near >= 4;
        if s.capital_besieged || s.besieged >= 2 || (s.wars >= 2 && pressed) {
            return Mood::Crisis;
        }
        if fighting || s.fresh_war {
            return Mood::War;
        }
    }
    if s.total_cities >= 10 && s.city_share >= SUPREMACY_CITY_SHARE {
        return Mood::Supremacy;
    }
    if s.wars > 0 || s.max_friction >= TENSION_FRICTION || s.min_opinion <= TENSION_OPINION {
        return Mood::Tension;
    }
    Mood::Peace
}

/// Seconds a higher-intensity target must persist before the score escalates.
pub const ESCALATE_SECS: f32 = 5.0;
/// Seconds a lower-intensity (or sideways) target must persist before the score relaxes.
pub const RELAX_SECS: f32 = 35.0;

/// Hysteresis between the instantaneous target and the mood actually playing.
#[derive(Clone, Debug)]
pub struct MoodDirector {
    current: Mood,
    pending: Mood,
    pending_secs: f32,
}

impl MoodDirector {
    pub fn new(initial: Mood) -> Self {
        Self { current: initial, pending: initial, pending_secs: 0.0 }
    }

    pub fn current(&self) -> Mood {
        self.current
    }

    /// Advance by `dt` real seconds toward `target`; returns the mood to play.
    pub fn update(&mut self, target: Mood, dt: f32) -> Mood {
        if target == self.current {
            self.pending = target;
            self.pending_secs = 0.0;
            return self.current;
        }
        // Screen changes and outcomes switch at once.
        let immediate = matches!(target, Mood::Title | Mood::Victory | Mood::Defeat)
            || matches!(self.current, Mood::Title | Mood::Victory | Mood::Defeat);
        if target != self.pending {
            // Moving between two non-current targets keeps the more intense clock.
            let keep = target.rank() > self.current.rank() && self.pending.rank() > self.current.rank();
            self.pending = target;
            if !keep {
                self.pending_secs = 0.0;
            }
        }
        self.pending_secs += dt;
        let need = if target.rank() > self.current.rank() { ESCALATE_SECS } else { RELAX_SECS };
        if immediate || self.pending_secs >= need {
            self.current = target;
            self.pending_secs = 0.0;
        }
        self.current
    }
}

// ---------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------

/// Crossfade between moods (seconds).
const MOOD_XFADE: f32 = 4.0;
/// Overlap when a looping cue restarts or rotates to the next cue (seconds).
const LOOP_XFADE: f32 = 6.0;
/// Master gain multiplier while the game is paused.
const PAUSE_DUCK: f32 = 0.55;
const TICK: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, Deserialize)]
struct TrackInfo {
    file: String,
    secs: f32,
    #[serde(rename = "loop")]
    looping: bool,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    tracks: HashMap<String, TrackInfo>,
}

#[derive(Clone, Debug)]
struct Shared {
    mood: Mood,
    volume: f32,
    muted: bool,
    ducked: bool,
    now_playing: Option<String>,
    shutdown: bool,
}

/// Handle to the background music thread. Dropping it stops playback.
pub struct MusicPlayer {
    shared: Arc<Mutex<Shared>>,
    director: MoodDirector,
}

impl MusicPlayer {
    /// Start the music thread, or `None` when assets or an audio device are missing.
    pub fn start(dir: &Path, volume: f32, muted: bool) -> Option<Self> {
        let manifest_path = dir.join("manifest.json");
        let manifest: Manifest = match std::fs::read_to_string(&manifest_path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
        {
            Ok(m) => m,
            Err(e) => {
                eprintln!("music: disabled ({}: {e})", manifest_path.display());
                return None;
            }
        };
        let shared = Arc::new(Mutex::new(Shared {
            mood: Mood::Title,
            volume: volume.clamp(0.0, 1.0),
            muted,
            ducked: false,
            now_playing: None,
            shutdown: false,
        }));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread_shared = shared.clone();
        let dir = dir.to_path_buf();
        std::thread::Builder::new()
            .name("music".into())
            .spawn(move || {
                let (_stream, handle) = match rodio::OutputStream::try_default() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("music: no audio output ({e})");
                        let _ = ready_tx.send(false);
                        return;
                    }
                };
                let _ = ready_tx.send(true);
                Engine::new(dir, manifest.tracks, handle).run(&thread_shared);
            })
            .ok()?;
        if !ready_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false) {
            return None;
        }
        Some(Self { shared, director: MoodDirector::new(Mood::Title) })
    }

    /// Feed the latest target mood (call once per frame with real `dt`).
    pub fn update(&mut self, target: Mood, dt: f32, paused: bool) {
        let mood = self.director.update(target, dt);
        if let Ok(mut s) = self.shared.lock() {
            s.mood = mood;
            s.ducked = paused;
        }
    }

    pub fn mood(&self) -> Mood {
        self.director.current()
    }

    pub fn volume(&self) -> f32 {
        self.shared.lock().map_or(0.0, |s| s.volume)
    }

    pub fn set_volume(&self, v: f32) {
        if let Ok(mut s) = self.shared.lock() {
            s.volume = v.clamp(0.0, 1.0);
        }
    }

    pub fn muted(&self) -> bool {
        self.shared.lock().map_or(true, |s| s.muted)
    }

    pub fn set_muted(&self, m: bool) {
        if let Ok(mut s) = self.shared.lock() {
            s.muted = m;
        }
    }

    pub fn now_playing(&self) -> Option<String> {
        self.shared.lock().ok().and_then(|s| s.now_playing.clone())
    }
}

impl Drop for MusicPlayer {
    fn drop(&mut self) {
        if let Ok(mut s) = self.shared.lock() {
            s.shutdown = true;
        }
    }
}

struct Voice {
    sink: rodio::Sink,
    cue: String,
    mood: Mood,
    started: Instant,
    secs: f32,
    looping: bool,
    gain: f32,
    target: f32,
    /// Gain change per second.
    rate: f32,
}

struct Engine {
    dir: PathBuf,
    tracks: HashMap<String, TrackInfo>,
    handle: rodio::OutputStreamHandle,
    voices: Vec<Voice>,
    /// Next rotation index per mood.
    rotation: HashMap<Mood, usize>,
    /// Mood the engine is actually playing (a finished sting hands over to its follow-up).
    playing: Option<Mood>,
    /// Requested mood when the current sting started (so a sting plays once).
    sting_for: Option<Mood>,
    master: f32,
}

impl Engine {
    fn new(dir: PathBuf, tracks: HashMap<String, TrackInfo>, handle: rodio::OutputStreamHandle) -> Self {
        Self {
            dir,
            tracks,
            handle,
            voices: Vec::new(),
            rotation: HashMap::new(),
            playing: None,
            sting_for: None,
            master: 0.0,
        }
    }

    fn run(mut self, shared: &Arc<Mutex<Shared>>) {
        let mut last = Instant::now();
        loop {
            std::thread::sleep(TICK);
            let now = Instant::now();
            let dt = (now - last).as_secs_f32().min(0.5);
            last = now;
            let Ok(s) = shared.lock().map(|s| s.clone()) else { return };
            if s.shutdown {
                for v in &self.voices {
                    v.sink.stop();
                }
                return;
            }
            self.tick(&s, dt);
            let lead = self.voices.iter().rev().find(|v| v.target > 0.0).map(|v| v.cue.clone());
            if let Ok(mut g) = shared.lock() {
                g.now_playing = lead;
            }
        }
    }

    fn tick(&mut self, s: &Shared, dt: f32) {
        // Requested mood, unless a one-shot sting for it already played out.
        let mut want = s.mood;
        if self.sting_for == Some(want) && self.playing != Some(want) {
            want = want.after_sting();
        } else if self.sting_for.is_some_and(|m| m != s.mood) {
            self.sting_for = None;
        }

        let lead_idx = self.voices.iter().rposition(|v| v.target > 0.0);
        match lead_idx {
            None => self.start(want, MOOD_XFADE),
            Some(i) => {
                let (mood, remaining, looping) = {
                    let v = &self.voices[i];
                    (v.mood, v.secs - v.started.elapsed().as_secs_f32(), v.looping)
                };
                if self.playing != Some(want) && mood != want {
                    self.start(want, MOOD_XFADE);
                } else if looping && remaining <= LOOP_XFADE {
                    self.start(mood, LOOP_XFADE);
                } else if !looping && remaining <= 0.25 {
                    // Sting finished: hand over to its follow-up mood.
                    self.voices[i].target = 0.0;
                    self.playing = None;
                }
            }
        }

        let target_master = if s.muted { 0.0 } else { s.volume * if s.ducked { PAUSE_DUCK } else { 1.0 } };
        self.master += (target_master - self.master) * (1.0 - (-dt * 6.0).exp());
        for v in &mut self.voices {
            let step = v.rate * dt;
            v.gain = if v.gain < v.target { (v.gain + step).min(v.target) } else { (v.gain - step).max(v.target) };
            // Equal-power crossfade curve, squared master for a perceptual volume slider.
            let g = (v.gain * std::f32::consts::FRAC_PI_2).sin();
            v.sink.set_volume(g * self.master * self.master);
        }
        self.voices.retain(|v| {
            let done = (v.target == 0.0 && v.gain <= 0.0) || v.sink.empty();
            if done {
                v.sink.stop();
            }
            !done
        });
    }

    fn start(&mut self, mood: Mood, fade: f32) {
        let cues = mood.cues();
        let idx = self.rotation.entry(mood).or_insert(0);
        let cue = cues[*idx % cues.len()];
        *idx = (*idx + 1) % cues.len();
        self.playing = Some(mood);
        let Some(info) = self.tracks.get(cue).cloned() else {
            return;
        };
        let source = File::open(self.dir.join(&info.file))
            .map_err(|e| e.to_string())
            .and_then(|f| rodio::Decoder::new(BufReader::new(f)).map_err(|e| e.to_string()));
        let sink = rodio::Sink::try_new(&self.handle).map_err(|e| e.to_string());
        let (source, sink) = match (source, sink) {
            (Ok(src), Ok(sink)) => (src, sink),
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("music: cannot play {cue}: {e}");
                return;
            }
        };
        let rate = 1.0 / fade.max(0.05);
        for v in &mut self.voices {
            v.target = 0.0;
            v.rate = rate;
        }
        sink.set_volume(0.0);
        sink.append(source);
        if !info.looping {
            self.sting_for = Some(mood);
        }
        self.voices.push(Voice {
            sink,
            cue: cue.to_string(),
            mood,
            started: Instant::now(),
            secs: info.secs,
            looping: info.looping,
            gain: 0.0,
            target: 1.0,
            rate,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peace() -> MoodSignals {
        MoodSignals { min_opinion: 20.0, total_cities: 30, city_share: 0.15, ..MoodSignals::default() }
    }

    #[test]
    fn classify_basic_moods() {
        assert_eq!(classify(&MoodSignals::title()), Mood::Title);
        assert_eq!(classify(&peace()), Mood::Peace);
        assert_eq!(classify(&MoodSignals { max_friction: 60.0, ..peace() }), Mood::Tension);
        // A quiet war is tension; first blood (or a fresh declaration) is war.
        assert_eq!(classify(&MoodSignals { wars: 1, ..peace() }), Mood::Tension);
        assert_eq!(classify(&MoodSignals { wars: 1, fresh_war: true, ..peace() }), Mood::War);
        assert_eq!(classify(&MoodSignals { wars: 1, combat_near: 1, ..peace() }), Mood::War);
        assert_eq!(classify(&MoodSignals { wars: 1, besieging: 1, ..peace() }), Mood::War);
        assert_eq!(classify(&MoodSignals { wars: 1, besieged: 2, ..peace() }), Mood::Crisis);
        assert_eq!(classify(&MoodSignals { wars: 2, besieged: 1, ..peace() }), Mood::Crisis);
        assert_eq!(classify(&MoodSignals { wars: 1, besieged: 1, capital_besieged: true, ..peace() }), Mood::Crisis);
        assert_eq!(classify(&MoodSignals { city_share: 0.5, ..peace() }), Mood::Supremacy);
        // A hegemon still hears war music while fighting.
        assert_eq!(classify(&MoodSignals { city_share: 0.5, wars: 1, combat_near: 2, ..peace() }), Mood::War);
        assert_eq!(classify(&MoodSignals { outcome: Some(CampaignOutcome::Victory), ..peace() }), Mood::Victory);
        assert_eq!(classify(&MoodSignals { outcome: Some(CampaignOutcome::Defeat), ..peace() }), Mood::Defeat);
    }

    #[test]
    fn director_escalates_fast_and_relaxes_slowly() {
        let mut d = MoodDirector::new(Mood::Peace);
        // A brief skirmish does not change the score.
        for _ in 0..30 {
            d.update(Mood::War, 0.1);
        }
        assert_eq!(d.current(), Mood::Peace);
        for _ in 0..20 {
            d.update(Mood::Peace, 0.1);
        }
        // Sustained combat escalates after ESCALATE_SECS.
        for _ in 0..55 {
            d.update(Mood::War, 0.1);
        }
        assert_eq!(d.current(), Mood::War);
        // Lulls shorter than RELAX_SECS keep the war score.
        for _ in 0..200 {
            d.update(Mood::Tension, 0.1);
        }
        assert_eq!(d.current(), Mood::War);
        d.update(Mood::War, 0.1);
        for _ in 0..360 {
            d.update(Mood::Tension, 0.1);
        }
        assert_eq!(d.current(), Mood::Tension);
    }

    #[test]
    fn director_escalation_clock_survives_war_to_crisis() {
        let mut d = MoodDirector::new(Mood::Peace);
        for _ in 0..30 {
            d.update(Mood::War, 0.1);
        }
        for _ in 0..25 {
            d.update(Mood::Crisis, 0.1);
        }
        assert_eq!(d.current(), Mood::Crisis);
    }

    #[test]
    fn every_mood_cue_ships_and_decodes() {
        use rodio::Source;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/music");
        let manifest: Manifest =
            serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        let moods = [
            Mood::Title,
            Mood::Peace,
            Mood::Tension,
            Mood::Supremacy,
            Mood::War,
            Mood::Crisis,
            Mood::Victory,
            Mood::Defeat,
        ];
        for mood in moods {
            for cue in mood.cues() {
                let info = manifest.tracks.get(*cue).unwrap_or_else(|| panic!("{cue} missing from manifest"));
                assert_eq!(info.looping, !matches!(mood, Mood::Victory | Mood::Defeat), "{cue} loop flag");
                assert!(info.secs > LOOP_XFADE * 3.0, "{cue} too short");
                let f = File::open(dir.join(&info.file)).unwrap();
                let dec = rodio::Decoder::new(BufReader::new(f)).unwrap();
                assert_eq!((dec.channels(), dec.sample_rate()), (2, 48_000), "{cue} format");
                assert_eq!(dec.take(48_000).count(), 48_000, "{cue} decodes");
            }
        }
    }

    #[test]
    fn director_switches_screens_and_outcomes_immediately() {
        let mut d = MoodDirector::new(Mood::Title);
        assert_eq!(d.update(Mood::Peace, 0.016), Mood::Peace);
        assert_eq!(d.update(Mood::Victory, 0.016), Mood::Victory);
        assert_eq!(d.update(Mood::Title, 0.016), Mood::Title);
    }

    #[test]
    fn observer_signals_track_world_wars_not_polity_zero() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let w = crate::continuum::ContinuumWorld::load_dir(&dir).unwrap();
        let mut c = Campaign::new_observer(&w, crate::continuum::Era::Napoleonic, "Europe & Med");
        let s0 = MoodSignals::from_campaign(&c);
        assert_eq!(s0.wars, 0);
        // Start a war between polities 2 and 3 (polity 0 stays at peace).
        c.sim_days = 40.0;
        let _ = c.declare_war(2, 3);
        let s1 = MoodSignals::from_campaign(&c);
        assert_eq!(s1.wars, 1);
        assert!(s1.fresh_war);
        assert_eq!(classify(&s1), Mood::War);
    }
}
