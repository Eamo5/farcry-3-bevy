//! The world's bounds (`CWorldZoneEvent`, by sector: `terrain::ZoneEvent`).
//! A band round the world warns the player he is leaving it (the game's
//! "WARNING: going out of bounds. Turn around!" in the hint box), and past
//! it, or after `MAX_WARNING` seconds in it, the screen fades to black and he
//! is put back where he last stood inside, turned round, with what he
//! drives. The south island is out of bounds the same way, behind its own
//! warning band along the strait, while the story's conditional zone events
//! are on (`Story::conditional_zones`: from JAS_020's end until chapter 8's
//! mission, or JAS_170, is done). The timings are the player's
//! `OutOfBoundsParams` (`generated\nomadobjecttemplates.fcb`).

use std::collections::HashMap;

use avian3d::prelude::{AngularVelocity, LinearVelocity};
use bevy::prelude::*;
use fc3_formats::terrain::{SectorCoord, ZoneEvent};

use crate::player::Player;

pub struct BoundsPlugin;

impl Plugin for BoundsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Zones>()
            .init_resource::<Bounds>()
            .add_systems(Update, (load_zones.run_if(resource_exists::<crate::data::CacheInfo>), keep_in_bounds).chain().run_if(in_state(crate::menu::GameState::Playing)));
    }
}

/// `fOutOfBoundsFadeOutTime`, `...BlackScreenTime`, `...FadeInTime`,
/// `...MaxWarningTime` (s).
const FADE_OUT: f32 = 1.5;
const BLACK: f32 = 1.0;
const FADE_IN: f32 = 1.0;
const MAX_WARNING: f32 = 5.0;
/// `fOutOfBoundsDisableInputTime`: so far into the fade the player stops.
const STOP_AFTER: f32 = 0.2;
/// The warning's string.
const WARNING_TEXT: u32 = 163_339;
/// How often (s) where he stands inside is kept.
const SAFE_EVERY: f32 = 0.25;

/// The events by sector id (none loaded: no bounds).
#[derive(Resource, Default)]
pub struct Zones {
    loaded: bool,
    by_sector: HashMap<u32, ZoneEvent>,
}

impl Zones {
    /// The event where a Bevy-space point lies, as it holds now.
    pub fn at(&self, p: Vec3, conditional: bool) -> Option<ZoneEvent> {
        let [x, y, _] = crate::data::to_dunia(p);
        let c = SectorCoord::containing(x, y);
        // (Off the grid is no one's: the scripts' far-off stages.)
        if !c.valid() {
            return None;
        }
        self.by_sector.get(&c.id()).copied().filter(|e| conditional || !e.conditional())
    }

    /// The middle of the nearest sector clear of any event (Dunia x, y): for
    /// one taken back who never stood inside (a save or a placement out of
    /// bounds).
    fn nearest_inside(&self, p: Vec3, conditional: bool) -> Option<[f32; 2]> {
        let [x, y, _] = crate::data::to_dunia(p);
        let c = SectorCoord::containing(x, y);
        for r in 1..60i32 {
            let mut best: Option<(f32, SectorCoord)> = None;
            for dx in -r..=r {
                for dy in -r..=r {
                    if dx.abs() != r && dy.abs() != r {
                        continue;
                    }
                    let s = SectorCoord::new(c.x + dx, c.y + dy);
                    if !s.valid() || self.by_sector.get(&s.id()).is_some_and(|e| conditional || !e.conditional()) {
                        continue;
                    }
                    let d = (dx * dx + dy * dy) as f32;
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, s));
                    }
                }
            }
            if let Some((_, s)) = best {
                let [ox, oy] = s.origin();
                let half = fc3_formats::terrain::SECTOR_SIZE * 0.5;
                return Some([ox + half, oy + half]);
            }
        }
        None
    }
}

