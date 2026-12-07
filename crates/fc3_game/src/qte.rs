//! Quick-time events: the game's `QTEGSF` specific gameplay (the first
//! struggle with a pirate, the escape crawl, the knife fights).
//!
//! A QTE names a move for the player and one for the opponent, and the
//! move's own data runs it (`fc3_formats::qte`, in the cache): its states
//! play under the QTEs' results (none, in progress, failed, succeeded), and
//! the QTEs are events in their clips. A press, a hold or a mash asks the
//! player for an input (the prompt, and a meter for a mash or a hold); a
//! "zombie" QTE waits for the scripts (`QteSetResult`). The state's clip
//! plays to its end before the next is chosen, unless a QTE is decided and
//! the state no longer holds (a press answered while idle crawls at once).
//! A state played from the scene's anchor starts there; others go on from
//! where the last one left the player. The phases play as sequences in the
//! cinematic player, the opponent bound to its character.
//!
//! The scripts hear `QTE<n>_InProgress` as a QTE starts, `QTE<n>_Success`
//! or `QTE<n>_Fail` as it is decided, the clips' own messages (`PlayerDie`
//! once a lost fight has played out), and `ExoticQteGSFEnded` as the
//! sequence ends, then the gameplay ends.

use std::collections::{BTreeMap, HashMap};

use bevy::prelude::*;
use fc3_formats::cinema::{Clip, ClipKind, Group, GroupKind, Sequence};
use fc3_formats::moves::MoveStates;
use fc3_formats::qte::{self as q, Kind, QteTable};

use crate::cache_assets::{cache_path, Fc3Clip};
use crate::cinema::{clip_root, Built, Cinema};
use crate::controls::{Action, ActionState};
use crate::data::{to_bevy, CacheInfo};
use crate::story::StoryHost;

pub struct QtePlugin;

impl Plugin for QtePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Qtes>()
            .init_resource::<QteAsking>()
            .init_resource::<MoveTable>()
            .init_resource::<QteMoves>()
            .add_systems(OnExit(crate::menu::GameState::Loading), (load_moves, load_qte_moves))
            .add_systems(Update, run_qtes.after(crate::story::StorySet).run_if(in_state(crate::menu::GameState::Playing)));
    }
}

/// The engine's moves by lower-case name.
#[derive(Resource, Default)]
pub struct MoveTable(pub BTreeMap<String, MoveStates>);

fn load_moves(info: Res<CacheInfo>, mut table: ResMut<MoveTable>) {
    let text = std::fs::read_to_string(info.root.join(fc3_formats::moves::MOVES_REL)).unwrap_or_default();
    table.0 = fc3_formats::moves::moves_from_text(&text);
}

/// The QTE moves and their clips' QTE events.
#[derive(Resource, Default)]
pub struct QteMoves(pub QteTable);

fn load_qte_moves(info: Res<CacheInfo>, mut moves: ResMut<QteMoves>) {
    let text = std::fs::read_to_string(info.root.join(q::QTE_REL)).unwrap_or_default();
    if !QteTable::is_current(&text) {
        warn!("qte: the cache has no current {} (run the converter, or `fc3tool qte-moves write`); QTEs end at once", q::QTE_REL);
    }
    moves.0 = QteTable::from_text(&text);
}

/// A QTE the story created: its gameplay id and parameters.
pub struct QteStart {
    pub id: u64,
    /// The gameplay's name (`QTEGSF`, or its own: `JAS_020_GrantDeath`).
    pub gameplay: String,
    pub params: HashMap<String, String>,
}

#[derive(Resource, Default)]
pub struct Qtes {
    pub pending: Vec<QteStart>,
    /// Gameplays the scripts destroyed.
    pub cancelled: Vec<u64>,
    /// QTEs the scripts decided (`QteSetResult`): (QTE id, succeeded).
    pub decided: Vec<(u8, bool)>,
    active: Option<Qte>,
}

impl Qtes {
    /// A QTE is playing (the player's input is its).
    pub fn active(&self) -> bool {
        self.active.is_some()
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.cancelled.clear();
        self.decided.clear();
        self.active = None;
    }
}

/// How many QTEs a move runs at once (their ids).
const SLOTS: usize = 8;

/// How long the story autopilot takes to answer a QTE.
const AUTOPILOT_ANSWER: f32 = 0.3;

/// A QTE's way out ("Exit"), and how long into the move the autopilot
/// leaves it unanswered.
const EXIT_PROMPT: u32 = 149209;
const EXIT_AFTER: f32 = 25.0;

/// How long a posed clip (a state played from a time in a longer clip, the
/// mass grave's reaches) plays before the state is chosen again.
const POSED_FOR: f32 = 2.0;

