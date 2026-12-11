//! Player-facing danger alerts: structured, located notifications for events
//! that demand a reaction (enemy columns marching on your cities, sieges,
//! lost cities, new wars, destroyed armies), plus a live threat board.
//!
//! The campaign raises alerts only for the human player's realm; the UI
//! tails [`Campaign::alerts`] by `seq`, shows toasts, and may auto-pause.

use crate::campaign::{Campaign, CAPTURE_KM};
use crate::continuum::{great_circle_km, MAX_POLITIES};
use crate::gpu_sim::FieldSnapshot;
use std::collections::HashMap;

/// Keep at most this many alerts in the rolling feed.
pub const ALERT_CAP: usize = 64;
/// Lookahead (sim days) for "enemy marching on your city" warnings.
pub const APPROACH_LOOKAHEAD_DAYS: f32 = 6.0;
/// Approach-warning radius clamp (km).
pub const APPROACH_MIN_KM: f32 = 220.0;
pub const APPROACH_MAX_KM: f32 = 900.0;
/// Re-warn about the same enemy army only after this many sim days.
pub const APPROACH_REWARN_DAYS: f64 = 40.0;
/// Siege progress fraction that triggers the "about to fall" warning.
pub const SIEGE_CRITICAL_FRAC: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AlertLevel {
    Info,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// Visible hostile army marching on one of your cities / ports.
    EnemyApproaching,
    /// A hostile army began besieging your city / port.
    SiegeBegun,
    /// Siege past the halfway mark: the site falls soon.
    SiegeCritical,
    /// A siege on your site ended without capture.
    SiegeLifted,
    /// You lost a city / port.
    SiteLost,
    /// You lost your capital.
    CapitalLost,
    /// You captured a city / port.
    SiteCaptured,
    /// A realm is newly at war with you.
    WarDeclared,
    /// One of your armies / fleets was destroyed.
    UnitDestroyed,
}

impl AlertKind {
    pub fn level(self) -> AlertLevel {
        match self {
            AlertKind::SiegeBegun | AlertKind::SiteLost | AlertKind::CapitalLost | AlertKind::WarDeclared => {
                AlertLevel::Critical
            }
            AlertKind::EnemyApproaching | AlertKind::SiegeCritical | AlertKind::UnitDestroyed => AlertLevel::Warning,
            AlertKind::SiegeLifted | AlertKind::SiteCaptured => AlertLevel::Info,
        }
    }

    /// Kinds that the "pause on invasion" setting covers.
    pub fn is_invasion(self) -> bool {
        matches!(self, AlertKind::EnemyApproaching)
    }

    /// Kinds that the "pause on siege / war / loss" setting covers.
    pub fn is_emergency(self) -> bool {
        matches!(
            self,
            AlertKind::SiegeBegun | AlertKind::SiteLost | AlertKind::CapitalLost | AlertKind::WarDeclared
        )
    }

    pub fn tag(self) -> &'static str {
        match self {
            AlertKind::EnemyApproaching => "INVASION",
            AlertKind::SiegeBegun => "SIEGE",
            AlertKind::SiegeCritical => "FALLING",
            AlertKind::SiegeLifted => "RELIEVED",
            AlertKind::SiteLost => "LOST",
            AlertKind::CapitalLost => "CAPITAL LOST",
            AlertKind::SiteCaptured => "CAPTURED",
            AlertKind::WarDeclared => "WAR",
            AlertKind::UnitDestroyed => "DESTROYED",
        }
    }
}

/// What an alert points at (for camera jumps and selection).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertSite {
    City(u32),
    Port(u32),
    Army(u32),
}

#[derive(Clone, Debug)]
pub struct Alert {
    /// Monotonic (1-based) sequence number so the UI can tail new alerts.
    pub seq: u64,
    pub day: f32,
    pub kind: AlertKind,
    pub text: String,
    /// The rival realm responsible (for color), if any.
    pub other: Option<usize>,
    pub at: Option<(f32, f32)>,
    pub site: Option<AlertSite>,
}

impl Alert {
    pub fn level(&self) -> AlertLevel {
        self.kind.level()
    }
}

/// Edge-detection state for alert generation (not saved: rebuilt after load).
#[derive(Clone, Debug, Default)]
pub struct AlertWatch {
    seq: u64,
    initialized: bool,
    /// Sites we have announced as besieged: `(attacker, falling_warned)`.
    sieges: HashMap<AlertSite, (usize, bool)>,
    /// Enemy army id -> sim day it was last announced as approaching.
    approach: HashMap<u32, f64>,
    /// Realms we already know to be at war with the player.
    wars: Vec<bool>,
}

