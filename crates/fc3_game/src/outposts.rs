//! Enemy outposts: garrisons, alarms, reinforcements, liberation and fast travel.
//!
//! Outposts come from the converter (`world/outposts.txt`, see
//! `fc3_formats::outposts`). Every guard post inside one is manned. When a
//! guard spots the player, the nearest one runs for an alarm box; if they get
//! there the alarm sounds (the game's own two-tone alarm from every box) and reinforcements arrive. The player can sabotage
//! alarm boxes beforehand. Once every guard is dead the outpost is liberated:
//! it stops spawning enemies, shows as friendly on the map, and becomes a
//! fast-travel destination. Liberated outposts are saved.

use bevy::prelude::*;
use fc3_formats::outposts::Outpost;

use crate::combat::Health;
use crate::data::CacheInfo;
use crate::hud::HudState;
use crate::npc::{Npc, NpcState};
use crate::player::Player;

pub struct OutpostsPlugin;

impl Plugin for OutpostsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Outposts>().add_message::<AlarmRaised>().add_message::<OutpostLiberated>().add_systems(
            Update,
            (
                load_outposts.run_if(resource_exists::<CacheInfo>),
                assign_runners,
                sound_alarms,
                reinforce,
                sabotage_alarms.before(crate::hud::HudSet).after(crate::turrets::man_turrets),
                liberate,
                sync_safe_houses,
                outpost_status.before(crate::hud::HudSet),
                outpost_test,
                travel_test,
                convoy_test,
            )
                .chain()
                .run_if(in_state(crate::menu::GameState::Playing)),
        );
    }
}

/// How far (m) past an outpost's edge its safe house may stand.
const SAFE_HOUSE_REACH: f32 = 40.0;

/// Each outpost's safe house (the game's: `CSafeHouseComponent`), the
/// nearest within its bounds: the two kept as one. An outpost taken
/// unlocks its safe house in the story, as the engine does (its flag
/// controller plays the taking, and the outposts manager opens the
/// country's activities: hunting, wanted dead, supplies); one a script
/// unlocks (JAS_100's first outpost) has its outpost taken with it. On
/// a load the two agree again.
fn sync_safe_houses(host: Option<NonSendMut<crate::story::StoryHost>>, time: Res<Time>, mut outposts: ResMut<Outposts>, mut matched: Local<Option<Vec<Option<u64>>>>) {
    let Some(mut host) = host else { return };
    if outposts.list.is_empty() {
        return;
    }
    if matched.is_none() {
        let houses = host.story.safe_houses();
        let found: Vec<Option<u64>> = outposts
            .list
            .iter()
            .map(|o| {
                houses
                    .iter()
                    .map(|(id, at, _)| (*id, crate::data::to_bevy(*at)))
                    .map(|(id, at)| (id, Vec2::new(at.x - o.centre.x, at.z - o.centre.z).length()))
                    .filter(|(_, d)| *d < o.radius + SAFE_HOUSE_REACH)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(id, _)| id)
            })
            .collect();
        // Each outpost's zone: the one its safe house names, else the one
        // its outline holds it in.
        let zones = host.story.outpost_zones();
        for (o, house) in outposts.list.iter_mut().zip(&found) {
            let outline = |z: &fc3_story::OutpostZone| -> Vec<Vec2> {
                z.outline.iter().map(|p| crate::data::to_bevy([p[0], p[1], 0.0])).map(|b| Vec2::new(b.x, b.z)).collect()
            };
            let centre = Vec2::new(o.centre.x, o.centre.z);
            o.zone = zones
                .iter()
                .find(|z| house.is_some() && z.safe_house == *house)
                .or_else(|| zones.iter().find(|z| inside(&outline(z), centre)))
                .map(|z| Zone { id: z.id, outline: outline(z) });
            o.arrival = house.and_then(|h| host.story.safe_house_arrival(h));
        }
        info!(
            "outposts: {} of {} with their safe house, {} with their zone (of {})",
            found.iter().flatten().count(),
            found.len(),
            outposts.list.iter().filter(|o| o.zone.is_some()).count(),
            zones.len()
        );
        *matched = Some(found);
    }
    let Some(matched) = matched.as_ref() else { return };
    // FC3_LIBERATE_ALL (tests): every outpost the story doesn't take itself
    // taken, and every radio tower, as the story starts: the whole island's
    // side quests and activities open.
    // (Once the story is under way: a save it loads would undo it.)
    if std::env::var_os("FC3_LIBERATE_ALL").is_some() && time.elapsed_secs() > 20.0 && !std::mem::replace(&mut outposts.all_taken_test, true) {
        let mut n = 0;
        for o in outposts.list.iter_mut().filter(|o| !o.scripted && !o.liberated) {
            o.liberated = true;
            n += 1;
        }
        let panels: Vec<u64> = host.story.data().entities.values().filter(|e| e.has("CRadioTowerPanelComponent")).map(|e| e.id).collect();
        let mut towers = 0;
        for panel in panels {
            if host.story.take_radio_tower(panel) {
                host.story.radio_tower_finished(panel);
                towers += 1;
            }
        }
        info!("liberate-all: {n} outposts and {towers} radio towers taken");
    }
    for (o, house) in outposts.list.iter_mut().zip(matched.iter()) {
        let Some(id) = *house else { continue };
        o.scripted = host.story.safe_house_scripted(id);
        let unlocked = host.story.safe_house_unlocked(id);
        if o.liberated && !unlocked {
            info!("outpost taken: safe house {id} unlocked");
            host.story.unlock_safe_house(id);
        } else if unlocked && !o.liberated {
            info!("safe house {id} unlocked: its outpost taken");
            o.liberated = true;
        }
    }
}