/// The longest a QTE plays before it is ended (a guard against one nothing
/// decides).
const MAX_AGE: f32 = 300.0;

/// A QTE in progress that asks the player for an input.
#[derive(Clone)]
struct Asked {
    kind: Kind,
    input: u8,
    prompt: Option<u32>,
    values: [f32; 4],
    /// Time since it started; a mash's intensity or a hold's time held; the
    /// last counted press.
    t: f32,
    progress: f32,
    last: f32,
}

impl Asked {
    /// The answer this frame (the QTE's input pressed, or held; or the
    /// autopilot's, after a moment), given the QTE's result (a hold let go
    /// is in progress again): whether it decides the QTE, won or lost.
    fn answer(&mut self, dt: f32, pressed: bool, held: bool, autopilot: bool, result: &mut u8) -> Option<bool> {
        self.t += dt;
        let auto = autopilot && self.t > AUTOPILOT_ANSWER;
        match self.kind {
            Kind::Press if pressed || auto => Some(true),
            Kind::Press => (self.values[1] > 0.0 && self.t > self.values[1]).then_some(false),
            Kind::Hold => {
                if held || auto {
                    self.progress += dt;
                } else {
                    // Let go: in progress again until held long enough.
                    self.progress = 0.0;
                    if *result == q::SUCCEEDED {
                        *result = q::IN_PROGRESS;
                    }
                }
                if self.progress >= self.values[0].max(0.01) && *result != q::SUCCEEDED {
                    Some(true)
                } else {
                    (self.values[1] > 0.0 && self.t > self.values[1] && self.progress <= 0.0 && *result == q::IN_PROGRESS).then_some(false)
                }
            }
            Kind::Mash => {
                if (pressed && self.t - self.last >= self.values[2]) || (auto && self.t - self.last >= 0.1) {
                    self.progress += 1.0;
                    self.last = self.t;
                }
                self.progress = (self.progress - self.values[1] * dt).max(0.0);
                if self.progress >= self.values[0].max(1.0) {
                    Some(true)
                } else {
                    (self.values[3] > 0.0 && self.t > self.values[3]).then_some(false)
                }
            }
            _ => None,
        }
    }
}

struct Qte {
    id: u64,
    /// The player's move, and the opponent's (both keys of the table).
    player: String,
    npc: Option<String>,
    opponent: Option<u64>,
    /// The gameplay's other people and things with moves of their own (its
    /// `OptionalPawns`: Grant and his heartbeat, the mass grave's bodies,
    /// Riley and Sam): each move, chosen by the same QTEs, and its entity.
    others: Vec<(String, u64)>,
    anchor: Transform,
    results: [u8; SLOTS],
    /// Each QTE's progress, 0 to 1 (a mash's intensity, a hold's time held,
    /// what an event set): the moves' `Interactive_Float`s.
    progress: [f32; SLOTS],
    asked: [Option<Asked>; SLOTS],
    handles: HashMap<String, Handle<Fc3Clip>>,
    loading: f32,
    /// The state playing (in the player's move), its clip's time (and the
    /// time its events have fired to) and length, the sequence playing it
    /// and where it plays from.
    state: Option<usize>,
    t: f32,
    fired: f32,
    length: f32,
    playing: Option<String>,
    origin: Transform,
    plays: u32,
    age: f32,
    ended: bool,
    /// The move killed the player (its `PlayerDeath` event).
    died: bool,
    /// A wild animal's bite (`wildlife::AnimalBite`): the animal, and what
    /// failing costs the player. Its outcome is the animal's death or the
    /// player's harm, not the scripts'.
    wild: Option<(Entity, f32)>,
}

impl Qte {
    /// A QTE decided: its result, and the scripts told. Whether it changed.
    fn decide(&mut self, host: &mut StoryHost, id: usize, won: bool) -> bool {
        let r = if won { q::SUCCEEDED } else { q::FAILED };
        if id >= SLOTS || self.results[id] == r {
            return false;
        }
        self.results[id] = r;
        if self.wild.is_none() {
            host.story.message(&format!("QTE{id}_{}", if won { "Success" } else { "Fail" }));
        }
        info!("qte: QTE{id} {}", if won { "succeeded" } else { "failed" });
        true
    }
}

/// The actions that answer a QTE's input (`fc3_formats::qte::INPUTS`): the
/// gamepad's buttons and sticks as the controls map them.
fn answers(input: u8) -> &'static [Action] {
    match q::input_name(input) {
        "Button_1" => &[Action::Interact, Action::Jump],
        "Button_2" => &[Action::Crouch],
        "Button_3" => &[Action::Reload, Action::Interact],
        "Button_4" => &[Action::NextWeapon],
        "RT" => &[Action::Fire],
        "LT" => &[Action::Aim],
        "LB" => &[Action::Grenade],
        "RB" => &[Action::Melee],
        "Up" | "LeftStickUp" | "RightStickUp" => &[Action::Forward],
        "Down" | "LeftStickDown" | "RightStickDown" => &[Action::Back],
        "Left" | "LeftStickLeft" | "RightStickLeft" => &[Action::Left],
        "Right" | "LeftStickRight" | "RightStickRight" => &[Action::Right],
        _ => &[Action::Interact, Action::Jump, Action::Fire],
    }
}