#[derive(Default, PartialEq, Debug, Clone, Copy)]
enum Phase {
    #[default]
    Inside,
    /// In a warning band so long (s).
    Warned(f32),
    /// Being taken back, so far in (s).
    Returning(f32),
}

/// Where the player is with the bounds, and where he last stood inside.
#[derive(Resource, Default)]
pub struct Bounds {
    /// Whether the zones closed only for a time are in force.
    conditional: bool,
    phase: Phase,
    /// His place and heading there, and his vehicle's place (if he drove).
    safe: Option<(Vec3, f32, Option<(Entity, Transform)>)>,
    since_safe: f32,
    /// Where he stopped as the fade went on.
    held: Option<Vec3>,
    warning: Option<String>,
    shown: bool,
}

impl Bounds {
    /// Being taken back (the story's own placements wait).
    /// Whether a place is closed to the player as the story stands (he would
    /// be taken back from it).
    pub fn closed(&self, zones: &Zones, at: Vec3) -> bool {
        zones.at(at, self.conditional).is_some_and(|e| e.out_of_bounds())
    }

    pub fn returning(&self) -> bool {
        matches!(self.phase, Phase::Returning(_))
    }
}

fn load_zones(info: Res<crate::data::CacheInfo>, mut zones: ResMut<Zones>) {
    if zones.loaded {
        return;
    }
    zones.loaded = true;
    let Ok(text) = std::fs::read_to_string(info.root.join(fc3_formats::cache::ZONES_REL)) else {
        warn!("bounds: no zone events in the cache (re-run the converter): the world has no edge");
        return;
    };
    zones.by_sector = text
        .lines()
        .filter_map(|l| {
            let (id, e) = l.split_once(' ')?;
            Some((id.parse().ok()?, ZoneEvent::from_code(e.trim().parse().ok()?)?))
        })
        .collect();
    info!("bounds: {} sectors with zone events", zones.by_sector.len());
}