/// A live danger to one of the player's sites (for the threat board).
#[derive(Clone, Debug)]
pub struct Threat {
    pub site: AlertSite,
    pub name: String,
    pub lat: f32,
    pub lon: f32,
    pub is_capital: bool,
    /// Leading hostile realm.
    pub enemy: usize,
    /// Number of hostile armies involved and their total strength (k men).
    pub armies: usize,
    pub men_k: f32,
    pub kind: ThreatKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ThreatKind {
    /// Siege underway: `progress` 0..1, `eta_days` to capture (None = stalled).
    Siege { progress: f32, eta_days: Option<f32> },
    /// Hostile armies marching in: nearest distance and rough arrival time.
    Approach { dist_km: f32, eta_days: Option<f32> },
}

impl ThreatKind {
    /// Lower is more urgent.
    fn urgency(&self) -> f32 {
        match *self {
            ThreatKind::Siege { eta_days, .. } => eta_days.unwrap_or(50.0) - 1000.0,
            ThreatKind::Approach { eta_days, dist_km } => eta_days.unwrap_or(dist_km / 10.0),
        }
    }
}

/// Approach-warning radius for an army that moves `speed_kmd` km/day.
pub fn approach_radius_km(speed_kmd: f32) -> f32 {
    (CAPTURE_KM + APPROACH_LOOKAHEAD_DAYS * speed_kmd.max(0.0)).clamp(APPROACH_MIN_KM, APPROACH_MAX_KM)
}

struct SiteInfo {
    site: AlertSite,
    name: String,
    lat: f32,
    lon: f32,
    is_capital: bool,
    siege: f32,
    siege_by: Option<usize>,
    capture_days: f32,
}

impl Campaign {
    /// Append an alert to the rolling feed.
    pub fn push_alert(
        &mut self,
        kind: AlertKind,
        text: String,
        other: Option<usize>,
        at: Option<(f32, f32)>,
        site: Option<AlertSite>,
    ) {
        self.alert_watch.seq += 1;
        self.alerts.push(Alert {
            seq: self.alert_watch.seq,
            day: self.sim_days as f32,
            kind,
            text,
            other,
            at,
            site,
        });
        if self.alerts.len() > ALERT_CAP {
            let drop = self.alerts.len() - ALERT_CAP;
            self.alerts.drain(0..drop);
        }
    }

    /// Sequence number of the newest alert ever raised (0 = none).
    pub fn alert_seq(&self) -> u64 {
        self.alert_watch.seq
    }

    /// Mark a war the player started themselves as already known (no alert).
    pub(crate) fn note_player_war(&mut self, other: usize) {
        if self.alert_watch.wars.len() <= other {
            self.alert_watch.wars.resize(other + 1, false);
        }
        self.alert_watch.wars[other] = true;
    }

    fn player_sites(&self, me: usize) -> Vec<SiteInfo> {
        let mut out = Vec::new();
        for c in self.cities.iter().filter(|c| c.owner == me) {
            out.push(SiteInfo {
                site: AlertSite::City(c.id),
                name: c.name.clone(),
                lat: c.lat,
                lon: c.lon,
                is_capital: c.is_capital,
                siege: c.siege,
                siege_by: c.siege_by,
                capture_days: c.capture_days(),
            });
        }
        for p in self.ports.iter().filter(|p| p.owner == me) {
            out.push(SiteInfo {
                site: AlertSite::Port(p.id),
                name: format!("port of {}", p.name),
                lat: p.land_lat,
                lon: p.land_lon,
                is_capital: false,
                siege: p.siege,
                siege_by: p.siege_by,
                capture_days: p.capture_days(),
            });
        }
        out
    }

    /// Siege progress per sim day by `att` against `owner` at a site (mirrors `resolve_captures`).
    fn siege_rate(&self, snap: &FieldSnapshot, att: usize, owner: usize, lat: f32, lon: f32) -> f32 {
        let field = snap.sample_land(lat, lon);
        let rate = if field[att.min(MAX_POLITIES - 1)] > field[owner.min(MAX_POLITIES - 1)] { 3.0 } else { 1.0 };
        rate * self.polity_effects(att).siege_speed_mult
    }

    /// Hostile, visible, landed armies at war with `me`: `(id, owner, lat, lon, men_k, heading_to)`.
    fn hostile_armies(&self, me: usize) -> Vec<(u32, usize, f32, f32, f32, Option<(f32, f32)>)> {
        self.armies
            .iter()
            .filter(|a| !a.embarked && a.owner != me && self.are_at_war(me, a.owner))
            .filter(|a| self.is_visible_to_player(a.lat, a.lon))
            .map(|a| (a.id, a.owner, a.lat, a.lon, a.men_k, a.waypoints.last().map(|w| (w.0, w.1))))
            .collect()
    }