/// A clip loaded for the QTE, by archive path.
fn clip_of<'a>(handles: &HashMap<String, Handle<Fc3Clip>>, clips: &'a Assets<Fc3Clip>, path: &Option<String>) -> Option<&'a Fc3Clip> {
    path.as_ref().and_then(|p| handles.get(p)).and_then(|h| clips.get(h))
}

#[derive(Component)]
struct QtePrompt;

#[derive(Component)]
struct QteMeter;

/// What a QTE asks of the player now, for the original HUD's prompt (the
/// interaction movie's exotic QTE: `original_ui::drive_qte`): the key, the
/// QTE's word, its kind, and the last one decided (won, when).
#[derive(Resource, Default)]
pub struct QteAsking {
    pub now: Option<QteAsk>,
    pub decided: Option<(bool, f32)>,
    /// The original HUD is shown (original_ui::drive_hud): hidden (a
    /// struggle's scene hides it), the prompt is ours.
    pub hud_shown: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct QteAsk {
    pub key: String,
    pub word: String,
    pub kind: Kind,
}

#[allow(clippy::too_many_arguments)]
fn run_qtes(
    host: Option<NonSendMut<StoryHost>>,
    time: Res<Time>,
    mut qtes: ResMut<Qtes>,
    table: Res<QteMoves>,
    mut cinema: ResMut<Cinema>,
    server: Res<AssetServer>,
    clips: Res<Assets<Fc3Clip>>,
    (mut actions, settings, mut asking, original): (ResMut<ActionState>, Res<crate::settings::Settings>, ResMut<QteAsking>, Res<crate::hud::OriginalHud>),
    prompts: Query<Entity, With<QtePrompt>>,
    mut meters: Query<&mut Node, With<QteMeter>>,
    mut shown: Local<String>,
    mut commands: Commands,
    players: Query<(Entity, &Transform, &crate::player::Player)>,
    (mut bites, mut wilds, mut damage): (
        MessageReader<crate::wildlife::AnimalBite>,
        Query<(&Transform, &mut crate::wildlife::WildAnimal, Option<&crate::story_actors::StoryActor>), Without<crate::player::Player>>,
        MessageWriter<crate::combat::DamageEvent>,
    ),
    (info, mut gsf): (Option<Res<CacheInfo>>, Local<Option<Vec<u8>>>),
) {
    // Tutorial modals pause virtual time while remaining in Playing. Their
    // inputs must not also answer a QTE in the paused world.
    if time.delta_secs() <= 0.0 {
        return;
    }
    let Some(mut host) = host else {
        // (No story, no struggle: the bite is a strike.)
        let player = players.single().ok().map(|(e, _, _)| e);
        for bite in bites.read() {
            if let (Ok((at, mut a, _)), Some(player)) = (wilds.get_mut(bite.animal), player) {
                a.release();
                damage.write(crate::combat::DamageEvent {
                    target: player,
                    amount: bite.damage,
                    kind: crate::combat::DamageKind::Melee,
                    source: Some(at.translation),
                    instigator: Some(bite.animal),
                    headshot: false,
                    hit: crate::combat::Hit::Whole,
                });
            }
        }
        return;
    };
    let qtes = &mut *qtes;
    let moves = &table.0;
    for start in std::mem::take(&mut qtes.pending) {
        let name = |key: &str| start.params.get(key).map(|m| m.to_ascii_lowercase());
        let player = name("QTE_move_file").unwrap_or_default();
        let Some(states) = moves.moves.get(&player) else {
            warn!("qte: no QTE move {player}; it ends at once");
            host.story.gameplay_ended(start.id);
            continue;
        };
        let npc = name("Optional_QTE_move_file").filter(|m| moves.moves.contains_key(m));
        // (Its library entry's others, each with a move: not the opponent
        // the script named.)
        let opponent_id = start.params.get("Optional_pawn/EntityID").and_then(|e| e.parse::<u64>().ok());
        let library = gsf.get_or_insert_with(|| info.as_ref().and_then(|i| std::fs::read(i.root.join(fc3_formats::gsf::CACHE_REL)).ok()).unwrap_or_default());
        let others: Vec<(String, u64)> = fc3_formats::gsf::optional_pawns(library, &start.gameplay)
            .unwrap_or_default()
            .into_iter()
            .filter(|(m, e)| moves.moves.contains_key(m) && Some(*e) != opponent_id && npc.as_deref() != Some(m.as_str()))
            .collect();
        let paths: Vec<&String> = states
            .iter()
            .chain(npc.iter().chain(others.iter().map(|(m, _)| m)).flat_map(|m| &moves.moves[m]))
            .filter_map(|s| s.clip.as_ref())
            .collect();
        let handles = paths.into_iter().map(|c| (c.clone(), server.load(cache_path(&fc3_formats::cache::anim_rel(c))))).collect();
        let data = host.story.data();
        let anchor = start.params.get("AnchorScene").and_then(|a| a.parse::<u64>().ok()).and_then(|a| data.entities.get(&a));
        // (None named: where the player stands, facing his way (the move's
        // own forward is its +Z). BNG_010's dance at Riley's club names none,
        // and played at the world's origin, out at sea.)
        let anchor = anchor
            .map(|e| Transform { translation: to_bevy(e.pos), rotation: Quat::from_array(fc3_formats::world::angles_to_bevy_quat(e.angles)), scale: Vec3::ONE })
            .or_else(|| {
                let (_, t, p) = players.single().ok()?;
                Some(Transform::from_translation(t.translation - Vec3::Y * crate::player::HALF_HEIGHT).with_rotation(Quat::from_rotation_y(p.yaw + std::f32::consts::PI)))
            })
            .unwrap_or_default();
        let opponent = opponent_id;
        info!("qte: {player} (opponent {opponent:?}, {npc:?}; others {others:?})");
        qtes.active = Some(Qte {
            id: start.id,
            player,
            npc,
            opponent,
            others,
            anchor,
            results: [q::NONE; SLOTS],
            progress: [0.0; SLOTS],
            asked: std::array::from_fn(|_| None),
            handles,
            loading: 0.0,
            state: None,
            t: 0.0,
            fired: -1.0,
            length: 0.0,
            playing: None,
            origin: anchor,
            plays: 0,
            age: 0.0,
            ended: false,
            died: false,
            wild: None,
        });
    }
    // A predator's bite: the struggle its moves play (the player's, the
    // animal's), the animal held meanwhile. (Not over another QTE.)
    for bite in bites.read() {
        let Ok((at, mut animal, story)) = wilds.get_mut(bite.animal) else { continue };
        let player = format!("jason_{}_qte_bite", bite.prefix);
        let npc = format!("{}_jason_qte_bite", bite.prefix);
        let (Some(states), Ok((_, pt, _))) = (moves.moves.get(&player).filter(|s| !s.is_empty()), players.single()) else {
            animal.release();
            continue;
        };
        if qtes.active.is_some() || !qtes.pending.is_empty() {
            animal.release();
            continue;
        }
        let npc = moves.moves.contains_key(&npc).then_some(npc);
        let paths: Vec<&String> = states.iter().chain(npc.iter().flat_map(|m| &moves.moves[m])).filter_map(|s| s.clip.as_ref()).collect();
        let handles = paths.into_iter().map(|c| (c.clone(), server.load(cache_path(&fc3_formats::cache::anim_rel(c))))).collect();
        // (Where the player stands, facing the animal.)
        let to = (at.translation - pt.translation).with_y(0.0);
        let yaw = (-to.x).atan2(-to.z);
        let anchor = Transform::from_translation(pt.translation - Vec3::Y * crate::player::HALF_HEIGHT).with_rotation(Quat::from_rotation_y(yaw + std::f32::consts::PI));
        info!("qte: {player} (a wild animal's bite, {npc:?})");
        qtes.active = Some(Qte {
            id: 0,
            player,
            npc,
            opponent: story.map(|s| s.id),
            others: Vec::new(),
            anchor,
            results: [q::NONE; SLOTS],
            progress: [0.0; SLOTS],
            asked: std::array::from_fn(|_| None),
            handles,
            loading: 0.0,
            state: None,
            t: 0.0,
            fired: -1.0,
            length: 0.0,
            playing: None,
            origin: anchor,
            plays: 0,
            age: 0.0,
            ended: false,
            died: false,
            wild: Some((bite.animal, bite.damage)),
        });
    }
    for id in std::mem::take(&mut qtes.cancelled) {
        if qtes.active.as_ref().is_some_and(|q| q.id == id) {
            if let Some(name) = qtes.active.as_ref().and_then(|q| q.playing.clone()) {
                cinema.stop_built(&name);
            }
            qtes.active = None;
        }
    }
    let decided = std::mem::take(&mut qtes.decided);
    let Some(qt) = qtes.active.as_mut() else {
        for e in &prompts {
            commands.entity(e).despawn();
        }
        shown.clear();
        asking.now = None;
        return;
    };
    let dt = time.delta_secs();
    qt.age += dt;
    let states = &moves.moves[&qt.player];
    if qt.state.is_none() {
        qt.loading += dt;
        let settled = qt.handles.values().all(|h| crate::cache_assets::settled(&server, h.id()));
        if !settled && qt.loading < 4.0 {
            return;
        }
    }

    // The scripts' and the player's answers.
    let mut decisive = false;
    for (id, won) in decided {
        if let Some(slot) = qt.asked.get_mut(id as usize) {
            *slot = None;
        }
        decisive |= qt.decide(&mut host, id as usize, won);
    }
    // (Not the bite of a hunt's quarry when the hunt asks for another weapon
    // than a blade: won, it dies by the machete and the hunt fails, as
    // SQA_G3's leopards did the flamethrower's. The autopilot takes the
    // bite.)
    let quarry_bite = qt.wild.is_some()
        && host.story.hunt_weapon().and_then(|c| crate::story::hunt_class(&c)).is_some_and(|w| w != crate::weapons::WeaponClass::Melee)
        && qt.opponent.is_some_and(|o| host.story.counted_members().contains(&o) || host.story.watched_singly().contains(&o));
    let autopilot = std::env::var_os("FC3_STORY_AUTOPILOT").is_some() && !quarry_bite;
    for id in 0..SLOTS {
        let Some(a) = qt.asked[id].as_mut() else { continue };
        let acts = answers(a.input);
        let pressed = acts.iter().any(|&x| actions.just_pressed(x));
        let held = acts.iter().any(|&x| actions.pressed(x));
        // (A way out on offer, "Exit", taken only after a while: BNG_010's
        // dance ends on it, or on the script's own word 20 s in, and the
        // autopilot, taking it at once, never danced.)
        let leaving = a.prompt == Some(EXIT_PROMPT) && qt.age < EXIT_AFTER;
        let outcome = a.answer(dt, pressed, held, autopilot && !leaving, &mut qt.results[id]);
        qt.progress[id] = match a.kind {
            Kind::Mash => a.progress / a.values[0].max(1.0),
            Kind::Hold => a.progress / a.values[0].max(0.01),
            _ => qt.progress[id],
        }
        .clamp(0.0, 1.0);
        if let Some(won) = outcome {
            if a.kind == Kind::Press && won {
                qt.progress[id] = 1.0;
            }
            // A hold stays asked: let go, it is in progress again.
            if !(a.kind == Kind::Hold && won) {
                qt.asked[id] = None;
            }
            asking.decided = Some((won, time.elapsed_secs()));
            decisive |= qt.decide(&mut host, id, won);
        }
    }

    // The state's clip: its events, then the next state at its end (or at
    // once when a QTE decided leaves it).
    if let Some(s) = qt.state {
        qt.t += dt;
        let events = states[s].clip.as_ref().and_then(|c| moves.clips.get(c)).map(Vec::as_slice).unwrap_or_default();
        // (A posed clip plays from its time: its events from there.)
        let start = states[s].start;
        for e in events.iter().filter(|e| e.time - start > qt.fired && e.time - start <= qt.t) {
            let id = e.id as usize;
            match e.kind {
                Kind::Press | Kind::Hold | Kind::Mash | Kind::Zombie if id < SLOTS => {
                    qt.asked[id] = (e.kind != Kind::Zombie).then(|| Asked {
                        kind: e.kind,
                        input: e.input,
                        prompt: e.prompt,
                        values: e.values,
                        t: 0.0,
                        progress: 0.0,
                        last: -1.0,
                    });
                    qt.results[id] = q::IN_PROGRESS;
                    if qt.wild.is_none() {
                        host.story.message(&format!("QTE{id}_InProgress"));
                    }
                }
                Kind::End if id < SLOTS => qt.asked[id] = None,
                Kind::Reset | Kind::Set if id < SLOTS => {
                    let add = e.kind == Kind::Set && e.values[2] > 0.5;
                    let progress = (if add { qt.progress[id] + e.values[0] } else { e.values[0] }).clamp(0.0, 1.0);
                    qt.progress[id] = progress;
                    qt.results[id] = (e.values[1] as u8).min(q::NONE);
                    // (An asked QTE's own count, in its units.)
                    if let Some(a) = qt.asked[id].as_mut() {
                        a.progress = progress * a.values[0].max(if a.kind == Kind::Mash { 1.0 } else { 0.01 });
                    }
                }
                Kind::EndSequence => qt.ended = true,
                Kind::PlayerDeath => {
                    qt.died = true;
                    if qt.wild.is_none() {
                        host.story.message("PlayerDie");
                    }
                }
                Kind::Message if !e.text.is_empty() && qt.wild.is_none() => host.story.message(&e.text),
                _ => {}
            }
        }
        qt.fired = qt.t;
    }
    let leaves = qt.state.is_some_and(|s| decisive && !q::holds_within(states, s, &qt.results));
    if !qt.ended && (qt.state.is_none() || leaves || qt.t >= qt.length) {
        // (Nothing to play, for a QTE the states test that no clip of the
        // move asks: taken as won. BNG_030's bar fight branches on QTE1 after
        // the counter punch, and nothing asks it; the intro played over and
        // over for 300 s.)
        if q::select(states, &qt.results, &qt.progress).is_none() {
            let asked: Vec<u8> = states
                .iter()
                .filter_map(|s| s.clip.as_ref().and_then(|c| moves.clips.get(c)))
                .flatten()
                .filter(|e| matches!(e.kind, Kind::Press | Kind::Hold | Kind::Mash | Kind::Zombie))
                .map(|e| e.id)
                .collect();
            for &(id, _) in states.iter().flat_map(|s| &s.conds) {
                if (id as usize) < SLOTS && !asked.contains(&id) && qt.results[id as usize] == q::NONE {
                    info!("qte: {} tests QTE{id}, which nothing asks: won", qt.player);
                    qt.results[id as usize] = q::SUCCEEDED;
                }
            }
        }
        // (Nothing to play: the state plays again.)
        if let Some(n) = q::select(states, &qt.results, &qt.progress).or(qt.state) {
            let next = &states[n];
            let origin = match qt.state {
                Some(s) if !next.anchored => {
                    // On from where the last clip has left the player.
                    let at = states[s].start + qt.t;
                    let now = clip_of(&qt.handles, &clips, &states[s].clip).map_or(qt.origin, |c| qt.origin * clip_root(&c.0, at.min(c.0.duration)));
                    let from = clip_of(&qt.handles, &clips, &next.clip).map_or(Transform::IDENTITY, |c| clip_root(&c.0, next.start.min(c.0.duration)));
                    now * Transform::from_matrix(from.to_matrix().inverse())
                }
                _ => qt.anchor,
            };
            let npc_state = qt.npc.as_ref().and_then(|m| q::select(&moves.moves[m], &qt.results, &qt.progress).map(|i| &moves.moves[m][i]));
            let npc_clip = npc_state.and_then(|s| s.clip.clone());
            // A posed clip plays from its time, a moment of it (it is
            // chosen again as the progress moves on).
            let length = |path: &Option<String>, start: f32| {
                let rest = clip_of(&qt.handles, &clips, path).map_or(2.0, |c| c.0.duration - start);
                (if start > 0.0 { rest.min(POSED_FOR) } else { rest }).max(0.1)
            };
            let d = length(&next.clip, next.start);
            let anim = |source: String, start: f32, d: f32| Clip {
                start: 0.0,
                duration: d,
                kind: ClipKind::Animation { source, from: (start * 30.0) as u32, to: ((start + d) * 30.0) as u32, blend: 0.15, anchored: false },
            };
            let mut groups = Vec::new();
            if let Some(mine) = next.clip.clone() {
                groups.push(Group { uid: 1, kind: GroupKind::Player, name: "player".into(), archetype: 0, clips: vec![anim(mine, next.start, d)] });
            }
            let mut bindings = HashMap::new();
            if let (Some(theirs), Some(npc), Some(st)) = (npc_clip.clone(), qt.opponent, npc_state) {
                let clip = anim(theirs, st.start, length(&npc_clip, st.start));
                groups.push(Group { uid: 2, kind: GroupKind::Character, name: "opponent".into(), archetype: 0, clips: vec![clip] });
                bindings.insert(2, npc);
            }
            // (The others each play their own move's state for the same
            // QTEs: Grant's breaths as the player presses on his wound.)
            for (i, (m, entity)) in qt.others.iter().enumerate() {
                let Some(st) = q::select(&moves.moves[m], &qt.results, &qt.progress).map(|i| &moves.moves[m][i]) else { continue };
                let Some(theirs) = st.clip.clone() else { continue };
                let uid = 3 + i as u64;
                let clip = anim(theirs.clone(), st.start, length(&Some(theirs), st.start));
                groups.push(Group { uid, kind: GroupKind::Character, name: m.clone(), archetype: 0, clips: vec![clip] });
                bindings.insert(uid, *entity);
            }
            if let Some(old) = qt.playing.take() {
                cinema.stop_built(&old);
            }
            let name = format!("qte_{}_{}", qt.id, qt.plays);
            qt.plays += 1;
            cinema.play_built(Built {
                name: name.clone(),
                seq: Sequence { name: name.clone(), duration: d, looping: false, groups, ..Default::default() },
                origin,
                bindings,
            });
            if qt.state != Some(n) {
                info!("qte: {} plays {} ({:.1} s)", qt.player, next.name, d);
            }
            if origin.translation.distance(qt.anchor.translation) > 20.0 || !origin.translation.is_finite() {
                warn!("qte: {} {} starts {:?} from its anchor {:?} (anchored {})", qt.player, next.name, origin.translation, qt.anchor.translation, next.anchored);
            }
            (qt.state, qt.t, qt.fired, qt.length, qt.origin, qt.playing) = (Some(n), 0.0, -1.0, d, origin, Some(name));
        }
    }
    if qt.ended || qt.age > MAX_AGE {
        if !qt.ended {
            warn!("qte: {} played {MAX_AGE} s without ending; it ends", qt.player);
        }
        if let Some(old) = qt.playing.take() {
            cinema.stop_built(&old);
        }
        let id = qt.id;
        // The gameplay's outcome, as the scripts hear it besides each QTE's
        // (JAS_150's escape waits on it): failed if a QTE ended failed or
        // the move killed the player.
        let won = !qt.died && !qt.results.contains(&q::FAILED);
        info!("qte: {} ended, {}", qt.player, if won { "won" } else { "lost" });
        // A bite struggled out of: the animal killed with the machete (as
        // the game's struggle ends: a hunt asking for a blade takes it), or
        // the player hurt (his share of health the animal's), and let go.
        if let Some((animal, harm)) = qt.wild {
            let player = players.single().ok().map(|(e, _, _)| e);
            if let Ok((at, mut a, _)) = wilds.get_mut(animal) {
                a.release();
                let (target, amount, instigator) = if won { (animal, 1.0e6, player) } else { (player.unwrap_or(animal), harm, Some(animal)) };
                damage.write(crate::combat::DamageEvent {
                    target,
                    amount,
                    kind: crate::combat::DamageKind::Melee,
                    source: Some(at.translation),
                    instigator,
                    headshot: false,
                    hit: crate::combat::Hit::Whole,
                });
            }
            qtes.active = None;
            return;
        }
        qtes.active = None;
        host.story.message(if won { "QTE_Success" } else { "QTE_Failure" });
        host.story.message("ExoticQteGSFEnded");
        host.story.gameplay_ended(id);
        return;
    }

    // The prompt (and a meter for a mash or a hold) while a QTE asks; its
    // inputs are the QTE's.
    let ask = qt.asked.iter().flatten().next().cloned();
    let Some(a) = ask else {
        for e in &prompts {
            commands.entity(e).despawn();
        }
        shown.clear();
        asking.now = None;
        return;
    };
    for &x in answers(a.input) {
        actions.consume(x);
    }
    let word = a.prompt.and_then(|p| host.story.data().strings.get(p).map(str::to_string)).unwrap_or_else(|| format!("{:?}", a.kind).to_uppercase());
    let key = actions.label(answers(a.input)[0], &settings);
    let now = QteAsk { key: key.clone(), word: word.clone(), kind: a.kind };
    if asking.now.as_ref() != Some(&now) {
        asking.now = Some(now);
    }
    // (With the original HUD, its own prompt says it: the meter alone.)
    let theirs = original.0 && asking.hud_shown;
    let text = if theirs { String::new() } else { format!("[{key}]  {word}") };
    let meter = match a.kind {
        Kind::Mash => Some(a.progress / a.values[0].max(1.0)),
        Kind::Hold => Some(a.progress / a.values[0].max(0.01)),
        _ => None,
    };
    if *shown != text || prompts.is_empty() {
        for e in &prompts {
            commands.entity(e).despawn();
        }
        *shown = text.clone();
        let mut e = commands.spawn((
            Node {
                position_type: PositionType::Absolute,
                bottom: Val::Percent(if theirs { 12.0 } else { 22.0 }),
                width: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: Val::Px(10.0),
                ..default()
            },
            GlobalZIndex(9),
            QtePrompt,
        ));
        if !text.is_empty() {
            e.with_child((Text::new(text), TextFont { font_size: bevy::text::FontSize::Px(30.0), ..default() }, TextColor(Color::srgb(1.0, 0.85, 0.35))));
        }
        if meter.is_some() {
            e.with_child((
                Node { width: Val::Px(320.0), height: Val::Px(10.0), ..default() },
                BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.6)),
                children![(
                    Node { width: Val::Percent(0.0), height: Val::Percent(100.0), ..default() },
                    BackgroundColor(Color::srgb(1.0, 0.85, 0.35)),
                    QteMeter
                )],
            ));
        }
    }
    for mut n in &mut meters {
        n.width = Val::Percent(meter.unwrap_or(0.0).clamp(0.0, 1.0) * 100.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qte_inputs_are_answered_by_the_controls() {
        // The crawl alternates the triggers (fire and aim on the keyboard);
        // the shimmy holds the stick left; the struggles mash a button.
        assert_eq!(answers(5), [Action::Fire]);
        assert_eq!(answers(6), [Action::Aim]);
        assert_eq!(answers(13), [Action::Left]);
        assert_eq!(answers(1)[0], Action::Interact);
    }

    fn asked(kind: Kind, values: [f32; 4]) -> Asked {
        Asked { kind, input: 1, prompt: None, values, t: 0.0, progress: 0.0, last: -1.0 }
    }

    /// Frames of `dt` until the answer decides the QTE (won, and when), or
    /// none within `secs`.
    fn play(a: &mut Asked, secs: f32, input: impl Fn(f32) -> (bool, bool), autopilot: bool, result: &mut u8) -> Option<(bool, f32)> {
        let dt = 1.0 / 60.0;
        let mut t = 0.0;
        while t < secs {
            t += dt;
            let (pressed, held) = input(t);
            if let Some(won) = a.answer(dt, pressed, held, autopilot, result) {
                return Some((won, t));
            }
        }
        None
    }

    #[test]
    fn a_press_is_won_by_pressing_and_lost_by_waiting() {
        let mut r = q::IN_PROGRESS;
        let mut a = asked(Kind::Press, [0.0, 1.5, 0.0, 0.0]);
        assert_eq!(play(&mut a, 3.0, |t| ((0.5..0.52).contains(&t), t > 0.5), false, &mut r).map(|x| x.0), Some(true));
        let mut a = asked(Kind::Press, [0.0, 1.5, 0.0, 0.0]);
        let (won, at) = play(&mut a, 3.0, |_| (false, false), false, &mut r).unwrap();
        assert!(!won && (1.5..1.6).contains(&at), "{at}");
        // No time limit: it waits.
        let mut a = asked(Kind::Press, [0.0; 4]);
        assert_eq!(play(&mut a, 10.0, |_| (false, false), false, &mut r), None);
        // The autopilot answers after a moment.
        let mut a = asked(Kind::Press, [0.0; 4]);
        let (won, at) = play(&mut a, 3.0, |_| (false, false), true, &mut r).unwrap();
        assert!(won && at > AUTOPILOT_ANSWER && at < AUTOPILOT_ANSWER + 0.05, "{at}");
    }

    #[test]
    fn a_hold_is_won_by_holding_long_enough_and_let_go_is_in_progress_again() {
        let mut r = q::IN_PROGRESS;
        let mut a = asked(Kind::Hold, [1.0, 0.0, 0.0, 0.0]);
        // Let go halfway: it starts over.
        let (won, at) = play(&mut a, 5.0, |t| (false, !(0.5..0.6).contains(&t)), false, &mut r).unwrap();
        assert!(won && (1.55..1.7).contains(&at), "{at}");
        r = q::SUCCEEDED;
        // Still held: no news.
        assert_eq!(a.answer(0.1, false, true, false, &mut r), None);
        // Let go: in progress again, and held again it succeeds again.
        assert_eq!(a.answer(0.1, false, false, false, &mut r), None);
        assert_eq!(r, q::IN_PROGRESS);
        assert_eq!(play(&mut a, 5.0, |_| (false, true), false, &mut r).map(|x| x.0), Some(true));
        // Never held within its time: lost.
        let mut r = q::IN_PROGRESS;
        let mut a = asked(Kind::Hold, [1.0, 2.0, 0.0, 0.0]);
        assert_eq!(play(&mut a, 5.0, |_| (false, false), false, &mut r).map(|x| x.0), Some(false));
    }

    #[test]
    fn a_mash_is_won_by_pressing_faster_than_it_decays() {
        let mut r = q::IN_PROGRESS;
        // 10 presses, losing 2 a second, at least 0.05 s apart; 6 s to do it.
        let values = [10.0, 2.0, 0.05, 6.0];
        // A press on the first frame of each 1/rate of a second.
        let presses = |rate: f32| move |t: f32| ((t * rate).fract() < rate / 60.0, false);
        // Eight a second: won.
        let mut a = asked(Kind::Mash, values);
        assert_eq!(play(&mut a, 7.0, presses(8.0), false, &mut r).map(|x| x.0), Some(true));
        // Two a second: no faster than it decays; lost at the time limit.
        let mut a = asked(Kind::Mash, values);
        let (won, at) = play(&mut a, 7.0, presses(2.0), false, &mut r).unwrap();
        assert!(!won && (6.0..6.1).contains(&at), "{at}");
        // The autopilot mashes ten a second.
        let mut a = asked(Kind::Mash, values);
        assert_eq!(play(&mut a, 7.0, |_| (false, false), true, &mut r).map(|x| x.0), Some(true));
    }
}