#[allow(clippy::too_many_arguments)]
fn keep_in_bounds(
    time: Res<Time>,
    zones: Res<Zones>,
    mut bounds: ResMut<Bounds>,
    host: Option<NonSend<crate::story::StoryHost>>,
    info: Res<crate::data::CacheInfo>,
    cinema: Option<Res<crate::cinema::Cinema>>,
    driving: Res<crate::vehicles::Driving>,
    (mut scripted, mut ui): (ResMut<crate::story::ScriptedPlayer>, ResMut<crate::story::StoryUi>),
    mut players: Query<(&mut Transform, &mut Player, &crate::combat::Health)>,
    mut vehicles: Query<(&mut Transform, Option<&mut LinearVelocity>, Option<&mut AngularVelocity>), (With<crate::vehicles::Vehicle>, Without<Player>)>,
    heights: Res<crate::terrain::Heightfield>,
) {
    if zones.by_sector.is_empty() {
        return;
    }
    let Ok((mut t, mut p, health)) = players.single_mut() else { return };
    let dt = time.delta_secs();
    // (The travel test goes everywhere, whatever the story has opened.)
    let conditional = host.as_ref().is_some_and(|h| h.story.conditional_zones()) && std::env::var_os("FC3_TRAVEL_TEST").is_none();
    let vehicle = driving.vehicle.filter(|_| p.driving);
    let here = vehicle.and_then(|v| vehicles.get(v).ok()).map_or(t.translation, |(vt, _, _)| vt.translation);
    // (Not while a scene has the view, nor flying free, nor dead.)
    let busy = p.noclip || health.dead || p.spawning || cinema.as_ref().is_some_and(|c| c.view.is_some());
    bounds.conditional = conditional;
    let event = if busy { None } else { zones.at(here, conditional) };
    let phase = bounds.phase;
    bounds.phase = match (phase, event) {
        (Phase::Returning(at), _) => {
            let at = at + dt;
            if at < FADE_OUT + BLACK + FADE_IN {
                Phase::Returning(at)
            } else {
                Phase::Inside
            }
        }
        (_, None) => Phase::Inside,
        (_, Some(e)) if e.out_of_bounds() => Phase::Returning(0.0),
        (Phase::Warned(for_), Some(_)) if for_ + dt >= MAX_WARNING => Phase::Returning(0.0),
        (Phase::Warned(for_), Some(_)) => Phase::Warned(for_ + dt),
        (Phase::Inside, Some(_)) => Phase::Warned(0.0),
    };
    // Where he stands inside, now and then (on his feet, swimming, or
    // driving).
    if bounds.phase == Phase::Inside && !busy {
        bounds.since_safe += dt;
        if bounds.since_safe >= SAFE_EVERY && (p.grounded || p.swimming || vehicle.is_some()) {
            bounds.since_safe = 0.0;
            let carried = vehicle.and_then(|v| vehicles.get(v).ok().map(|(vt, _, _)| (v, *vt)));
            bounds.safe = Some((t.translation, p.yaw, carried));
        }
    }
    // The warning in the hint box while it holds.
    let warn = matches!(bounds.phase, Phase::Warned(_) | Phase::Returning(_));
    if warn != bounds.shown {
        bounds.shown = warn;
        if warn {
            if bounds.warning.is_none() {
                bounds.warning = warning_text(host.as_deref(), &info.root);
            }
            ui.hints.insert(crate::story::BOUNDS_HINT, (String::new(), bounds.warning.clone().unwrap_or_default()));
        } else {
            ui.hints.remove(&crate::story::BOUNDS_HINT);
        }
    }
    let Phase::Returning(at) = bounds.phase else {
        bounds.held = None;
        return;
    };
    if phase != bounds.phase && at == 0.0 {
        info!("bounds: out of bounds at {here:.0} ({event:?}, conditional zones {conditional}); taken back to {:?}", bounds.safe.map(|s| s.0.round()));
        scripted.fade = (scripted.fade.0, 1.0, FADE_OUT);
    }
    // He stops a moment into the fade, and is put back in the black (unless
    // put down somewhere new: the ground there his).
    if at >= STOP_AFTER && !p.spawning {
        let held = *bounds.held.get_or_insert(here);
        p.velocity = Vec3::ZERO;
        match vehicle.and_then(|v| vehicles.get_mut(v).ok()) {
            Some((mut vt, lin, ang)) => {
                vt.translation = held;
                if let Some(mut l) = lin {
                    l.0 = Vec3::ZERO;
                }
                if let Some(mut a) = ang {
                    a.0 = Vec3::ZERO;
                }
            }
            None => t.translation = held,
        }
    }
    let back_at = FADE_OUT + BLACK * 0.5;
    if at >= back_at && at - dt < back_at {
        if let Some((pos, yaw, carried)) = bounds.safe {
            let turned = yaw + std::f32::consts::PI;
            match carried.filter(|(v, _)| Some(*v) == vehicle) {
                Some((v, mut vt)) => {
                    if let Ok((mut now, lin, ang)) = vehicles.get_mut(v) {
                        vt.rotate_y(std::f32::consts::PI);
                        *now = vt;
                        if let Some(mut l) = lin {
                            l.0 = Vec3::ZERO;
                        }
                        if let Some(mut a) = ang {
                            a.0 = Vec3::ZERO;
                        }
                    }
                }
                None => {
                    t.translation = pos;
                    p.yaw = turned;
                    p.pitch = 0.0;
                    p.velocity = Vec3::ZERO;
                }
            }
            bounds.held = Some(carried.map_or(pos, |(_, vt)| vt.translation));
            bounds.since_safe = 0.0;
        } else if let Some([x, y]) = zones.nearest_inside(here, conditional) {
            // (Never inside yet: the nearest ground clear of the bounds.)
            let ground = heights.height_at(crate::data::to_bevy([x, y, 0.0]));
            info!("bounds: nowhere inside known; to the nearest sector clear of them, at {x:.0}, {y:.0}");
            let at = [x, y, ground.unwrap_or(0.0).max(crate::sky::SEA_LEVEL)];
            match vehicle.and_then(|v| vehicles.get_mut(v).ok()) {
                Some((mut vt, lin, ang)) => {
                    vt.translation = crate::data::to_bevy(at) + Vec3::Y * 1.5;
                    if let Some(mut l) = lin {
                        l.0 = Vec3::ZERO;
                    }
                    if let Some(mut a) = ang {
                        a.0 = Vec3::ZERO;
                    }
                    bounds.held = Some(vt.translation);
                }
                None => {
                    crate::story::teleport(&mut t, &mut p, at, 0.0);
                    p.keep_height = ground.is_some();
                    bounds.held = None;
                }
            }
        }
    }
    if at >= FADE_OUT + BLACK && at - dt < FADE_OUT + BLACK {
        scripted.fade = (scripted.fade.0, 0.0, FADE_IN);
    }
}