/// Seconds between the alarm and the reinforcements setting off.
const REINFORCE_DELAY: f32 = 10.0;
/// Siren runs this long after the last guard in combat.
const ALARM_SECS: f32 = 50.0;

/// Marks an enemy belonging to an outpost's garrison (outpost index).
#[derive(Component, Clone, Copy)]
pub struct Garrison(pub usize);

/// How far a liberated outpost's hold on the country reaches (rebel patrols
/// drive the roads there).
const REBEL_COUNTRY: f32 = 700.0;

/// A guard reached an alarm box.
#[derive(Message, Clone, Copy)]
pub struct AlarmRaised {
    pub outpost: usize,
}

/// An outpost was taken (`undetected`: without its garrison ever fighting
/// the player; `alarm`: whether its alarm was raised).
#[derive(Message, Clone, Copy)]
pub struct OutpostLiberated {
    pub outpost: usize,
    pub undetected: bool,
    pub alarm: bool,
}

pub struct OutpostState {
    pub centre: Vec3,
    pub radius: f32,
    pub alarms: Vec<Vec3>,
    pub disabled: Vec<bool>,
    pub liberated: bool,
    /// Time the siren started (game seconds) while it sounds.
    pub alarm_since: Option<f32>,
    pub alarm_raised: bool,
    /// Its garrison has fought the player.
    pub detected: bool,
    /// Reinforcements arrive at this time.
    reinforce_at: Option<f32>,
    /// When the last reinforcements were sent (they take a moment to appear).
    reinforced: f32,
    /// Garrison seen alive while the player was near (an assault is under way).
    engaged: bool,
    /// Guard posts inside (marker ids), filled from loaded sectors.
    pub posts: Vec<(u64, Vec3)>,
    /// Its flag pole's entity id, which saves name it by.
    pub flag: Option<u64>,
    /// Its index in older tables, which older saves name it by.
    legacy: Option<u32>,
    /// Its safe house is the story's to unlock (`Story::safe_house_scripted`):
    /// cleared, it isn't taken till a script unlocks it.
    scripted: bool,
    /// The country it holds (`COutpostZone`), once the story has said.
    pub zone: Option<Zone>,
    /// Where its safe house has the player arrive (Dunia), likewise.
    pub arrival: Option<fc3_story::Pose>,
}

/// An outpost's zone: the country it holds, the enemy's till it's taken
/// (the world map shades it; the patrols and encounters in it change sides
/// with it).
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub id: u64,
    /// Its outline's corners (Bevy x, z).
    pub outline: Vec<Vec2>,
}

impl Zone {
    pub fn contains(&self, p: Vec3) -> bool {
        inside(&self.outline, Vec2::new(p.x, p.z))
    }
}

/// Whether a point is inside an outline (even-odd).
fn inside(outline: &[Vec2], p: Vec2) -> bool {
    let mut odd = false;
    for (i, a) in outline.iter().enumerate() {
        let b = outline[(i + 1) % outline.len()];
        if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x) {
            odd = !odd;
        }
    }
    odd
}