    /// True if an army `dist` km from `site` and heading to `dest` (if moving) is closing on `site`.
    fn closing_on(dest: Option<(f32, f32)>, site: (f32, f32), dist: f32) -> bool {
        match dest {
            Some(d) => great_circle_km(d.0, d.1, site.0, site.1) < dist - 20.0,
            // Parked: only a threat when practically at the gates.
            None => dist < CAPTURE_KM * 2.0,
        }
    }

    /// Live threats to the player's cities and ports, most urgent first.
    pub fn player_threats(&self, snap: &FieldSnapshot) -> Vec<Threat> {
        let Some(me) = self.live_player() else { return Vec::new() };
        let hostiles = self.hostile_armies(me);
        let mut out = Vec::new();
        for s in self.player_sites(me) {
            let near: Vec<_> = hostiles
                .iter()
                .map(|h| (h, great_circle_km(s.lat, s.lon, h.2, h.3)))
                .collect();
            if let (Some(att), true) = (s.siege_by, s.siege > 0.0) {
                let besiegers: Vec<_> = near.iter().filter(|(_, d)| *d < CAPTURE_KM).collect();
                let active = besiegers.iter().any(|(h, _)| h.1 == att) || !self.fog_active();
                let rate = if active && !besiegers.is_empty() { self.siege_rate(snap, att, me, s.lat, s.lon) } else { 0.0 };
                let remaining = (s.capture_days - s.siege).max(0.0);
                out.push(Threat {
                    site: s.site,
                    name: s.name.clone(),
                    lat: s.lat,
                    lon: s.lon,
                    is_capital: s.is_capital,
                    enemy: att,
                    armies: besiegers.len().max(1),
                    men_k: besiegers.iter().map(|(h, _)| h.4).sum(),
                    kind: ThreatKind::Siege {
                        progress: (s.siege / s.capture_days.max(1e-3)).clamp(0.0, 1.0),
                        eta_days: (rate > 0.0).then(|| remaining / rate),
                    },
                });
                continue;
            }
            let mut marching: Vec<(&(u32, usize, f32, f32, f32, Option<(f32, f32)>), f32)> = Vec::new();
            for &(h, d) in &near {
                let speed = self.polity_effects(h.1).army_speed_km_per_day;
                if d < approach_radius_km(speed) && Self::closing_on(h.5, (s.lat, s.lon), d) {
                    marching.push((h, d));
                }
            }
            if marching.is_empty() {
                continue;
            }
            marching.sort_by(|a, b| a.1.total_cmp(&b.1));
            let (lead, dist) = marching[0];
            let speed = self.polity_effects(lead.1).army_speed_km_per_day.max(1.0);
            out.push(Threat {
                site: s.site,
                name: s.name.clone(),
                lat: s.lat,
                lon: s.lon,
                is_capital: s.is_capital,
                enemy: lead.1,
                armies: marching.len(),
                men_k: marching.iter().map(|(h, _)| h.4).sum(),
                kind: ThreatKind::Approach {
                    dist_km: dist,
                    eta_days: Some(((dist - CAPTURE_KM).max(0.0)) / speed),
                },
            });
        }
        out.sort_by(|a, b| a.kind.urgency().total_cmp(&b.kind.urgency()));
        out
    }