/// The warning as the game's strings have it.
fn warning_text(host: Option<&crate::story::StoryHost>, root: &std::path::Path) -> Option<String> {
    if let Some(text) = host.and_then(|h| h.story.data().strings.get(WARNING_TEXT).map(str::to_string)) {
        return Some(text);
    }
    let bytes = std::fs::read(root.join("story/strings.bin")).ok()?;
    fc3_formats::oasis::Strings::from_bytes(&bytes).ok()?.get(WARNING_TEXT).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zones() -> Zones {
        let mut z = Zones { loaded: true, ..Default::default() };
        let id = |x: f32, y: f32| SectorCoord::containing(x, y).id();
        z.by_sector.insert(id(10.0, 10.0), ZoneEvent::Warning);
        z.by_sector.insert(id(100.0, 10.0), ZoneEvent::OutOfBounds);
        z.by_sector.insert(id(10.0, -100.0), ZoneEvent::ConditionalOutOfBounds);
        z
    }

    /// The conditional zones hold only while they're on; off the grid is no
    /// one's.
    #[test]
    fn conditional_zones_hold_only_while_on() {
        let z = zones();
        let bevy = |x: f32, y: f32| crate::data::to_bevy([x, y, 0.0]);
        assert_eq!(z.at(bevy(10.0, 10.0), false), Some(ZoneEvent::Warning));
        assert_eq!(z.at(bevy(100.0, 10.0), false), Some(ZoneEvent::OutOfBounds));
        assert_eq!(z.at(bevy(10.0, -100.0), false), None);
        assert_eq!(z.at(bevy(10.0, -100.0), true), Some(ZoneEvent::ConditionalOutOfBounds));
        assert!(Bounds { conditional: true, ..Default::default() }.closed(&z, bevy(10.0, -100.0)));
        assert!(!Bounds::default().closed(&z, bevy(10.0, -100.0)), "open once the story has got there");
        assert_eq!(z.at(bevy(500.0, 500.0), true), None);
        assert_eq!(z.at(bevy(99_999.0, 0.0), false), None);
    }

    /// One taken back who never stood inside goes to the nearest sector clear
    /// of the zones that hold.
    #[test]
    fn the_nearest_sector_clear_of_the_bounds() {
        let z = zones();
        let bevy = |x: f32, y: f32| crate::data::to_bevy([x, y, 0.0]);
        // (From the out-of-bounds sector at 64..128 east: one beside it.)
        let [x, y] = z.nearest_inside(bevy(100.0, 10.0), false).unwrap();
        assert!((x - 96.0).abs() <= 64.0 && (y - 32.0).abs() <= 64.0, "{x} {y}");
        assert!(z.at(bevy(x, y), false).is_none());
        // (The conditional one is left only while it holds.)
        let [x, y] = z.nearest_inside(bevy(10.0, -100.0), true).unwrap();
        assert!(z.at(bevy(x, y), true).is_none());
    }
}