impl OutpostState {
    fn new(o: &Outpost) -> OutpostState {
        let v = |p: [f32; 3]| Vec3::from_array(p);
        OutpostState {
            flag: o.flag,
            legacy: o.legacy,
            centre: v(o.centre),
            radius: o.radius,
            alarms: o.alarms.iter().copied().map(v).collect(),
            disabled: vec![false; o.alarms.len()],
            liberated: false,
            alarm_since: None,
            alarm_raised: false,
            detected: false,
            reinforce_at: None,
            reinforced: f32::MIN,
            engaged: false,
            posts: Vec::new(),
            scripted: false,
            zone: None,
            arrival: None,
        }
    }

    pub fn contains(&self, p: Vec3) -> bool {
        Vec2::new(p.x - self.centre.x, p.z - self.centre.z).length() <= self.radius
    }

    fn working_alarms(&self) -> impl Iterator<Item = Vec3> + '_ {
        self.alarms.iter().zip(&self.disabled).filter(|(_, d)| !**d).map(|(a, _)| *a)
    }
}

#[derive(Resource, Default)]
pub struct Outposts {
    pub list: Vec<OutpostState>,
    loaded: bool,
    /// Liberated outposts restored from a save before the table loaded.
    pending: Option<Taken>,
    /// `FC3_LIBERATE_ALL` has taken them all.
    all_taken_test: bool,
}

/// Liberated outposts as a save names them: by their flag pole's id, or
/// (older saves, and outposts without one) by their index in older tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Taken {
    pub flags: Vec<u64>,
    pub legacy: Vec<u32>,
}

impl Outposts {
    /// The outpost containing a position, if any.
    pub fn at(&self, p: Vec3) -> Option<usize> {
        self.list.iter().position(|o| o.contains(p))
    }

    /// The zones, each once: its id, outline and whether it's the player's
    /// (an outpost holding it taken).
    pub fn zones(&self) -> Vec<(u64, &[Vec2], bool)> {
        let mut out: Vec<(u64, &[Vec2], bool)> = Vec::new();
        for o in &self.list {
            let Some(z) = &o.zone else { continue };
            match out.iter_mut().find(|s| s.0 == z.id) {
                Some(s) => s.2 |= o.liberated,
                None => out.push((z.id, &z.outline, o.liberated)),
            }
        }
        out
    }

    /// Whether the country at `p` is the player's, if a zone holds it.
    pub fn zone_taken(&self, p: Vec3) -> Option<bool> {
        let mut held = self.list.iter().filter(|o| o.zone.as_ref().is_some_and(|z| z.contains(p))).peekable();
        held.peek()?;
        Some(held.any(|o| o.liberated))
    }

    /// Whether the rebels hold the country round `p`: its zone's outpost is
    /// taken (outside the zones, the nearest outpost within `REBEL_COUNTRY`
    /// is).
    pub fn rebel_country(&self, p: Vec3) -> bool {
        if let Some(taken) = self.zone_taken(p) {
            return taken;
        }
        self.list
            .iter()
            .map(|o| (o.centre.distance(p), o.liberated))
            .filter(|(d, _)| *d < REBEL_COUNTRY)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .is_some_and(|(_, liberated)| liberated)
    }

    pub fn liberated_count(&self) -> usize {
        self.list.iter().filter(|o| o.liberated).count()
    }

    /// The liberated outposts, as saves name them.
    pub fn taken(&self) -> Taken {
        let mut t = Taken::default();
        for o in self.list.iter().filter(|o| o.liberated) {
            match (o.flag, o.legacy) {
                (Some(id), _) => t.flags.push(id),
                (None, Some(n)) => t.legacy.push(n),
                (None, None) => {}
            }
        }
        t
    }

    pub fn set_liberated(&mut self, taken: &Taken) {
        if !self.loaded {
            self.pending = Some(taken.clone());
            return;
        }
        for o in self.list.iter_mut() {
            o.liberated = o.flag.is_some_and(|id| taken.flags.contains(&id)) || o.legacy.is_some_and(|n| taken.legacy.contains(&n));
        }
    }
}

/// The alarm box's sounds (`CombatHelpers/AlarmPoint`): the two-tone alarm it
/// sounds while raised, and the crackle as it's switched off.
pub(crate) const ALARM_LOOP: u32 = 0x0013_DA46;
pub(crate) const ALARM_OFF: u32 = 0x0013_DA49;

fn load_outposts(info: Res<CacheInfo>, mut outposts: ResMut<Outposts>) {
    if outposts.loaded {
        return;
    }
    outposts.loaded = true;
    let text = std::fs::read_to_string(info.root.join(fc3_formats::cache::OUTPOSTS_REL)).unwrap_or_default();
    outposts.list = fc3_formats::outposts::from_text(&text).iter().map(OutpostState::new).collect();
    if let Some(pending) = outposts.pending.take() {
        outposts.set_liberated(&pending);
    }
    info!("{} outposts", outposts.list.len());
}