    /// Edge-detect new dangers to the player and raise alerts. Called every tick.
    pub(crate) fn scan_player_threats(&mut self, snap: &FieldSnapshot) {
        let Some(me) = self.live_player() else { return };
        let n = self.polities.len();
        let day = self.sim_days;

        // --- New wars against the player.
        if self.alert_watch.wars.len() < n {
            self.alert_watch.wars.resize(n, false);
        }
        let first = !self.alert_watch.initialized;
        self.alert_watch.initialized = true;
        for p in 0..n {
            if p == me {
                continue;
            }
            let at_war = self.polities[p].alive && self.are_at_war(me, p);
            let known = self.alert_watch.wars[p];
            self.alert_watch.wars[p] = at_war;
            if at_war && !known && !first {
                let pn = self.polity_name(p).to_string();
                let cap = self.cities.iter().find(|c| c.owner == p && c.is_capital).map(|c| (c.lat, c.lon));
                self.push_alert(AlertKind::WarDeclared, format!("{pn} is now at war with you!"), Some(p), cap, None);
            }
        }

        // --- Sieges on player sites.
        let sites = self.player_sites(me);
        let mut live: Vec<AlertSite> = Vec::new();
        for s in &sites {
            let Some(att) = s.siege_by.filter(|_| s.siege > 0.0) else { continue };
            live.push(s.site);
            let rate = self.siege_rate(snap, att, me, s.lat, s.lon);
            let eta = (s.capture_days - s.siege).max(0.0) / rate.max(1e-3);
            let an = self.polity_name(att).to_string();
            let cap = if s.is_capital { "your capital " } else { "" };
            let prev = self.alert_watch.sieges.get(&s.site).copied();
            if prev.map(|p| p.0) != Some(att) {
                self.alert_watch.sieges.insert(s.site, (att, false));
                self.push_alert(
                    AlertKind::SiegeBegun,
                    format!("{an} besieges {cap}{}! Falls in ~{eta:.1} days.", s.name),
                    Some(att),
                    Some((s.lat, s.lon)),
                    Some(s.site),
                );
            }
            let falling = s.siege / s.capture_days.max(1e-3) >= SIEGE_CRITICAL_FRAC;
            if falling && !self.alert_watch.sieges.get(&s.site).is_some_and(|p| p.1) {
                self.alert_watch.sieges.insert(s.site, (att, true));
                self.push_alert(
                    AlertKind::SiegeCritical,
                    format!("{cap}{} is about to fall to {an} (~{eta:.1} days)!", s.name),
                    Some(att),
                    Some((s.lat, s.lon)),
                    Some(s.site),
                );
            }
        }
        let ended: Vec<(AlertSite, usize)> = self
            .alert_watch
            .sieges
            .iter()
            .filter(|(k, _)| !live.contains(k))
            .map(|(k, v)| (*k, v.0))
            .collect();
        for (site, att) in ended {
            self.alert_watch.sieges.remove(&site);
            // Still ours: the siege was lifted (captures raise their own alert).
            if let Some(s) = sites.iter().find(|s| s.site == site) {
                let an = self.polity_name(att).to_string();
                self.push_alert(
                    AlertKind::SiegeLifted,
                    format!("The siege of {} by {an} has been lifted.", s.name),
                    Some(att),
                    Some((s.lat, s.lon)),
                    Some(site),
                );
            }
        }

        // --- Hostile armies marching on player sites (grouped per site).
        self.alert_watch.approach.retain(|_, d| day - *d < APPROACH_REWARN_DAYS);
        let hostiles = self.hostile_armies(me);
        let mut per_site: Vec<(usize, Vec<(u32, usize, f32, f32)>)> = Vec::new();
        for h in &hostiles {
            if self.alert_watch.approach.contains_key(&h.0) {
                continue;
            }
            let speed = self.polity_effects(h.1).army_speed_km_per_day;
            let radius = approach_radius_km(speed);
            // Nearest threatened, not-already-besieged site this army is closing on.
            let best = sites
                .iter()
                .enumerate()
                .filter(|(_, s)| !live.contains(&s.site))
                .map(|(i, s)| (i, great_circle_km(s.lat, s.lon, h.2, h.3)))
                .filter(|&(i, d)| d < radius && Self::closing_on(h.5, (sites[i].lat, sites[i].lon), d))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, d)) = best {
                match per_site.iter_mut().find(|e| e.0 == i) {
                    Some(e) => e.1.push((h.0, h.1, h.4, d)),
                    None => per_site.push((i, vec![(h.0, h.1, h.4, d)])),
                }
            }
        }
        for (i, group) in per_site {
            for g in &group {
                self.alert_watch.approach.insert(g.0, day);
            }
            let s = &sites[i];
            let lead = group.iter().min_by(|a, b| a.3.total_cmp(&b.3)).unwrap();
            let men: f32 = group.iter().map(|g| g.2).sum();
            let an = self.polity_name(lead.1).to_string();
            let speed = self.polity_effects(lead.1).army_speed_km_per_day.max(1.0);
            let eta = (lead.3 - CAPTURE_KM).max(0.0) / speed;
            let who = if group.len() == 1 {
                format!("A {an} army ({men:.0}k)")
            } else {
                format!("{} {an} armies ({men:.0}k)", group.len())
            };
            let cap = if s.is_capital { "your capital " } else { "" };
            self.push_alert(
                AlertKind::EnemyApproaching,
                format!("{who} marching on {cap}{}: {:.0} km, ~{eta:.0} days out.", s.name, lead.3),
                Some(lead.1),
                Some((s.lat, s.lon)),
                Some(s.site),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approach_radius_scales_with_speed_and_clamps() {
        assert_eq!(approach_radius_km(0.0), APPROACH_MIN_KM);
        assert!(approach_radius_km(25.0) > APPROACH_MIN_KM);
        assert!(approach_radius_km(36.0) > approach_radius_km(25.0));
        assert_eq!(approach_radius_km(10_000.0), APPROACH_MAX_KM);
    }

    #[test]
    fn emergency_kinds_are_critical() {
        for k in [AlertKind::SiegeBegun, AlertKind::SiteLost, AlertKind::CapitalLost, AlertKind::WarDeclared] {
            assert!(k.is_emergency());
            assert_eq!(k.level(), AlertLevel::Critical);
        }
        assert!(AlertKind::EnemyApproaching.is_invasion());
        assert!(!AlertKind::SiteCaptured.is_emergency());
    }
}