/// Sends the nearest fighting guard to a working alarm box.
fn assign_runners(mut outposts: ResMut<Outposts>, mut npcs: Query<(&Transform, &mut Npc, &Health, &Garrison)>) {
    for (i, o) in outposts.list.iter_mut().enumerate() {
        if o.liberated || o.alarm_since.is_some() {
            continue;
        }
        let mut running = false;
        let mut best: Option<(f32, Vec3)> = None;
        for (t, npc, h, g) in &npcs {
            if g.0 != i || h.dead {
                continue;
            }
            if npc.alarm_target.is_some() {
                running = true;
            }
            if npc.state == NpcState::Combat {
                for a in o.working_alarms() {
                    let d = t.translation.distance(a);
                    if best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, a));
                    }
                }
            }
        }
        if running {
            continue;
        }
        let Some((_, alarm)) = best else { continue };
        // The closest guard in combat to that box goes.
        if let Some((_, mut npc, _, _)) = npcs
            .iter_mut()
            .filter(|(_, n, h, g)| g.0 == i && !h.dead && n.state == NpcState::Combat)
            .min_by(|a, b| a.0.translation.distance(alarm).total_cmp(&b.0.translation.distance(alarm)))
        {
            npc.alarm_target = Some(alarm);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sound_alarms(
    time: Res<Time>,
    mut loops: MessageWriter<crate::sound::LoopSfx>,
    mut raised: MessageReader<AlarmRaised>,
    mut outposts: ResMut<Outposts>,
    npcs: Query<(&Npc, &Health, &Garrison)>,
    mut hud: ResMut<HudState>,
) {
    let now = time.elapsed_secs();
    for r in raised.read() {
        let Some(o) = outposts.list.get_mut(r.outpost) else { continue };
        if o.liberated || o.alarm_since.is_some() {
            continue;
        }
        o.alarm_since = Some(now);
        o.alarm_raised = true;
        o.reinforce_at = Some(now + REINFORCE_DELAY);
        hud.notify("ALARM RAISED - reinforcements are coming");
    }
    // The siren stops once the garrison has stood down for a while.
    for (i, o) in outposts.list.iter_mut().enumerate() {
        let Some(since) = o.alarm_since else { continue };
        let fighting = npcs.iter().any(|(n, h, g)| g.0 == i && !h.dead && matches!(n.state, NpcState::Combat | NpcState::Search));
        if fighting {
            o.alarm_since = Some(since.max(now - 5.0));
        }
        if o.liberated || now - since > ALARM_SECS {
            o.alarm_since = None;
            continue;
        }
        // Every box sounds while the alarm is up.
        for (k, a) in o.alarms.iter().enumerate() {
            let key = 0x414C_0000_0000_0000 | (i as u64) << 8 | k as u64;
            loops.write(crate::sound::LoopSfx { key, event: ALARM_LOOP, at: Some(*a + Vec3::Y * 2.0), volume: 1.0, ..default() });
        }
    }
}

/// `FC3_CONVOY_TEST` (with `--patrol-test` for its log): reinforcements for
/// the nearest outpost, five seconds in.
fn convoy_test(
    time: Res<Time>,
    mut sent: Local<Option<f32>>,
    outposts: Res<Outposts>,
    players: Query<(&Transform, &Player)>,
    mut convoys: MessageWriter<crate::patrols::Convoy>,
) {
    if std::env::var("FC3_CONVOY_TEST").is_err() || sent.is_some_and(|t| t < 0.0) {
        return;
    }
    let Ok((pt, p)) = players.single() else { return };
    if p.spawning {
        return;
    }
    let start = *sent.get_or_insert(time.elapsed_secs());
    if time.elapsed_secs() < start + 5.0 {
        return;
    }
    let Some((i, o)) = outposts.list.iter().enumerate().min_by(|a, b| a.1.centre.distance(pt.translation).total_cmp(&b.1.centre.distance(pt.translation)))
    else {
        return;
    };
    convoys.write(crate::patrols::Convoy { to: o.centre, radius: o.radius, garrison: i });
    *sent = Some(-1.0);
}

/// Reinforcements arrive at the outpost's edge, hunting the player.
fn reinforce(time: Res<Time>, mut outposts: ResMut<Outposts>, mut convoys: MessageWriter<crate::patrols::Convoy>) {
    let now = time.elapsed_secs();
    for (i, o) in outposts.list.iter_mut().enumerate() {
        let Some(at) = o.reinforce_at else { continue };
        if now < at || o.liberated {
            continue;
        }
        o.reinforce_at = None;
        o.reinforced = now;
        // They drive in from the nearest road (on foot if there's none).
        convoys.write(crate::patrols::Convoy { to: o.centre, radius: o.radius, garrison: i });
    }
}

/// Alarm boxes can be switched off up close.
/// The game's "All alarms disabled".
const ALL_ALARMS_DISABLED: u32 = 166404;

#[allow(clippy::too_many_arguments)]
fn sabotage_alarms(
    actions: Res<crate::controls::ActionState>,
    (settings, text, time): (Res<crate::settings::Settings>, Option<Res<crate::hud::GameText>>, Res<Time>),
    mut held: Local<f32>,
    mut outposts: ResMut<Outposts>,
    players: Query<(&Transform, &Health), With<Player>>,
    mut hud: ResMut<HudState>,
    mut sfx: MessageWriter<crate::sound::PlaySfx>,
    (mut xp, skills): (MessageWriter<crate::progression::XpGain>, Option<Res<crate::progression::Skills>>),
) {
    let Ok((pt, h)) = players.single() else { return };
    if h.dead || hud.prompt.is_some() {
        return;
    }
    for o in outposts.list.iter_mut().filter(|o| !o.liberated) {
        for (k, a) in o.alarms.iter().enumerate() {
            if o.disabled[k] || a.distance(pt.translation) > 2.6 {
                continue;
            }
            let prompt = text.as_deref().and_then(|t| t.prompt(crate::hud::prompt::DISABLE_ALARM, &actions, &settings));
            hud.prompt = Some(prompt.unwrap_or_else(|| format!("hold {}  disable alarm", actions.label(crate::controls::Action::Interact, &settings))));
            let interact = crate::controls::Action::Interact;
            if crate::hud::held_long_enough(&mut held, actions.pressed(interact), actions.just_pressed(interact), time.delta_secs(), crate::hud::ALARM_HOLD) {
                o.disabled[k] = true;
                let left = o.disabled.iter().filter(|d| !**d).count();
                // (The last, in the game's words; the count is ours alone.)
                match text.as_deref().and_then(|t| t.get(ALL_ALARMS_DISABLED)).filter(|_| left == 0) {
                    Some(all) => hud.notify(all.to_string()),
                    None if left == 0 => hud.notify("All alarms disabled"),
                    None => hud.notify_native(format!("Alarm disabled ({left} left)")),
                }
                sfx.write(crate::sound::PlaySfx { event: ALARM_OFF, at: Some(*a), volume: 1.0 });
                // (The game's reward for it.)
                let amount = skills.as_ref().and_then(|s| s.xp_reward("DisableAlarm")).unwrap_or(0.0) as u32;
                if amount > 0 {
                    xp.write(crate::progression::XpGain { amount, reason: "Alarm disabled" });
                }
            }
            return;
        }
    }
}

/// The original HUD's card for a liberated outpost (the game's strings):
/// undetected, with no alarm, or not; and the count under it ("%d of 34").
const CARD_UNDETECTED: u32 = 154986;
const CARD_NO_ALARMS: u32 = 154987;
const CARD_LIBERATED: u32 = 111340;
const CARD_OUTPOSTS: u32 = 156253;

/// An outpost falls when its whole garrison is dead.
#[allow(clippy::too_many_arguments)]
fn liberate(
    time: Res<Time>,
    mut outposts: ResMut<Outposts>,
    director: Res<crate::npc::NpcDirector>,
    players: Query<&Transform, With<Player>>,
    garrison: Query<(&Health, &Garrison, &crate::npc::Npc)>,
    mut hud: ResMut<HudState>,
    mut story_ui: ResMut<crate::story::StoryUi>,
    mut done: MessageWriter<OutpostLiberated>,
    mut sfx: MessageWriter<crate::sound::PlaySfx>,
    story_foes: Query<(&Transform, &Health, &crate::npc::Npc), (With<crate::story_actors::StoryActor>, Without<Garrison>, Without<Player>)>,
) {
    let Ok(pt) = players.single() else { return };
    let mut count = outposts.list.iter().filter(|o| o.liberated).count();
    for (i, o) in outposts.list.iter_mut().enumerate() {
        // (Nor one the story takes itself: JAS_100's, whose B10 listens for
        // its taking only once its own fight is through; taken as its
        // garrison fell, the outpost's news came before it listened.)
        if o.liberated || o.scripted {
            continue;
        }
        let near = Vec2::new(pt.translation.x - o.centre.x, pt.translation.z - o.centre.z).length() < o.radius + 120.0;
        // (A mission's own men in it hold it too: JAS_100's pirates, its
        // outpost on the mission's layer, stood while the rebels killed
        // the garrison, and the outpost fell before the mission listened
        // for it.)
        let inside = |t: &Transform| Vec2::new(t.translation.x - o.centre.x, t.translation.z - o.centre.z).length() < o.radius;
        let mission_men = story_foes.iter().filter(|(t, h, n)| !h.dead && n.hostile() && inside(t)).count();
        let alive = garrison.iter().filter(|(h, g, _)| g.0 == i && !h.dead).count() + mission_men;
        if garrison.iter().any(|(h, g, n)| g.0 == i && !h.dead && n.state == crate::npc::NpcState::Combat) {
            o.detected = true;
        }
        if alive > 0 && near {
            o.engaged = true;
        }
        if !o.engaged || alive > 0 || o.reinforce_at.is_some() || time.elapsed_secs() < o.reinforced + 3.0 {
            continue;
        }
        if !near {
            // The player left mid-assault: the outpost regroups.
            o.engaged = false;
            continue;
        }
        // Posts that never got a guard only count if they were too close to
        // the player to spawn one.
        let unmanned = o.posts.iter().filter(|(id, p)| !director.was_killed(*id) && p.distance(pt.translation) > 40.0).count();
        if unmanned > 0 {
            continue;
        }
        o.liberated = true;
        o.alarm_since = None;
        let undetected = !o.detected && !o.alarm_raised;
        hud.notify_native(match (undetected, o.alarm_raised) {
            (true, _) => "OUTPOST LIBERATED - UNDETECTED",
            (false, false) => "OUTPOST LIBERATED - NO ALARMS",
            _ => "OUTPOST LIBERATED",
        });
        count += 1;
        let text = match (undetected, o.alarm_raised) {
            (true, _) => CARD_UNDETECTED,
            (false, false) => CARD_NO_ALARMS,
            _ => CARD_LIBERATED,
        };
        story_ui.cards.push(crate::story::MissionCard::Event { text, count: Some((CARD_OUTPOSTS, count)) });
        done.write(OutpostLiberated { outpost: i, undetected, alarm: o.alarm_raised });
        sfx.write(crate::sound::PlaySfx { event: crate::sound::ev::UI_CLICK, at: None, volume: 1.0 });
    }
}

/// HUD line while inside an enemy outpost.
fn outpost_status(
    outposts: Res<Outposts>,
    players: Query<(&Transform, &Player)>,
    garrison: Query<(&Health, &Garrison)>,
    mut hud: ResMut<HudState>,
    area: Res<crate::story::MissionArea>,
) {
    let Ok((pt, p)) = players.single() else { return };
    // The vehicle readout takes the line while driving.
    if p.driving {
        return;
    }
    // No outpost play inside a mission being played.
    if area.contains(pt.translation) {
        hud.status = None;
        return;
    }
    let Some(i) =
        outposts.list.iter().position(|o| !o.liberated && Vec2::new(pt.translation.x - o.centre.x, pt.translation.z - o.centre.z).length() < o.radius + 60.0)
    else {
        hud.status = None;
        return;
    };
    let o = &outposts.list[i];
    let alive = garrison.iter().filter(|(h, g)| g.0 == i && !h.dead).count();
    let alarms = if o.alarm_since.is_some() {
        "ALARM SOUNDING".to_string()
    } else if o.alarms.is_empty() {
        String::new()
    } else {
        format!("alarms {}/{} active", o.disabled.iter().filter(|d| !**d).count(), o.alarms.len())
    };
    hud.status = Some(format!("ENEMY OUTPOST   {alive} hostiles   {alarms}"));
}

/// Fast travel to a liberated outpost: puts the player where its safe house
/// has him arrive, else drops him at its centre, at its height. (The centre
/// is some 3 m up, and at ten of the 34 over a low roof.)
pub fn fast_travel(outposts: &Outposts, index: usize, t: &mut Transform, p: &mut Player) -> bool {
    let Some(o) = outposts.list.get(index).filter(|o| o.liberated) else { return false };
    if let Some(at) = &o.arrival {
        crate::story::teleport(t, p, at.position, at.angles[2]);
        return true;
    }
    t.translation = Vec3::new(o.centre.x + 4.0, o.centre.y + 2.0, o.centre.z + 4.0);
    p.velocity = Vec3::ZERO;
    p.spawning = true;
    p.keep_height = true;
    true
}

#[derive(Default)]
struct TravelTest {
    /// The outposts to go to, and how many have been.
    list: Option<Vec<usize>>,
    done: usize,
    left_at: Option<f32>,
    landed: Option<(f32, f32)>,
}

/// How long after landing the travel test looks at where the player is.
const TRAVEL_TEST_REST: f32 = 2.5;

/// `FC3_TRAVEL_TEST=all|<index>,...` (tests): fast travels to each outpost in
/// turn (taken for it), logging how long the player took to be set down, how
/// far over the terrain he stands, how far he has dropped since, what is
/// over his head and how many solid things he is inside.
fn travel_test(
    time: Res<Time>,
    mut test: Local<TravelTest>,
    mut outposts: ResMut<Outposts>,
    heights: Res<crate::terrain::Heightfield>,
    spatial: avian3d::prelude::SpatialQuery,
    mut players: Query<(Entity, &mut Transform, &mut Player)>,
) {
    use avian3d::prelude::{Collider, SpatialQueryFilter};
    let Ok(want) = std::env::var("FC3_TRAVEL_TEST") else { return };
    let Ok((entity, mut t, mut p)) = players.single_mut() else { return };
    let now = time.elapsed_secs();
    if outposts.list.is_empty() || (test.left_at.is_none() && p.spawning) {
        return;
    }
    let (count, done) = (outposts.list.len(), test.done);
    let list = test.list.get_or_insert_with(|| match want.as_str() {
        "all" => (0..count).collect(),
        some => some.split(',').filter_map(|i| i.trim().parse().ok()).filter(|i| *i < count).collect(),
    });
    let Some(&i) = list.get(done) else { return };
    let Some(left) = test.left_at else {
        outposts.list[i].liberated = true;
        if fast_travel(&outposts, i, &mut t, &mut p) {
            test.left_at = Some(now);
        }
        return;
    };
    if p.spawning {
        return;
    }
    let (landed, y) = *test.landed.get_or_insert((now, t.translation.y));
    if now - landed < TRAVEL_TEST_REST {
        return;
    }
    let feet = t.translation.y - crate::player::HALF_HEIGHT;
    let over = heights.height_at(t.translation).map(|g| feet - g);
    let filter = SpatialQueryFilter::from_excluded_entities([entity]);
    let head = spatial.cast_ray(t.translation, Dir3::Y, 40.0, true, &filter).map(|h| h.distance);
    let inside = spatial.shape_intersections(&Collider::cuboid(0.3, 1.3, 0.3), t.translation, Quat::IDENTITY, &filter).len();
    info!(
        "travel-test: outpost {i} ({}) in {:.1} s: feet {over:.2?} m over the terrain, {:.2} m under where he was set down, {head:.1?} m to what is overhead, inside {inside} at {:.1?}",
        if outposts.list[i].arrival.is_some() { "its safe house's" } else { "its centre" },
        landed - left,
        y - t.translation.y,
        crate::data::to_dunia(t.translation)
    );
    (test.left_at, test.landed) = (None, None);
    test.done += 1;
    if test.list.as_ref().is_some_and(|l| l.len() == test.done) {
        info!("travel-test: done, {} outposts", test.done);
    }
}

#[derive(Default)]
struct OutpostTest {
    phase: u8,
    t0: f32,
    target: Option<usize>,
}

/// `--outpost-test`: alerts the nearest outpost's garrison, waits for the
/// alarm, then kills the garrison and reinforcements until it is liberated.
#[allow(clippy::too_many_arguments)]
fn outpost_test(
    args: Res<crate::Args>,
    time: Res<Time>,
    mut test: Local<OutpostTest>,
    outposts: Res<Outposts>,
    players: Query<(Entity, &Transform, &Player)>,
    mut npcs: Query<(Entity, &mut Npc, &Health, &Garrison)>,
    mut damage: MessageWriter<crate::combat::DamageEvent>,
    mut liberated: MessageReader<OutpostLiberated>,
) {
    if !args.outpost_test {
        return;
    }
    let now = time.elapsed_secs();
    let Ok((pe, pt, p)) = players.single() else { return };
    if p.spawning {
        return;
    }
    let Some(i) = test.target.or_else(|| {
        outposts.list.iter().enumerate().min_by(|a, b| a.1.centre.distance(pt.translation).total_cmp(&b.1.centre.distance(pt.translation))).map(|(i, _)| i)
    }) else {
        return;
    };
    test.target = Some(i);
    let o = &outposts.list[i];
    let alive: Vec<Entity> = npcs.iter().filter(|(_, _, h, g)| g.0 == i && !h.dead).map(|(e, ..)| e).collect();
    for l in liberated.read() {
        info!("outpost-test: outpost {} liberated (undetected: {}) at t={:.1}", l.outpost, l.undetected, now - test.t0);
    }
    match test.phase {
        0 if !alive.is_empty() => {
            info!("outpost-test: outpost {i} at {:?}, garrison {} of {} posts", o.centre, alive.len(), o.posts.len());
            test.phase = 1;
            test.t0 = now;
        }
        1 if now - test.t0 > 2.0 => {
            for (_, mut n, h, g) in &mut npcs {
                if g.0 == i && !h.dead {
                    n.awareness = 1.0;
                    n.last_known = Some(pt.translation);
                }
            }
            info!("outpost-test: garrison alerted");
            test.phase = 2;
        }
        2 if o.alarm_raised || now - test.t0 > 40.0 => {
            info!("outpost-test: alarm raised: {} (t={:.1})", o.alarm_raised, now - test.t0);
            test.phase = 3;
        }
        3 => {
            if o.liberated {
                test.phase = 4;
                return;
            }
            for e in alive {
                damage.write(crate::combat::DamageEvent {
                    target: e,
                    amount: 1000.0,
                    kind: crate::combat::DamageKind::Bullet,
                    source: Some(pt.translation),
                    instigator: Some(pe),
                    headshot: false,
                    hit: crate::combat::Hit::Whole,
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outpost(at: [f32; 3]) -> OutpostState {
        OutpostState::new(&Outpost { centre: at, radius: 60.0, alarms: vec![], rebels: vec![], flag: None, legacy: None })
    }

    /// Fast travel goes only to a taken outpost, and sets the player down at
    /// its height, not on the highest thing over it.
    #[test]
    fn fast_travel_keeps_to_the_outposts_height() {
        let mut outposts = Outposts::default();
        outposts.list.push(outpost([200.0, 30.0, 200.0]));
        let (mut t, mut p) = (Transform::IDENTITY, crate::player::test_player());
        (p.spawning, p.keep_height) = (false, false);
        assert!(!fast_travel(&outposts, 0, &mut t, &mut p));
        assert!(!p.spawning);
        outposts.list[0].liberated = true;
        assert!(fast_travel(&outposts, 0, &mut t, &mut p));
        assert!(p.spawning && p.keep_height);
        assert_eq!(t.translation, Vec3::new(204.0, 32.0, 204.0));
        // (Where its safe house has him arrive, when it has one.)
        outposts.list[0].arrival = Some(fc3_story::Pose { position: [210.0, -190.0, 28.0], angles: [0.0; 3] });
        assert!(fast_travel(&outposts, 0, &mut t, &mut p));
        assert_eq!((t.translation.x, t.translation.z), (210.0, 190.0));
        assert!(p.spawning && p.keep_height && t.translation.y < 30.0);
    }

    /// The country an outpost holds is its zone's outline: the rebels' once
    /// it's taken, wherever in the outline, and only there; outside every
    /// zone the nearest outpost still says.
    #[test]
    fn a_taken_outposts_zone_is_the_rebels_country() {
        let square = |x: f32, z: f32| vec![Vec2::new(x, z), Vec2::new(x + 400.0, z), Vec2::new(x + 400.0, z + 400.0), Vec2::new(x, z + 400.0)];
        let mut outposts = Outposts::default();
        let mut a = outpost([200.0, 0.0, 200.0]);
        a.zone = Some(Zone { id: 7, outline: square(0.0, 0.0) });
        let mut b = outpost([1200.0, 0.0, 200.0]);
        b.zone = Some(Zone { id: 8, outline: square(1000.0, 0.0) });
        outposts.list = vec![a, b];
        let corner = Vec3::new(390.0, 0.0, 390.0);
        assert_eq!(outposts.zone_taken(corner), Some(false));
        assert!(!outposts.rebel_country(corner));
        outposts.list[0].liberated = true;
        assert_eq!(outposts.zone_taken(corner), Some(true));
        assert!(outposts.rebel_country(corner));
        // (Beside it, the other's country stays the enemy's.)
        assert!(!outposts.rebel_country(Vec3::new(1010.0, 0.0, 10.0)));
        assert_eq!(outposts.zone_taken(Vec3::new(700.0, 0.0, 200.0)), None);
        let zones = outposts.zones();
        assert_eq!(zones.iter().map(|z| (z.0, z.2)).collect::<Vec<_>>(), [(7, true), (8, false)]);
    }
}