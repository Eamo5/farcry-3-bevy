//! The game's story missions and side activities in the world.
//!
//! The story itself (the game's own Domino graphs and the mission system
//! around them) is `fc3_story`; this module hosts it: it builds what the
//! scripts may see of the world each frame (the player, who is where) and
//! applies what they ask for: mission layers in the streamed world,
//! objectives, voiced lines with subtitles, mission titles and results,
//! teleports. Cinematics play in `cinema`.
//!
//! A new game plays the story unless the settings say free roam
//! (`FC3_STORY=1` / `0` overrides); a continued game plays it when the save
//! has the story's progress next to it. FC3_DOMINO_TRACE logs the
//! natives scripts reach that aren't provided, and FC3_STORY_TRACE=<path
//! part> logs the calls into matching graphs.

use std::collections::HashMap;

use bevy::prelude::*;
use fc3_story::{Arg, Command, LayerState, Story, View};

use crate::data::{to_bevy, to_dunia, CacheInfo};
use crate::menu::GameState;
use crate::mission_layers::MissionLayers;
use crate::player::Player;

pub struct StoryPlugin;

impl Plugin for StoryPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<StoryUi>()
            .init_resource::<BoxMovie>()
            .init_resource::<ScriptedPlayer>()
            .init_resource::<MissionArea>()
            .init_resource::<ObjectiveMarkers>()
            .init_resource::<HudMarkers>()
            .init_resource::<HiddenEntities>()
            .init_resource::<EntityPlacements>()
            .init_resource::<StoryPurchases>()
            .init_resource::<StoryLoot>()
            .init_resource::<StoryCrafts>()
            .init_resource::<StoryMenuEvents>()
            .add_systems(Update, hide_entities.after(StorySet))
            .add_systems(Update, stream_world_scripts.after(StorySet).run_if(in_state(GameState::Playing)))
            .add_systems(Update, apply_entity_poses.after(StorySet).in_set(EntityPosesSet))
            .add_systems(Update, apply_entity_physics.after(StorySet).in_set(EntityPosesSet))
            .add_systems(Update, apply_entity_scales.after(apply_entity_poses).in_set(EntityPosesSet))
            .add_systems(Update, (hud_markers.after(StorySet), draw_markers.after(hud_markers)))
            .add_systems(Update, (weapon_events, shot_events).after(StorySet).run_if(in_state(GameState::Playing)))
            .add_systems(Update, (player_landings, autopilot_drop).after(StorySet).run_if(in_state(GameState::Playing)))
            .add_systems(Update, story_blasts.after(StorySet).before(crate::breakables::BreakablesSet))
            .add_systems(Update, (story_damage, story_searches).after(StorySet))
            .add_systems(PreUpdate, story_boxes.after(crate::controls::update_actions))
            .add_systems(PreUpdate, (story_interactions, script_message).chain().after(story_boxes))
            .add_systems(PreUpdate, autopilot_loot.after(story_interactions).before(crate::controls::apply_action_maps).run_if(in_state(GameState::Playing)))
            .add_systems(PreUpdate, collect_shop_purchases)
            .add_systems(PreUpdate, collect_loot)
            .add_systems(Update, forward_pickups)
            .add_systems(Update, ui_interaction_exited)
            .add_systems(Update, sweep_arrows)
            .add_systems(Update, box_test.run_if(in_state(GameState::Playing)))
            .add_systems(Update, pass_for_privateer.run_if(in_state(GameState::Playing)))
            .add_systems(Update, forward_camera)
            .add_systems(PreUpdate, collect_crafts)
            .add_systems(PreUpdate, collect_menu_events)
            .add_systems(Startup, setup_story_ui)
            .add_systems(Update, (fade_screen, observer_view))
            .add_systems(Update, start_story.after(crate::save::continue_game).run_if(in_state(GameState::Playing)))
            .add_systems(Update, run_story.in_set(StorySet).run_if(|state: Res<State<GameState>>| {
                matches!(state.get(), GameState::Playing | GameState::Paused | GameState::Map | GameState::Journal | GameState::Shop)
            }))
            .add_systems(Update, show_story_ui)
            .add_systems(Update, (apply_sides, apply_tags, scripted_controls, scripted_ambience, apply_damage_rates, script_sounds, holster_characters, swap_blade, (tracker_test, put_tracker_away).chain()).after(StorySet));
        if std::env::var_os("FC3_STORY_RETRY_TEST").is_some() {
            app.add_systems(Update, retry_inventory_test.after(StorySet).run_if(in_state(GameState::Playing)));
        }
    }
}

/// Tests: `FC3_TRACKER_TEST=<metres>` puts the tracking device in hand a few
/// seconds into play, tracking a point that far ahead (redone every 10 s,
/// for screenshots).
fn tracker_test(time: Res<Time>, players: Query<&GlobalTransform, With<Player>>, mut scripted: ResMut<ScriptedPlayer>, mut next: Local<f32>) {
    let Some(metres) = std::env::var("FC3_TRACKER_TEST").ok().and_then(|v| v.parse::<f32>().ok()) else { return };
    if time.elapsed_secs() < 3.0 || time.elapsed_secs() < *next {
        return;
    }
    let Ok(p) = players.single() else { return };
    *next = time.elapsed_secs() + 10.0;
    scripted.gadgets.insert("weapons:FC3/GPS".into());
    scripted.tracker_drawn = true;
    scripted.tracked = Some(p.translation() + p.forward().as_vec3() * metres);
    info!("tracker test: tracking {metres} m ahead");
}

/// The tracking device put away as the player takes up a weapon, the camera
/// or a throw, and when it's no longer carried.
fn put_tracker_away(actions: Res<crate::controls::ActionState>, mut scripted: ResMut<ScriptedPlayer>) {
    use crate::controls::Action as A;
    if !scripted.tracker_drawn {
        return;
    }
    let taken_up = [A::Fire, A::Aim, A::Melee, A::NextWeapon, A::PrevWeapon, A::Tag, A::Grenade, A::Molotov, A::ThrowRock, A::Reload]
        .into_iter()
        .find(|a| actions.just_pressed(*a));
    let carried = scripted.gadgets.iter().any(|g| g.to_ascii_lowercase().ends_with("/gps"));
    if taken_up.is_some() || !carried {
        debug!("story: the tracking device put away ({taken_up:?}, carried {carried})");
        scripted.tracker_drawn = false;
    }
}

/// The melee blade drawn as the ceremonial knife while a script has it so.
fn swap_blade(scripted: Res<ScriptedPlayer>, server: Res<AssetServer>, mut blade: ResMut<crate::weapons::BladeSwap>) {
    if scripted.ceremonial_knife != blade.0.is_some() {
        blade.0 = scripted.ceremonial_knife.then(|| crate::weapons::model_handle(&server, crate::weapons::CHINESE_KNIFE));
    }
}

/// Characters whose weapons the scripts took away hold none: what's in their
/// hand hidden till they're given back (`StoryHost::holstered`).
fn holster_characters(
    host: Option<NonSend<StoryHost>>,
    actors: Query<(&crate::story_actors::StoryActor, &crate::npc::Npc)>,
    rigs: Query<&crate::characters::CharacterRig>,
    mut held: Query<(&ChildOf, &mut Visibility), With<crate::characters::HeldWeapon>>,
    mut hidden: Local<std::collections::HashSet<u64>>,
) {
    let Some(host) = host else { return };
    if host.holstered.is_empty() && hidden.is_empty() {
        return;
    }
    for (actor, npc) in &actors {
        let (wanted, was) = (host.holstered.contains(&actor.id), hidden.contains(&actor.id));
        let Some(rig) = npc.rig.and_then(|r| rigs.get(r).ok()) else { continue };
        if wanted {
            crate::guard_spots::hold_weapon(rig, &mut held, false);
            hidden.insert(actor.id);
        } else if was {
            crate::guard_spots::hold_weapon(rig, &mut held, true);
            hidden.remove(&actor.id);
        }
    }
}

/// The sounds scripts play (`CDominoSoundManager:PlaySound`): a one-off
/// heard once, its box told it's finished when it has played through; a
/// looping one (an alarm, a radio, a generator) kept going, on the entity it
/// plays on, till the script stops it (`StopSound`), when it fades out.
/// (Every one had been played once and called finished 2 s on; a loop went
/// quiet at its first turn, and `StopSound` had nothing to stop.)
fn script_sounds(
    host: Option<NonSendMut<StoryHost>>,
    bank: Option<Res<crate::sound::SoundBank>>,
    time: Res<Time>,
    mut sfx: MessageWriter<crate::sound::PlaySfx>,
    mut loops: MessageWriter<crate::sound::LoopSfx>,
) {
    let (Some(mut host), Some(bank)) = (host, bank) else { return };
    let now = time.elapsed_secs();
    let host = &mut *host;
    let at = |story: &Story, e: Option<u64>| e.and_then(|e| story.data().position(e)).map(to_bevy);
    for (handle, event, entity) in std::mem::take(&mut host.sounds_asked) {
        if bank.loops(event) {
            info!("story: a script's sound {event:08x} loops on {entity:?} till it's stopped ({handle})");
            host.sound_loops.insert(handle, (event, entity));
        } else {
            sfx.write(crate::sound::PlaySfx { event, at: at(&host.story, entity), volume: 1.0 });
            host.due.push((now + bank.length(event).unwrap_or(2.0).clamp(0.2, 60.0), Due::Sound(handle)));
        }
    }
    for (&handle, &(event, entity)) in &host.sound_loops {
        loops.write(crate::sound::LoopSfx { key: 0x5343_0000_0000_0000 ^ handle, event, at: at(&host.story, entity), volume: 1.0, ..default() });
    }
}

/// The sides scripts choose: each character's army (`CAPI_NPC.SwitchArmy`):
/// red the player's foes (back to its own side, if it was his), grey his
/// side, neutral out of the fight (G3_SC_05's sitting ducks until the player
/// comes near: their reinforcement points', passed to the mercs they call
/// in; blue and green aren't the player's business); and the throwable they
/// choose for the HUD.
fn apply_sides(
    host: Option<NonSendMut<StoryHost>>,
    mut npcs: Query<(&crate::story_actors::StoryActor, &mut crate::npc::Npc)>,
    mut thrown: ResMut<crate::controls::ThrowChoice>,
    mut orders: ResMut<crate::barks::OrderCalls>,
    (mut threats, mut cleanup): (ResMut<crate::npc::ThreatStims>, ResMut<crate::npc::BodyCleanup>),
) {
    use crate::npc::Faction;
    let Some(mut host) = host else { return };
    if let Some(choice) = host.throw_choice.take() {
        thrown.0 = Some(choice);
    }
    orders.0.append(&mut host.order_calls);
    if std::mem::take(&mut host.player_threat) {
        threats.player = true;
    }
    if let Some(range) = host.body_cleanup.take() {
        cleanup.0 = Some(range);
    }
    // Allies sent to a battlefield take up their posts round its point
    // (each its own, a few metres off).
    if !host.battlefield_posts.is_empty() {
        let data = host.story.data();
        for (actor, mut npc) in &mut npcs {
            let Some(at) = host.battlefield_posts.get(&actor.id).and_then(|s| data.entities.get(s)).map(|s| to_bevy(s.pos)) else { continue };
            let turn = (actor.id % 360) as f32 * std::f32::consts::TAU / 360.0;
            let post = at + Vec3::new(turn.cos(), 0.0, turn.sin()) * (2.0 + (actor.id % 5) as f32);
            if npc.post.distance(post) > 0.5 {
                debug!("story: {} posted at its battlefield {post}", actor.id);
                npc.post = post;
                npc.post_yaw = turn;
                npc.at_spot = false;
            }
        }
    }
    // The regions scripts keep them to: to fight from (handed to one come
    // into the world since too), and to wait in (a post outside it moved to
    // its middle).
    if !host.combat_areas.is_empty() || !host.idle_areas.is_empty() || !host.search_areas.is_empty() || host.areas_changed {
        let changed = std::mem::take(&mut host.areas_changed);
        let data = host.story.data();
        let shape = |region: Option<&u64>| region.and_then(|r| data.entities.get(r)).and_then(fc3_story::triggers::shape_of).map(std::sync::Arc::new);
        for (actor, mut npc) in &mut npcs {
            let wanted = host.combat_areas.get(&actor.id);
            let searched = host.search_areas.get(&actor.id);
            // (One come into the world since, a reinforcement called to its
            // battlefield, too.)
            let newly = (wanted.is_some() && npc.combat_area.is_none()) || (searched.is_some() && npc.search_area.is_none());
            if changed || newly {
                npc.combat_area = shape(wanted);
                npc.search_area = shape(searched);
            }
            if changed || newly {
                if let Some(area) = shape(host.idle_areas.get(&actor.id)) {
                    let post = npc.post;
                    if !area.holds(to_dunia(post), 0.0, fc3_story::triggers::BODY_HALF_HEIGHT) {
                        if let Some(mid) = crate::npc::area_middle(&area) {
                            npc.post = to_bevy(mid).with_y(post.y);
                            npc.at_spot = false;
                        }
                    }
                }
            }
        }
    }
    // Whom scripts set them against or beside (SQC_010's rebels turned on
    // the player, CIT_020's held back from the pirates a while).
    if !host.relations.is_empty() {
        for (actor, mut npc) in &mut npcs {
            let Some(&relations) = host.relations.get(&actor.id) else { continue };
            if npc.relations != relations {
                let was = npc.hostile();
                npc.relations = relations;
                debug!("story: {} relations {relations:?}", actor.id);
                // (Its fight looked at afresh: a foe it now spares is let be.)
                npc.foe = None;
                npc.foe_seen = false;
                if was && !npc.hostile() {
                    npc.awareness = 0.0;
                    npc.state = crate::npc::NpcState::Idle;
                }
            }
        }
    }
    // Cover looked for afresh.
    if !host.recover.is_empty() {
        let recover = std::mem::take(&mut host.recover);
        for (actor, mut npc) in &mut npcs {
            if recover.contains(&actor.id) {
                npc.reevaluate_cover();
            }
        }
    }
    // How they make their way to the fight a script gives them.
    if !host.progression.is_empty() {
        for (actor, mut npc) in &mut npcs {
            let Some(&mode) = host.progression.get(&actor.id) else { continue };
            let mode = crate::npc::Progression::from_mode(mode);
            if npc.progression != mode {
                npc.progression = mode;
            }
        }
    }
    // Hurt let pass (`SetNPCFact` IgnoreHurt): WIL_050's Oliver, kept on
    // his knees while his captors are shot round him.
    if !host.ignore_hurt.is_empty() {
        for (actor, mut npc) in &mut npcs {
            let Some(&ignore) = host.ignore_hurt.get(&actor.id) else { continue };
            if npc.ignore_hurt != ignore {
                debug!("story: {} ignores being hurt: {ignore}", actor.id);
                npc.ignore_hurt = ignore;
            }
        }
    }
    // Senses a script holds: a captive tied up forgets the fight.
    if !host.impaired.is_empty() {
        for (actor, mut npc) in &mut npcs {
            let Some(&state) = host.impaired.get(&actor.id) else { continue };
            let impaired = crate::npc::Impaired::from_state(state);
            if npc.impaired != impaired {
                debug!("story: {} impaired {impaired:?}", actor.id);
                npc.impaired = impaired;
                if impaired == crate::npc::Impaired::Fully {
                    npc.foe = None;
                    npc.awareness = 0.0;
                    npc.state = crate::npc::NpcState::Idle;
                }
            }
        }
    }
    if host.armies.is_empty() {
        return;
    }
    for (actor, mut npc) in &mut npcs {
        // (Its own, else its reinforcement point's.)
        let army = host.armies.get(&actor.id).or_else(|| host.called_from.get(&actor.id).and_then(|p| host.armies.get(p)));
        let Some((faction, neutral)) = army.and_then(|&a| side_for(a, npc.faction)) else { continue };
        if npc.faction != faction || npc.neutral != neutral {
            info!(
                "story: {} now {}",
                actor.id,
                if neutral {
                    "neutral"
                } else if faction == Faction::Rebel {
                    "on the player's side"
                } else {
                    "the player's foe"
                }
            );
            if npc.faction != faction {
                npc.armies = crate::npc::Armies::of(faction);
            }
            npc.faction = faction;
            npc.neutral = neutral;
            // (Out of the fight: what it was after is forgotten.)
            if neutral {
                npc.foe = None;
                npc.awareness = 0.0;
                npc.state = crate::npc::NpcState::Idle;
            }
        }
    }
}

/// The tags scripts give and take (`TaggingModifier`): a character kept from
/// being tagged loses its tag and the camera passes it by; one tagged
/// outright (WIL_050's guards round Oliver) is marked as if the player had.
fn apply_tags(
    host: Option<NonSendMut<StoryHost>>,
    actors: Query<(Entity, &crate::story_actors::StoryActor, Has<crate::stealth::Tagged>, Has<crate::stealth::NoTag>)>,
    mut commands: Commands,
) {
    let Some(mut host) = host else { return };
    if host.taggable.is_empty() && host.tag_now.is_empty() {
        return;
    }
    for (e, actor, tagged, kept) in &actors {
        let allowed = host.taggable.get(&actor.id).copied().unwrap_or(true);
        if !allowed && !kept {
            commands.entity(e).insert(crate::stealth::NoTag).remove::<crate::stealth::Tagged>();
        } else if allowed && kept {
            commands.entity(e).remove::<crate::stealth::NoTag>();
        }
        if allowed && host.tag_now.remove(&actor.id) && !tagged {
            commands.entity(e).insert(crate::stealth::Tagged);
        }
    }
}

/// The side an army (`CAPI_NPC.SwitchArmy`'s number) puts a character of a
/// faction on, and whether it is out of the fight: red the player's foes
/// (a pirate, if it was on his side), grey his side, neutral as it was but
/// out of it; none for blue and green.
fn side_for(army: u8, faction: crate::npc::Faction) -> Option<(crate::npc::Faction, bool)> {
    use crate::npc::Faction;
    match army {
        1 if faction == Faction::Rebel => Some((Faction::Pirate, false)),
        1 => Some((faction, false)),
        2 => Some((Faction::Rebel, false)),
        3 => Some((faction, true)),
        _ => None,
    }
}

#[cfg(test)]
mod side_tests {
    use super::side_for;
    use crate::npc::Faction;

    #[test]
    fn armies_put_characters_on_sides() {
        assert_eq!(side_for(3, Faction::Pirate), Some((Faction::Pirate, true)));
        assert_eq!(side_for(1, Faction::Privateer), Some((Faction::Privateer, false)));
        assert_eq!(side_for(1, Faction::Rebel), Some((Faction::Pirate, false)));
        assert_eq!(side_for(2, Faction::Pirate), Some((Faction::Rebel, false)));
        assert_eq!(side_for(0, Faction::Pirate), None);
    }
}

/// The story's frame; systems acting on what it asked run after it.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorySet;

/// Sector-owned Domino graphs include outpost flag controllers and their
/// authored unlock cinematics. Start them only after their object sector is
/// present; the runtime tears them down when the sector or layer leaves.
fn stream_world_scripts(
    host: Option<NonSendMut<StoryHost>>,
    sectors: Query<&crate::objects::SectorObjects>,
    time: Res<Time>,
    mut remaining: Local<f32>,
) {
    *remaining -= time.delta_secs();
    if *remaining > 0.0 { return; }
    *remaining = 0.5;
    let Some(mut host) = host else { return };
    let loaded = sectors.iter().map(|s| s.coord.id()).collect();
    host.story.stream_scripts(Some(&loaded));
}

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityPosesSet;

/// Opt-in fault injection: exercise combat death and the ordinary mission
/// retry, without pretending this is uninterrupted player-input evidence.
fn retry_inventory_test(
    time: Res<Time>,
    host: Option<NonSend<StoryHost>>,
    mut stage: Local<(u8, f32)>,
    mut players: Query<(Entity, &crate::combat::Health, &mut crate::combat::PlayerStats, &mut crate::weapons::Inventory), With<Player>>,
    mut progress: ResMut<crate::progression::Progress>,
    menu: Res<crate::progression::PauseMenu>,
    mut damage: MessageWriter<crate::combat::DamageEvent>,
    ambient: Query<Entity, (With<crate::wildlife::WildAnimal>, Without<crate::story_actors::StoryActor>)>,
    mut previous_wildlife: Local<Vec<Entity>>,
) {
    let Some(host) = host else { return };
    let Some(save) = &host.checkpoint_game else { return };
    let Ok((entity, health, mut stats, mut inv)) = players.single_mut() else { return };
    let now = time.elapsed_secs();
    if stage.0 == 0 && now > 12.0 && !health.dead {
        if std::env::var("FC3_STORY_RETRY_WILDLIFE_TEST").is_ok() && ambient.is_empty() {
            assert!(now < 30.0, "retry test: no ambient wildlife spawned to validate cleanup");
            return;
        }
        *previous_wildlife = ambient.iter().collect();
        for slot in &mut inv.slots { slot.mag = 0; slot.reserve = 0; }
        inv.grenades = 0;
        stats.medkits = 0;
        progress.money = 0;
        progress.plants.fill(0);
        damage.write(crate::combat::DamageEvent {
            target: entity, amount: 100000.0, kind: crate::combat::DamageKind::Fall,
            source: None, instigator: None, headshot: false,
            hit: crate::combat::Hit::Whole,
        });
        *stage = (1, now);
        info!("retry test: spent carried supplies and requested lethal combat damage");
    } else if stage.0 == 1 || stage.0 == 2 {
        assert!(now - stage.1 < 30.0, "retry test: normal checkpoint reload did not complete");
        if health.dead { stage.0 = 2; }
        if stage.0 == 1 { return; }
        if now - stage.1 < 8.0 || health.dead || host.was_dead || host.reload_at.is_some() { return; }
        let mut actual: Vec<_> = inv.slots.iter().filter(|s| inv.defs[s.def].name != crate::weapons::UNARMED)
            .map(|s| (inv.defs[s.def].name.to_string(), s.mag, s.reserve)).collect();
        let mut expected = save.weapons.clone();
        expected.retain(|s| s.0 != crate::weapons::UNARMED);
        actual.sort(); expected.sort();
        assert_eq!(actual, expected, "retry test: carried ammunition");
        assert_eq!(stats.medkits, save.medkits, "retry test: medkits");
        assert_eq!(inv.grenades, save.grenades, "retry test: grenades");
        assert_eq!(*progress, save.progress, "retry test: progression and ingredients");
        assert_eq!(menu.tutorial, save.craft_tutorial, "retry test: crafting tutorial");
        assert!(previous_wildlife.iter().all(|e| !ambient.contains(*e)), "retry test: previous attempt's ambient wildlife survived");
        stage.0 = 3;
        info!("retry test: PASS exact ammunition, supplies, progression and crafting tutorial restored after combat death");
        info!("retry test: cleared {} previous ambient wildlife entities", previous_wildlife.len());
    }
}

/// Scripted placements survive streaming, so a character teleported before
/// its models load spawns at the destination rather than its editor position.
#[derive(Resource, Default)]
pub struct EntityPlacements {
    poses: HashMap<u64, (u64, Transform)>,
    revision: u64,
    physics: HashMap<u64, (u64, bool)>,
    scales: HashMap<u64, f32>,
    /// Props scripts set loose (`CAPI_Entity.StartPhysOnEntity`), for
    /// `loose_props`.
    pub loose: std::collections::HashSet<u64>,
    /// Pushes scripts give props (`CAPI_Entity.AddPhysicsImpulseToEntity`),
    /// to be given once each is loose: the prop, the impulse's size, and
    /// where (Bevy space) it pushes toward.
    pub impulses: Vec<(u64, f32, Vec3)>,
}

impl EntityPlacements {
    pub fn pose(&self, id: u64) -> Option<Transform> {
        self.poses.get(&id).map(|(_, t)| *t)
    }

    /// Everything a script or a scene has put somewhere, and where.
    pub fn moved(&self) -> impl Iterator<Item = (u64, Transform)> + '_ {
        self.poses.iter().map(|(id, (_, t))| (*id, *t))
    }

    /// Where a scene left a character (`cinema`): it stays there, and comes
    /// into the world there if it isn't in it yet.
    pub fn place(&mut self, id: u64, at: Transform) {
        self.revision += 1;
        self.poses.insert(id, (self.revision, Transform { scale: Vec3::ONE, ..at }));
    }

    fn set(&mut self, id: u64, pose: fc3_story::Pose) {
        self.revision += 1;
        let transform = Transform {
            translation: to_bevy(pose.position),
            rotation: Quat::from_array(fc3_formats::world::angles_to_bevy_quat(pose.angles)),
            scale: Vec3::ONE,
        };
        self.poses.insert(id, (self.revision, transform));
    }

    fn reset(&mut self, data: &fc3_story::data::StoryData) {
        let ids: Vec<u64> = self.poses.keys().copied().collect();
        for id in ids {
            if let Some(e) = data.entities.get(&id) {
                self.set(id, fc3_story::Pose { position: e.pos, angles: e.angles });
            }
        }
        let ids: Vec<u64> = self.physics.keys().copied().collect();
        for id in ids {
            self.set_physics(id, true);
        }
        // (Back to their own sizes.)
        for scale in self.scales.values_mut() {
            *scale = 1.0;
        }
        self.loose.clear();
    }

    fn set_physics(&mut self, id: u64, enabled: bool) {
        self.revision += 1;
        self.physics.insert(id, (self.revision, enabled));
    }

    /// Whether a script has turned an entity's physics off.
    pub fn physics_off(&self, id: u64) -> bool {
        self.physics.get(&id).is_some_and(|(_, enabled)| !enabled)
    }

    /// An entity a script resized (`CAPI_Entity.SetScale`): its size times
    /// this, from now on.
    fn set_scale(&mut self, id: u64, scale: f32) {
        self.scales.insert(id, scale);
    }
}

/// An entity's size before a script resized it.
#[derive(Component)]
struct BaseScale(Vec3);

/// Resizes what scripts resized (visuals only, as the engine's box says:
/// a body keeps its size).
#[allow(clippy::type_complexity)]
fn apply_entity_scales(
    placements: Res<EntityPlacements>,
    mut roots: Query<
        (Entity, Option<&crate::objects::PlacedId>, Option<&crate::story_actors::StoryActor>, &mut Transform, Option<&BaseScale>),
        Or<(With<crate::objects::PlacedId>, With<crate::story_actors::StoryActor>)>,
    >,
    mut commands: Commands,
) {
    if placements.scales.is_empty() {
        return;
    }
    for (e, prop, actor, mut t, base) in &mut roots {
        let Some(id) = prop.map(|p| p.0).or_else(|| actor.map(|a| a.id)) else { continue };
        let Some(&scale) = placements.scales.get(&id) else { continue };
        let base = match base {
            Some(b) => b.0,
            None => {
                commands.entity(e).insert(BaseScale(t.scale));
                t.scale
            }
        };
        let want = base * scale.max(1e-3);
        if t.scale != want {
            t.scale = want;
        }
    }
}

#[derive(Component)]
struct AppliedPose(u64);

#[derive(Component)]
struct AppliedPhysics(u64);

#[allow(clippy::type_complexity)]
fn apply_entity_physics(
    placements: Res<EntityPlacements>,
    roots: Query<(Entity, Option<&crate::objects::PlacedId>, Option<&crate::story_actors::StoryActor>, Option<&AppliedPhysics>),
        Or<(With<crate::objects::PlacedId>, With<crate::story_actors::StoryActor>)>>,
    mut commands: Commands,
) {
    if placements.physics.is_empty() {
        return;
    }
    for (root, prop, actor, applied) in &roots {
        let Some(id) = prop.map(|p| p.0).or_else(|| actor.map(|a| a.id)) else { continue };
        let Some(&(revision, enabled)) = placements.physics.get(&id) else { continue };
        if applied.is_some_and(|a| a.0 == revision) {
            continue;
        }
        if enabled {
            commands.entity(root).remove::<avian3d::prelude::ColliderDisabled>();
        } else {
            commands.entity(root).insert(avian3d::prelude::ColliderDisabled);
        }
        commands.entity(root).insert(AppliedPhysics(revision));
    }
}

/// Applies each teleport once to every visual root of the entity, including
/// roots that stream in later. Props retain their model's scale.
#[allow(clippy::type_complexity)]
fn apply_entity_poses(
    poses: Res<EntityPlacements>,
    nav: Res<crate::nav::NavMesh>,
    mut actors: Query<(Entity, &mut crate::story_actors::StoryActor, &mut Transform, Option<&AppliedPose>)>,
    mut props: Query<
        (Entity, Ref<crate::objects::PlacedId>, &mut Transform, Option<&AppliedPose>, Option<&ChildOf>, Has<crate::vehicles::Vehicle>),
        Without<crate::story_actors::StoryActor>,
    >,
    parents: Query<&GlobalTransform>,
    mut commands: Commands,
) {
    if poses.poses.is_empty() {
        return;
    }
    for (entity, mut actor, mut at, applied) in &mut actors {
        let Some(&(revision, mut pose)) = poses.poses.get(&actor.id) else { continue };
        if !actor.is_added() && applied.is_some_and(|a| a.0 == revision) {
            continue;
        }
        pose.translation += Vec3::Y * crate::player::HALF_HEIGHT;
        pose.scale = at.scale;
        *at = pose;
        actor.relocate(pose.translation, &nav);
        commands.entity(entity).insert(AppliedPose(revision));
    }
    for (entity, id, mut at, applied, parent, vehicle) in &mut props {
        let Some(&(revision, mut pose)) = poses.poses.get(&id.0) else { continue };
        if !id.is_added() && applied.is_some_and(|a| a.0 == revision) {
            continue;
        }
        if let Some(parent) = parent.and_then(|p| parents.get(p.parent()).ok()) {
            pose = Transform::from_matrix(parent.to_matrix().inverse() * pose.to_matrix());
        }
        pose.scale = at.scale;
        *at = pose;
        commands.entity(entity).insert(AppliedPose(revision));
        if vehicle {
            commands.entity(entity).insert(crate::vehicles::SetDown { at: pose, since: 0.0 });
        }
    }
}

/// Purchases made while mission simulation is paused (the shop).
#[derive(Resource, Default)]
struct StoryPurchases(Vec<crate::progression::ItemBought>);

/// Bevy messages expire after two frames, even while virtual time is paused.
/// Keep shop events until the mission can consume them with play resumed.
fn collect_shop_purchases(
    host: Option<NonSend<StoryHost>>,
    mut bought: MessageReader<crate::progression::ItemBought>,
    mut pending: ResMut<StoryPurchases>,
) {
    if host.is_some() {
        pending.0.extend(bought.read().cloned());
    } else {
        bought.clear();
        pending.0.clear();
    }
}

/// A shop a script opened (`StartUIInteraction`: a shopkeeper used) closed:
/// the script hears its page unload (`Pause_0_UnLoaded` on the player) and
/// makes the keeper usable again. The game opens the shop itself as the
/// keeper is used; one the script asked for that never opened (the
/// autopilot's use of the keeper) closes at once.
fn ui_interaction_exited(
    host: Option<NonSendMut<StoryHost>>,
    state: Res<State<crate::menu::GameState>>,
    time: Res<Time>,
    mut shown: Local<bool>,
) {
    let Some(mut host) = host else { return };
    let Some(asked) = host.ui_interaction else { return };
    if *state.get() == crate::menu::GameState::Shop {
        *shown = true;
        return;
    }
    if *state.get() != crate::menu::GameState::Playing || (!*shown && time.elapsed_secs() - asked < 1.0) {
        return;
    }
    host.ui_interaction = None;
    *shown = false;
    host.story.entity_event(fc3_story::PLAYER, "Pause_0_UnLoaded", vec![]);
}

/// The privateer's uniform passes outside their restricted zones
/// (`npc::Disguise`); going into one in it, the game says so.
fn pass_for_privateer(
    host: Option<NonSend<StoryHost>>,
    progress: Res<crate::progression::Progress>,
    players: Query<&Transform, With<Player>>,
    mut disguise: ResMut<crate::npc::Disguise>,
    mut hud: ResMut<crate::hud::HudState>,
    mut inside: Local<bool>,
) {
    let (Some(host), Ok(t)) = (host, players.single()) else { return };
    if !progress.costume {
        disguise.0 = false;
        *inside = false;
        return;
    }
    let feet = to_dunia(t.translation - Vec3::Y * crate::player::HALF_HEIGHT);
    let restricted = host.story.in_restricted_zone(feet);
    if restricted && !*inside {
        hud.notify(host.story.data().strings.get(RESTRICTED_AREA).unwrap_or("This is a restricted area. Privateers will attack trespassers on sight."));
    }
    *inside = restricted;
    disguise.0 = !restricted;
}

/// "This is a restricted area. Privateers will attack trespassers on
/// sight.", and the uniform's tutorial ("Privateer Uniform": "Now wearing a
/// privateer uniform", "Privateers will not attack unless provoked").
const RESTRICTED_AREA: u32 = 163805;
const UNIFORM_TITLE: u32 = 127109;
const UNIFORM_TEXT: u32 = 127110;

/// The spent arrows lying about cleared, as a script asks (a scene starting).
/// `FC3_BOX_TEST=<title>|<text>[|choice[|<reward>:<amount>:<amount>]]`
/// (tests): that box (a side quest giver's with a reward), 8 s after the
/// player is set down, and again each time it's answered (`FC3_BOX_TIMES`,
/// 2 in all by default).
fn box_test(time: Res<Time<Real>>, mut ui: ResMut<StoryUi>, players: Query<&Player>, mut due: Local<(Option<f32>, u32)>, host: Option<NonSend<StoryHost>>) {
    let Ok(spec) = std::env::var("FC3_BOX_TEST") else { return };
    let Ok(p) = players.single() else { return };
    if p.spawning || !ui.boxes.is_empty() {
        due.0 = None;
        return;
    }
    let times = std::env::var("FC3_BOX_TIMES").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    if due.1 >= times {
        return;
    }
    let wait = if due.1 == 0 { 8.0 } else { 1.5 };
    let at = *due.0.get_or_insert(time.elapsed_secs() + wait);
    if time.elapsed_secs() < at {
        return;
    }
    let mut parts = spec.split('|');
    let title = parts.next().unwrap_or_default().to_string();
    let body = parts.next().unwrap_or_default().replace("\\n", "\n");
    let choice = parts.next() == Some("choice");
    // (A reward line, "<title>:<amount>:<amount>": a side quest giver's.)
    let reward = parts.next().map(|r| {
        let mut r = r.split(':').map(str::to_string);
        BoxReward { title: r.next().unwrap_or_default(), amounts: [r.next().unwrap_or_default(), r.next().unwrap_or_default()] }
    });
    // (A string of the game's for the text, `#<id>`, with the story on.)
    let html = body.strip_prefix('#').and_then(|id| id.parse().ok()).and_then(|id| host.as_ref()?.story.data().strings.get(id).map(str::to_string)).unwrap_or_default();
    let body = if html.is_empty() { body } else { plain(&html) };
    // (`hint:<title>`: a mission's hint instead, in the tutorial box.)
    if let Some(title) = title.strip_prefix("hint:") {
        info!("FC3_BOX_TEST: hint ({title})");
        ui.hints.insert(0xB0C5, (title.to_string(), if html.is_empty() { body } else { html }));
        due.1 = u32::MAX;
        return;
    }
    info!("FC3_BOX_TEST: box {} ({title})", due.1 + 1);
    ui.boxes.push_back(StoryBox { id: 0xB0C5, title, body, choice, prompt: None, reward, html });
    due.1 += 1;
    due.0 = None;
}

fn sweep_arrows(host: Option<NonSendMut<StoryHost>>, pickups: Query<(Entity, &crate::pickups::Pickup)>, mut commands: Commands) {
    let Some(mut host) = host else { return };
    if !std::mem::take(&mut host.sweep_arrows) {
        return;
    }
    for (e, p) in &pickups {
        if matches!(p.kind, crate::pickups::PickupKind::Arrows(_)) && crate::pickups::is_dropped(p.id) {
            commands.entity(e).despawn();
        }
    }
}

/// Pickups picked up: the scripts waiting on them hear of it.
fn forward_pickups(host: Option<NonSendMut<StoryHost>>, mut picked: MessageReader<crate::pickups::PickedUp>) {
    let Some(mut host) = host else {
        picked.clear();
        return;
    };
    for p in picked.read() {
        debug!("story: pickup {} picked up", p.0);
        host.story.pickup_picked(p.0);
    }
}

/// The player touching ground after a fall or a flight (a wingsuit drop, a
/// parachute): scripts waiting for it hear `DominoEvent_PlayerLanded`
/// (JAS_170's drop onto the beach).
fn player_landings(host: Option<NonSendMut<StoryHost>>, players: Query<&Player>, time: Res<Time>, mut air: Local<f32>) {
    let (Some(mut host), Ok(p)) = (host, players.single()) else { return };
    if p.grounded || p.swimming || p.driving || p.spawning {
        if p.grounded && *air >= LANDING_AFTER {
            info!("story: the player landed after {:.1} s in the air", *air);
            host.story.entity_event(fc3_story::PLAYER, "DominoEvent_PlayerLanded", vec![]);
        }
        *air = 0.0;
        return;
    }
    *air += time.delta_secs();
}

/// How long in the air makes touching ground a landing.
const LANDING_AFTER: f32 = 1.5;

/// The player in the air where a script waits for him to land: the
/// autopilot's other steps wait for the landing (one setting him down by a
/// foe left JAS_170's drop zone waiting for a landing it never heard).
fn landing_awaited(host: &StoryHost, p: &Player, t: &Transform, heights: &crate::terrain::Heightfield) -> bool {
    // (Or high in the air, before any listens: JAS_170's drop zone arms some
    // seconds after the jump, and meanwhile a step to its flare point set
    // the player down from 390 m up, no landing heard.)
    // (Not held up at a high trigger: that's the autopilot's own.)
    let high = !p.noclip && heights.height_at(t.translation).is_some_and(|g| t.translation.y - g.max(crate::sky::SEA_LEVEL) > HIGH_IN_AIR);
    // (Or under the parachute or in the wingsuit, however low: a fight's
    // step set him down from his canopy, no landing heard.)
    let flying = p.air != crate::player::AirMode::None;
    !p.grounded && !p.swimming && !p.driving && (high || flying || host.story.awaits_event(fc3_story::PLAYER, "DominoEvent_PlayerLanded"))
}

/// How high (m) over the ground or the sea the player falling counts as in
/// the air: the autopilot's steps wait for him to come down.
const HIGH_IN_AIR: f32 = 30.0;

/// The story autopilot, falling from high up (JAS_170's wingsuit drop, from
/// 300 m over the sea): down to 60 m over the objective marker nearest, to
/// land there, as a player would steer the wingsuit to the drop zone. Not
/// before the scripts listen for the landing, as long as a flight lasts:
/// JAS_170 arms its drop zone some 7 s after the jump, and a landing before
/// that goes unheard (held in the air meanwhile, gliding).
fn autopilot_drop(
    host: Option<NonSend<StoryHost>>,
    cinema: Res<crate::cinema::Cinema>,
    heights: Res<crate::terrain::Heightfield>,
    time: Res<Time>,
    mut players: Query<(&mut Transform, &mut Player)>,
    mut dropped: Local<bool>,
    mut held: Local<f32>,
    progress: Res<crate::progression::Progress>,
) {
    let _slow = crate::story::Slow::new("autopilot_drop");
    if std::env::var_os("FC3_STORY_AUTOPILOT").is_none() {
        return;
    }
    let (Some(host), Ok((mut t, mut p))) = (host, players.single_mut()) else { return };
    if p.grounded || p.swimming {
        *dropped = false;
        *held = 0.0;
        return;
    }
    // (Over the drop zone, the parachute open, as a player opens it to come
    // down there: with the wingsuit owned, the fall glided off 115 m and into
    // the ground.)
    if *dropped && !p.spawning && progress.upgrade(crate::freefall::PARACHUTE) > 0 && p.air != crate::player::AirMode::Chute {
        p.air = crate::player::AirMode::Chute;
    }
    let surface = heights.height_at(t.translation).unwrap_or(0.0).max(crate::sky::SEA_LEVEL);
    let high = t.translation.y - crate::player::HALF_HEIGHT - surface > DROP_FROM && p.velocity.y < 0.0;
    if *dropped || p.spawning || p.driving || cinema.plays_player() {
        return;
    }
    if !host.story.awaits_event(fc3_story::PLAYER, "DominoEvent_PlayerLanded") {
        if !high && *held == 0.0 {
            return;
        }
        if *held < GLIDE_FOR {
            if *held == 0.0 {
                info!("story autopilot: gliding till a script waits for the landing");
            }
            *held += time.delta_secs().max(1e-3);
            p.velocity = Vec3::ZERO;
            return;
        }
    }
    let here = to_dunia(t.translation);
    // (An objective's marker, not a giver's or an activity's: DEN_060's
    // dream drops the player 600 m over the start of its scene, with no
    // marker up, and he was set down at a lost expedition's giver 1.6 km
    // off. With none, he falls where he is, as a player would.)
    let data = host.story.data();
    let Some((id, at)) = host
        .story
        .objective_markers()
        .into_iter()
        .filter(|(id, _)| data.markers.get(id).is_none_or(|m| !NOT_OBJECTIVES.contains(&m.kind)))
        .min_by(|a, b| {
            let d = |m: &[f32; 3]| (m[0] - here[0]).hypot(m[1] - here[1]);
            d(&a.1).total_cmp(&d(&b.1))
        })
    else {
        *dropped = true;
        return;
    };
    *dropped = true;
    let ground = heights.height_at(to_bevy(at)).unwrap_or(at[2]).max(crate::sky::SEA_LEVEL);
    info!("story autopilot: down to land at {}", host.story.data().name_of(id).unwrap_or("?"));
    // (Under the parachute he drifts on the way he faces, north as set
    // down here, some 45 m from 60 m up: from that far short of the zone,
    // as a player steers to come down in it. Straight over it, he came down
    // in the sea past the beach.)
    let short = if progress.upgrade(crate::freefall::PARACHUTE) > 0 { CHUTE_DRIFT } else { 0.0 };
    teleport(&mut t, &mut p, [at[0], at[1] - short, ground + DROP_HEIGHT], 0.0);
}

/// How far (m) the parachute drifts from `DROP_HEIGHT` down.
const CHUTE_DRIFT: f32 = 45.0;

/// How high over the drop zone the autopilot puts the player to land there,
/// and how high over the ground a fall must be for the autopilot to steer it.
const DROP_HEIGHT: f32 = 60.0;
const DROP_FROM: f32 = 100.0;
/// How long the autopilot glides, at most, for the scripts to listen.
const GLIDE_FOR: f32 = 30.0;

/// The camera took in one of the story's characters (a VIP's body), or a
/// thing the scripts wait to see: the scripts watching for it hear it
/// discovered, and tagged if alive. (What they wait to see, for the camera.)
fn forward_camera(
    host: Option<NonSendMut<StoryHost>>,
    mut saw: MessageReader<crate::stealth::CameraSaw>,
    mut targets: ResMut<crate::stealth::CameraTargets>,
    time: Res<Time>,
    mut next: Local<f32>,
) {
    let Some(mut host) = host else {
        saw.clear();
        return;
    };
    *next -= time.delta_secs();
    if *next <= 0.0 {
        *next = 0.5;
        let awaited = host.story.awaited_discoveries();
        if targets.awaited != awaited {
            let data = host.story.data();
            targets.spots = awaited.iter().filter_map(|id| data.entities.get(id).map(|e| (*id, to_bevy(e.pos)))).collect();
            targets.awaited = awaited;
        }
    }
    let mut taken = false;
    for s in saw.read() {
        debug!("story: camera took in {}", s.id);
        host.story.entity_event(s.id, "Entity_Discovered", vec![Arg::id(s.id)]);
        if s.tagged {
            host.story.entity_event(s.id, "Entity_Tagged", vec![Arg::id(s.id)]);
        }
        taken = true;
    }
    // (The shutter went: a picture taken, on the player, `GadgetCameraListener`:
    // JAS_200 B30's barks over the pictures.)
    if taken {
        host.story.entity_event(fc3_story::PLAYER, "Picture_Taken", vec![]);
    }
}

/// Gathering may open a tutorial that pauses mission simulation; keep its
/// event until the story can read the updated inventory on a playing frame.
#[derive(Resource, Default)]
struct StoryLoot(Vec<crate::progression::ItemLooted>);

fn collect_loot(
    host: Option<NonSend<StoryHost>>,
    mut looted: MessageReader<crate::progression::ItemLooted>,
    mut pending: ResMut<StoryLoot>,
) {
    if host.is_some() {
        pending.0.extend(looted.read().copied());
    } else {
        looted.clear();
        pending.0.clear();
    }
}

/// The running story (its Lua state lives on the main thread).
#[derive(Resource, Default)]
struct StoryCrafts(Vec<crate::crafting::ItemCrafted>);

fn collect_crafts(host: Option<NonSend<StoryHost>>, mut crafted: MessageReader<crate::crafting::ItemCrafted>, mut pending: ResMut<StoryCrafts>) {
    if host.is_some() { pending.0.extend(crafted.read().cloned()); }
    else { crafted.clear(); pending.0.clear(); }
}

/// Menu callbacks outlive message expiry and are delivered after the live
/// inventory snapshot and any committed crafting callbacks, even while paused.
#[derive(Resource, Default)]
struct StoryMenuEvents(Vec<&'static str>);

fn collect_menu_events(
    host: Option<NonSend<StoryHost>>, state: Res<State<GameState>>, menu: Res<crate::progression::PauseMenu>,
    mut previous: Local<Option<(GameState, crate::progression::JournalPage)>>, mut events: ResMut<StoryMenuEvents>,
) {
    use crate::progression::JournalPage;
    let current = (*state.get(), menu.page);
    let old = previous.replace(current);
    if host.is_none() { events.0.clear(); return; }
    let Some((old_state, old_page)) = old else { return; };
    if current == (old_state, old_page) { return; }
    if old_state != current.0 {
        match current.0 {
            GameState::Map => events.0.push("CDominoWorldMapOpenedEvent"),
            GameState::Paused | GameState::Journal if !matches!(old_state, GameState::Paused | GameState::Journal) => {
                events.0.push("CDominoOpenPauseMenuEvent");
            }
            GameState::Playing if matches!(old_state, GameState::Paused | GameState::Journal) && menu.can_exit() => {
                events.0.push("CDominoExitPauseMenuEvent");
            }
            _ => {}
        }
    }
    if current.0 == GameState::Journal && (old_state != GameState::Journal || old_page != current.1) {
        let event = match current.1 {
            JournalPage::Crafting => Some("CDominoCraftingPageOpenedEvent"),
            JournalPage::Skills => Some("CDominoSkillPageOpenedEvent"),
            JournalPage::Handbook => None,
        };
        events.0.extend(event);
    }
}

/// The running story (its Lua state lives on the main thread).
pub struct StoryHost {
    pub story: Story,
    /// Host work due later: (time, what).
    due: Vec<(f32, Due)>,
    /// The sounds scripts asked for this frame (`script_sounds`): handle,
    /// event, and the entity it plays on (none for the player's own).
    sounds_asked: Vec<(u64, u32, Option<u64>)>,
    /// The scripts' looping sounds, playing till they stop them.
    sound_loops: HashMap<u64, (u32, Option<u64>)>,
    /// The last block that completed, and whether it was a cinematic one
    /// (its end spawn is where the cinematic left the player).
    last_completed: Option<String>,
    /// The block done when the things used were last let go of.
    used_since: Option<String>,
    /// The autopilot's: the missions running and the last block completed,
    /// and since when they've been so.
    focus_since: Option<((Vec<String>, Option<String>, usize), f32)>,
    /// The block last completed, and since when it has been (or since the
    /// autopilot last went on for all the fighting: `ADVANCE_DESPITE_FIGHT`).
    block_since: (Option<String>, f32),
    /// Whether a scene held the view during the running block, and during
    /// the last one completed (its scene, played, left the player there).
    scene_in_block: bool,
    scene_in_last: bool,
    /// Tests (`FC3_STORY_AUTOPILOT`): seconds since anything happened, and
    /// the triggers already walked into.
    quiet: f32,
    /// When the autopilot last threw a rock to lure a guard off (tests).
    distracted_at: f32,
    /// What last kept the story from going quiet (tests: the stall dump),
    /// and the autopilot's step that last did (where in the code).
    stirred_by: String,
    stepped_from: Option<&'static std::panic::Location<'static>>,
    /// When the autopilot last went near a place a script waits for the
    /// player to come near, by the place.
    near_at: HashMap<u64, f32>,
    /// Scenes by file: when last started and how often (a script's own
    /// loop isn't the story moving on), and the files of their meta ids.
    replays: std::collections::HashMap<String, (f32, u32)>,
    replay_metas: std::collections::HashMap<String, String>,
    /// When each command (as it reads) last came.
    recent: std::collections::HashMap<String, f32>,
    /// When each pawn was last put to an action (`replayed`).
    pawn_actions: std::collections::HashMap<u64, f32>,
    used: std::collections::HashSet<(u64, String)>,
    /// The trigger last stepped into and when; those that failed a mission
    /// at once (CIT_020 B30's escaping-on-foot box), left alone since, over
    /// reloads.
    last_step: Option<(u64, String, f32)>,
    /// The step before it (`StoryHost::culprit`).
    prev_step: Option<(u64, String, f32)>,
    /// A script dealt the player a killing blow (since the last reload), and
    /// until when the autopilot goes on at once after the reload, without
    /// stopping to fight.
    script_killed: bool,
    hurry_until: f32,
    /// Where the player last died soon after a step (a fall, a script's
    /// blow), and, after the reload, until when the autopilot goes on at
    /// once near there.
    died_after_step: Option<Vec3>,
    hurry_near: Option<(Vec3, f32)>,
    /// When that blow was dealt (the autopilot takes no step for a moment
    /// after, the death still to land).
    killing_blow_at: f32,
    /// The last time the autopilot shot at a foe not yet fighting (him and
    /// when): a mission failing at once after is put down to that.
    provoked: Option<(u64, f32)>,
    /// The last foe near who went from unaware to fighting (him and when),
    /// and each story fighter's state as scripts last knew it.
    spotted: Option<(u64, f32)>,
    ai_seen: std::collections::HashMap<u64, u8>,
    /// The autopilot has the player crouched, creeping through.
    creeping: bool,
    /// When the autopilot last held the camera up at a thing to photograph
    /// (standing for it: crouched, the parapet of JAS_200's guard tower
    /// filled the view of the meeting).
    photo_at: f32,
    /// Since when the companion has kept the player, dry, from going after
    /// the foes with the machete.
    dry_leashed: Option<f32>,
    /// When the player, dry, last went after a foe beyond the companion's
    /// leash, it let go.
    leash_let_go: Option<f32>,
    fatal: Fatal,
    /// Radio towers' panels whose camera flight plays (panel, scene, file):
    /// each is done once its flight is over.
    tower_flights: Vec<(u64, u64, String)>,
    /// The objective up for the mission in progress before this frame's
    /// scripts ran (`Fatal`).
    objective_before: Option<u32>,
    /// The last checkpoint's progress, and when a reload to it is due.
    checkpoint: Option<fc3_story::save::StorySave>,
    reload_at: Option<f32>,
    /// A mission failed and the reload it asked for is still to come.
    failure_due: bool,
    was_dead: bool,
    /// Put the player at the story's respawn point (a test load).
    to_respawn: bool,
    /// Checkpoints kept for tests.
    kept: u32,
    /// A smoke checkpoint's matching live inventory/world snapshot, captured
    /// after host commands have settled. Never written to a real save slot.
    pub(crate) checkpoint_game_paths: Vec<std::path::PathBuf>,
    pub(crate) checkpoint_game: Option<crate::save::SaveGame>,
    pub(crate) checkpoint_game_pending: bool,
    /// The player's progress when the story saved: the game's half of the
    /// checkpoint is taken later in the frame, after the script's further
    /// commands (JAS_190 takes the takedowns away right after the save its
    /// acknowledgement makes, and a reload then found them gone).
    pub(crate) checkpoint_progress: Option<crate::progression::Progress>,
    /// The shop's weapons as scripts know them: model path -> (archetype,
    /// shop name id).
    shop_items: HashMap<String, (String, u32)>,
    /// The character last sent on an action (tests: the one to follow).
    last_ordered: Option<u64>,
    /// The autopilot's: whom it last caught up with, and from where.
    followed: Option<(u64, Vec3)>,
    /// The hidden entities were set from the story's removed ones.
    hidden_synced: bool,
    /// Reinforcements the story has called in, not yet in the world.
    pub reinforcements: Vec<crate::story_actors::Reinforcement>,
    /// AI event points the story has logged (`LogEventInAIDiary`), not yet
    /// put to the army.
    pub ai_events: Vec<u64>,
    /// Explosives scripts set off (`CAPI_Entity.SendDetonateEvent`), not
    /// yet gone off.
    pub detonations: Vec<u64>,
    /// GSF generic events scripts send (`SendGSFGenericEventToEntity`'s
    /// first parameter: `StartPokerJAS220`, `CinemaSequenceFinished`), for
    /// the minigames to read.
    pub gsf_events: Vec<String>,
    /// Each specific gameplay's parameters (`CreateSpecificGameplay`'s,
    /// by its id), for the minigames that read them.
    pub gameplay_params: std::collections::HashMap<u64, Vec<(String, String)>>,
    /// Characters whose weapons the scripts took away (a companion holstering
    /// for a talk: `CAPI_Pawn.RemoveAllWeapon`), till they give them back.
    pub holstered: std::collections::HashSet<u64>,
    /// Where the radio towers whose markers a script hid stand (their
    /// panels', Bevy space: `HideRadioTowerObjectiveMarker`, JAS_060's
    /// tower while the mission's own marker leads to it), left off the map.
    pub hidden_towers: std::collections::HashMap<u64, Vec3>,
    /// A minigame holds the player where it plays (the drinking game at the
    /// bar): the autopilot takes no step meanwhile.
    pub minigame_holds: bool,
    /// The autopilot's: he is sat at a poker table.
    table_holds: bool,
    /// When the autopilot last tried its used triggers again, the story
    /// stirring but going nowhere (`USED_RETRY_AFTER`).
    used_retried_at: f32,
    /// The objective the player took up a mounted gun under, and when the
    /// autopilot last got him off one.
    mounted_under: Option<Option<u32>>,
    off_gun_at: f32,
    /// The share of their harm companions deal, as scripts set it
    /// (`CAPI_Companion.CompanionSetDamage`).
    pub companion_damage: HashMap<u64, f32>,
    /// Characters a script has on their guard at their posts
    /// (`SetIdleSubState` cautious).
    pub cautious: std::collections::HashSet<u64>,
    /// Moves scripts play on characters (`CAPI_Pawn.PlayAnimation`: the
    /// character and the move's path id), for `story_actors`.
    pub actor_moves: Vec<(u64, String)>,
    /// The armies scripts put their characters in (`CAPI_NPC.SwitchArmy`:
    /// 1 red, 2 grey, 3 neutral), by story id, and the throwable a script
    /// chose for the player (`CAPI_Player.SelectThrowGadget`).
    pub armies: std::collections::HashMap<u64, u8>,
    pub throw_choice: Option<crate::controls::Action>,
    /// The reinforcement point each called-in merc came from.
    pub called_from: std::collections::HashMap<u64, u64>,
    /// Whether scripts let each character be tagged
    /// (`CAPI_Entity.ChangeTagActivation`), and those they tag outright
    /// (`CAPI_Entity.ValidateTag`) until they are in the world.
    pub taggable: std::collections::HashMap<u64, bool>,
    pub tag_now: std::collections::HashSet<u64>,
    /// The game is over: the end credits are due (`PopUpEndOfGame`; the
    /// story waits for `CreditsFinished`).
    pub end_of_game: bool,
    /// Harm scripts deal (`HealthModifier`'s `DamagePawn`: JAS_190's
    /// fall into the cenote's depths kills), by pawn.
    pub damages: Vec<(u64, f32)>,
    /// Characters' senses as scripts hold them (`SetImpairedState`), by id.
    pub impaired: HashMap<u64, u8>,
    /// Characters scripts have take their hurt unmoved (`SetNPCFact`
    /// IgnoreHurt), by id.
    pub ignore_hurt: HashMap<u64, bool>,
    /// How characters make their way to the fight a script gives them
    /// (`SetProgressionMode`: 0 straight, 1 shooting when hard pressed, 2
    /// shooting always, 3 straight without stopping), by id.
    pub progression: HashMap<u64, u8>,
    /// The chances (percent) scripts set on characters' own loot groups,
    /// by character and group name (`UpdateLootItemDropPercentage`).
    pub loot_chances: HashMap<(u64, String), f32>,
    /// Whom scripts set characters against or beside
    /// (`PawnRelationshipModifier`), by id.
    pub relations: HashMap<u64, crate::npc::Relations>,
    /// How much of other characters' gunfire characters take
    /// (`NPC_SetDamage`): the level last set, and whether it is in force.
    pub npc_damage: HashMap<u64, (u8, bool)>,
    /// Characters scripts made invincible (`PawnInvincibleState`), or let
    /// go again, by id (the player's own).
    pub invincible: HashMap<u64, bool>,
    /// Vehicles scripts blow up, for `vehicles`.
    pub vehicle_explosions: Vec<u64>,
    /// Characters told to look for cover afresh.
    pub recover: Vec<u64>,
    /// Orders scripts have someone call out, for `barks`.
    pub order_calls: Vec<(u8, Vec<u64>, &'static str)>,
    /// A threatening action of the player's a script registered, for
    /// `npc::ThreatStims`.
    pub player_threat: bool,
    /// The range beyond which a script clears the bodies, for
    /// `npc::BodyCleanup`.
    pub body_cleanup: Option<f32>,
    /// Characters vehicles can't hurt by ramming them, by id.
    pub collision_immune: std::collections::HashSet<u64>,
    /// Usable things scripts made unusable, and where they are.
    pub unusable: HashMap<u64, Vec3>,
    /// The autopilot's burn step is setting a field alight, or its wreck
    /// step going after a vehicle (the other steps wait).
    pub autopilot_burning: bool,
    pub autopilot_wrecking: bool,
    /// The vehicle the autopilot last went after, since when and till when:
    /// a mission failing then (JAS_200's meeting, its visitor's jeep shot at:
    /// `Detected!`) has it left alone under that objective from then on;
    /// not one failing as it began (the boss's 4x4 got away first).
    pub last_wreck: Option<(u64, f32, f32)>,
    /// When the autopilot last went off for rounds, to a gun or a body.
    last_fetch: Option<f32>,
    /// When a script opened a shop (`StartUIInteraction`), till it closes.
    pub ui_interaction: Option<f32>,
    /// Spent arrows lying about to be cleared (`DeleteAllArrowPickups`).
    pub sweep_arrows: bool,
    /// When the player last gave up a mission (its scripts' failure, heard
    /// just after, isn't shown), and whether the reload it's due goes on
    /// where he stands.
    abandoned_at: Option<f32>,
    reload_in_place: bool,
    /// Fast travel asked about, and agreed to (`ask_travel`; the map
    /// carries it out: `map::travel_when_due`).
    pub travel_asked: Option<crate::map::TravelTo>,
    pub travel_due: Option<crate::map::TravelTo>,
    /// The autopilot's: the body it is searching, and since when.
    autopilot_search: Option<(u64, f32)>,
    /// When the autopilot last went after a hunt's quarry.
    hunted_at: f32,
    /// The autopilot's: when it may next reach for a medkit.
    autopilot_heal_at: f32,
    /// Saving turned off by a script (`SetEnableSaveGame 0`: BAM_020's
    /// ship), till it turns it on again (`save::on_mission`).
    pub save_disabled: bool,
    /// When a script last hurt the player (`CAPI_Pawn.DamagePawn`: fire on
    /// the ground, scalding water), for the autopilot to get out of it.
    hurt_at: f32,
    /// Placed particle systems scripts started (true) or stopped
    /// (`ParticleSystem`), for `story_fx`.
    pub fx_switched: HashMap<u64, bool>,
    /// Lights scripts switched on (true) or off (`DynamicLightModifier`),
    /// for `lamps`.
    pub lights_switched: HashMap<u64, bool>,
    /// Allied fighters sent to a battlefield's point (`SetBattlefields`).
    pub battlefield_posts: HashMap<u64, u64>,
    /// Characters a script keeps to a region when they fight (their combat
    /// BSR, `SetBattlefields <group> <region> 3`) or idle (1), by id: the
    /// region; and whether any changed since they were last handed out.
    pub combat_areas: HashMap<u64, u64>,
    pub idle_areas: HashMap<u64, u64>,
    /// Where scripts keep them searching (kind 2), by id.
    pub search_areas: HashMap<u64, u64>,
    pub areas_changed: bool,
    /// Alarm boxes scripts switched (`SetAlarmState`), for `story_alarms`.
    pub alarm_sets: Vec<(u64, u8)>,
    /// Health scripts set (`SetPawnHealth`), by pawn.
    pub health_sets: Vec<(u64, f32)>,
    /// Props scripts spawned, not yet drawn.
    pub spawned_props: Vec<crate::story_props::SpawnedProp>,
    /// Specific gameplays the game doesn't play, and how long each has run
    /// (they end a moment after they start).
    unplayed: HashMap<u64, f32>,
}

impl StoryHost {
    /// The autopilot took a step (into a trigger, out of one, toward a
    /// marker), the one before kept.
    fn stepped(&mut self, id: u64, event: &str, now: f32) {
        self.prev_step = self.last_step.replace((id, event.to_string(), now));
    }

    /// The step a death or a failure now is put down to: the last one taken
    /// within `within` s; but one taken just now that couldn't have done it
    /// at once (a trigger left, a walk begun: only stepping into a death
    /// volume kills on the spot) is passed over for the one before. (JAS_020's
    /// escape shoots the player who lingers 2 s in the trigger by the camp;
    /// he was dead as the autopilot left it, and the leaving was learned,
    /// then the walk to the next marker begun as he died, and the mission
    /// stood still for good.)
    fn culprit(&mut self, now: f32, within: f32) -> Option<(u64, String, f32)> {
        self.culprit_of(now, within, false)
    }

    /// As `culprit`, for a mission failed: leaving a trigger fails one at
    /// once (CIT_020 B20's water tower, "Left the vantage point.", left
    /// again by the leave step 23 s after every reload).
    fn failure_culprit(&mut self, now: f32, within: f32) -> Option<(u64, String, f32)> {
        self.culprit_of(now, within, true)
    }

    fn culprit_of(&mut self, now: f32, within: f32, failed: bool) -> Option<(u64, String, f32)> {
        let last = self.last_step.as_ref()?;
        // (A use acts at once too: JAS_060's Amanaki, used as the map was to
        // be opened, set the player in B40's failing zone, which failed the
        // mission 30 ms on, reload after reload.)
        let at_once = last.1 == "Enter" || last.1 == "Use" || (failed && last.1 == "Leave");
        if now - last.2 < CULPRIT_AT_ONCE && !at_once {
            if self.prev_step.as_ref().is_some_and(|p| now - p.2 < within + CULPRIT_AT_ONCE) {
                self.last_step = None;
                return self.prev_step.take();
            }
            return None;
        }
        if now - last.2 < within {
            self.prev_step = None;
            return self.last_step.take();
        }
        None
    }

    /// Back to the last checkpoint as play resumes (the pause menu's "last
    /// checkpoint").
    pub(crate) fn reload_checkpoint(&mut self, now: f32) {
        if self.checkpoint.is_some() {
            self.reload_at = Some(now);
        }
    }

    /// Where the checkpoint about to be gone back to sets the player down
    /// (Dunia, and his heading), if one is.
    pub(crate) fn reload_place(&self) -> Option<([f32; 3], f32)> {
        self.reload_at?;
        let data = self.story.data();
        let sp = data.spawn_points.get(&self.story.respawn_point()?)?;
        Some((sp.pos, sp.angles[2]))
    }

    /// How long the story has gone without anything happening (tests).
    pub fn quiet(&self) -> f32 {
        self.quiet
    }

    /// The autopilot's: one of its steps that holds the player a while
    /// (burning a field, going after a vehicle) is under way.
    pub fn autopilot_held(&self) -> bool {
        self.autopilot_burning || self.autopilot_wrecking || self.minigame_holds || self.table_holds
    }

    /// The autopilot's: something a running mission offers to use that it
    /// hasn't (WIL_020's flamethrower on the table): before any door.
    pub fn pending_use(&self) -> bool {
        let focus = self.story.missions_running();
        !focus.is_empty()
            && self.story.watched_triggers_of(None, &focus).iter().any(|w| {
                w.1 == "Use" && w.3 && !self.used.contains(&(w.0, w.1.clone())) && !self.fatal.contains(&(w.0, w.1.clone()))
            })
    }

    /// A thing to use that any script waits on (a briefing's too), not used
    /// yet, within `reach` of `at` (Bevy): WIL_020's flamethrower on the table
    /// beside the hut's door, its briefing run while HUR_040 held the focus.
    pub fn pending_use_by(&self, at: Vec3, reach: f32) -> bool {
        self.story.watched_triggers().iter().any(|w| {
            w.1 == "Use" && w.3 && to_bevy(w.2).distance(at) < reach && !self.used.contains(&(w.0, w.1.clone())) && !self.fatal.contains(&(w.0, w.1.clone()))
        })
    }

    /// As `pending_use`, one within `reach` of `at` (Bevy).
    pub fn pending_use_near(&self, at: Vec3, reach: f32) -> bool {
        let focus = self.story.missions_running();
        !focus.is_empty()
            && self.story.watched_triggers_of(None, &focus).iter().any(|w| {
                w.1 == "Use" && w.3 && to_bevy(w.2).distance(at) < reach && !self.used.contains(&(w.0, w.1.clone())) && !self.fatal.contains(&(w.0, w.1.clone()))
            })
    }

    /// Something happened (a test's step).
    #[track_caller]
    pub fn reset_quiet(&mut self) {
        self.quiet = 0.0;
        self.stepped_from = Some(std::panic::Location::caller());
    }

    /// Whether a step of the autopilot's on a thing failed the mission before
    /// (under the objective now up, or any).
    pub(crate) fn left_alone(&self, id: u64, event: &str) -> bool {
        self.fatal.contains(&(id, event.to_string()))
    }

    /// A library weapon's def (`weapon_def`), else the def drawing the model
    /// the shop's table gives its family (a shooting gallery's
    /// `weapons:FC3/R700`: the 700's, as `FC3/R700.R700_NPC` and the rest).
    pub(crate) fn weapon_def(&self, inv: &crate::weapons::Inventory, archetype: &str) -> Option<usize> {
        weapon_def(inv, archetype, &self.story.data()).or_else(|| {
            let family = |a: &str| a.split_once(':').map_or(a, |(_, n)| n).split('.').next().unwrap_or_default().to_ascii_lowercase();
            let wanted = family(archetype);
            let model = self.shop_items.iter().find(|(_, (a, _))| family(a) == wanted).map(|(m, _)| m)?;
            let folder = model.rsplit('\\').nth(1)?;
            inv.defs.iter().position(|d| d.model.split('\\').next().is_some_and(|f| f.eq_ignore_ascii_case(folder)))
        })
    }

    fn forward_menu_events(&mut self, events: &mut StoryMenuEvents) {
        for event in events.0.drain(..) { self.story.generic_event(event, vec![]); }
    }

    fn forward_crafts(&mut self, crafts: &mut StoryCrafts) {
        for crafted in crafts.0.drain(..) {
            self.story.entity_event(fc3_story::PLAYER, "DominoEvent_CraftRecipe",
                vec![Arg::Num(crafted.kind as f64), Arg::Str(crafted.label)]);
        }
    }
    /// Called after updating the story's view, so loot callbacks querying
    /// quantities see the items just collected, not the preceding frame.
    fn forward_loot(&mut self, loot: &mut StoryLoot, catalog: &crate::progression::LootCatalog) {
        for looted in loot.0.drain(..) {
            if let Some(item) = catalog.item(looted.0) {
                info!("story loot: {} ({})", item.name, item.name_id);
                self.story.entity_event(fc3_story::PLAYER, "CPawnLootItemEvent",
                    vec![Arg::Str(item.key.clone()), Arg::Str("Name".into()), Arg::Str(item.name_id.to_string())]);
            }
        }
    }

    fn forward_purchases(&mut self, purchases: &mut StoryPurchases) {
        for b in purchases.0.drain(..) {
            if let Some((archetype, id)) = b.model.as_ref().and_then(|m| self.shop_items.get(m)) {
                self.story.entity_event(fc3_story::PLAYER, "CPawnBuyItemEvent",
                    vec![Arg::Str(archetype.clone()), Arg::Str("Name".into()), Arg::Str(id.to_string())]);
            }
        }
    }

    /// Whether a command repeats what the scripts did within the last half
    /// minute, as their own loops do: the very same command again (an
    /// action switched on again, a fire's particles played again), or a
    /// scene started again (under a new meta id) or stopped.
    fn replayed(&mut self, c: &Command, now: f32) -> bool {
        const WITHIN: f32 = 30.0;
        // (A sound is the same one again whatever its instance number, the
        // first argument: BAM_040's collapsing temple rumbles every second.)
        let key = match c {
            Command::Native { name, args } if name == "PlaySound" => format!("{name}{:?}", args.get(1..)),
            _ => format!("{c:?}"),
        };
        let same = self.recent.insert(key, now).is_some_and(|at| now - at < WITHIN);
        if self.recent.len() > 1024 {
            self.recent.retain(|_, at| now - *at < WITHIN);
        }
        // (A pawn put to one action after another is on its rounds: HUR_030's
        // privateers at the temple, each taking up one post after another,
        // kept the story from ever going quiet, and the diamonds it waited
        // for were never gone to.)
        if let Command::Action { pawn, .. } = c {
            let before = self.pawn_actions.insert(*pawn, now);
            if self.pawn_actions.len() > 512 {
                self.pawn_actions.retain(|_, at| now - *at < ROUNDS_WITHIN);
            }
            return same || before.is_some_and(|at| now - at < ROUNDS_WITHIN);
        }
        let Command::Native { name, args } = c else { return same };
        let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
        let again = |r: Option<&(f32, u32)>| r.is_some_and(|&(at, n)| n > 1 && now - at < WITHIN);
        same || match name.as_str() {
            "Sequence" if a(0).starts_with("play") => {
                let r = self.replays.entry(a(2).to_string()).or_insert((now, 0));
                r.1 = if now - r.0 < WITHIN { r.1 + 1 } else { 1 };
                r.0 = now;
                self.replay_metas.insert(a(3).to_string(), a(2).to_string());
                again(Some(r))
            }
            "Sequence" => again(self.replays.get(a(2))),
            "CSequenceManager:StopCinematicMetaSequence" => {
                let file = self.replay_metas.remove(a(0));
                again(file.and_then(|f| self.replays.get(&f)))
            }
            _ => false,
        }
    }

    pub(crate) fn new(story: Story, checkpoint: Option<fc3_story::save::StorySave>) -> StoryHost {
        StoryHost {
            story,
            due: Vec::new(),
            sounds_asked: Vec::new(),
            sound_loops: HashMap::new(),
            last_completed: None,
        used_since: None,
            focus_since: None,
            block_since: (None, 0.0),
            scene_in_block: false,
            scene_in_last: false,
            quiet: 0.0,
            distracted_at: f32::MIN,
            stirred_by: String::new(),
            stepped_from: None,
            near_at: HashMap::new(),
            replays: Default::default(),
            replay_metas: Default::default(),
            recent: Default::default(),
            pawn_actions: Default::default(),
            used: Default::default(),
            last_step: None,
            prev_step: None,
            script_killed: false,
            hurry_until: f32::MIN,
            died_after_step: None,
            hurry_near: None,
            killing_blow_at: f32::MIN,
            provoked: None,
            spotted: None,
            ai_seen: Default::default(),
            creeping: false,
            photo_at: f32::NEG_INFINITY,
            dry_leashed: None,
            leash_let_go: None,
            fatal: fatal_learned(),
            tower_flights: Vec::new(),
            objective_before: None,
            checkpoint,
            reload_at: None,
            failure_due: false,
            was_dead: false,
            to_respawn: false,
            kept: 0,
            checkpoint_game_paths: Vec::new(),
            checkpoint_game: None,
            checkpoint_game_pending: false,
            checkpoint_progress: None,
            shop_items: HashMap::new(),
            last_ordered: None,
            followed: None,
            hidden_synced: false,
            reinforcements: Vec::new(),
            ai_events: Vec::new(),
            detonations: Vec::new(),
            gsf_events: Vec::new(),
            gameplay_params: Default::default(),
            holstered: Default::default(),
            hidden_towers: Default::default(),
            minigame_holds: false,
            table_holds: false,
            used_retried_at: f32::MIN,
            mounted_under: None,
            off_gun_at: f32::MIN,
            companion_damage: HashMap::new(),
            cautious: Default::default(),
            actor_moves: Vec::new(),
            armies: Default::default(),
            throw_choice: None,
            called_from: Default::default(),
            taggable: Default::default(),
            tag_now: Default::default(),
            end_of_game: false,
            damages: Vec::new(),
            impaired: HashMap::new(),
            ignore_hurt: HashMap::new(),
            progression: HashMap::new(),
            loot_chances: HashMap::new(),
            relations: HashMap::new(),
            battlefield_posts: HashMap::new(),
            combat_areas: HashMap::new(),
            idle_areas: HashMap::new(),
            search_areas: HashMap::new(),
            areas_changed: false,
            npc_damage: HashMap::new(),
            invincible: HashMap::new(),
            vehicle_explosions: Vec::new(),
            recover: Vec::new(),
            order_calls: Vec::new(),
            player_threat: false,
            body_cleanup: None,
            collision_immune: std::collections::HashSet::new(),
            unusable: HashMap::new(),
            autopilot_burning: false,
            autopilot_wrecking: false,
            last_wreck: None,
            last_fetch: None,
            ui_interaction: None,
            sweep_arrows: false,
            abandoned_at: None,
            reload_in_place: false,
            travel_asked: None,
            travel_due: None,
            autopilot_search: None,
            hunted_at: f32::MIN,
            autopilot_heal_at: 0.0,
            save_disabled: false,
            hurt_at: f32::MIN,
            fx_switched: HashMap::new(),
            lights_switched: HashMap::new(),
            alarm_sets: Vec::new(),
            health_sets: Vec::new(),
            spawned_props: Vec::new(),
            unplayed: HashMap::new(),
        }
    }
}

enum Due {
    Sound(u64),
    /// A HUD popup's time is up (`DisplayCustomUIMsg`'s timer).
    HidePopup,
}

/// The hint box's key for a HUD popup (`DisplayCustomUIMsg`: the mission
/// area's "leaving" warning), above every script's hint so it shows first.
const POPUP_HINT: u64 = u64::MAX;
/// The hint box's key for the world's out-of-bounds warning (`bounds`).
pub const BOUNDS_HINT: u64 = u64::MAX - 1;

/// A mission's card for the original HUD (`original_ui`): its title as
/// it starts, its end.
#[derive(Clone, Debug, PartialEq)]
pub enum MissionCard {
    Start { title: String },
    /// (A side quest's on the quest card.)
    Complete { title: String, quest: bool },
    Failed { text: String, quest: bool },
    /// A world event's (an outpost liberated, a radio tower taken), by the
    /// game's strings: its text, and under it a count (`%d` in the string).
    Event {
        text: u32,
        count: Option<(u32, usize)>,
    },
    /// A script's success screen, by the game's string: dropped when an
    /// event's card has just shown the same news (an outpost the player
    /// takes shows its own, with how it was taken and the count, and its
    /// flag controller then plays the taking).
    Success {
        text: u32,
    },
}

/// What the story shows on screen.
#[derive(Resource, Default)]
pub struct StoryUi {
    pub objective: Option<String>,
    /// The mission under way's name (its title as it started).
    pub mission: Option<String>,
    /// Mission cards the original HUD hasn't shown yet.
    pub cards: Vec<MissionCard>,
    /// A subtitle and how long it stays.
    pub subtitle: Option<(String, f32)>,
    /// A large centre banner (mission title, complete, failed).
    pub banner: Option<(String, f32)>,
    /// A checkpoint the story has just reached (the game is saved with it).
    pub checkpoint_reached: bool,
    /// Hint texts by id (tutorial boxes): title and text, as the game's strings
    /// have them (HTML).
    pub hints: HashMap<u64, (String, String)>,
    /// Authored checklist rows, updated and hidden individually by missions.
    pub checklist: std::collections::BTreeMap<u32, String>,
    /// Message and tutorial boxes waiting, the first one shown.
    pub boxes: std::collections::VecDeque<StoryBox>,
    /// How the last box closed: accepted, or cancelled (`false`).
    pub answered: Option<bool>,
    /// A phone call: who, incoming, and how long it has gone on.
    pub phone: Option<(String, bool, f32)>,
    pub timers: Vec<fc3_story::Timer>,
    /// Flash movies scripts play over the game (the `FlashMovie` box:
    /// `UICreatePlayer`, `UILoadMovie`, `DestroyPlayer`), for the original
    /// interface: a player's id and the movie's path id to load, or none to
    /// take the player's movie away.
    pub movies: Vec<(u64, Option<u64>)>,
}

/// A box the game stops for until the player closes it.
#[derive(Default)]
pub struct StoryBox {
    pub id: u64,
    pub title: String,
    pub body: String,
    /// Accept or cancel (else just closed).
    pub choice: bool,
    /// A localized footer supplied by a queued tutorial.
    pub prompt: Option<String>,
    /// A side quest giver's (`SideQuestBox.feu`), with its reward line.
    pub reward: Option<BoxReward>,
    /// The text as the game's strings have it (HTML: its bullets and icons,
    /// words in colour), for the original interface; blank for ours.
    pub html: String,
}

/// A side quest's reward under its description: the line's title
/// ("Reward") and the amounts as shown ("$500", "250 XP").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoxReward {
    pub title: String,
    pub amounts: [String; 2],
}

impl BoxReward {
    /// The line as one text (ours).
    pub fn line(&self) -> String {
        std::iter::once(self.title.as_str()).chain(self.amounts.iter().map(String::as_str)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ")
    }
}

/// What missions set on the player: signals ignored (jumping, sprinting
/// through a scene), a movement scale, no damage, no HUD, and the screen
/// fading to black.
#[derive(Resource)]
pub struct ScriptedPlayer {
    pub ignored: std::collections::HashSet<String>,
    pub movement: f32,
    pub god: bool,
    pub hud_hidden: bool,
    /// A line a script holds in the interaction prompt, by its string
    /// (`DisplayInteractionMessageUI`: SAM_020's "[Shoot] Detonate" on the
    /// helicopter).
    pub message: Option<u32>,
    /// The "observer" beautifiers pushed on the player: while any is, he
    /// stands still.
    pub observers: u32,
    /// How far (degrees) he may look about meanwhile, as a script wrote it
    /// (`ObserverEyeAngle`; `observer_view`).
    pub observer_angle: Option<f32>,
    /// The machete drawn as the ceremonial knife (`IsChineseSwordEquipped`:
    /// JAS_240's hallucination, `weapons::BladeSwap`).
    pub ceremonial_knife: bool,
    /// The tracking device (`weapons:FC3/GPS`, WIL_010's) in hand: drawn by
    /// a script (`tracking_device`), put away as another weapon or the
    /// camera is taken up; and where what it tracks lies
    /// (`UpdateDeviceToTrack`: a package to photograph), Bevy space.
    pub tracker_drawn: bool,
    pub tracked: Option<Vec3>,
    /// Black over the screen: (now, target, seconds to get there).
    pub fade: (f32, f32, f32),
    /// Seconds the screen has been held black (a scene lifts it; this is
    /// the fallback).
    pub black_for: f32,
    /// A script takes the player off his zip line (`RemovePawnFromZipline`:
    /// he falls), for `traversal::ride`.
    pub drop_zipline: bool,
    /// The inventory a mission put aside (`BackupInventory`).
    backup: Option<InventoryBackup>,
    /// That one came with a checkpoint, from before it: the block the
    /// checkpoint starts puts the inventory aside again as it replays, and
    /// what it holds then is what the mission gave (CIT_030's bow: the
    /// machete and the guns were lost for good).
    backup_from_save: bool,
    /// A weapon the scripts give is drawn at once (`SetAutoDraw`: F3's
    /// trial hands the player one weapon after another), and the last they
    /// gave (drawn when they ask for that after giving it).
    pub auto_draw: bool,
    last_granted: Option<usize>,
    /// The weapon in hand is drawn again for the scripts (the one they gave
    /// was already in hand).
    redraw: bool,
    /// A script put the weapon in hand away (`CAPI_Pawn.Holster`): the
    /// scripts hear it holstered.
    holstered: bool,
    /// Non-weapon inventory entries missions give and take (rock, camera).
    pub gadgets: std::collections::HashSet<String>,
    /// Weapons scripts gave by an archetype of their own (the Ink Monster
    /// fight's `BOW.citraBossFightBow`), by weapon: the story knows them by
    /// that name while they are carried.
    pub granted: HashMap<usize, String>,
    /// A script drew the camera (`CAPI_Player.DrawGadget`): it stays up
    /// until a script holsters it or the player puts it away.
    pub camera_drawn: bool,
    /// The camera is up (its view over the screen), for the scripts.
    pub camera_up: bool,
    pub animal_looting: bool,
    pub plant_looting: bool,
    /// The HUD's parts scripts have hidden (`UISendEventToPlayer` to the
    /// HUD, `HideUIElement Radar|Reticule|Ammo`, until `ShowUIElement`),
    /// lower case.
    pub hud_parts_hidden: std::collections::BTreeSet<String>,
    /// The character or vehicle whose health a script has the HUD show
    /// (`DisplayHealthBar`: an escort, HUR_040's barge, JAS_220's
    /// helicopter).
    pub health_bar: Option<HealthBar>,
    /// The player's weapon put away for a scene (`CAPI_Pawn.SetNoWeaponMode`:
    /// the narrative scenes' setup, until their cleanup).
    pub no_weapon: bool,
    /// The player's weapon out of sight, though still in hand
    /// (`CAPI_Pawn.SetWeaponVisibility`: an outpost's flag being raised).
    pub weapon_hidden: bool,
    /// Where the maps show the player while a script says (Bevy space;
    /// `OverridePlayerPosition`: BAM_020's sunken ship and the other
    /// places under the world, shown where they lie on it).
    pub map_position: Option<Vec3>,
    /// The player's field of view while a script sets it (degrees;
    /// `CAPI_Player.SetPlayerFOV`: JAS_100's car ride), and the seconds it
    /// takes to get there or back.
    pub fov: (Option<f32>, f32),
    /// The player's air as a script last set it (a share of the most), to
    /// put on once; and whether the player breathes at all
    /// (`CAPI_Player.SetOxygenLevel`: BAM_020's oxygen bottles and the
    /// drowning pirate's struggle). Without air to use he can't drown.
    pub oxygen: Option<f32>,
    pub no_drowning: bool,
    /// A stance a script put the player in (`CAPI_Pawn.SetPawnStance`:
    /// crouched or standing), and a sprint it stopped
    /// (`CAPI_Player.SetSprinting` false, the speed box's ForceWalk), for
    /// the controls to take up.
    pub stance: Option<bool>,
    pub break_sprint: bool,
}

impl ScriptedPlayer {
    /// The player's place on the maps: theirs, or where a script shows
    /// them.
    pub fn on_map(&self, t: &Transform) -> Transform {
        Transform { translation: self.map_position.unwrap_or(t.translation), ..*t }
    }
}

/// A health bar a script put up: whose, the name it shows (a string id) and
/// the health left (0 to 1).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct HealthBar {
    pub entity: u64,
    pub name: u32,
    pub fraction: f32,
}

struct InventoryBackup {
    slots: Vec<crate::weapons::WeaponSlot>,
    current: usize,
    explosives: [u32; 4],
    gadgets: std::collections::HashSet<String>,
}

impl Default for ScriptedPlayer {
    fn default() -> Self {
        ScriptedPlayer {
            ignored: Default::default(),
            movement: 1.0,
            god: false,
            hud_hidden: false,
            message: None,
            observers: 0,
            observer_angle: None,
            ceremonial_knife: false,
            tracker_drawn: false,
            tracked: None,
            fade: (0.0, 0.0, 0.0),
            black_for: 0.0,
            drop_zipline: false,
            backup: None,
            backup_from_save: false,
            auto_draw: false,
            last_granted: None,
            redraw: false,
            holstered: false,
            gadgets: ["gadgets:FC3/Rock".into(), "gadgets:Equipped/Tablet".into()].into_iter().collect(),
            granted: HashMap::new(),
            animal_looting: true, plant_looting: true, camera_drawn: false, camera_up: false,
            hud_parts_hidden: Default::default(),
            health_bar: None,
            no_weapon: false,
            weapon_hidden: false,
            map_position: None,
            fov: (None, 0.0),
            oxygen: None,
            no_drowning: false,
            stance: None,
            break_sprint: false,
        }
    }
}

/// The share of other characters' gunfire scripts let characters take, and
/// who they make invincible.
#[allow(clippy::type_complexity)]
fn apply_damage_rates(
    host: Option<NonSend<StoryHost>>,
    actors: Query<(Entity, &crate::story_actors::StoryActor, Option<&crate::combat::NpcDamageRate>)>,
    mut spared: Query<(Entity, Option<&crate::story_actors::StoryActor>, Has<Player>, Option<&mut crate::combat::Invincible>), Or<(With<crate::story_actors::StoryActor>, With<Player>)>>,
    immune: Query<(Entity, &crate::story_actors::StoryActor, Has<crate::vehicles::ImmuneToCollisions>)>,
    dealing: Query<(Entity, &crate::story_actors::StoryActor, Option<&crate::combat::DamageDealt>)>,
    mut commands: Commands,
    mut guards: Query<(&crate::story_actors::StoryActor, &mut crate::npc::Npc)>,
) {
    let Some(host) = host else { return };
    for (actor, mut npc) in &mut guards {
        let cautious = host.cautious.contains(&actor.id);
        if npc.cautious != cautious {
            npc.cautious = cautious;
        }
    }
    for (e, actor, dealt) in &dealing {
        match (host.companion_damage.get(&actor.id), dealt) {
            (Some(&share), Some(d)) if d.0 != share => {
                commands.entity(e).insert(crate::combat::DamageDealt(share));
            }
            (Some(&share), None) => {
                commands.entity(e).insert(crate::combat::DamageDealt(share));
            }
            (None, Some(_)) => {
                commands.entity(e).remove::<crate::combat::DamageDealt>();
            }
            _ => {}
        }
    }
    for (e, actor, rammed) in &immune {
        let want = host.collision_immune.contains(&actor.id);
        if want && !rammed {
            commands.entity(e).insert(crate::vehicles::ImmuneToCollisions);
        } else if !want && rammed {
            commands.entity(e).remove::<crate::vehicles::ImmuneToCollisions>();
        }
    }
    for (e, actor, is_player, inv) in &mut spared {
        let id = if is_player { fc3_story::PLAYER } else { actor.map_or(u64::MAX, |a| a.id) };
        let held = host.invincible.get(&id).copied().unwrap_or(false);
        match inv {
            Some(mut i) if i.scripted != held => i.scripted = held,
            None if held => {
                commands.entity(e).insert(crate::combat::Invincible { scripted: true, ..default() });
            }
            _ => {}
        }
    }
    for (e, actor, rate) in &actors {
        if host.npc_damage.is_empty() && rate.is_none() {
            continue;
        }
        let want = host.npc_damage.get(&actor.id).filter(|(_, on)| *on).map(|(l, _)| crate::combat::NpcDamageRate::of_level(*l));
        if want.as_ref() != rate {
            match want {
                Some(r) => commands.entity(e).insert(r),
                None => commands.entity(e).remove::<crate::combat::NpcDamageRate>(),
            };
        }
    }
}

/// The ambience a script plays in place of the place's (a boss fight's),
/// and the sea where a script has moved it.
fn scripted_ambience(
    host: Option<NonSend<StoryHost>>,
    regions: Option<ResMut<crate::sound::SoundRegions>>,
    unusable: Option<ResMut<crate::traversal::Unusable>>,
) {
    let Some(host) = host else { return };
    let sea = host.story.ocean_level().unwrap_or(crate::sky::SEA_LEVEL);
    if crate::water::ocean_level() != sea {
        crate::water::set_ocean_level(sea);
    }
    // (And the usable things scripts made unusable, for the zip lines.)
    if let Some(mut unusable) = unusable {
        if unusable.0 != host.unusable {
            unusable.0 = host.unusable.clone();
        }
    }
    let Some(mut regions) = regions else { return };
    let forced = host.story.ambience_override().and_then(|i| u8::try_from(i).ok());
    if regions.forced != forced {
        debug!("story: ambience of sound region {forced:?}");
        regions.forced = forced;
    }
}

/// The stance and sprint scripts set go to the controls (held there until
/// the player changes them himself).
fn scripted_controls(mut scripted: ResMut<ScriptedPlayer>, mut actions: ResMut<crate::controls::ActionState>) {
    if let Some(crouch) = scripted.stance.take() {
        actions.script_stance(crouch);
    }
    if std::mem::take(&mut scripted.break_sprint) {
        actions.break_sprint();
    }
}

/// The world sectors of the mission zones being played: the world's own
/// enemies and outposts keep out of them while a mission runs there.
#[derive(Resource, Default)]
pub struct MissionArea {
    pub sectors: std::collections::HashSet<u32>,
}

impl MissionArea {
    /// Whether a point (Bevy space) is in a mission zone being played.
    pub fn contains(&self, at: Vec3) -> bool {
        if self.sectors.is_empty() {
            return false;
        }
        let d = to_dunia(at);
        self.sectors.contains(&fc3_formats::terrain::SectorCoord::containing(d[0], d[1]).id())
    }
}

/// Story entities scripts have hidden or removed: their placed objects and
/// characters aren't shown.
#[derive(Resource, Default)]
pub struct HiddenEntities(pub std::collections::HashSet<u64>);


/// Shows and hides placed objects and characters as the scripts ask (when
/// that changes, and as they come into the world).
#[allow(clippy::type_complexity)]
fn hide_entities(
    hidden: Res<HiddenEntities>,
    binds: Res<crate::binds::Binds>,
    mut props: Query<(Ref<crate::objects::PlacedId>, &mut Visibility), Without<crate::story_actors::StoryActor>>,
    mut actors: Query<(Ref<crate::story_actors::StoryActor>, &mut Visibility)>,
) {
    let all = hidden.is_changed() || binds.is_changed();
    for (id, mut vis) in &mut props {
        if all || id.is_added() {
            // (Nor what is in the player's hands: the arms' own shows.)
            let want = if hidden.0.contains(&id.0) || binds.in_players_hands(id.0) { Visibility::Hidden } else { Visibility::Inherited };
            vis.set_if_neq(want);
        }
    }
    for (a, mut vis) in &mut actors {
        if all || a.is_added() {
            let want = if hidden.0.contains(&a.id) { Visibility::Hidden } else { Visibility::Visible };
            vis.set_if_neq(want);
        }
    }
}

/// The mission's objective markers (Bevy space), shown on screen.
#[derive(Resource, Default)]
pub struct ObjectiveMarkers(pub Vec<Vec3>);

/// The markers the HUD shows in the world: those whose kind shows there
/// (`map_objectives`' `DisplayOnHUD`: a mission's or quest's objective, a
/// giver, an activity; not a shop, a safe house or a collectible), most
/// important first, each with how near it must be to show and the clip its
/// indicator plays (`ObjectiveIndicator.feu`'s frame labels).
#[derive(Resource, Default)]
pub struct HudMarkers(pub Vec<HudMarker>);

#[derive(Clone, Debug, PartialEq)]
pub struct HudMarker {
    pub at: Vec3,
    /// The indicator's clip: `ObjectiveMarker`, `HuntingIndicator`, ...
    pub label: String,
    /// How near (m) it shows (0: however far).
    pub within: f32,
    pub priority: u32,
}

impl HudMarker {
    /// An objective's own marker (the others are givers' and places'
    /// icons): held at the screen's edge when off it.
    pub fn objective(&self) -> bool {
        self.label == "ObjectiveMarker"
    }
}

fn hud_markers(
    host: Option<NonSend<StoryHost>>,
    info: Option<Res<CacheInfo>>,
    mut kinds: Local<Option<HashMap<u64, fc3_formats::map_objectives::MapObjectiveType>>>,
    mut out: ResMut<HudMarkers>,
) {
    let (Some(host), Some(info)) = (host, info) else { return };
    let kinds = kinds.get_or_insert_with(|| {
        let text = std::fs::read_to_string(info.root.join(fc3_formats::map_objectives::MAP_OBJECTIVES_REL)).unwrap_or_default();
        let table = fc3_formats::map_objectives::from_text(&text).unwrap_or_else(|e| {
            warn!("map markers' kinds: {e:#} (convert the game again)");
            Vec::new()
        });
        table.into_iter().map(|t| (t.key, t)).collect()
    });
    let data = host.story.data();
    let mut now: Vec<HudMarker> = host
        .story
        .objective_markers_shown()
        .into_iter()
        .filter_map(|(id, p, sub)| {
            let marker = data.markers.get(&id);
            match marker.and_then(|m| kinds.get(&m.kind)) {
                Some(kind) if !kind.on_hud => None,
                Some(kind) => {
                    let sub_id = marker.map_or(0, |m| m.sub_kind);
                    Some(HudMarker { at: to_bevy(p), label: kind.label_for(sub_id, &sub).to_string(), within: kind.hud_within, priority: kind.priority_for(sub_id) })
                }
                // (Of no kind we know, or the kinds not converted: an objective.)
                None => Some(HudMarker { at: to_bevy(p), label: if sub.eq_ignore_ascii_case("ThrowRock") { sub } else { "ObjectiveMarker".into() }, within: 0.0, priority: 0 }),
            }
        })
        .collect();
    now.sort_by_key(|m| m.priority);
    if out.0.len() != now.len() && std::env::var_os("FC3_STORY_WAIT_DEBUG").is_some() {
        let shown: Vec<String> = host
            .story
            .objective_markers_shown()
            .into_iter()
            .map(|(id, _, sub)| {
                let kind = data.markers.get(&id).map(|m| kinds.get(&m.kind).map_or_else(|| format!("{:#x}", m.kind), |k| k.name.clone()));
                format!("{} {kind:?} {sub}", data.name_of(id).unwrap_or("?"))
            })
            .collect();
        info!("story: {} markers shown in the world of {}: {shown:?}", now.len(), shown.len());
    }
    if out.0 != now {
        out.0 = now;
    }
}

#[derive(Component)]
struct MarkerIcon;

/// Objective markers: a diamond and the distance, held at the screen's edge
/// when off screen; none while a scene holds the view or the HUD is off.
fn draw_markers(
    markers: Res<HudMarkers>,
    scripted: Res<ScriptedPlayer>,
    cinema: Res<crate::cinema::Cinema>,
    cameras: Query<(&Camera, &GlobalTransform), With<crate::player::PlayerCamera>>,
    icons: Query<Entity, With<MarkerIcon>>,
    mut commands: Commands,
    (scale, minigame, races, trials): (Res<UiScale>, Option<Res<crate::hud::Minigame>>, Option<Res<crate::races::Races>>, Option<Res<crate::trials::Trials>>),
    original: Res<crate::hud::OriginalHud>,
) {
    for e in &icons {
        commands.entity(e).despawn();
    }
    // (The original HUD shows them its own way: `original_ui::drive_indicators`.)
    if original.0 {
        return;
    }
    // (A race's next gate with them; while a race holds the player, the gate
    // alone.)
    let racing = races.as_ref().is_some_and(|r| r.holds_player()) || trials.is_some_and(|t| t.holds_player());
    let Ok((cam, cam_t)) = cameras.single() else { return };
    // (Each as near as its kind shows; a giver's or a place's off screen
    // not at all.)
    let near = |m: &&HudMarker| m.within <= 0.0 || m.at.distance(cam_t.translation()) <= m.within;
    let all: Vec<(Vec3, bool)> =
        markers.0.iter().filter(near).map(|m| (m.at, m.objective())).filter(|_| !racing).chain(races.and_then(|r| r.marker).map(|m| (m, true))).collect();
    if all.is_empty() || scripted.hud_hidden || cinema.view.is_some() || minigame.is_some_and(|m| m.holds_player()) {
        if !markers.0.is_empty() {
            trace!("markers hidden: hud {} scene view {}", scripted.hud_hidden, cinema.view.is_some());
        }
        return;
    }
    let Some(size) = cam.logical_viewport_size() else { return };
    let size = crate::ui_nav::viewport_to_ui(size, scale.0);
    // Off screen markers sit on a frame inside the compass and the HUD.
    let (lo, hi) = (Vec2::new(40.0, 90.0), size - Vec2::new(40.0, 150.0));
    let mid = (lo + hi) * 0.5;
    let view = cam_t.affine().inverse();
    for &(at, edge) in &all {
        let to = at - cam_t.translation();
        let local = view.transform_point3(at);
        let seen = cam.world_to_viewport(cam_t, at).ok().map(|p| crate::ui_nav::viewport_to_ui(p, scale.0))
            .filter(|p| local.z < 0.0 && p.cmpge(lo).all() && p.cmple(hi).all());
        if seen.is_none() && !edge {
            continue;
        }
        let px = seen.unwrap_or_else(|| {
            // Toward it from the middle, out to the frame (behind: its side).
            let mut d = Vec2::new(local.x, -local.y);
            if local.z > 0.0 {
                d.y = d.y.max(0.0);
            }
            if d.length_squared() < 1e-6 {
                d = Vec2::Y;
            }
            let half = (hi - lo) * 0.5;
            let k = (half.x / d.x.abs().max(1e-6)).min(half.y / d.y.abs().max(1e-6));
            mid + d * k
        });
        let metres = to.length();
        commands.spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(px.x - 8.0),
                top: Val::Px(px.y - 8.0),
                width: Val::Px(16.0),
                height: Val::Px(16.0),
                ..default()
            },
            BackgroundColor(Color::srgba(1.0, 0.82, 0.25, 0.9)),
            UiTransform::from_rotation(Rot2::degrees(45.0)),
            MarkerIcon,
            crate::hud::HudElement,
        ));
        commands.spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(px.x - 30.0),
                top: Val::Px(px.y + 12.0),
                width: Val::Px(60.0),
                justify_content: JustifyContent::Center,
                ..default()
            },
            children![(
                Text::new(format!("{metres:.0}m")),
                TextFont { font_size: bevy::text::FontSize::Px(14.0), ..default() },
                TextColor(Color::srgba(1.0, 0.9, 0.6, 0.9))
            )],
            MarkerIcon,
            crate::hud::HudElement,
        ));
    }
}

/// A weapon by a script's archetype name (`weapons:FC3/machete`): the
/// game's weapon whose name or model folder it is.
pub(crate) fn weapon_def(inv: &crate::weapons::Inventory, archetype: &str, data: &fc3_story::data::StoryData) -> Option<usize> {
    let short = archetype.rsplit(['/', ':']).next().unwrap_or(archetype).to_ascii_lowercase();
    let in_folder = |folder: &str| inv.defs.iter().position(|d| d.model.split('\\').next().is_some_and(|f| f.eq_ignore_ascii_case(folder)));
    if let Some(def) = inv.defs.iter().position(|d| d.name.to_ascii_lowercase() == short).or_else(|| in_folder(&short)) {
        return Some(def);
    }
    // By its family (`LPO-50` of `LPO-50.LPO-50_NPC`): the folder of the
    // model the game's weapons of that family draw (or the family's own
    // folder: the Ink Monster fight's `BOW.citraBossFightBow`).
    let family = short.split('.').next().filter(|f| !f.is_empty())?;
    if let Some(def) = in_folder(family) {
        return Some(def);
    }
    // (Or its model's own name, letters and digits alike: JAS_130's
    // `GM-94`, ours the `GL-94` drawn by `gm94grenadelauncher\gm94.xbg`.)
    let plain = |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    let want = plain(family);
    if let Some(def) = inv.defs.iter().position(|d| d.model.rsplit('\\').next().and_then(|f| f.split('.').next()).is_some_and(|stem| plain(stem) == want)) {
        return Some(def);
    }
    data.entities.values().filter(|e| e.has("CFCXWeapon") && e.name.to_ascii_lowercase().contains(family)).find_map(|e| {
        let mut folder = None;
        e.component("CGraphicComponent")?.walk(&mut |o, _| {
            if folder.is_none() {
                folder = o.str_h(0x3182_766C).filter(|m| m.to_ascii_lowercase().ends_with(".xbg")).and_then(|m| m.rsplit('\\').nth(1).map(str::to_string));
            }
        });
        in_folder(&folder?)
    })
}

impl ScriptedPlayer {
    pub fn has_gadget(&self, archetype: &str) -> bool {
        self.gadgets.iter().any(|g| g.eq_ignore_ascii_case(archetype))
    }

    pub fn has_camera(&self) -> bool {
        self.gadgets.iter().any(|g| camera_gadget(g))
    }

    /// The camera the player carries, as the scripts name it.
    fn camera(&self) -> Option<&String> {
        self.gadgets.iter().filter(|g| camera_gadget(g)).min()
    }

    fn backup_inventory(&mut self, inv: &crate::weapons::Inventory) {
        if std::mem::take(&mut self.backup_from_save) && self.backup.is_some() {
            return;
        }
        self.backup = Some(InventoryBackup {
            slots: inv.slots.clone(), current: inv.current,
            explosives: [inv.grenades, inv.molotovs, inv.c4, inv.mines],
            gadgets: self.gadgets.clone(),
        });
    }

    /// The inventory put aside, as a checkpoint keeps it.
    pub(crate) fn saved_backup(&self, inv: &crate::weapons::Inventory) -> Option<crate::save::SavedBackup> {
        let b = self.backup.as_ref()?;
        let name = |s: &crate::weapons::WeaponSlot| inv.defs.get(s.def).map(|d| d.name.to_string());
        let mut gadgets: Vec<String> = b.gadgets.iter().cloned().collect();
        gadgets.sort();
        Some(crate::save::SavedBackup {
            current: b.slots.get(b.current).and_then(name).unwrap_or_default(),
            weapons: b.slots.iter().filter_map(|s| Some((name(s)?, s.mag, s.reserve))).collect(),
            explosives: b.explosives,
            gadgets,
        })
    }

    /// The inventory put aside as a checkpoint kept it (none: nothing put
    /// aside).
    pub(crate) fn load_backup(&mut self, inv: &crate::weapons::Inventory, saved: Option<&crate::save::SavedBackup>) {
        self.backup = saved.map(|b| {
            let slots: Vec<crate::weapons::WeaponSlot> = b
                .weapons
                .iter()
                .filter_map(|(name, mag, reserve)| Some(crate::weapons::WeaponSlot { def: inv.defs.iter().position(|d| d.name == name)?, mag: *mag, reserve: *reserve }))
                .collect();
            let current = slots.iter().position(|s| inv.defs[s.def].name == b.current).unwrap_or(0);
            InventoryBackup { slots, current, explosives: b.explosives, gadgets: b.gadgets.iter().cloned().collect() }
        });
        self.backup_from_save = self.backup.is_some();
    }

    fn restore_inventory(&mut self, inv: &mut crate::weapons::Inventory) {
        self.backup_from_save = false;
        let Some(backup) = self.backup.take() else { return };
        inv.slots = backup.slots;
        inv.current = backup.current;
        (inv.grenades, inv.molotovs, inv.c4, inv.mines) = (
            backup.explosives[0], backup.explosives[1], backup.explosives[2], backup.explosives[3],
        );
        self.gadgets = backup.gadgets;
        crate::weapons::settle_unarmed(inv);
    }
}

fn camera_gadget(archetype: &str) -> bool {
    ["gadgets:Equipped/Tablet", "gadgets:Equipped/Binoculars"].iter().any(|g| archetype.eq_ignore_ascii_case(g))
}

/// Inventory entries as the original scripts name them. Empty hands are not
/// a weapon, and the currently held entry uses the same name as the list.
fn story_weapons(
    defs: &[crate::weapons::WeaponDef],
    slots: &[crate::weapons::WeaponSlot],
    current: usize,
    shop: &HashMap<String, (String, u32)>,
    granted: &HashMap<usize, String>,
) -> (Vec<fc3_story::Item>, Option<String>) {
    use crate::weapons::{WeaponClass as W, UNARMED};
    let mut items = Vec::new();
    let mut held = None;
    for (i, slot) in slots.iter().enumerate() {
        let Some(def) = defs.get(slot.def).filter(|d| d.name != UNARMED) else { continue };
        let name = granted
            .get(&slot.def)
            .or_else(|| shop.get(&def.model_path()).map(|(a, _)| a))
            .cloned()
            .unwrap_or_else(|| format!("weapons:FC3/{}", def.model.split('\\').next().unwrap_or(def.name)));
        let category = match def.class {
            W::Melee => "melee", W::Pistol => "handgun", W::Smg => "smg",
            W::Rifle => "assault", W::Shotgun => "shotgun", W::Sniper => "sniper",
            W::Lmg | W::Mounted => "lmg", W::Launcher => "rpg", W::Bow => "bow",
            W::Flamethrower => "flamethrower", W::GrenadeLauncher => "grenadelauncher",
        };
        if i == current {
            held = Some(name.clone());
        }
        items.push(fc3_story::Item { name, class: category.into(), category: category.into(), count: 1 });
    }
    (items, held)
}

/// The story's texts carry the game's UI markup (`<br>`, `<font>`, images).
pub fn plain(text: &str) -> String {
    let text = text.replace("<br>", "\n").replace("<BR>", "\n");
    let mut out = String::new();
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Replaces action placeholders with the current device's bound controls;
/// unfamiliar bracketed text (including subtitles) is kept verbatim.
pub(crate) fn prompt_text(text: &str, actions: &crate::controls::ActionState, settings: &crate::settings::Settings) -> String {
    let mut rest = text;
    let mut out = String::new();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let Some(close) = rest.find(']') else { break };
        use crate::controls::Action;
        // (Several keys for one: walking, steering, a zip line's speed.)
        let keys = |list: &[Action]| list.iter().map(|a| format!("[{}]", actions.label(*a, settings))).collect::<Vec<_>>().join("/");
        let several = match rest[1..close].to_ascii_lowercase().as_str() {
            "move" => Some(if actions.gamepad_active { "[Left stick]".to_string() } else { keys(&[Action::Forward, Action::Left, Action::Back, Action::Right]) }),
            "steer" => Some(if actions.gamepad_active { "[Left stick]".to_string() } else { keys(&[Action::Left, Action::Right]) }),
            "zipspeed" => Some(if actions.gamepad_active { "[Left stick]".to_string() } else { keys(&[Action::Forward, Action::Back]) }),
            "look" => Some(if actions.gamepad_active { "[Right stick]" } else { "[Mouse]" }.to_string()),
            "start" => Some(if actions.gamepad_active { "[Start]" } else { "[Esc]" }.to_string()),
            _ => None,
        };
        if let Some(text) = several {
            out.push_str(&text);
        } else if let Some(action) = Action::from_prompt(&rest[1..close]) {
            out.push_str(&format!("[{}]", actions.label(action, settings)));
        } else if rest[1..close].eq_ignore_ascii_case("MapFastTravel") {
            out.push_str(if actions.gamepad_active { "[A]" } else { "[LMB]" });
        } else if rest[1..close].eq_ignore_ascii_case("WeaponWheelSelect") {
            out.push_str(if actions.gamepad_active { "[Right stick]" } else { "[Mouse]" });
        } else {
            out.push_str(&rest[..=close]);
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn timer_text(timer: &fc3_story::Timer) -> String {
    if !timer.append_time && !timer.label.is_empty() {
        return plain(&timer.label);
    }
    let value = timer.seconds.max(0.0);
    let seconds = if timer.increasing { value.floor() } else { value.ceil() } as u64;
    let time = if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    };
    let label = plain(&timer.label);
    if label.is_empty() { time } else { format!("{label}  {time}") }
}

/// Opens the story from the cache, from a save when given one.
/// The story opened, from a save or new; `ids_from`, the last id the story it
/// replaces gave out (0 for the session's first), for its own to go on past.
/// With `like`, the story it replaces, that one's scripts and data are used
/// again: reading them from the cache held a reload up for seconds.
fn open_story(root: &std::path::Path, save: Option<&fc3_story::save::StorySave>, ids_from: u64, like: Option<&Story>) -> Option<Story> {
    let mut story = match like.map_or_else(|| Story::open(root), Story::reopened) {
        Ok(s) => s,
        Err(e) => {
            warn!("the story could not start: {e:#} (convert the game again to include it)");
            return None;
        }
    };
    story.continue_ids(ids_from);
    if let Ok(p) = std::env::var("FC3_STORY_TRACE") {
        let _ = story.domino().trace_calls(&p);
    }
    match save {
        Some(s) => story.boot_saved(s),
        None => story.boot(),
    }
    Some(story)
}

/// Starts the story with the game (once, when asked for): from its save
/// when the session continues one.
/// No story runs in this game (a free-roam one, or a test at a place): what
/// needs the story's entity table reads it for itself.
#[derive(Resource)]
pub struct NoStory;

fn start_story(world: &mut World, mut tried: Local<bool>) {
    if *tried {
        return;
    }
    *tried = true;
    let wanted = match std::env::var("FC3_STORY").as_deref() {
        Ok("0") | Ok("false") => false,
        Ok(_) => true,
        // (Tests at a place, or of something else, go without.)
        Err(_) => {
            world.get_resource::<crate::settings::Settings>().is_none_or(|s| s.story)
                && world.get_resource::<crate::Args>().is_none_or(|a| !a.placed && !a.scripted_test())
        }
    };
    if !wanted {
        world.insert_resource(NoStory);
        return;
    }
    let Some(root) = world.get_resource::<CacheInfo>().map(|c| c.root.clone()) else { return };
    let continued = world.get_resource::<crate::save::SaveContinued>().is_some_and(|c| c.0);
    // FC3_STORY_LOAD=<file> (tests): from a kept checkpoint (see
    // FC3_STORY_CHECKPOINTS), at its respawn point (unless `--pos` places
    // the player: an outpost to take, from the story as it stands).
    let test_load = std::env::var("FC3_STORY_LOAD").ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| fc3_story::save::StorySave::from_text(&t));
    let to_respawn = test_load.is_some() && world.get_resource::<crate::Args>().is_none_or(|a| !a.placed);
    let saved = test_load.or_else(|| {
        world
            .get_resource::<crate::save::SaveSlot>()
            .and_then(|s| s.story_path())
            .filter(|_| continued)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| fc3_story::save::StorySave::from_text(&t))
    });
    // A save from free roam goes on without the story.
    if continued && saved.is_none() && !to_respawn {
        info!("story: the save has no story progress; free roam");
        return;
    }
    let started = std::time::Instant::now();
    let Some(story) = open_story(&root, saved.as_ref(), 0, None) else { return };
    if let Some(mut menu) = world.get_resource_mut::<crate::progression::PauseMenu>() {
        let previous = std::mem::replace(&mut *menu, crate::progression::PauseMenu::from_story(&story));
        if continued {
            menu.tutorial = previous.tutorial;
            menu.tutorial_completed = previous.tutorial_completed;
        }
    }
    if saved.is_none() && !continued {
        // The campaign begins empty-handed; the free-roam starter medical
        // supplies are not a story reward. Continued inventories are untouched.
        for mut stats in world.query_filtered::<&mut crate::combat::PlayerStats, With<Player>>().iter_mut(world) {
            stats.medkits = 0;
        }
    }
    info!("story started in {:.1}s{}", started.elapsed().as_secs_f32(), if saved.is_some() { " from its save" } else { "" });
    // Its completed missions open abilities in the skill tree.
    let done: Vec<String> = story.missions().iter().filter(|m| m.1 == "Completed").map(|m| m.0.to_ascii_lowercase()).collect();
    if let Some(mut progress) = world.get_resource_mut::<crate::progression::Progress>() {
        progress.story = true;
        progress.missions.extend(done);
    }
    let mut host = StoryHost::new(story, saved);
    // Continue runs before this host exists during startup. Retain its paired
    // inventory here too, so death before the next checkpoint can roll back.
    if continued {
        host.checkpoint_game = world.get_resource::<crate::save::SaveSlot>().and_then(|s| s.existing.clone());
    }
    host.to_respawn = to_respawn;
    host.shop_items = std::fs::read_to_string(root.join(fc3_formats::story::SHOP_ITEMS_REL))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?.to_string(), (it.next()?.to_string(), it.next()?.parse().ok()?)))
        })
        .collect();
    // The old model-name lookup includes menu and signature prototypes that
    // share a model. Prefer the shopping database's actual base item identity.
    if let Some(catalog) = world.get_resource::<crate::progression::ShopCatalog>() {
        for weapon in catalog.0.iter().filter(|w| w.is_base()) {
            host.shop_items.insert(weapon.model.clone(), (weapon.archetype.clone(), weapon.name_id));
        }
    }
    world.insert_non_send(host);
}

#[allow(clippy::too_many_arguments)]
fn run_story(
    host: Option<NonSendMut<StoryHost>>,
    time: Res<Time>,
    mut ui: ResMut<StoryUi>,
    mut layers: ResMut<MissionLayers>,
    mut hud: ResMut<crate::hud::HudState>,
    (mut players, mut stats, perks, mount, state, actor_health, mut pawn_fx, mut shimmers, mut light_switches): (
        Query<(&mut Transform, &mut Player, Option<&mut crate::combat::Health>)>,
        Query<&mut crate::combat::PlayerStats, With<Player>>,
        Res<crate::progression::Perks>,
        Res<crate::traversal::Mount>,
        Res<State<GameState>>,
        Query<(&crate::story_actors::StoryActor, &crate::combat::Health), Without<Player>>,
        ResMut<crate::pawn_fx::PawnFx>,
        ResMut<crate::shimmer::Shimmers>,
        ResMut<crate::light_switch::LightSwitches>,
    ),
    mut sfx: MessageWriter<crate::sound::PlaySfx>,
    actors: Query<(&crate::story_actors::StoryActor, &Transform, Option<&crate::npc::Npc>), Without<Player>>,
    mut orders: ResMut<crate::story_actors::ActorOrders>,
    mut scripted: ResMut<ScriptedPlayer>,
    (mut inventory, mut clock, catalog, mut shop_override, mut pause_menu, mut next, mut menu_events): (
        Query<&mut crate::weapons::Inventory, With<Player>>, ResMut<crate::sky::TimeOfDay>,
        Res<crate::progression::ShopCatalog>, ResMut<crate::progression::ShopOverride>,
        ResMut<crate::progression::PauseMenu>, ResMut<NextState<GameState>>, ResMut<StoryMenuEvents>,
    ),
    (mut area, mut cinema, mut placements, original_hud, mut mixings, zones, bounds): (
        ResMut<MissionArea>,
        ResMut<crate::cinema::Cinema>,
        ResMut<EntityPlacements>,
        Res<crate::hud::OriginalHud>,
        ResMut<crate::mixer::Mixings>,
        Res<crate::bounds::Zones>,
        Res<crate::bounds::Bounds>,
    ),
    (actions, mut markers, heights, mut voices, driving, vehicle_views, mut seat_requests, mut vehicle_paths, mut drive, guns, helis, spatial): (
        Res<crate::controls::ActionState>,
        ResMut<ObjectiveMarkers>,
        Res<crate::terrain::Heightfield>,
        ResMut<crate::faces::Voices>,
        Res<crate::vehicles::Driving>,
        Query<(Entity, &crate::vehicles::Vehicle, &Transform, Option<&crate::combat::Health>), Without<Player>>,
        ResMut<crate::vehicles::StorySeatRequests>,
        ResMut<crate::vehicle_paths::StoryVehiclePaths>,
        ResMut<crate::vehicles::AutopilotDrive>,
        Query<&crate::turrets::Turret>,
        Query<(&crate::story_helis::Heli, &Transform, &crate::combat::Health), Without<Player>>,
        avian3d::prelude::SpatialQuery,
    ),
    (info, slot, fov, mut bought, mut towers, ways, mut looted, loot_catalog, mut crafted, mut crafting, mut target_markers, mut ignitions): (
        Res<CacheInfo>,
        Res<crate::save::SaveSlot>,
        Res<crate::settings::Settings>,
        ResMut<StoryPurchases>,
        MessageReader<crate::traversal::TowerTaken>,
        Res<crate::traversal::Ways>,
        ResMut<StoryLoot>,
        Res<crate::progression::LootCatalog>,
        ResMut<StoryCrafts>,
        ResMut<crate::crafting::CraftCatalog>,
        ResMut<crate::staged_fire::TargetMarkers>,
        ResMut<crate::burning::ScriptIgnitions>,
    ),
    (checkpoint_actors, mut commands_out, mut hidden, tagged, mut tattoo, mut shakes): (
        Query<Entity, Or<(With<crate::story_actors::StoryActor>, With<crate::wildlife::WildAnimal>)>>, Commands, ResMut<HiddenEntities>,
        Query<&crate::story_actors::StoryActor, With<crate::stealth::Tagged>>,
        ResMut<crate::tattoo::TattooShown>,
        MessageWriter<crate::shake::Shake>,
    ),
    (
        mut xp_gain,
        mut progress,
        mut music,
        mut rock_test,
        mut videos,
        mut qtes,
        mut vines,
        mut postfx,
        mut pawn_anims,
        mut action_maps,
        mut breaks,
        mut trees,
        mut doors,
        mut stims,
        (
            mut sniping,
            mut boss_fight,
            mut binds,
            mut unlimited_ammo,
            mut intoxication,
            mut prompts,
            mut chopper,
            mut car_chase,
            mut gallery,
            (poker, minigame, mut races, mut trials, outposts, mut scripted_map, mut fp, mut glows, startled, mut metas, mut world_state),
            detection,
            mut env_overrides,
            (mut fires, mut burnable, mut sticky, mut alarms, mut boosts),
            (mut arrivals, mut flights, mut story_rides, flown),
        ),
    ): (
        MessageWriter<crate::progression::XpGain>,
        ResMut<crate::progression::Progress>,
        ResMut<crate::music::Music>,
        Option<ResMut<crate::stealth::RockAimTest>>,
        ResMut<crate::video::Videos>,
        ResMut<crate::qte::Qtes>,
        ResMut<crate::vine::Vines>,
        ResMut<crate::post_effects::PostFx>,
        ResMut<crate::pawn_anims::PawnAnims>,
        ResMut<crate::controls::ScriptActionMaps>,
        ResMut<crate::breakables::Breaks>,
        ResMut<crate::tree_growth::TreeGrowth>,
        ResMut<crate::doors::Doors>,
        ResMut<crate::stims::Stims>,
        (
            ResMut<crate::sniping::Sniping>,
            ResMut<crate::boss_fight::BossFight>,
            ResMut<crate::binds::Binds>,
            ResMut<crate::weapons::UnlimitedAmmo>,
            ResMut<crate::intoxication::Intoxication>,
            ResMut<crate::input_prompts::InputPrompts>,
            ResMut<crate::chopper_fight::ChopperFight>,
            ResMut<crate::car_chase::CarChase>,
            ResMut<crate::shooting_gallery::Gallery>,
            (
                Res<crate::poker::PokerTable>,
                Res<crate::hud::Minigame>,
                ResMut<crate::races::Races>,
                ResMut<crate::trials::Trials>,
                Res<crate::outposts::Outposts>,
                ResMut<crate::map::ScriptedMap>,
                ResMut<crate::fp::FpState>,
                ResMut<crate::unlit_effects::GlowBlends>,
                Res<crate::story_actors::Startled>,
                ResMut<crate::story_actors::MetaCharacters>,
                ResMut<crate::pickups::WorldState>,
            ),
            Res<crate::stealth::Detection>,
            ResMut<crate::sky::EnvOverrides>,
            (
                ResMut<crate::fire::Fires>,
                ResMut<crate::fire::Regions>,
                ResMut<crate::sticky_fire::Burning>,
                ResMut<crate::story_alarms::StoryAlarms>,
                ResMut<crate::syringes::Boosts>,
            ),
            (
                ResMut<crate::story_actors::Arrivals>,
                ResMut<crate::story_helis::Flights>,
                ResMut<crate::story_rides::Rides>,
                Query<Entity, With<crate::story_helis::Heli>>,
            ),
        ),
    ),
) {
    let _slow = crate::story::Slow::new("run_story");
    // (Not a run condition: those may run off the main thread.)
    let Some(mut host) = host else { return };
    let now = time.elapsed_secs();
    let gameplay = *state.get() == GameState::Playing;
    let dt = if gameplay { time.delta_secs().min(0.1) } else { 0.0 };
    let host = &mut *host;
    // Host work that came due.
    host.due.sort_by(|a, b| a.0.total_cmp(&b.0));
    while host.due.first().is_some_and(|d| d.0 <= now) {
        match host.due.remove(0).1 {
            Due::Sound(id) => host.story.sound_finished(id),
            Due::HidePopup => {
                ui.hints.remove(&POPUP_HINT);
            }
        }
    }
    // Screen effects started and ended, for the scripts that listen
    // (`PostFxListener`).
    for (start, id) in postfx.take_events() {
        let event = if start { "DominoEvent_FxStart" } else { "DominoEvent_FxStop" };
        if host.story.awaits_event(fc3_story::PLAYER, event) {
            host.story.entity_event(fc3_story::PLAYER, event, vec![fc3_story::Arg::Num(id as f64)]);
        }
    }
    let Ok((mut t, mut p, mut health)) = players.single_mut() else { return };
    let mut heal = false;
    host.scene_in_block |= cinema.view.is_some();
    // Dying in a mission takes the player back to its last checkpoint.
    if std::mem::take(&mut host.to_respawn) {
        let data = host.story.data();
        if let Some(sp) = host.story.respawn_point().and_then(|r| data.spawn_points.get(&r)) {
            teleport(&mut t, &mut p, sp.pos, sp.angles[2]);
        }
    }
    let dead = health.as_ref().is_some_and(|h| h.dead);
    // (Once: a death again before then doesn't put it off. BAM_055's tomb
    // went on hurting the player where he came to, and each death had put
    // the reload off again, for good.)
    if dead && !host.was_dead && host.reload_at.is_none() && host.story.missions().iter().any(|m| m.1 == "Running") {
        host.reload_at = Some(now + 6.0);
    }
    // (A fall soon after a step: the trigger stepped into, and its namesakes
    // about it, left alone from now. BAM_040's temple path falls away under
    // whoever stands on it, piece by piece, and the autopilot, stepping onto
    // one piece after another, fell with each, checkpoint after checkpoint.)
    // (Any death right after a step is the step's too: CIT_020's trigger by
    // the burning fuel truck, stepped into, put the player in its fire.)
    let fell = stats.single().is_ok_and(|s| s.last_hurt == crate::combat::DamageKind::Fall);
    if dead && !host.was_dead {
        if let Some((id, event, _)) = host.culprit(now, if fell { FALL_FATAL_WITHIN } else { FATAL_WITHIN }) {
            let ids = if fell { fatal_namesakes(&host.story.data(), id) } else { vec![id] };
            info!("story autopilot: {event} {} let the player die; it and {} like it left alone from now", host.story.data().name_of(id).unwrap_or("?"), ids.len() - 1);
            for i in ids {
                learn_fatal(&mut host.fatal, i, event.clone(), None);
            }
            host.died_after_step = Some(t.translation);
        }
        if host.script_killed {
            host.died_after_step.get_or_insert(t.translation);
        }
    }
    host.was_dead = dead;
    if host.reload_at.is_some_and(|at| now >= at) && !dead {
        host.reload_at = None;
        host.failure_due = false;
        let checkpoint = host.checkpoint.clone();
        // (Its ids go on past the last story's: the world keeps that one's
        // called-in men by theirs, their bodies, and the places they fight.)
        let began = std::time::Instant::now();
        if let Some(story) = open_story(&info.root, checkpoint.as_ref(), host.story.last_id(), Some(&host.story)) {
            info!("story: back to the last checkpoint (opened in {:.0?})", began.elapsed());
            host.story = story;
            // (The scripts say again whether saving is off, and which
            // targets are on, as they replay.)
            host.save_disabled = false;
            target_markers.switched.clear();
            ignitions.0.clear();
            clock.axis_yaw = None;
            if let Some(save) = &host.checkpoint_game {
                if let Ok(mut inv) = inventory.single_mut() { crate::save::restore_inventory(&mut inv, save); }
                if let Ok(mut stats) = stats.single_mut() {
                    stats.medkits = save.medkits;
                    stats.kills = save.kills;
                    stats.burning = 0.0;
                    stats.hurt_dir = None;
                    stats.respawn_timer = 0.0;
                }
                // (The tutorials seen since stay seen.)
                let seen = std::mem::take(&mut progress.tutorials);
                *progress = save.progress.clone();
                progress.tutorials.extend(seen);
                if let Some(h) = health.as_mut() { **h = crate::combat::Health::new(h.max); }
                info!("story checkpoint: restored {} carried weapons, {} medkits, ${}", save.weapons.len(), save.medkits, save.progress.money);
                // (What the mission's layers lay out, taken since, is back:
                // the layers lay it out afresh. ULC_010's lab fragments, taken
                // before a death, were gone for good, the count back at 0.)
                let data = host.story.data();
                let kept: std::collections::HashSet<u64> = save.removed.iter().copied().collect();
                let before = world_state.removed.len();
                world_state.removed.retain(|id| kept.contains(id) || data.entities.get(id).is_none_or(|e| e.layer == fc3_formats::world::DEFAULT_MISSION_LAYER));
                if world_state.removed.len() != before {
                    info!("story checkpoint: {} of the missions' pickups back", before - world_state.removed.len());
                }
            }
            *vehicle_paths = Default::default();
            if let Some(test) = rock_test.as_mut() { test.0 = None; }
            placements.reset(&host.story.data());
            host.hidden_synced = false;
            host.due.clear();
            host.sounds_asked.clear();
            host.sound_loops.clear();
            host.holstered.clear();
            host.companion_damage.clear();
            host.cautious.clear();
            host.actor_moves.clear();
            // (A step of the life before isn't one of this life's: a
            // scripted kill soon after the reload was put down to a trigger
            // stepped into before it, JAS_020's jump at the escape's end,
            // and the escape could never end.)
            host.last_step = None;
            host.prev_step = None;
            // (Killed by a script soon after the last reload: on at once
            // this time, without stopping to fight. JAS_020's escape shoots
            // one who lingers 2 s by the camp, and the autopilot, set down
            // there, turned on the henchman by it each time.)
            if std::mem::take(&mut host.script_killed) {
                host.hurry_until = now + HURRY_FOR;
                info!("story autopilot: killed by a script last time; on at once for {HURRY_FOR} s");
            }
            // (And near where a step got him killed, a while longer: on
            // BAM_040's falling temple path, the steps across, 6 s apart
            // once the hurry after the reload had run out on the way there,
            // were each still on the path as it fell, for twenty minutes.)
            host.hurry_near = host.died_after_step.take().map(|at| (at, now + HURRY_NEAR_FOR));
            // (What the autopilot did since is to do again, but for what
            // failed the mission: JAS_020 B15's guard, lured off before the
            // reload, was never lured again.)
            host.used.clear();
            // (Back at the checkpoint, nowhere has been gone yet.)
            host.focus_since = None;
            host.block_since.1 = now;
            host.near_at.clear();
            host.impaired.clear();
            host.ignore_hurt.clear();
            host.progression.clear();
            host.loot_chances.clear();
            host.relations.clear();
            host.battlefield_posts.clear();
            host.combat_areas.clear();
            host.idle_areas.clear();
            host.search_areas.clear();
            host.areas_changed = true;
            host.npc_damage.clear();
            host.invincible.clear();
            host.collision_immune.clear();
            host.unusable.clear();
            host.fx_switched.clear();
            host.lights_switched.clear();
            env_overrides.active.clear();
            env_overrides.seconds = 0.0;
            env_overrides.storm = None;
            pawn_fx.clear = true;
            shimmers.script.clear();
            light_switches.0.clear();
            layers.present.clear();
            layers.reset = true;
            orders.0.clear();
            cinema.reset();
            *scripted = ScriptedPlayer::default();
            // (But for the inventory the mission put aside at the
            // checkpoint, to give back at its end.)
            if let (Some(save), Ok(inv)) = (&host.checkpoint_game, inventory.single()) {
                scripted.load_backup(&inv, save.backup.as_ref());
            }
            shop_override.0 = None;
            *pause_menu = crate::progression::PauseMenu::from_story(&host.story);
            if let Some(save) = &host.checkpoint_game {
                pause_menu.tutorial = save.craft_tutorial;
                pause_menu.tutorial_completed = save.craft_tutorial == Some(crate::progression::CraftTutorial::Done);
            }
            bought.0.clear();
            looted.0.clear();
            crafted.0.clear();
            menu_events.0.clear();
            ui.objective = None;
            ui.hints.clear();
            ui.boxes.clear();
            ui.phone = None;
            ui.timers.clear();
            music.reset();
            videos.reset();
            qtes.reset();
            stims.reset();
            fires.put_out();
            sticky.put_out();
            burnable.back_to_checkpoint();
            host.alarm_sets.clear();
            alarms.reset();
            boosts.reset();
            pawn_anims.reset();
            action_maps.reset();
            trees.reset();
            vines.reset();
            sniping.reset();
            boss_fight.reset();
            binds.reset();
            glows.reset();
            metas.reset();
            unlimited_ammo.0 = false;
            intoxication.reset();
            prompts.reset();
            chopper.reset();
            car_chase.reset();
            gallery.reset();
            races.reset();
            trials.reset();
            postfx.reset();
            breaks.release_all();
            // (What was broken since the checkpoint is whole again, as the
            // game kept it: ULC_030's gas containers, broken before a
            // death, stayed broken, and the gas that opens the lab's last
            // door never came again.)
            breaks.back_to_checkpoint();
            ui.subtitle = None;
            // Rebuild mission actors and discard transient wildlife together.
            // Leaving an ambient predator at its post-death position makes
            // retries inherit the previous attempt's chase and immediate hits.
            let reset_count = checkpoint_actors.iter().count();
            for e in &checkpoint_actors {
                commands_out.entity(e).despawn();
            }
            // (And the men called in and still on their way, with what brings
            // them: a helicopter overhead at a death flew on into the retry.)
            host.reinforcements.clear();
            arrivals.0.clear();
            flights.0.clear();
            story_rides.0.clear();
            let heli_count = flown.iter().count();
            for e in &flown {
                commands_out.entity(e).despawn();
            }
            info!("story checkpoint: reset {reset_count} mission/wildlife actors, {heli_count} helicopters");
            // (Not after giving up a mission: he goes on where he is.)
            let in_place = std::mem::take(&mut host.reload_in_place);
            let data = host.story.data();
            if let Some(sp) = host.story.respawn_point().and_then(|r| data.spawn_points.get(&r)).filter(|_| !in_place) {
                teleport(&mut t, &mut p, sp.pos, sp.angles[2]);
            }
        }
    }
    if !host.hidden_synced {
        host.hidden_synced = true;
        hidden.0 = host.story.removed();
    }
    // Where the view looks (Bevy forward at this yaw and pitch, in Dunia).
    let forward = Quat::from_euler(EulerRot::YXZ, p.yaw, p.pitch, 0.0) * Vec3::NEG_Z;
    let mut view = View {
        player: to_dunia(t.translation),
        player_yaw: -p.yaw.to_degrees(),
        look: [forward.x, -forward.z, forward.y],
        fov: fov.fov,
        time_of_day: clock.hours,
        difficulty: fov.difficulty.index() as u8,
        player_in_vehicle: p.driving,
        tagged: tagged.iter().map(|a| a.id).collect(),
        ..View::default()
    };
    if let Some(h) = health.as_ref() {
        view.player_dead = h.dead;
        view.player_state.health = h.current;
        view.player_state.max_health = h.max;
    }
    view.player_state.money = progress.money;
    view.player_state.in_qte = qtes.active();
    view.player_state.loot = loot_catalog.quantities(&progress);
    view.player_state.medpacks = stats.single().map_or(0, |s| s.medkits);
    view.player_state.weapon_slots = perks.weapon_slots as u32;
    // (Skills by name, and the bonus plans in force: scripts ask after
    // either, `HasBonus`.)
    view.player_state.skills = progress.skills.iter().map(|s| s.to_ascii_lowercase()).chain(perks.plans.iter().cloned()).collect();
    view.player_state.on_zipline = matches!(*mount, crate::traversal::Mount::Zip { .. });
    // (Yaw as an entity's and `GetAnglesFromDir`'s: about up from north.)
    view.player_state.look_angles = [p.pitch.to_degrees(), 0.0, p.yaw.to_degrees()];
    // (Story helicopters too: G3's trial's, flying in.)
    for (heli, at, health) in &helis {
        view.spawned.insert(
            heli.vehicle,
            fc3_story::Live { pos: to_dunia(at.translation), alive: !health.dead, health: health.current, max_health: health.max, ai_state: 0 },
        );
    }
    for (entity, vehicle, at, health) in &vehicle_views {
        view.spawned.insert(
            vehicle.story_id(),
            fc3_story::Live {
                pos: to_dunia(at.translation),
                alive: health.is_none_or(|h| !h.dead),
                health: health.map_or(1.0, |h| h.current),
                max_health: health.map_or(1.0, |h| h.max),
                ai_state: 0,
            },
        );
        view.pawn_vehicles.extend(vehicle.npc_occupants());
        // (On its mounted gun, in its gunner seat: HUR_040's barge.)
        let gunning = p.mounted.and_then(|m| guns.get(m.turret).ok()).and_then(|g| g.on_vehicle()) == Some(entity);
        let occupant = if p.driving && driving.vehicle == Some(entity) {
            vehicle.occupant(driving.seat)
        } else if gunning {
            vehicle.gunner_occupant()
        } else {
            None
        };
        if let Some(occupant) = occupant {
            view.player_in_vehicle = true;
            view.player_state.vehicle = Some(occupant.vehicle);
            view.player_state.seat = occupant.kind;
            view.player_state.seat_index = occupant.index;
            view.player_state.vehicle_type = occupant.vehicle_type;
        }
    }
    if let Ok(inv) = inventory.single() {
        if !scripted.granted.is_empty() {
            scripted.granted.retain(|def, _| inv.slots.iter().any(|s| s.def == *def));
        }
        (view.player_state.weapons, view.player_state.in_hands) = story_weapons(&inv.defs, &inv.slots, inv.current, &host.shop_items, &scripted.granted);
        for (name, count) in [("Grenade", inv.grenades), ("Molotov", inv.molotovs), ("C4", inv.c4), ("Mine", inv.mines)] {
            if count > 0 {
                view.player_state.gadgets.push(fc3_story::Item { name: format!("gadgets:FC3/{name}"), count, ..Default::default() });
            }
        }
    }
    view.player_state.gadgets.extend(scripted.gadgets.iter().map(|name| {
        let camera = camera_gadget(name);
        fc3_story::Item {
            name: name.clone(), count: 1,
            category: if camera { "binoculars" } else { "" }.into(),
            class: if camera { "binoculars" } else { "" }.into(),
        }
    }));
    // The camera up is the gadget in the player's hands.
    if let Some(camera) = scripted.camera().filter(|_| scripted.camera_up) {
        view.player_state.in_hands = Some(camera.clone());
        view.player_state.gadget = Some(fc3_story::Item { name: camera.clone(), count: 1, category: "binoculars".into(), class: "binoculars".into() });
    }
    // FC3_STORY_LOOK=<entity id>: face that character once it is in (tests).
    if let Some(id) = std::env::var("FC3_STORY_LOOK").ok().and_then(|v| v.parse::<u64>().ok()) {
        if let Some((_, at, _)) = actors.iter().find(|(a, _, _)| a.id == id) {
            let dir = at.translation - t.translation;
            if dir.length() > 0.5 {
                p.yaw = (-dir.x).atan2(-dir.z);
                p.pitch = -0.1;
            }
        }
    }
    for (a, at, npc) in &actors {
        // The AI's state as scripts' state listeners know it: relaxed,
        // investigating, alerted, in combat, dead.
        // (One who doesn't fight, startled: in combat, as the engine's are.)
        let ai_state = match npc.map(|n| n.state) {
            _ if a.dead => 4,
            None if startled.now(a.id, now) => 3,
            Some(crate::npc::NpcState::Suspicious) => 1,
            Some(crate::npc::NpcState::Search) => 2,
            Some(crate::npc::NpcState::Combat) => 3,
            _ => 0,
        };
        // (A foe near, unaware till now, fighting: the player spotted.)
        let was = host.ai_seen.insert(a.id, ai_state);
        if ai_state == 3 && matches!(was, Some(0 | 1)) && npc.is_some_and(|n| n.hostile()) && at.translation.distance(t.translation) < SPOTTED_FROM {
            host.spotted = Some((a.id, now));
        }
        view.spawned.insert(
            a.id,
            fc3_story::Live { pos: to_dunia(at.translation - Vec3::Y * crate::player::HALF_HEIGHT), alive: !a.dead, health: 1.0, max_health: 1.0, ai_state },
        );
    }
    // The health a script's bar shows: a character's, else a vehicle's
    // (none left once it's gone).
    if let Some(bar) = scripted.health_bar.as_mut() {
        let character = actor_health.iter().find(|(a, _)| a.id == bar.entity).map(|(a, h)| if a.dead { 0.0 } else { h.fraction() });
        let vehicle = || view.spawned.get(&bar.entity).map(|l| if l.alive && l.max_health > 0.0 { (l.health / l.max_health).clamp(0.0, 1.0) } else { 0.0 });
        bar.fraction = character.or_else(vehicle).unwrap_or(bar.fraction);
    }
    // (Not swimming while held after a move or played by a scene: the flag
    // is the last the movement saw, the sea a reload took him from;
    // JAS_170's plane-crash scene failed at once for "landing" in it.)
    view.player_state.stealth = detection.0;
    view.player_state.stance = if p.swimming && !p.spawning && !cinema.plays_player() {
        2
    } else if p.crouching {
        1
    } else {
        0
    };
    // The player's inputs, as the signals scripts listen for (not while a
    // cutscene holds the view: the game takes no gameplay input then, and a
    // scene's skip listener waits for `move`, which would end it at once).
    if gameplay && cinema.view.is_none() {
        use crate::controls::Action;
        const SIGNALS: [(Action, &str); 11] = [
            (Action::Jump, "jump"),
            (Action::Sprint, "sprint"),
            (Action::Crouch, "crouch"),
            (Action::ThrowRock, "throw_rock"),
            (Action::Grenade, "throw_grenade"),
            (Action::Fire, "updateshooting"),
            (Action::Map, "show_map"),
            (Action::Medkit, "heal"),
            (Action::NextWeapon, "select_next_weapon"),
            (Action::PrevWeapon, "select_previous_weapon"),
            (Action::Interact, "use"),
        ];
        for (action, signal) in SIGNALS {
            if actions.just_pressed(action) && !scripted.ignored.contains(signal) {
                host.story.input_signal(signal);
            }
        }
        if actions.movement.length() > 0.1 && !scripted.ignored.contains("move") {
            host.story.input_signal("move");
        }
    }
    // A radio tower taken: its panel's start and finish (on the player and
    // on the panel).
    for tower in towers.read() {
        // (Then the camera's flight over the country it opens, as the
        // panel names it; the panel is done once it's over.)
        let Some(panel) = tower_taken(&mut host.story, tower.at) else { continue };
        match tower_flight(&host.story, panel) {
            Some((scene, file)) => {
                scripted.fade = (scripted.fade.0, 0.0, 0.6);
                cinema.requests.push(crate::cinema::Request { mode: "play".into(), scene, file: file.clone(), sync: None, meta: None });
                host.tower_flights.push((panel, scene, file));
            }
            None => host.story.radio_tower_finished(panel),
        }
    }
    let flown: Vec<u64> = host.tower_flights.iter().filter(|f| !cinema.plays(f.1, &f.2)).map(|f| f.0).collect();
    host.tower_flights.retain(|f| !flown.contains(&f.0));
    for panel in flown {
        info!("story: radio tower {panel} done, its flight over");
        host.story.radio_tower_finished(panel);
    }
    // (The objective up before this frame's scripts run: a failure they make
    // is learned under it, the objective it clears with it.)
    host.objective_before = host.story.objective_in_progress();
    host.fatal.objective = host.objective_before;
    // Purchases, as the shop's buy event on the player (the game's item,
    // its name's section and string id).
    let mut commands = host.story.update(dt, view);
    if time.elapsed_secs() as u32 != (time.elapsed_secs() - dt) as u32 {
        if let Some(id) = std::env::var("FC3_STORY_TRIGGER_DEBUG").ok().and_then(|s| s.parse::<u64>().ok()) {
            info!("story trigger diagnostic {id}: {}", host.story.trigger_debug(id));
        }
    }
    host.forward_purchases(&mut bought);
    host.forward_loot(&mut looted, &loot_catalog);
    host.forward_crafts(&mut crafted);
    host.forward_menu_events(&mut menu_events);
    crafting.completed_missions = host.story.missions().into_iter().filter(|m| m.1 == "Completed")
        .map(|m| m.0.to_ascii_lowercase()).collect();
    pause_menu.update_unlocks(&crafting.completed_missions);
    commands.extend(host.story.take_commands());
    ui.timers = host.story.timers();
    let data = host.story.data();
    let now_markers: Vec<Vec3> = host.story.objective_markers().into_iter().map(|(_, p)| to_bevy(p)).collect();
    if now_markers.len() != markers.0.len() {
        debug!("story: {} objective markers", now_markers.len());
    }
    markers.0 = now_markers;
    let in_mission = host.story.missions().iter().any(|m| m.1 == "Running");
    if music.in_mission != in_mission {
        music.in_mission = in_mission;
    }
    let sectors = host.story.active_zone_sectors();
    if sectors != area.sectors {
        area.sectors = sectors;
    }
    // A specific gameplay the game doesn't play yet ends a moment after it
    // starts: a script waiting for it to stop would otherwise hold the story
    // for good (JAS_130's car chase, JAS_150's chopper fight).
    if gameplay {
        let unplayed: Vec<(u64, String)> = host.story.gameplays().into_iter().filter(|(id, name)| !played_gameplay(&host, *id, name)).collect();
        host.unplayed.retain(|id, _| unplayed.iter().any(|(u, _)| u == id));
        let mut over = Vec::new();
        for (id, name) in unplayed {
            let ran = host.unplayed.entry(id).or_insert(0.0);
            *ran += dt;
            if *ran >= UNPLAYED_GRACE {
                over.push((id, name));
            }
        }
        for (id, name) in over {
            info!("story: {name} ({id}) ends: not played");
            host.unplayed.remove(&id);
            host.story.gameplay_ended(id);
        }
    }
    // A mission's pickup a script still waits to see taken is in the world,
    // whatever the save says (once a second): SQH_020's dog tags were taken
    // in a save its checkpoint's story never heard of, and the quest asked
    // for them for good.
    if (time.elapsed_secs() as u32) != ((time.elapsed_secs() - dt) as u32) {
        let data = host.story.data();
        let stale: Vec<u64> = host
            .story
            .awaited_pickups()
            .into_iter()
            .filter(|id| world_state.removed.contains(id) && data.entities.get(id).is_some_and(|e| e.layer != fc3_formats::world::DEFAULT_MISSION_LAYER))
            .collect();
        if !stale.is_empty() {
            info!("story: {} awaited pickups taken already put back ({stale:?})", stale.len());
            for id in &stale {
                world_state.removed.remove(id);
            }
            layers.relay.extend(stale);
        }
    }
    // Tests: when nothing has happened for a while, step into a trigger a
    // script waits on.
    host.quiet += dt;
    // (Nor does a script holding the time of day, set again every few
    // seconds: BAM_020's ship; nor one repeating itself: BNG_010's club
    // replays its light scenes, each start clearing arrows first, and
    // switches the same action on again and again; BAM_030's ruins play
    // and stop their particles; nor a warning on the screen coming and
    // going: HOY_010's to stay close to Sam; nor an effect played or paused,
    // whatever its entity: BAM_055's dozens of geysers, each in its turn.)
    let now = time.elapsed_secs();
    let mut stirred = None;
    for c in &commands {
        let quiet = matches!(c, Command::Layer { .. } | Command::Print(_) | Command::Dialog { .. })
            || matches!(c, Command::EntityEvent { event, .. } if event.starts_with("CNewParticlesComponent_"))
            || matches!(c, Command::Native { name, .. }
                if name == "SetTimeOfDay" || name == "DeleteAllArrowPickups" || name == "HudText" || name == "HudTextHidden");
        if !quiet && !host.replayed(c, now) {
            stirred.get_or_insert(c);
        }
    }
    if let Some(c) = stirred {
        host.quiet = 0.0;
        host.stirred_by = format!("{c:?}").chars().take(120).collect();
        host.stepped_from = None;
    }
    // (With FC3_STORY_WAIT_DEBUG, a minute on too: a script's looping bark
    // can keep the story from ever going quiet.)
    let minute = std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (time.elapsed_secs() / 60.0) as u32 != ((time.elapsed_secs() - dt) / 60.0) as u32;
    if gameplay
        && (std::env::var("FC3_STORY_AUTOPILOT").is_ok() || std::env::var("FC3_STORY_WAIT_DEBUG").is_ok())
        && ((host.quiet > 20.0 && host.quiet - dt <= 20.0) || minute)
    {
        info!(
            "story autopilot: stalled ({:.1} s quiet, last stirred by {}, the autopilot's last step at {}; scene view {}, scene plays the player {}); triggers {:?}, signals {:?}",
            host.quiet,
            host.stirred_by,
            host.stepped_from.map_or("none".to_string(), |l| format!("{}:{}", l.file(), l.line())),
            cinema.view.is_some(),
            cinema.plays_player(),
            host.story.watched_triggers(),
            host.story.watched_signals()
        );
        for w in host.story.waiting_on() {
            info!("story autopilot: waiting on {w}");
        }
        for p in host.story.proximity_debug() {
            info!("story autopilot: distance check: {p}");
        }
        for w in host.story.watched_triggers() {
            info!("story autopilot: trigger {} {}: {}", w.0, w.1, host.story.trigger_debug(w.0));
        }
        for g in host.story.counted_report() {
            info!("story autopilot: counting {g}");
        }
    }
    // Slow inspection runs deliberately pause between actions. Chase/escape
    // fixtures can request a shorter pause without changing gameplay AI.
    let autopilot_delay = std::env::var("FC3_STORY_AUTOPILOT_DELAY").ok()
        .and_then(|s| s.parse::<f32>().ok()).filter(|s| s.is_finite())
        .unwrap_or(6.0).max(0.5);
    // (On at once after a reload that followed a scripted kill.)
    let near_death = host.hurry_near.is_some_and(|(at, until)| now < until && at.distance(t.translation) < HURRY_NEAR);
    let autopilot_delay = if now < host.hurry_until || near_death { 0.5 } else { autopilot_delay };
    // (At the wheel, the autopilot drives into the boxes scripts wait on.)
    let at_wheel = p.driving && vehicle_views.iter().any(|(e, v, _, _)| driving.vehicle == Some(e) && v.is_driver_seat(driving.seat));
    // (Hurt by a script just now, as a player would it gets out without
    // waiting for the story to go quiet: the scripts hurting him keep it
    // from ever doing so. BAM_055's trap room sets the floor alight under
    // the sarcophagus, and the autopilot stood there till it died.)
    let scorched = now - host.hurt_at < SCORCHED_FOR && !p.spawning;
    // (Sat at a poker table, none of its steps moves him: JAS_170's, in the
    // bar's basement, was left mid-hand for a door upstairs.)
    host.table_holds = poker.holds_player();
    // (And on through a fight without end: CIT_050's last walk calls in a
    // foe every two seconds till the player has crossed the room, and each
    // one shot stirred the story, so that it was never quiet.)
    if host.block_since.0 != host.last_completed {
        host.block_since = (host.last_completed.clone(), now);
    }
    let fight_on = now - host.block_since.1 > ADVANCE_DESPITE_FIGHT;
    // (Where being seen or shooting first failed the objective, crouched,
    // as a player creeping through would be; up again once it's another.)
    if gameplay && std::env::var_os("FC3_STORY_AUTOPILOT").is_some() {
        let creep = host.fatal.contains(&(PROVOKE, PROVOKE_EVENT.to_string())) && !p.swimming && !p.driving && now - host.photo_at > 1.0;
        if creep && !p.crouching {
            scripted.stance = Some(true);
        } else if !creep && host.creeping {
            scripted.stance = Some(false);
        }
        host.creeping = creep;
    }
    // (Not while a sniping challenge holds the player at its rifle: WIL_050's
    // B20 has him cover Oliver from it on his way to the boat.)
    if gameplay
        && health.as_ref().is_none_or(|h| !h.dead)
        // (Nor once a script has dealt the killing blow, the death still to
        // land: BAM_030's death area struck, the autopilot stepped into the
        // next trigger in the moment before the player fell, and that was
        // learned as the death's, the way on left alone for good.)
        && now - host.killing_blow_at > KILLING_BLOW_HOLD
        && (!p.driving || at_wheel)
        && !sniping.holds_player()
        && !boss_fight.holds_player()
        && !gallery.holds_player()
        && !races.holds_player()
        && !poker.holds_player()
        && !minigame.holds_player()
        && cinema.view.is_none()
        && !cinema.plays_player()
        && std::env::var("FC3_STORY_AUTOPILOT").is_ok()
        && !landing_awaited(&host, &p, &t, &heights)
        // (At the wheel against a clock, sooner: a supply run's 45 s.)
        && (host.quiet > autopilot_delay || scorched || fight_on || (at_wheel && !ui.timers.is_empty() && host.quiet > VEHICLE_NEAR_AFTER))
        // (Not while it's still being set down where the last step put it,
        // unless that's taking far too long: a far step's ground streams in
        // a while, and stepping on meanwhile left WIL_020's village for a
        // lab across the island before the player ever got there.)
        && (!p.spawning || host.quiet > autopilot_delay + SPAWN_WAIT)
        && !host.autopilot_held()
        && crafting.still_wanted(host.story.watched_loot_filters(), &progress.loot).is_empty()
        // (A picture a running mission waits for, the camera in hand, first:
        // JAS_200's meeting, failed by the triggers either way out of the
        // camp, was walked out of as the camera came up.)
        && !(scripted.has_camera() && host.quiet < PHOTOS_FIRST_FOR && !host.story.awaited_discoveries_of(&host.story.missions_running()).is_empty())
    {
        if fight_on {
            // (One step, then as long to fight again.)
            host.block_since.1 = now;
            info!("story autopilot: no block done in {ADVANCE_DESPITE_FIGHT} s; on, fight or not");
        }
        let graph = std::env::var("FC3_STORY_AUTOPILOT_GRAPH").ok();
        // The missions running go first (CIT_020 holds the player on its
        // water tower while quests' starts wait): their triggers before the
        // others', and no other mission is started meanwhile (HUR_040
        // started across the island failed for CIT_020's triggers drawing
        // the player out of its zone).
        let mut focus = host.story.missions_running();
        // (Not one all of whose triggers lie where the player isn't let yet:
        // HUR_040, begun early, held the focus with its camp still closed,
        // and Buck's hut was never gone to.)
        focus.retain(|m| {
            let of = host.story.watched_triggers_of(None, std::slice::from_ref(m));
            of.is_empty() || !of.iter().all(|w| bounds.closed(&zones, to_bevy(w.2)))
        });
        // (With none of the story's own taken on, the one whose objective
        // is up too, the latest: JAS_145's brief, "Go talk to Buck.", while
        // a supply run long taken on held the focus and Buck's door was
        // never gone to.)
        if focus.iter().all(|m| side_mission(m)) {
            if let Some(next) = host.story.objective_missions().into_iter().find(|m| !side_mission(m)) {
                focus.push(next);
            }
        }
        // (And a briefing running about the player, its things to use by
        // him: WIL_020's, in Willis's hut as Hurk's call began HUR_040, left
        // the flamethrower on the table, and its fields were never burnt.)
        for (name, state) in host.story.missions() {
            if state == "Running" && name.ends_with("_BRIEF") && !focus.iter().any(|f| name.starts_with(f.as_str())) {
                let here = host.story.watched_triggers_of(None, std::slice::from_ref(&name)).iter().any(|w| w.3 && to_bevy(w.2).distance(t.translation) < BRIEF_NEAR);
                if here {
                    focus.push(name);
                }
            }
        }
        // (On a mission, the places of the missions running only.) (A Lost
        // Expedition's isn't one while the autopilot leaves them be.)
        let skip_dlc = std::env::var_os("FC3_STORY_AUTOPILOT_DLC").is_none();
        let mission_on = host.story.mission_in_progress().is_some_and(|m| !(skip_dlc && dlc_mission(&m)));
        // (Nor in the middle of a briefing: WIL_020's, Willis's loop playing
        // as he waited for his hut's secret door, was left for HUR_020's
        // briefing spot across the island, and never went on.)
        let briefing = focus.iter().any(|m| m.ends_with("_BRIEF"));
        let in_focus: std::collections::HashSet<u64> =
            if mission_on || briefing { host.story.watched_proximity_of_missions(&focus).into_iter().collect() } else { Default::default() };
        // (The story's own missions before side ones, a lost expedition's or
        // a supply run's: WIL_020's boat got away while the autopilot went
        // through a lab's triggers across the island.)
        let (main, side): (Vec<String>, Vec<String>) = focus.iter().cloned().partition(|m| !side_mission(m));
        let mut focused = Vec::new();
        for group in [main, side] {
            if !group.is_empty() {
                let mut of = host.story.watched_triggers_of(graph.as_deref(), &group);
                // (Things to use before places to go: WIL_020's briefing
                // offers the flamethrower on the table as it asks the player
                // to leave the hut, and stepping out first took the offer
                // away.)
                of.sort_by_key(|w| w.1 != "Use");
                focused.append(&mut of);
            }
        }
        focused.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        // (Unless those missions have long gone nowhere, nothing of theirs
        // left it can do: a supply run it can't drive held CIT_010 and
        // BNG_010 back for good.)
        // (A foe down is getting somewhere too: BAM_020's ship was given up
        // with its last pirate standing, mid-fight.)
        let marker = (focus.clone(), host.last_completed.clone(), host.story.dead_count());
        if host.focus_since.as_ref().is_none_or(|(m, _)| *m != marker) {
            host.focus_since = Some((marker, now));
        }
        let stuck = host.focus_since.as_ref().is_some_and(|(_, since)| now - since > FOCUS_GIVE_UP);
        let given_up = stuck && !focused.iter().any(|w| w.3 && !host.fatal.contains(&(w.0, w.1.clone())) && !host.used.contains(&(w.0, w.1.clone())));
        if given_up && minute {
            info!("story autopilot: {focus:?} gone nowhere a while; the others' triggers too");
        }
        let mut watched = if (focus.is_empty() || given_up) && mission_on {
            // (On a mission, given up or not, no other mission is taken on.)
            host.story.watched_triggers_taken(graph.as_deref())
        } else if focus.is_empty() || given_up {
            host.story.watched_triggers_in_graph(graph.as_deref())
        } else {
            host.story.watched_triggers_unowned(graph.as_deref())
        };
        // (On a mission, no mission's own far off: JAS_060's player, up the
        // tower with the scrambler to see to, was sent to Amanaki's shop
        // keeper a tutorial waits to see used, and the mission failed.)
        if mission_on && !given_up {
            watched.retain(|w| to_bevy(w.2).distance(t.translation) < UNOWNED_REACH);
        }
        // (Not the Lost Expeditions' (`FC3_STORY_AUTOPILOT_DLC` lets it):
        // their labs are entered as places apart, and the autopilot, gone
        // off to the story's missions mid-lab, left a lab's block running
        // that put the player back in it on every reload.)
        if skip_dlc {
            let dlc: Vec<String> = host.story.missions().into_iter().map(|m| m.0).filter(|m| dlc_mission(m)).map(|m| m.trim_end_matches("_MAIN").to_string()).collect();
            if !dlc.is_empty() {
                let skip: std::collections::HashSet<u64> = host.story.watched_triggers_of(graph.as_deref(), &dlc).into_iter().map(|w| w.0).collect();
                focused.retain(|w| !skip.contains(&w.0));
                watched.retain(|w| !skip.contains(&w.0));
            }
        }
        let awaiting_rock = host.story.watched_signals().iter().any(|s| s == "throw_rock");
        // (A block done, the people used are to be used again: SQC_060's
        // Nina, used for its brief, takes the diamonds at its end.)
        if host.used_since != host.last_completed {
            host.used.retain(|u| u.1 != "Use");
            host.used_since = host.last_completed.clone();
        }
        // Stuck: triggers stepped into before they were armed go again.
        // (Or the missions in focus gone nowhere a long while though the
        // story stirs: BNG_010's club, its lights' scenes looping and its
        // dancers' actions switching every few seconds, was never quiet,
        // and Raiden's trigger, stepped into while the bar held the player,
        // was never stepped into again.)
        let long_stuck = host.focus_since.as_ref().is_some_and(|(_, since)| now - since > USED_RETRY_AFTER) && now - host.used_retried_at > USED_RETRY_AFTER;
        if long_stuck {
            host.used_retried_at = now;
        }
        if host.quiet > 25.0 {
            host.used.retain(|u| !focused.iter().chain(watched.iter()).any(|w| w.0 == u.0 && w.1 == u.1));
        } else if long_stuck {
            // (Only places to go: the club's dance and its bar, used again
            // every time, took most of each go.)
            host.used.retain(|u| u.1 != "Enter" || !focused.iter().chain(watched.iter()).any(|w| w.0 == u.0 && w.1 == u.1));
        }
        // On a mission with nothing of its own left to step into, gone
        // nowhere a while: on to its objective's marker, as a player follows
        // it, before other missions' triggers and before following anyone
        // (SQC_070's privateers, far off, each watched by a health listener
        // alone: the autopilot went back and forth between Amanaki's shop and
        // its villagers' trigger, and followed a villager, for good).
        let focus_stuck = host.focus_since.as_ref().is_some_and(|(_, since)| now - since > MARKER_WALK_AFTER);
        let own_left = focused.iter().any(|w| w.3 && !host.fatal.contains(&(w.0, w.1.clone())) && !host.used.contains(&(w.0, w.1.clone())))
            // (Nor while it goes for a pickup a script waits on: SQH_020's
            // dog tags, each left as it was reached for the markers.)
            || host.autopilot_search.is_some_and(|(_, since)| now - since < SEARCH_FOR * 2.0)
            // (Nor during a hunt: SQA_G4's crocodile, left for the markers,
            // went out of the world.)
            || now - host.hunted_at < 10.0;
        let marker_walk = host
            .story
            .objective_markers()
            .into_iter()
            .filter(|_| mission_on && !own_left && (host.quiet > MARKER_WALK_AFTER || focus_stuck))
            // (An objective's, not a giver's, a shop's or an activity's.)
            .filter(|(id, _)| data.markers.get(id).is_none_or(|m| !NOT_OBJECTIVES.contains(&m.kind)))
            // (One of the missions in focus, where it's known whose it is:
            // WIL_020's, running beside HUR_040, drew the player off the
            // barge's beach and out of its mission's zone.)
            .filter(|(id, _)| host.story.marker_block(*id).is_none_or(|b| focus.iter().any(|f| b.starts_with(f.as_str()))))
            .map(|(id, p)| (id, to_bevy(p)))
            .filter(|(id, at)| at.with_y(0.0).distance(t.translation.with_y(0.0)) > MARKER_WALK_NEAR && !host.used.contains(&(*id, "go to".to_string())) && !host.fatal.contains(&(*id, "go to".to_string())))
            .min_by(|a, b| a.1.distance(t.translation).total_cmp(&b.1.distance(t.translation)));
        // (No mission on and nothing at all to do: on to the nearest quest's
        // or mission's giver not gone to, as a player looks over the map.
        // Their posters' scripts run only with their sector in the world:
        // the island's hunts, wanted posters and supply runs went unseen.)
        let nothing_left = !watched.iter().chain(focused.iter()).any(|w| w.3 && !host.used.contains(&(w.0, w.1.clone())) && !host.fatal.contains(&(w.0, w.1.clone())));
        let marker_walk = marker_walk.or_else(|| {
            host.story
                .objective_markers()
                .into_iter()
                // (Gone nowhere a while, not merely quiet: the world's people
                // at their business stir the story every half minute.)
                .filter(|_| !mission_on && focus.is_empty() && nothing_left && host.quiet > GIVER_WALK_QUIET)
                .filter(|_| host.focus_since.as_ref().is_some_and(|(_, since)| now - since > GIVER_WALK_AFTER))
                .filter(|(id, _)| data.markers.get(id).is_some_and(|m| GIVERS.contains(&m.kind)))
                .map(|(id, p)| (id, to_bevy(p)))
                .filter(|(id, at)| {
                    at.with_y(0.0).distance(t.translation.with_y(0.0)) > MARKER_WALK_NEAR
                        && !host.used.contains(&(*id, "go to".to_string()))
                        && !host.fatal.contains(&(*id, "go to".to_string()))
                })
                .min_by(|a, b| a.1.distance(t.translation).total_cmp(&b.1.distance(t.translation)))
        });
        // (A mission in focus with nothing of its own left, waiting on
        // something of a sector far off to come into the world: on to it, as
        // a player would go to the mission's giver. WIL_020's brief waits on
        // the door of Willis's hut; after BNG_010 the player, left by the
        // doctor's boat, went back and forth between its cave and the boat
        // through their teleports for half an hour.)
        let marker_walk = marker_walk.or_else(|| {
            host.story
                .awaited_spawns_of(&focus)
                .into_iter()
                .filter(|_| !focus.is_empty() && !own_left && (host.quiet > MARKER_WALK_AFTER || focus_stuck))
                .map(|(id, p)| (id, to_bevy(p)))
                .filter(|(id, at)| at.with_y(0.0).distance(t.translation.with_y(0.0)) > SPAWN_WALK_NEAR && !host.used.contains(&(*id, "go to".to_string())) && !host.fatal.contains(&(*id, "go to".to_string())))
                .min_by(|a, b| a.1.distance(t.translation).total_cmp(&b.1.distance(t.translation)))
        });
        if marker_walk.is_some() {
            watched.clear();
        }
        let tails: Vec<u64> = host.story.tail_targets().into_iter().map(|t| t.0).collect();
        // (Not while a companion leads: going on ahead leaves it behind.)
        // (While a companion leads, none; while one follows, only those
        // near it: going on ahead leaves it behind. One told to wait stays
        // where it is: HOY_010's Sam, waiting by the last bomb, kept the
        // player from JAS_200's start across the island.)
        let companions = host.story.companions();
        // (A leader in the world: one whose mission is over and who is gone,
        // its lead never ended, leads no one. JAS_100's Dennis held the
        // autopilot back through DOC_020.)
        let leaders: Vec<Vec3> = actors
            .iter()
            .filter(|(a, _, _)| !a.dead && companions.iter().any(|c| c.0 == a.id && matches!(c.1, fc3_story::Companion::Lead { .. })))
            .map(|(_, t, _)| t.translation)
            .collect();
        let leading = !leaders.is_empty();
        // (Led, only a trigger by the leader: WIL_040's escort, long past
        // giving up on its mission, went to WIL_010's start across the
        // fields and Rongo was left behind.)
        let by_leader = |p: [f32; 3]| leaders.iter().any(|c| c.distance(to_bevy(p)) < LED_STEP_NEAR);
        let kept: Vec<Vec3> = actors
            .iter()
            .filter(|(a, _, _)| !a.dead && companions.iter().any(|c| c.0 == a.id && matches!(c.1, fc3_story::Companion::Follow)))
            .map(|(_, t, _)| t.translation)
            .collect();
        // (Unless the story has long been quiet: the companion follows the
        // player, who waits by him for nothing. JAS_220's Riley, to be
        // brought to the chopper, stood with the player 40 m off it.)
        let near_companion = |p: [f32; 3]| kept.is_empty() || host.quiet > NEAR_DESPITE_FIGHT || kept.iter().any(|c| c.distance(to_bevy(p)) < COMPANION_REACH);
        // A door a script waits to see opened goes first: the triggers past
        // it (BAM_060's inside Buck's hut, which lock the door behind him)
        // are for walking through it into.
        let doors_ahead: Vec<Vec3> = host
            .story
            .awaited_doors()
            .into_iter()
            // (Until it has swung open: walked into as the ground there was
            // still coming in, BAM_060's didn't, and the trigger inside Buck's
            // hut, stepped into past it, locked it for good.)
            .filter(|d| !doors.through(*d))
            .filter_map(|d| data.entities.get(&d).map(|e| to_bevy(e.pos)))
            .collect();
        let past_door = |p: [f32; 3]| doors_ahead.iter().any(|d| d.distance(to_bevy(p)) < DOOR_REACH);
        // Something a script waits to see destroyed, near (BAM_030's boards
        // across the flooded tunnel): gone up to and broken, as the player
        // would with the machete.
        let here = t.translation;
        let destructible = host
            .story
            .watched_destructibles()
            .into_iter()
            .filter(|(id, _)| !host.used.contains(&(*id, "destroy".to_string())) && !host.fatal.contains(&(*id, "destroy".to_string())))
            .find(|(_, at)| to_bevy(*at).distance(here) < DESTROY_REACH);
        // A region a running mission waits for the player to leave, him in
        // it (JAS_220's start: out of Hoyt's compound for the airport), the
        // story quiet a while: just outside it.
        // (Hurt by a script, at once, and again: the region hurting him, a
        // floor alight, is one he may stand in more than once. On the floor
        // under him, a tomb's under the terrain.)
        let leave = if (host.quiet > LEAVE_AFTER || scorched) && !p.driving && !vines.autopilot_climbing() {
            let feet = to_dunia(t.translation - Vec3::Y * crate::player::HALF_HEIGHT);
            host.story.watched_leaves_of(&focus).into_iter().find_map(|(id, shape)| {
                let key = (id, "Leave".to_string());
                (shape.contains(feet) && (scorched || !host.used.contains(&key)) && !host.fatal.contains(&key))
                    .then(|| exit_point(&shape, feet, |x, y| ground_under(&spatial, &heights, x, y, feet[2] + 2.0)))
                    .flatten()
                    .map(|at| (id, at))
            })
        } else {
            None
        };
        // (Not while a script holds the player where he stands, its map in
        // force taking away moving: HUR_050's second pillar was used while
        // the first's bomb was still being placed, and its own bomb never
        // came to hand.)
        let held_still = !action_maps.lets("move");
        let next = focused.iter().chain(watched.iter()).find(|w| {
            !awaiting_rock
                && !(held_still && to_bevy(w.2).distance(t.translation) > 3.0)
                // (A vine being climbed: its gameplay goes on from the top.)
                && !vines.autopilot_climbing()
                // (Led, the leader's way is followed; but a while quiet, it
                // has brought the player where the script wants him: JAS_100's
                // Dennis, stopped by the outpost's building the player is to
                // go into.)
                && (!leading || (host.quiet > LED_STEP_AFTER && by_leader(w.2)))
                && near_companion(w.2)
                // (Something to use by the door is used where it is:
                // WIL_020's flamethrower on the table inside Willis's hut.)
                && (w.1 == "Use" || !past_door(w.2))
                && w.3
                && !host.used.contains(&(w.0, w.1.clone()))
                && !host.fatal.contains(&(w.0, w.1.clone()))
                && !(w.1 == "EnterFOV" && tails.contains(&w.0))
                && !data.name_of(w.0).is_some_and(names_a_failure)
                // (Nor where the player isn't let yet: Hurk's HUR_040, begun
                // early, had him jump to a camp still closed, be taken back
                // and fail it 303 times running, BAM_060 left waiting.)
                && !bounds.closed(&zones, to_bevy(w.2))
                && (!p.driving || matches!(w.1.as_str(), "Enter" | "EnterFOV"))
        });
        // (Long stuck with only a trigger of the mission's own it learned to
        // leave alone: that one again. A death an earlier run put down to
        // HUR_050_B90C's "Go speak to Hurk" kept the campaign there for good.)
        // (A death volume, by its name, last: BAM_040's elevator, learned
        // to leave alone in a run long gone, waited behind the shaft's
        // death volume, which was tried first and killed the player.)
        let deadly = |id: u64| data.name_of(id).is_some_and(|n| n.to_ascii_lowercase().contains("death"));
        // (Or the missions long gone nowhere though not quiet: BAM_030's
        // ledge, stepped into again every 25 s to no end, kept the story
        // from ever being quiet that long, its way on left alone.)
        let long_nowhere = host.focus_since.as_ref().is_some_and(|(_, since)| now - since > FATAL_RETRY_AFTER * 2.0);
        let next = next.or_else(|| {
            focused
                .iter()
                .filter(|w| {
                    (host.quiet > FATAL_RETRY_AFTER || long_nowhere)
                        && !awaiting_rock
                        && !vines.autopilot_climbing()
                        && !leading
                        && near_companion(w.2)
                        && w.3
                        && !host.used.contains(&(w.0, w.1.clone()))
                        && host.fatal.contains(&(w.0, w.1.clone()))
                        && (!p.driving || matches!(w.1.as_str(), "Enter" | "EnterFOV"))
                })
                .min_by_key(|w| deadly(w.0))
        });
        // (In the stall report: the triggers it may step into and what holds
        // each back.)
        if (host.quiet > 20.0 && host.quiet - dt <= 20.0) || minute {
            info!(
                "story autopilot: trigger step: {} focused (of {focus:?}), {} watched, rock {awaiting_rock}, led {leading} ({:?}), kept near {} companions",
                focused.len(),
                watched.len(),
                companions.iter().filter(|c| matches!(c.1, fc3_story::Companion::Lead { .. })).map(|c| c.0).collect::<Vec<_>>(),
                kept.len()
            );
            for w in focused.iter().chain(watched.iter()) {
                info!(
                    "story autopilot: candidate {} {} {}: near companion {}, past door {}, on {}, used {}, fatal {}, tailed {}",
                    w.0,
                    w.1,
                    data.name_of(w.0).unwrap_or("?"),
                    near_companion(w.2),
                    past_door(w.2),
                    w.3,
                    host.used.contains(&(w.0, w.1.clone())),
                    host.fatal.contains(&(w.0, w.1.clone())),
                    tails.contains(&w.0)
                );
            }
            let feet = t.translation - Vec3::Y * crate::player::HALF_HEIGHT;
            for w in host.story.watched_proximity_in_graph(graph.as_deref()) {
                let step = format!("near {}", w.1);
                info!(
                    "story autopilot: near candidate {} ({} m, {:.0} m off, at {:?}): in focus {}, used {}, fatal {}, tails {}",
                    data.name_of(w.0).unwrap_or("?"),
                    w.1,
                    to_bevy(w.2).distance(feet),
                    w.2,
                    !mission_on || in_focus.contains(&w.0),
                    host.used.contains(&(w.0, step.clone())),
                    host.fatal.contains(&(w.0, step)),
                    tails.len()
                );
            }
        }
        if p.driving {
            // At the wheel (CIT_020's chase after the convoy): the vehicle
            // goes into the box, the player with it; or before a spot to be
            // seen, facing it. Not while a scene drives the vehicle chased:
            // the player follows (cutting ahead to where it stops stops it
            // short of the ambushes it sets off on the way).
            if let Some((id, event, point, _)) = next.filter(|_| !cinema.drives_vehicle()) {
                info!("story autopilot: drive {} {}", if event == "EnterFOV" { "up to" } else { "into" }, data.name_of(*id).unwrap_or("?"));
                host.used.insert((*id, event.clone()));
                host.stepped(*id, event, now);
                if event == "EnterFOV" {
                    let at = to_bevy(host.story.look_at_point(*id).unwrap_or(*point));
                    let mut from = at + Vec3::Z * FOV_DRIVE_BACK;
                    from.y = heights.height_at(from).unwrap_or(at.y);
                    drive.0 = Some((from, Some(0.0)));
                } else {
                    let ground = |x: f32, y: f32, top: f32| ground_under(&spatial, &heights, x, y, top);
                    drive.0 = Some((to_bevy(host.story.trigger_ground_point(*id, ground).unwrap_or(*point)), None));
                }
                host.reset_quiet();
            } else if let Some((id, radius, point)) = host
                .story
                .watched_vehicle_proximity(graph.as_deref())
                .into_iter()
                .filter(|w| !host.used.contains(&(w.0, "drive near".to_string())))
                .min_by(|a, b| to_bevy(a.2).distance(t.translation).total_cmp(&to_bevy(b.2).distance(t.translation)))
                .filter(|_| host.quiet > VEHICLE_NEAR_AFTER && !cinema.drives_vehicle())
            {
                // A place a script waits for the vehicle to come near (a supply
                // run's flares, nearest first, and its drop point, against
                // the clock): there.
                info!("story autopilot: drive near {} ({radius} m)", data.name_of(id).unwrap_or("?"));
                host.used.insert((id, "drive near".into()));
                let at = to_bevy(point);
                drive.0 = Some((at.with_y(heights.height_at(at).unwrap_or(at.y)), None));
                host.reset_quiet();
            } else if host.quiet > 20.0 && !cinema.drives_vehicle() {
                // Nothing to drive into: on to an objective marker near
                // (SAM_015's, Sam to be brought to a building: its box
                // listens only once the vehicle has stopped there).
                let here = t.translation;
                let marker = host
                    .story
                    .objective_markers()
                    .into_iter()
                    // (An objective's: not an activity's, a giver's or a
                    // shop's, toured from one to the next after a supply
                    // run.)
                    .filter(|(id, _)| data.markers.get(id).is_none_or(|m| !NOT_OBJECTIVES.contains(&m.kind)))
                    .map(|(id, p)| (id, to_bevy(p)))
                    .filter(|(id, at)| {
                        (MARKER_DRIVE_NEAR..MARKER_DRIVE_FAR).contains(&at.with_y(0.0).distance(here.with_y(0.0)))
                            && !host.used.contains(&(*id, "drive to".to_string()))
                    })
                    .min_by(|a, b| a.1.distance(here).total_cmp(&b.1.distance(here)));
                if let Some((id, at)) = marker {
                    info!("story autopilot: drive to the marker {}", data.name_of(id).unwrap_or("?"));
                    host.used.insert((id, "drive to".into()));
                    drive.0 = Some((at.with_y(heights.height_at(at).unwrap_or(at.y)), None));
                    host.reset_quiet();
                }
            }
        } else if let Some((id, at)) = leave {
            info!("story autopilot: Leave {}", data.name_of(id).unwrap_or("?"));
            host.used.insert((id, "Leave".into()));
            host.stepped(id, "Leave", now);
            teleport(&mut t, &mut p, at, 0.0);
            host.reset_quiet();
        } else if let Some((id, at)) = destructible {
            info!("story autopilot: breaking {}", data.name_of(id).unwrap_or("?"));
            host.used.insert((id, "destroy".into()));
            // (A step like any, a death soon after put down to it: BAM_040's
            // dynamic-cover pillar, broken, brought the walkway down under
            // the player, into the temple's pit, checkpoint after checkpoint.)
            host.stepped(id, "destroy", now);
            // (From well off, on ground about as high, as one shoots it: put
            // on it or beside it, under BAM_040's falling stone covers, the
            // stone's death trigger killed him as it came down.)
            let base = to_bevy(at);
            let toward = (t.translation - base).with_y(0.0).normalize_or(Vec3::X);
            let off = (0..8)
                .flat_map(|k| [14.0f32, 18.0, 10.0].map(|r| base + Quat::from_rotation_y(k as f32 * std::f32::consts::FRAC_PI_4) * toward * r))
                .find_map(|s| {
                    let [x, y, _] = to_dunia(s);
                    let g = ground_under(&spatial, &heights, x, y, at[2] + 3.0)?;
                    ((g - at[2]).abs() < 3.0).then_some([x, y, g])
                });
            teleport(&mut t, &mut p, off.unwrap_or(at), 0.0);
            breaks.break_now(id);
            host.reset_quiet();
        } else if let Some((id, event, point, _)) = next {
            info!("story autopilot: {event} {}", data.name_of(*id).unwrap_or("?"));
            host.used.insert((*id, event.clone()));
            host.stepped(*id, event, now);
            // A region: somewhere its heights reach the ground.
            let ground = |x: f32, y: f32, top: f32| ground_under(&spatial, &heights, x, y, top);
            let point = host.story.trigger_ground_point(*id, ground).unwrap_or(*point);
            teleport(&mut t, &mut p, point, 0.0);
            // High up (a tower's top, a roof): held there, not set down on
            // whatever is below. (Not with a floor just under it: BAM_020's
            // ship stands 11 m over the ground of the place it's laid out
            // in, and its triggers are walked into on its decks.)
            let at = to_bevy(point);
            let floor = spatial.cast_ray(at + Vec3::Y, Dir3::NEG_Y, 4.0, true, &avian3d::prelude::SpatialQueryFilter::default()).is_some();
            p.noclip = event != "EnterFOV" && !floor && heights.height_at(at).is_some_and(|g| at.y > g + 6.0);
            if p.noclip {
                t.translation = at + Vec3::Y * crate::player::HALF_HEIGHT;
                p.spawning = false;
            }
            if event == "EnterFOV" {
                // Stand back from the spot and look at it (where it is now:
                // one riding on a character has gone with him).
                let at = to_bevy(host.story.look_at_point(*id).unwrap_or(point));
                t.translation = at + Vec3::new(0.0, 0.0, 2.0);
                p.yaw = 0.0;
                p.pitch = ((at.y - t.translation.y - 0.6) / 2.0).atan();
            }
            if event == "Use" {
                host.story.entity_event(*id, "Use", vec![Arg::id(fc3_story::PLAYER)]);
            }
            host.reset_quiet();
        } else if let Some((id, at)) = actors
            .iter()
            .filter(|(a, _, npc)| npc.is_some() && !a.dead && !host.used.contains(&(a.id, "distract".into())))
            .find(|(a, _, _)| host.story.current_action(a.id).is_some_and(|ca| host.story.awaited_interrupts().contains(&ca)))
            .map(|(a, t, _)| (a.id, t.translation))
        {
            // Aim at a trigger selecting this guard, then use the normal rock
            // input and projectile. A nearby arbitrary noise cannot prove the
            // guard physically reached the mission's distraction zone.
            let target = watched.iter().filter(|w| w.3 && w.1 == "Enter" && host.story.trigger_selects(w.0, id))
                .min_by(|a, b| to_bevy(a.2).distance_squared(at).total_cmp(&to_bevy(b.2).distance_squared(at)))
                .map(|w| host.story.trigger_ground_point(w.0, |x, y, top| ground_under(&spatial, &heights, x, y, top)).unwrap_or(w.2))
                .map(to_bevy).unwrap_or(at + (t.translation - at).with_y(0.0).normalize_or_zero() * 3.0);
            info!("story autopilot: aim a rock to distract {} at {target:?}", data.name_of(id).unwrap_or("?"));
            host.used.insert((id, "distract".into()));
            host.distracted_at = time.elapsed_secs();
            if let Some(test) = rock_test.as_mut() { test.0 = Some(target); }
            host.reset_quiet();
        } else if let Some((id, radius, point)) = host
            .story
            .watched_proximity_in_graph(graph.as_deref())
            .into_iter()
            // (Not another's while a mission is in progress, as with its
            // triggers: HUR_020's briefing spot, gone to just as WIL_050 put
            // the player at its sniper rifle, left him held 1.5 km from it.)
            .filter(|w| (!mission_on && !(briefing && !given_up)) || in_focus.contains(&w.0))
            // (Again a while later, gone out of its radius since: HOY_010's
            // Sam, defusing a bomb with the player kept near him; by the
            // feet, as the scripts measure: after following Sam to the end,
            // the player stood 6.8 m from the 5 m spot he was to talk to him
            // at, never near enough for either.)
            .find(|w| {
                // (Not one that failed the mission: DEN_040's camp is a
                // failing zone round HUR_020's briefing spot.)
                let feet = t.translation - Vec3::Y * crate::player::HALF_HEIGHT;
                !host.fatal.contains(&(w.0, format!("near {}", w.1)))
                    && (!host.used.contains(&(w.0, format!("near {}", w.1)))
                        || (to_bevy(w.2).distance(feet) > w.1 && now - host.near_at.get(&w.0).copied().unwrap_or(f32::MIN) > NEAR_AGAIN))
            })
            .filter(|_| tails.is_empty())
            .filter(|_| {
                // (Not with a fight on: a block's counted foes close by, the
                // reinforcements it waits on still coming. Unless the story
                // has long been quiet: JAS_220's last two guards at Hoyt's,
                // out of the autopilot's reach, held it from the airport till
                // the search for Riley ran out of time.)
                let counted = host.story.counted_members();
                host.quiet > NEAR_DESPITE_FIGHT
                    || !actors.iter().any(|(a, at, npc)| {
                        !a.dead && counted.contains(&a.id) && npc.is_some_and(|n| n.hostile()) && at.translation.distance(t.translation) < 200.0
                    })
            })
        {
            // A place a script waits for the player to come near (a quest
            // giver's spot): just inside its radius, on the side he's on
            // (again for a nearer radius: a companion who wants him closer
            // still at the end).
            info!("story autopilot: near {} ({radius} m)", data.name_of(id).unwrap_or("?"));
            host.used.insert((id, format!("near {radius}")));
            host.stepped(id, &format!("near {radius}"), now);
            host.near_at.insert(id, now);
            let at = to_bevy(point);
            let side = (t.translation - at).with_y(0.0).normalize_or(Vec3::Z);
            teleport(&mut t, &mut p, to_dunia(at + side * (radius * 0.5).min(1.5)), 0.0);
            host.reset_quiet();
        } else if !host.used.contains(&(0, "buy".into())) && host.story.waiting_on().iter().any(|w| w.contains("CPawnBuyItemEvent")) {
            if shop_override.0.is_some() {
                // The tutorial's smoke purchase uses the UI's real transaction,
                // rather than emitting a purchase for an unowned weapon.
                if let Some(item) = inventory.single_mut().ok().and_then(|mut inv|
                    crate::progression::purchase_tutorial_weapon(&mut inv, &mut progress, &perks, &catalog, &shop_override)) {
                    if let Some((archetype, id)) = item.model.as_ref().and_then(|m| host.shop_items.get(m)) {
                        info!("story autopilot: bought {archetype}");
                        host.story.entity_event(fc3_story::PLAYER, "CPawnBuyItemEvent",
                            vec![Arg::Str(archetype.clone()), Arg::Str("Name".into()), Arg::Str(id.to_string())]);
                        host.used.insert((0, "buy".into()));
                        host.reset_quiet();
                    }
                }
            }
        } else if let Some((id, name)) = host.story.gameplays().into_iter().find(|g| !played_gameplay(&host, g.0, &g.1)) {
            // A minigame or QTE the game doesn't play yet: done. (A sniping
            // challenge is played: its targets shot, see `autopilot_loot`.)
            info!("story autopilot: end gameplay {name}");
            host.story.gameplay_ended(id);
            host.reset_quiet();
        } else if let Some((id, at)) = marker_walk.filter(|_| !held_still) {
            // (Not while a script holds the player still: HUR_050's first
            // pillar's bomb was being placed when he was sent on to the
            // next marker, and the bomb's remote never reported in.)
            info!("story autopilot: go to the marker {}", data.name_of(id).unwrap_or("?"));
            host.used.insert((id, "go to".into()));
            // (One that fails the mission is left alone under its objective:
            // HUR_040's zone marker, gone to, failed its barge's defence on
            // every reload.)
            host.stepped(id, "go to", now);
            let side = (t.translation - at).with_y(0.0).normalize_or(Vec3::Z);
            let mut stand = at + side * MARKER_WALK_SHORT;
            // (On the floor by a marker under the ground, not the ground
            // over it: HUR_050's pillars stand in the sub pen 90 m down.)
            let terrain = heights.height_at(stand);
            let top = at.y + 2.0;
            let floor = spatial.cast_ray(stand.with_y(top), Dir3::NEG_Y, 6.0, true, &avian3d::prelude::SpatialQueryFilter::default()).map(|h| top - h.distance);
            stand.y = match (terrain, floor) {
                (Some(g), Some(f)) if g > at.y + 3.0 => f,
                (Some(g), _) => g,
                (None, f) => f.unwrap_or(at.y),
            };
            teleport(&mut t, &mut p, to_dunia(stand), 0.0);
            host.reset_quiet();
        } else if let Some(at) = host
            .last_ordered
            // (Not with the camera a script drew, an action map holding the
            // player to it: WIL_050's watch over Oliver's beating, followed
            // down to the convoy, never got its scene.)
            .filter(|_| host.quiet > 12.0 && !(scripted.camera_drawn && action_maps.in_force().is_some()))
            .and_then(|id| actors.iter().find(|(a, _, npc)| a.id == id && npc.is_none() && !a.dead))
            .map(|(_, at, _)| at.translation)
            .filter(|at| at.distance(t.translation) > 6.0)
        {
            // Following someone: catch up with the friend last sent off.
            // (Not one each catching up leaves where he was: a rebel come to
            // reward the player, out of reach, was followed every 12 s for
            // two hours, and the story never went quiet for anything else.)
            let id = host.last_ordered.unwrap_or_default();
            if host.followed.is_some_and(|(f, was)| f == id && was.distance(t.translation) < 2.0) {
                info!("story autopilot: {id} can't be caught up with; no more following");
                host.last_ordered = None;
                host.followed = None;
            } else {
                info!("story autopilot: follow");
                host.followed = Some((id, t.translation));
                let to = to_dunia(at + Vec3::new(1.5, 0.0, 1.5) - Vec3::Y * crate::player::HALF_HEIGHT);
                teleport(&mut t, &mut p, to, 0.0);
                host.reset_quiet();
            }
        } else if let Some(at) = ways
            .data
            .towers
            .iter()
            .enumerate()
            .filter(|(i, _)| !progress.towers.contains(&(*i as u32)))
            .map(|(_, at)| Vec3::from(*at))
            // (Within a tower's height and more: JAS_060's player, put on
            // its top, came down 98 m off and 80 m below the panel.)
            .filter(|at| host.quiet > 12.0 && at.distance(t.translation) < 200.0)
            // (Once a mission listens for the tower, not just the towers'
            // own manager.)
            .filter(|_| host.story.waiting_on().iter().any(|w| w.contains("CRadioTowerFinishedEvent") && !w.contains("RadioTowersManager")))
            .min_by(|a, b| a.distance(t.translation).total_cmp(&b.distance(t.translation)))
        {
            // Up a radio tower: its panel taken (the climb is the player's).
            info!("story autopilot: tower panel");
            if let Some(i) = ways.data.towers.iter().position(|w| Vec3::from(*w) == at) {
                progress.towers.insert(i as u32);
            }
            // (Its flight and finish as a player's take has them: taken alone,
            // JAS_060 waited for the finish for good.)
            if let Some(panel) = tower_taken(&mut host.story, at) {
                match tower_flight(&host.story, panel) {
                    Some((scene, file)) => {
                        cinema.requests.push(crate::cinema::Request { mode: "play".into(), scene, file: file.clone(), sync: None, meta: None });
                        host.tower_flights.push((panel, scene, file));
                    }
                    None => host.story.radio_tower_finished(panel),
                }
            }
            host.reset_quiet();
        } else if let Some(signal) = host.story.watched_signals().into_iter().find(|s| s != "throw_rock" && !host.used.contains(&(0, s.clone()))) {
            // No trigger left: give an input a script waits for.
            info!("story autopilot: input {signal}");
            host.used.insert((0, signal.clone()));
            host.story.input_signal(&signal);
            host.reset_quiet();
        }
    }
    for c in commands {
        match c {
            Command::Layer { layer, state } => {
                if state.present() {
                    layers.present.insert(layer);
                } else {
                    layers.present.remove(&layer);
                }
                let _ = LayerState::Active;
            }
            Command::Objective { text, id, .. } => {
                info!("story: objective {:?}", text.as_deref().map(plain));
                // (On a mission, only its objective: a side activity's
                // running alongside, set again on a reload ("Follow the
                // flares to the drop point"), took JAS_220's place.)
                if host.story.mission_in_progress().is_some() && id != host.story.objective_in_progress() {
                    continue;
                }
                // (The original HUD's objective box announces it itself.)
                if let Some(t) = text.as_ref().filter(|_| !original_hud.0) {
                    hud.notify_native(format!("New objective: {}", plain(t)));
                }
                ui.objective = text.map(|t| plain(&t));
            }
            Command::MissionTitle { title, .. } => {
                if let Some(t) = title {
                    ui.banner = Some((plain(&t), 5.0));
                    ui.mission = Some(plain(&t));
                    ui.cards.push(MissionCard::Start { title: plain(&t) });
                }
            }
            Command::MissionComplete { title, xp, money, quest, .. } => {
                // (A mission without its own text for it is named as it
                // started.)
                let name = title.map(|t| plain(&t)).filter(|t| !t.is_empty()).or_else(|| ui.mission.clone()).unwrap_or_default();
                // (Its name off the objective box with it: the next one's
                // objectives went under the last mission's name.)
                if !quest || ui.mission.as_deref() == Some(name.as_str()) {
                    ui.mission = None;
                }
                ui.banner = Some((format!("{name}\nMission complete"), 6.0));
                ui.cards.push(MissionCard::Complete { title: name.clone(), quest });
                if xp > 0 {
                    xp_gain.write(crate::progression::XpGain { amount: xp, reason: "Mission complete" });
                }
                if money > 0 {
                    let got = progress.add_money(money);
                    hud.notify_native(format!("+${got}"));
                }
            }
            Command::MissionFailed { text, reload, quest } => {
                info!("story: mission failed ({:?}), reload {reload}", text.as_deref().map(plain));
                // (The mission's own scripts failing it as it's given up.)
                if !reload && host.abandoned_at.is_some_and(|at| now - at < 2.0) {
                    continue;
                }
                // (Shots at a foe not yet fighting, just now and after the
                // last step: those, not the step, failed it. JAS_190's cave,
                // "Infiltrate the cave without being spotted.", failed as
                // the autopilot shot a guard who had grown suspicious, and
                // the trigger stepped into 5 s before was left alone, the
                // way on with it. Under that objective, only foes already
                // fighting are shot.)
                // (Or a foe who saw him, the first time under it: then the
                // autopilot creeps, crouched, and the step that brought him
                // into view is tried again so. JAS_190's dock guard saw him
                // set down by B20's first trigger.)
                let step_at = host.last_step.as_ref().map_or(f32::MIN, |s| s.2);
                let creeping = host.fatal.contains(&(PROVOKE, PROVOKE_EVENT.to_string()));
                let provoked = host.provoked.take().filter(|(_, at)| now - at < PROVOKED_WITHIN && *at > step_at);
                let spotted = host.spotted.take().filter(|(_, at)| now - at < SPOTTED_WITHIN && !creeping);
                if let Some((foe, _)) = provoked.or(spotted) {
                    let how = if provoked.is_some() { "shot at, not yet fighting," } else { "seeing the player" };
                    info!("story autopilot: {foe} {how} failed the mission; creeping, only those fighting shot, under it from now");
                    learn_fatal(&mut host.fatal, PROVOKE, PROVOKE_EVENT.into(), host.objective_before);
                    host.last_step = None;
                    host.prev_step = None;
                }
                // (A few seconds on too: CIT_060's brief fails one stepped
                // into its stuck-below region after a 4 s warning.)
                let mut blamed = false;
                if let Some((id, event, _)) = host.failure_culprit(now, FAILED_WITHIN) {
                    blamed = true;
                    info!("story autopilot: {event} {} failed the mission; left alone from now", host.story.data().name_of(id).unwrap_or("?"));
                    learn_fatal(&mut host.fatal, id, event, host.objective_before);
                }
                // (Or at once, its first step the failure: CIT_020's convoy,
                // gone after from the water tower, took the player off the
                // vantage point he was to keep, failing B20 as it began.)
                if let Some((id, ..)) = host.last_wreck.take_if(|w| now - w.2 < FAILED_WITHIN && (now - w.1 > WRECK_BLAMED_AFTER || now - w.1 < WRECK_AT_ONCE)) {
                    blamed = true;
                    info!("story autopilot: going after {} failed the mission; left alone under it from now", host.story.data().name_of(id).unwrap_or("?"));
                    learn_fatal(&mut host.fatal, id, "wreck".into(), host.objective_before);
                }
                // (Or off for rounds: the same tower, left for a dropped gun.
                // At once, and with nothing else to blame: JAS_200's time ran
                // out half a second after a body was searched, and the RPG it
                // asks for was never gone to again.)
                if host.last_fetch.take().is_some_and(|at| now - at < FETCH_AT_ONCE) && !blamed {
                    info!("story autopilot: going off for rounds failed the mission; stays, dry or not, under it from now");
                    learn_fatal(&mut host.fatal, PROVOKE, ROUNDS_EVENT.into(), host.objective_before);
                }
                let text = text.map(|t| plain(&t)).unwrap_or_default();
                ui.banner = Some((format!("Mission failed\n{text}"), 5.0));
                ui.cards.push(MissionCard::Failed { text, quest });
                host.failure_due |= reload;
                if reload && host.reload_at.is_none() {
                    host.reload_at = Some(now + 4.0);
                }
            }
            // Given up (a supply run's retry declined, the pause menu's
            // Abandon mission): no reload, its objective gone.
            // (Then the story goes on from it back at its start, offered
            // again: kept as the checkpoint, the game's side with it, and
            // reloaded where the player stands.)
            Command::MissionAbandoned { name, save } => {
                info!("story: {name} abandoned");
                host.abandoned_at = Some(now);
                ui.banner = Some(("Mission abandoned".to_string(), 4.0));
                ui.objective = None;
                ui.mission = None;
                ui.timers.clear();
                host.reload_at = None;
                host.failure_due = false;
                if let Some(save) = save {
                    if let Some(path) = slot.story_path() {
                        let tmp = path.with_extension("tmp");
                        if let Err(e) = std::fs::write(&tmp, save.to_text()).and_then(|_| std::fs::rename(&tmp, &path)) {
                            warn!("could not save the story to {}: {e}", path.display());
                        }
                    }
                    host.checkpoint = Some(*save);
                    host.checkpoint_game_pending = true;
                    host.checkpoint_progress = Some(progress.clone());
                    host.reload_at = Some(now + 0.5);
                    host.reload_in_place = true;
                    ui.checkpoint_reached = true;
                }
            }
            // (None between a failure and its reload: JAS_200's boss got
            // away, a checkpoint came a second later with him and his men
            // gone from the world, and every reload after came back to that,
            // the chase never to begin again. After a death alone it is
            // kept: DEN_040 completes as its last cache goes up, the player
            // caught in the blast or not.)
            Command::Checkpoint if host.failure_due => {
                info!("story: no checkpoint kept, a failure's reload is due");
            }
            Command::Checkpoint => {
                let save = host.story.save();
                if let Some(path) = slot.story_path() {
                    let tmp = path.with_extension("tmp");
                    if let Err(e) = std::fs::write(&tmp, save.to_text()).and_then(|_| std::fs::rename(&tmp, &path)) {
                        warn!("could not save the story to {}: {e}", path.display());
                    }
                }
                // FC3_STORY_CHECKPOINTS=<dir> (tests): every checkpoint kept,
                // named by the order and the missions running.
                if let Ok(dir) = std::env::var("FC3_STORY_CHECKPOINTS") {
                    let running: Vec<String> = host.story.blocks().into_iter().filter(|b| b.1 == "Running").map(|b| b.0).collect();
                    host.kept += 1;
                    let path = std::path::Path::new(&dir).join(format!("{:03}_{}.txt", host.kept, running.join("+")));
                    let _ = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, save.to_text()));
                    host.checkpoint_game_paths.push(path.with_extension("game.txt"));
                }
                host.checkpoint = Some(save);
                host.checkpoint_game_pending = true;
                host.checkpoint_progress = Some(progress.clone());
                ui.checkpoint_reached = true;
            }
            Command::MissionState { name, state, block } => {
                info!("story: {name} {state}");
                // A mission done opens the abilities it gates.
                if block.is_none() && state == "Completed" && !progress.missions.contains(&name.to_ascii_lowercase()) {
                    // (Counted for the handbook's progress by its type.)
                    if let Some((kind, giver)) = host.story.mission_type(&name) {
                        crate::statistics::mission_done(&mut progress, &kind, giver);
                    }
                    progress.missions.insert(name.to_ascii_lowercase());
                }
                if block.is_some() && state == "Completed" {
                    host.last_completed = Some(name);
                    host.scene_in_last = std::mem::take(&mut host.scene_in_block);
                }
            }
            // A pickup a script makes not to be taken for now, and takeable
            // again (`PickupState`).
            Command::EntityEvent { entity, event } if event == "CPickup_SetAsNotPickable" => {
                world_state.unpickable.insert(entity);
            }
            Command::EntityEvent { entity, event } if event == "CPickup_SetAsPickable" => {
                world_state.unpickable.remove(&entity);
            }
            // A script's `Door` box locks a swing door, and unlocks it.
            Command::EntityEvent { entity, event } if event == "CDoor_Disable" => {
                doors.locked.insert(entity);
            }
            Command::EntityEvent { entity, event } if event == "CDoor_Enable" => {
                doors.locked.remove(&entity);
            }
            // A script's `StimsEmitter` box switches a stims emitter.
            Command::EntityEvent { entity, event } if event == "CStimsEmitterComponent_Enable" || event == "CStimsEmitterComponent_Disable" => {
                stims.switched.push((entity, event.ends_with("_Enable")));
            }
            // A compound object kept whole against harm and let go
            // (`CompoundObjectModifier`'s SetUnDamageable and
            // SetDamageable: DEN_040's caches, the temple until it
            // collapses), or broken on to its next state (NextState).
            Command::EntityEvent { entity, event } if event == "CCompoundPhysComponent_SetAsNotDamageable" || event == "CCompoundPhysComponent_SetAsDamageable" => {
                breaks.set_immune(entity, event.ends_with("NotDamageable"));
            }
            Command::EntityEvent { entity, event } if event == "CCompoundPhysComponent_ChangeState" => {
                breaks.break_now(entity);
            }
            // A placed particle system a script starts, or stops, pauses or
            // cleans away (`ParticleSystem`).
            Command::EntityEvent { entity, event } if event.starts_with("CNewParticlesComponent_") => {
                debug!("story: effect {entity} {event}");
                host.fx_switched.insert(entity, event.ends_with("_PlayParticles"));
            }
            // A light a script switches (`DynamicLightModifier`).
            Command::EntityEvent { entity, event } if event == "CDynamicLightComponent_ActivateLight" || event == "CDynamicLightComponent_DeactivateLight" => {
                host.lights_switched.insert(entity, event.ends_with("_ActivateLight"));
            }
            // A vehicle a script blows up (`VehicleModifier`'s SetExplosion).
            Command::EntityEvent { entity, event } if event == "CVehicle_SetExplosion" => {
                host.vehicle_explosions.push(entity);
            }
            // A character (or the player) made invincible and back
            // (`PawnInvincibleState`).
            Command::EntityEvent { entity, event } if event == "CFCXCountersComponent_SetInvincible" || event == "CFCXCountersComponent_UnsetInvincible" => {
                host.invincible.insert(entity, event.ends_with("_SetInvincible"));
            }
            // Removed by a script: gone from the world (the story
            // remembers it in its saves).
            Command::Remove(id) => {
                hidden.0.insert(id);
            }
            Command::Teleport { entity, pose } => {
                if entity == fc3_story::PLAYER {
                    info!("story: a script moves the player to {:?}", pose.position);
                    teleport(&mut t, &mut p, pose.position, pose.angles[2]);
                } else {
                    placements.set(entity, pose);
                }
            }
            Command::RespawnPoint(spawn) => {
                // A cinematic block hands over where its scene left the
                // player: there, when its scene didn't play (one that did
                // left him where it ended).
                if host.last_completed.as_deref().is_some_and(|n| n.ends_with('C')) && !host.scene_in_last {
                    if let Some(sp) = data.spawn_points.get(&spawn) {
                        teleport(&mut t, &mut p, sp.pos, sp.angles[2]);
                    }
                }
            }
            Command::Dialog { speaker, sound, subtitle, seconds, .. } => {
                let at = if speaker == fc3_story::PLAYER {
                    None
                } else {
                    actors.iter().find(|(a, _, _)| a.id == speaker).map(|(_, t, _)| t.translation).or_else(|| data.position(speaker).map(to_bevy))
                };
                sfx.write(crate::sound::PlaySfx { event: sound, at, volume: 1.0 });
                voices.0.push((speaker, sound));
                if let Some(s) = subtitle {
                    ui.subtitle = Some((plain(&s), seconds.max(1.0)));
                }
            }
            Command::StopDialog { .. } => ui.subtitle = None,
            Command::Action { pawn, action } => {
                // (Not an animal's: a farm's pig sent to eat and sniff is
                // no one to follow. JAS_100's player was taken from Dennis,
                // leading him to the outpost, to the pig, and back, for
                // good.)
                let animal = data
                    .entities
                    .get(&pawn)
                    .is_some_and(|e| e.component("CAnimalNetworkComponent").is_some() || e.component("CFCXCountersComponentAnimal").is_some());
                if action.is_some() && !animal {
                    host.last_ordered = Some(pawn);
                }
                orders.0.insert(pawn, action);
            }
            Command::Print(text) => debug!("story: {text}"),
            Command::Message(m) if m == "PhoneCallEnd" => ui.phone = None,
            Command::Native { name, args } => {
                // (RUST_LOG=story_natives=debug: every native the host is asked.)
                debug!(target: "story_natives", "{name} {args:?}");
                let a = |i: usize| args.get(i).cloned().unwrap_or_default();
                if name == "CreateSpecificGameplay" {
                    let params = args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
                    host.gameplay_params.insert(a(0).parse().unwrap_or(0), params);
                }
                match name.as_str() {
                    "OverridePauseMenu" | "OverridePauseMenuTutorial" => {
                        pause_menu.override_page(a(1) == "true", a(2) == "true", name == "OverridePauseMenuTutorial");
                        if a(0) == "true" { next.set(GameState::Journal); }
                    }
                    // `group, battlefield, kind`: a character who isn't a
                    // fighter (Oliver being freed) goes to the battlefield
                    // he is given to be at (kind 0), as an action with no
                    // move of its own. (Fighters keep to their own AI.)
                    // A group's idle region (1) and combat region (3), its
                    // BSRs: where they wait, and where they fight from
                    // (`npc::Npc::combat_area`). (The search region, 2, is
                    // left to their own search.)
                    "SetBattlefields" if a(2) == "1" || a(2) == "2" || a(2) == "3" => {
                        if let Ok(region) = a(1).parse::<u64>() {
                            for pawn in host.story.group_members(&a(0)) {
                                match a(2).as_str() {
                                    "3" => host.combat_areas.insert(pawn, region),
                                    "2" => host.search_areas.insert(pawn, region),
                                    _ => host.idle_areas.insert(pawn, region),
                                };
                            }
                            host.areas_changed = true;
                        }
                    }
                    // (The group's areas let go: back to its own posts and
                    // ways.)
                    "ClearBattlefields" => {
                        for pawn in host.story.group_members(&a(0)) {
                            host.combat_areas.remove(&pawn);
                            host.search_areas.remove(&pawn);
                            host.idle_areas.remove(&pawn);
                            host.battlefield_posts.remove(&pawn);
                        }
                        host.areas_changed = true;
                    }
                    "SetBattlefields" if a(2) == "0" => {
                        if let Ok(field) = a(1).parse::<u64>() {
                            let data = host.story.data();
                            if let Some(region) = data.entities.get(&field) {
                                // (To the battlefield's strategic point, where
                                // its characters take up their places, else
                                // its middle.)
                                let at = region.pos;
                                let spot = data
                                    .entities
                                    .values()
                                    .filter(|e| e.class == "CStrategicPoint")
                                    .map(|e| (e.id, (e.pos[0] - at[0]).hypot(e.pos[1] - at[1])))
                                    .filter(|(_, d)| *d < STRATEGIC_REACH)
                                    .min_by(|a, b| a.1.total_cmp(&b.1))
                                    .map_or(field, |(id, _)| id);
                                for pawn in host.story.group_members(&a(0)) {
                                    if crate::story_actors::walks_to_battlefields(&data, pawn) && host.story.current_action(pawn).is_none() {
                                        debug!("story: {pawn} to battlefield {field} ({spot})");
                                        orders.0.insert(pawn, Some(spot));
                                    } else if crate::story_actors::fights_beside_player(&data, pawn) {
                                        // (An ally's post moves there: the
                                        // player's foes are its AI's own.)
                                        host.battlefield_posts.insert(pawn, spot);
                                    }
                                }
                            }
                        }
                    }
                    // A wave called off before it has come (`point`): its
                    // orders still waiting to land are dropped.
                    "CancelSpawnReinforcement" => {
                        if let Ok(point) = a(0).parse::<u64>() {
                            host.reinforcements.retain(|r| r.point != point);
                        }
                    }
                    // `point, mode, battlefield, vehicle id=archetype (or
                    // nothing), id=archetype...` (the mercs)
                    "SpawnReinforcement" => {
                        let pair = |m: &String| -> Option<(u64, u64)> {
                            let (id, ark) = m.split_once('=')?;
                            Some((id.parse().ok()?, u64::from_str_radix(ark, 16).ok()?))
                        };
                        let point = a(0).parse().unwrap_or(0);
                        let mercs: Vec<(u64, u64)> = args.iter().skip(4).filter_map(pair).collect();
                        // (A point's army is its mercs': G3_SC_05's ducks.)
                        host.called_from.extend(mercs.iter().map(|(id, _)| (*id, point)));
                        // (Their battlefield, a region, is where they fight
                        // and wait: WIL_050's last three, called to the dock
                        // below the player's rifle, gave up searching beside
                        // their point behind a gas station and stood there.)
                        let field = a(2).parse::<u64>().ok().filter(|b| host.story.data().entities.get(b).and_then(fc3_story::triggers::shape_of).is_some());
                        if let Some(field) = field {
                            for (id, _) in &mercs {
                                host.combat_areas.insert(*id, field);
                                host.search_areas.insert(*id, field);
                                host.idle_areas.insert(*id, field);
                            }
                            host.areas_changed = true;
                        }
                        host.reinforcements.push(crate::story_actors::Reinforcement {
                            point,
                            battlefield: a(2).parse().ok().filter(|&b| b != u64::MAX),
                            vehicle: args.get(3).and_then(pair),
                            mercs,
                            relaxed: a(1) == "0",
                        });
                    }
                    "LogEventInAIDiary" => host.ai_events.extend(a(0).parse::<u64>().ok()),
                    "CAPI_Entity.SendDetonateEvent" => host.detonations.extend(a(0).parse::<u64>().ok()),
                    // `pawn, origin, amount`
                    "CAPI_Pawn.DamagePawn" => {
                        if let (Ok(pawn), Ok(amount)) = (a(0).parse::<u64>(), a(2).parse::<f32>()) {
                            // A killing blow right after the autopilot
                            // stepped into a trigger (a fall-death zone):
                            // that trigger is left alone from now. (An older
                            // step is kept: a fall into a death volume a
                            // while after it is the step's, BAM_040's path.)
                            // (Some kill a while on: JAS_020's escape shoots
                            // one who lingers 2 s by the camp.)
                            if pawn == fc3_story::PLAYER && amount >= KILLING_BLOW {
                                host.script_killed = true;
                                host.killing_blow_at = now;
                                if let Some((id, event, _)) = host.culprit(now, SCRIPT_KILL_WITHIN) {
                                    info!("story autopilot: {event} {} killed the player; left alone from now", host.story.data().name_of(id).unwrap_or("?"));
                                    learn_fatal(&mut host.fatal, id, event, None);
                                }
                            }
                            if pawn == fc3_story::PLAYER && amount > 0.0 {
                                host.hurt_at = now;
                            }
                            host.damages.push((pawn, amount));
                        }
                    }
                    // `pawn, origin, health` (the `HealthModifier` box's Set:
                    // a beaten civilian left weak, a cage's door).
                    "CAPI_Pawn.SetPawnHealth" => {
                        if let (Ok(pawn), Ok(health)) = (a(0).parse::<u64>(), a(2).parse::<f32>()) {
                            host.health_sets.push((pawn, health));
                        }
                    }
                    // `id, archetype, x, y, z, angles`
                    "SpawnEntityFromArchetype" => {
                        let f = |i: usize| a(i).parse::<f32>().unwrap_or(0.0);
                        if let Ok(id) = a(0).parse::<u64>() {
                            host.spawned_props.push((id, a(1), [f(2), f(3), f(4)], [f(5), f(6), f(7)]));
                        }
                    }
                    "LockPauseMenuOption" => {
                        if a(1) == "true" { pause_menu.crafting_locked = a(0) == "true"; }
                        if a(2) == "true" { pause_menu.skills_locked = a(0) == "true"; }
                    }
                    // No cinematic player yet: a scene starts and ends at once.
                    // Scenes play in `cinema`.
                    "Sequence" => {
                        if a(0).starts_with("play") {
                            scripted.fade = (scripted.fade.0, 0.0, 0.6);
                        }
                        cinema.requests.push(crate::cinema::Request {
                            mode: a(0),
                            scene: a(1).parse().unwrap_or(0),
                            file: a(2),
                            sync: Some(a(4)).filter(|s| !s.is_empty()),
                            meta: a(3).parse().ok(),
                        });
                    }
                    "CSequenceManager:StopCinematicMetaSequence" => cinema.requests.push(crate::cinema::Request {
                        mode: "stop_meta".into(), scene: 0, file: String::new(), sync: None, meta: a(0).parse().ok(),
                    }),
                    // Videos play in `video` (which tells the story when
                    // they start and end).
                    "PlayBinkVideo" | "PlayFullscreenVideo" => videos.requests.push(crate::video::VideoRequest {
                        path: a(0),
                        // (A Bink "screen" that is the player, or with no
                        // material, is the whole screen.)
                        fullscreen: name == "PlayFullscreenVideo" || a(1) == fc3_story::PLAYER.to_string() || a(2).eq_ignore_ascii_case("not_used"),
                        looped: a(4) == "true",
                        volume: a(3).parse().unwrap_or(1.0),
                        // The screen it plays on: an entity and its material.
                        screen: a(1).parse::<u64>().ok().filter(|&id| id != fc3_story::PLAYER).map(|id| (id, a(2))),
                        backdrop: false,
                        inset: false,
                    }),
                    // Specific gameplays own their playback and completion.
                    // (A gameplay of its own name playing a QTE move is one
                    // too: JAS_150's escape from the ropes.)
                    "CreateSpecificGameplay" if a(1) == "QTEGSF" || args.iter().skip(2).any(|p| p.starts_with("QTE_move_file=")) => {
                        qtes.pending.push(crate::qte::QteStart {
                            id: a(0).parse().unwrap_or(0),
                            gameplay: a(1),
                            params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                        })
                    }
                    // (`FC3_VINE_GAMEPLAY_OFF`: left to the autopilot to end, as
                    // before the transition was played.)
                    "CreateSpecificGameplay" if a(1) == "CVineClimbingGameplay" && crate::vine::played() => vines.pending.push(crate::vine::Start {
                        id: a(0).parse().unwrap_or(0),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    "CreateSpecificGameplay" if a(1) == CHOPPER_FIGHT => chopper.pending.push(a(0).parse().unwrap_or(0)),
                    "CreateSpecificGameplay" if shooting_gallery(&a(1)) => gallery.pending.push(crate::shooting_gallery::Start {
                        id: a(0).parse().unwrap_or(0),
                        name: a(1),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    "CreateSpecificGameplay" if crate::races::race_gameplay(&a(1)) => races.pending.push(crate::races::Start {
                        id: a(0).parse().unwrap_or(0),
                        name: a(1),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    // A race's (or a gallery's) keeper calling the player over.
                    "CreateSpecificGameplay" if crate::races::entice_gameplay(&a(1)) => {
                        let param = |k: &str| args.iter().skip(2).find_map(|p| p.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
                        if let Some(keeper) = param("EnticeSystemSettings/hidChallengeKeeper/EntityID").and_then(|v| v.parse().ok()) {
                            races.entices.retain(|e| e.keeper != keeper);
                            races.entices.push(crate::races::Entice {
                                id: a(0).parse().unwrap_or(0),
                                keeper,
                                set: param("hidAIDialogIndex").and_then(|v| v.parse().ok()).unwrap_or(0),
                                gallery: a(1) == crate::races::GALLERY_ENTICE,
                            });
                        }
                    }
                    "CreateSpecificGameplay" if a(1) == CAR_CHASE => car_chase.pending.push(crate::car_chase::Start {
                        id: a(0).parse().unwrap_or(0),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    "CreateSpecificGameplay" if a(1) == INPUT_PROMPTS => {
                        let params = args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
                        prompts.start(a(0).parse().unwrap_or(0), &params);
                    }
                    "CreateSpecificGameplay" if a(1) == INTOXICATED => intoxication.pending.push(crate::intoxication::Start {
                        id: a(0).parse().unwrap_or(0),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    "CreateSpecificGameplay" if a(1) == BOSS_FIGHT => boss_fight.pending.push(crate::boss_fight::Start {
                        id: a(0).parse().unwrap_or(0),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    "EnableUnlimitedAmmo" => unlimited_ammo.0 = a(0) == "true" || a(0) == "1",
                    // Bound to another (on one of its bones): `parent, child, bone`.
                    "CAPI_Entity.Bind" => {
                        if let (Ok(parent), Ok(child)) = (a(0).parse(), a(1).parse()) {
                            binds.bind(parent, child, &a(2));
                        }
                    }
                    "CAPI_Entity.UnBind" => {
                        if let Ok(child) = a(1).parse() {
                            binds.unbind(child);
                        }
                    }
                    // A glow turned up or down: `entity, material, param,
                    // value, rate` (only `HDRMul` is ever turned).
                    "CAPI_Entity.UpdateMaterialFloat" if a(2) == "HDRMul" => {
                        if let (Ok(id), Ok(value)) = (a(0).parse(), a(3).parse()) {
                            glows.set(id, value, a(4).parse().unwrap_or(0.0));
                        }
                    }
                    "CreateSpecificGameplay" if a(1).starts_with("CSnipingChallenge") => sniping.pending.push(crate::sniping::Start {
                        id: a(0).parse().unwrap_or(0),
                        name: a(1),
                        params: args.iter().skip(2).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    }),
                    // A script decides a QTE: `QteSetResult <id> success|failure`.
                    // (In any case: BNG_010's dance sends `QTESETRESULT 4
                    // SUCCESS` to end it, and it had danced on 300 s.)
                    "SendGSFGenericEventToEntity" if a(2).eq_ignore_ascii_case("QteSetResult") => {
                        qtes.decided.push((a(3).parse().unwrap_or(0), a(4).eq_ignore_ascii_case("success")));
                    }
                    // A gallery's spots (its shooter's, its birds' boxes)
                    // registering, to the player: `<player>
                    // SpawnPointRegistration <kind> <spot>`.
                    "SendGSFGenericEventToEntity" if a(1).eq_ignore_ascii_case("SpawnPointRegistration") => {
                        if let Ok(spot) = a(3).parse::<u64>() {
                            if !gallery.spawn_points.iter().any(|(_, s)| *s == spot) {
                                gallery.spawn_points.push((a(2).to_string(), spot));
                            }
                        }
                    }
                    // A race's gates registering, to the player: `<player>
                    // GateRegisterEvent <gate> <bone> <bone> <index> <tolerance>`.
                    // A trial's clock started, or the trial failed (its
                    // scripts: off the zone too long).
                    "StartChallengeTimer" | "NotifyChallengerFailure" => trials.natives.push((name.clone(), a(0).parse().unwrap_or(0))),
                    "SendGSFGenericEventToEntity" if a(1).eq_ignore_ascii_case("GateRegisterEvent") => {
                        if let (Ok(id), Ok(index)) = (a(2).parse::<u64>(), a(5).parse::<u32>()) {
                            races.gates.retain(|g| g.id != id);
                            races.gates.push(crate::races::GateRegistration { id, index, tolerance: a(6).parse().unwrap_or(1.0) });
                        }
                    }
                    // A pulse of the pad (`Rumble <low> <high> <seconds>`:
                    // JAS_020's Grant's death scene, with each heartbeat).
                    "SendGSFGenericEventToEntity" if a(2).eq_ignore_ascii_case("Rumble") => {
                        let f = |i| a(i).parse().unwrap_or(0.0f32);
                        shakes.write(crate::shake::Shake::pulse(f(3), f(4), f(5)));
                    }
                    "SendGSFGenericEventToEntity" => {
                        intoxication.events.push(a(2).to_string());
                        host.gsf_events.push(a(2).to_string());
                    }
                    "PopUpEndOfGame" => host.end_of_game = true,
                    "DestroySpecificGameplay" => {
                        let id = a(0).parse().unwrap_or(0);
                        qtes.cancelled.push(id);
                        vines.cancelled.push(id);
                        sniping.cancelled.push(id);
                        boss_fight.cancelled.push(id);
                        intoxication.cancelled.push(id);
                        prompts.end(id);
                        chopper.cancelled.push(id);
                        car_chase.cancelled.push(id);
                        gallery.cancelled.push(id);
                        races.cancelled.push(id);
                    }
                    // The scripts' sound mixings, by name.
                    "StartSoundMixingFromLua" => mixings.start(&a(0)),
                    "StopSoundMixingFromLua" => mixings.stop(&a(0)),
                    "StopBinkVideo" => videos.stops.push(false),
                    "StopFullscreenVideo" => videos.stops.push(true),
                    // (Played by `script_sounds`: a looping one till the
                    // script stops it.)
                    "PlaySound" => {
                        let handle = a(0).parse().unwrap_or(0);
                        match fc3_story::values::Text(a(2)).sound() {
                            Some(event) => host.sounds_asked.push((handle, event, a(1).parse().ok().filter(|&e| e != fc3_story::PLAYER))),
                            None => host.due.push((now + 2.0, Due::Sound(handle))),
                        }
                    }
                    "StopSound" => {
                        let handle = a(0).parse().unwrap_or(0);
                        if host.sound_loops.remove(&handle).is_some() {
                            host.due.push((now, Due::Sound(handle)));
                        }
                    }
                    // (As the game's strings have them, HTML: the original
                    // HUD's box shows their bullets, icons and colours.)
                    "HudText" => {
                        ui.hints.insert(a(0).parse().unwrap_or(0), (a(2), a(3)));
                    }
                    // A shop a script opens (a shopkeeper used): the game's
                    // own, opened as he is used; its closing is told
                    // (`ui_interaction_exited`).
                    "StartUIInteraction" => host.ui_interaction = Some(now),
                    // A scene starting clears the spent arrows lying about
                    // (`PlaySequence`: none stuck in the set).
                    "DeleteAllArrowPickups" => host.sweep_arrows = true,
                    // A character made a kind of character (Amanaki's flower
                    // girl): its idle and walk theirs.
                    "CAPI_NPC.SetMetaCharacterType" => {
                        if let (Ok(id), Ok(kind)) = (a(0).parse(), a(1).parse()) {
                            metas.wanted.insert(id, kind);
                        }
                    }
                    // How a group gets about from now on (`AgentLocomotionModifier`:
                    // 0 as ever, 1 limping, 2 in a panic).
                    "SetLocomotionType" => {
                        let gait = a(1).parse::<f32>().unwrap_or(0.0) as u8;
                        let members = host.story.group_members(&a(0));
                        debug!("story: {members:?} told to get about in way {gait}");
                        for id in members {
                            metas.gaits.insert(id, gait);
                        }
                    }
                    "MusicState" => music.request(&a(0), a(1) == "play"),
                    "CAPI_Player.StartPhoneCall" => ui.phone = Some((plain(&a(2)), a(3) == "true", 0.0)),
                    "CFCXMusicService:SetMissionMTParameters" => {
                        let on = a(2) == "true" || a(2) == "1";
                        music.set_level(&a(0), if on { a(1).parse::<f32>().unwrap_or(0.0) as u8 } else { 0 });
                    }
                    "HudTextHidden" => {
                        ui.hints.remove(&a(0).parse().unwrap_or(0));
                    }
                    // A HUD popup (the mission area's warning as the player
                    // leaves it): the game's string by its id in the hint
                    // box, until hidden (-1) or its timer (s) runs out.
                    "DisplayCustomUIMsg" => {
                        let text = a(0).parse::<u32>().ok().and_then(|id| host.story.data().strings.get(id).map(str::to_string));
                        match text.filter(|_| a(1) == "true" || a(1) == "1") {
                            Some(text) => {
                                ui.hints.insert(POPUP_HINT, (String::new(), text));
                                if let Some(secs) = a(2).parse::<f32>().ok().filter(|s| *s > 0.0) {
                                    host.due.push((now + secs, Due::HidePopup));
                                }
                            }
                            None => {
                                ui.hints.remove(&POPUP_HINT);
                            }
                        }
                    }
                    "ChecklistObjective" => {
                        let id = a(1).parse().unwrap_or(0);
                        if a(0) == "true" {
                            ui.checklist.insert(id, plain(&a(2)));
                        } else {
                            ui.checklist.remove(&id);
                        }
                    }
                    // (A queued tutorial (`PushTutorialBox`: no answer awaited)
                    // once only: SQW_C4's tells of the WANTED posters each
                    // time its graph starts, while none has been done, and a
                    // checkpoint's reload starts it again.)
                    "ShowTutorialBox" if args.len() >= 6 && !progress.tutorials.insert(plain(&a(1)).replace('\n', " ")) => {}
                    "ShowDialogBox" | "ShowTutorialBox" => {
                        let dialog = name == "ShowDialogBox";
                        // (A dialog's package, footer and amounts; a queued
                        // tutorial's prompt and priority.)
                        let reward = (dialog && a(4).to_ascii_lowercase().contains("sidequestbox"))
                            .then(|| BoxReward { title: plain(&a(5)), amounts: [plain(&a(6)), plain(&a(7))] });
                        let box_ = StoryBox {
                            id: a(0).parse().unwrap_or(0), title: plain(&a(1)), body: plain(&a(2)), choice: a(3) == "true",
                            prompt: Some(plain(&a(4))).filter(|p| !dialog && !p.is_empty()),
                            reward,
                            html: a(2),
                        };
                        // A high-priority tutorial goes immediately after the
                        // current box, keeping that box's answer target intact.
                        if !dialog && a(5) == "true" && !ui.boxes.is_empty() {
                            ui.boxes.insert(1, box_);
                        } else {
                            ui.boxes.push_back(box_);
                        }
                    }
                    // The player's zip line: held on to by ignoring his
                    // `exitZipline` signal (the box asks this first, and
                    // ignores the signal itself), or dropped.
                    "CAPI_Pawn.PreventPawnFromDetachingFromZipline" | "CAPI_Pawn.PermitPawnToDetachFromZipline" => {}
                    "CAPI_Pawn.RemovePawnFromZipline" if a(0) == fc3_story::PLAYER.to_string() => scripted.drop_zipline = true,
                    // What a mission does to the player.
                    "CAPI_Player.SetIgnorePlayerSignal" => {
                        if a(2) == "true" || a(2) == "1" {
                            scripted.ignored.insert(a(1));
                        } else {
                            scripted.ignored.remove(&a(1));
                        }
                    }
                    "CAPI_Player.SetMovementSensitivity" => scripted.movement = a(1).parse().unwrap_or(1.0f32).clamp(0.0, 2.0),
                    // The player held still while a script turns his view
                    // to something (`PlayerLookAtModifier`'s lockPlayer, a
                    // mission bomb's countdown: the "observer" beautifier),
                    // and let go.
                    "CAPI_Pawn.PushBeautifier" if a(0) == fc3_story::PLAYER.to_string() && a(1).eq_ignore_ascii_case("observer") => {
                        scripted.observers += 1;
                    }
                    "CAPI_Pawn.PopBeautifier" if a(0) == fc3_story::PLAYER.to_string() && a(1).eq_ignore_ascii_case("observer") => {
                        scripted.observers = scripted.observers.saturating_sub(1);
                        if scripted.observers == 0 {
                            scripted.observer_angle = None;
                        }
                    }
                    // How far the observer may look about (the mission
                    // bomb's 40 degrees; its eye speed, 2, the look's own).
                    "CAPI_NPC.WriteBlackBoardFloat" if a(0) == fc3_story::PLAYER.to_string() && a(1) == "ObserverEyeAngle" => {
                        scripted.observer_angle = a(2).parse::<f32>().ok().filter(|d| d.is_finite() && *d >= 0.0);
                    }
                    "EnableGodMode" => scripted.god = a(0) != "0" && a(0) != "false",
                    "SetHudVisible" => scripted.hud_hidden = a(0) == "0" || a(0) == "false",
                    "OverrideShopMenu" => shop_override.set(a(0) == "true" || a(0) == "1", a(1).parse().unwrap_or(0), a(2).parse().unwrap_or(0)),
                    "CAPI_Player.StartPostFX" | "CAPI_Player.StopPostFX" => {
                        let on = name.ends_with("StartPostFX");
                        if a(0) == fc3_story::PLAYER.to_string() { postfx.request(&a(1), on); }
                        match a(1).to_ascii_lowercase().as_str() {
                            "blackscreennowfx" => scripted.fade = if on { (1.0, 1.0, 0.0) } else { (0.0, 0.0, 0.0) },
                            "blackscreenfx" | "fadetoblackfx" => scripted.fade = (scripted.fade.0, if on { 1.0 } else { 0.0 }, 0.6),
                            _ => {}
                        }
                    }
                    "CAPI_Entity.SetVisibility" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            if a(1) == "false" || a(1) == "0" {
                                hidden.0.insert(id);
                            } else {
                                hidden.0.remove(&id);
                            }
                        }
                    }
                    "SetTimeOfDay" => {
                        let (h, m, sec) = (a(0).parse().unwrap_or(12.0f32), a(1).parse().unwrap_or(0.0f32), a(2).parse().unwrap_or(0.0f32));
                        clock.hours = h + m / 60.0 + sec / 3600.0;
                    }
                    "SetTimeScale" => clock.speed = crate::sky::CLOCK_SPEED * a(0).parse().unwrap_or(1.0f32).max(0.0),
                    // One of the player's camera shakes and pad rumbles.
                    "CAPI_Player.CameraShakeAndGamePadRumble" if a(0) == fc3_story::PLAYER.to_string() => {
                        shakes.write(crate::shake::Shake::new(&a(1), a(2).parse().unwrap_or(1.0)));
                    }
                    // The arm's tattoo shown or hidden.
                    "CAPI_Player.ShowTattoo" if a(0) == fc3_story::PLAYER.to_string() => {
                        let show = a(1) != "false" && a(1) != "0";
                        if tattoo.0 != show {
                            tattoo.0 = show;
                        }
                    }
                    // The scripts open an ability in the skill tree.
                    // The player made another of his pawns (`player, archetype`:
                    // the privateer on Hoyt's island; `fp::dress_arms`).
                    // The world map opened or closed (`map::ScriptedMap`);
                    // JAS_100's reveal of the outposts' zones, the one just
                    // taken (the player's nearest) fading.
                    // (Its tutorial's opening too: JAS_060's, the map shown as
                    // the first radio tower is taken.)
                    "ShowWorldMap" | "ShowWorldMapTutorial" => scripted_map.open = Some(a(0) == "true" || a(0) == "1"),
                    "ShowWorldMapOutpostReveal" => {
                        scripted_map.reveal = outposts
                            .list
                            .iter()
                            .filter(|o| o.liberated)
                            .filter_map(|o| Some((o.zone.as_ref()?.id, o.centre.distance(t.translation))))
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .map(|z| z.0);
                        scripted_map.open = Some(true);
                    }
                    // A line held in the interaction prompt (`show, string`;
                    // `false, -1` takes it down).
                    "DisplayInteractionMessageUI" => {
                        scripted.message = (a(0) == "true" || a(0) == "1").then(|| a(1).parse::<u32>().ok()).flatten();
                    }
                    // The privateer's uniform on or off (HOY_020 on: Hoyt's
                    // men take the player for one of theirs from then on,
                    // `pass_for_privateer`), its tutorial once.
                    "CAPI_Player.EquipCostume" if a(0) == fc3_story::PLAYER.to_string() => {
                        let on = a(1) == "true" || a(1) == "1";
                        let data = host.story.data();
                        let title = data.strings.get(UNIFORM_TITLE).unwrap_or("Privateer Uniform").to_string();
                        if on && !progress.costume && progress.tutorials.insert(title.clone()) {
                            let body = plain(data.strings.get(UNIFORM_TEXT).unwrap_or("Privateers will not attack unless provoked"));
                            ui.boxes.push_back(StoryBox { id: 0, title, body, choice: false, prompt: None, ..Default::default() });
                        }
                        progress.costume = on;
                    }
                    "CAPI_Player.SwitchPlayerPawn" if a(0) == fc3_story::PLAYER.to_string() => {
                        progress.pawn = Some(a(1)).filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("player:MainCharacter/PawnPlayer"));
                    }
                    "CAPI_Player.SetAbilityUpgradable" if a(0) == fc3_story::PLAYER.to_string() => {
                        // (The wingsuit isn't a skill: enabling it, as JAS_170's
                        // brief does before the plane, hands it over, and the
                        // parachute that ends its flights. The mission then
                        // shows both's controls as the player drops 390 m,
                        // and without them he fell to his death.)
                        if a(1) == "SP_Wingsuit" {
                            for gear in [crate::freefall::WINGSUIT, crate::freefall::PARACHUTE] {
                                progress.upgrades.entry(gear.to_string()).or_insert(1);
                            }
                        }
                        progress.upgradable.insert(a(1));
                    }
                    // A script group opened (shop items, handbook pages).
                    "UnlockItemsFromScript" => {
                        progress.unlocks.insert(a(0));
                    }
                    // Rewards and fees the scripts hand out.
                    "CAPI_Player.GivePlayerXP" | "CAPI_Player.GivePlayerOutpostXPBonus" if a(0) == fc3_story::PLAYER.to_string() => {
                        let amount = a(1).parse::<f64>().unwrap_or(0.0).max(0.0) as u32;
                        if amount > 0 {
                            let reason = if name == "CAPI_Player.GivePlayerXP" { "Bonus" } else { "Outpost bonus" };
                            xp_gain.write(crate::progression::XpGain { amount, reason });
                        }
                    }
                    "CAPI_Player.AddPlayerMoney" | "CAPI_Player.WithdrawPlayerMoney" | "CAPI_Player.SetPlayerMoney" if a(0) == fc3_story::PLAYER.to_string() => {
                        let amount = a(1).parse::<f64>().unwrap_or(0.0).max(0.0) as u32;
                        match name.as_str() {
                            "CAPI_Player.AddPlayerMoney" => {
                                progress.add_money(amount);
                            }
                            "CAPI_Player.WithdrawPlayerMoney" => progress.money = progress.money.saturating_sub(amount),
                            _ => progress.money = amount.min(progress.money_cap()),
                        }
                    }
                    // The camera drawn by a script, and put away.
                    "CAPI_Player.DrawGadget" if a(0) == fc3_story::PLAYER.to_string() && a(1).eq_ignore_ascii_case("binoculars") => {
                        scripted.camera_drawn = scripted.has_camera();
                    }
                    "CAPI_Pawn.Holster" | "CAPI_Pawn.ForceHolster" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.camera_drawn = false;
                        scripted.tracker_drawn = false;
                        scripted.holstered = true;
                    }
                    // A weapon drawn by a script (`WieldInventory`'s
                    // DrawWeapon: `player, category, class, name, force`):
                    // the one named, else the first carried of its class or
                    // category. (JAS_130's ride hands the player the GM-94
                    // so, for the trucks behind; it had stayed on whatever
                    // was in hand.)
                    // The tracking device taken out (WIL_010's, once picked
                    // up: `tracking_device`, forced), if it's carried.
                    "CAPI_Pawn.DrawWeapon" if a(0) == fc3_story::PLAYER.to_string() && a(1).eq_ignore_ascii_case("tracking_device") => {
                        scripted.tracker_drawn = scripted.gadgets.iter().any(|g| g.to_ascii_lowercase().ends_with("/gps"));
                        debug!("story: the tracking device {}", if scripted.tracker_drawn { "in hand" } else { "not carried" });
                    }
                    // A radio tower's marker hidden or shown again (`panel,
                    // hide`: the `RadioTowerModifier` box).
                    "HideRadioTowerObjectiveMarker" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            if a(1) == "true" || a(1) == "1" {
                                if let Some(e) = data.entities.get(&id) {
                                    host.hidden_towers.insert(id, to_bevy(e.pos));
                                }
                            } else {
                                host.hidden_towers.remove(&id);
                            }
                        }
                    }
                    // What it tracks (`player, entity`; none for nothing).
                    "CAPI_Player.UpdateDeviceToTrack" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.tracked = a(1).parse::<u64>().ok().and_then(|id| data.entities.get(&id)).map(|e| to_bevy(e.pos));
                    }
                    "CAPI_Pawn.DrawWeapon" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.tracker_drawn = false;
                        if let Ok(mut inv) = inventory.single_mut() {
                            let named = Some(a(3)).filter(|n| !n.is_empty()).and_then(|n| weapon_def(&inv, &n, &host.story.data()));
                            let kind = |c: crate::weapons::WeaponClass| {
                                use crate::weapons::WeaponClass as W;
                                if !a(2).is_empty() {
                                    return hunt_class(&a(2)) == Some(c) || (a(2).eq_ignore_ascii_case("carlgustav") && c == W::Launcher);
                                }
                                match a(1).to_ascii_lowercase().as_str() {
                                    "handtohand" => c == W::Melee,
                                    "secondary" => c == W::Pistol,
                                    "primary" => matches!(c, W::Smg | W::Rifle | W::Shotgun | W::Sniper | W::Lmg),
                                    "special" => matches!(c, W::Launcher | W::Bow | W::Flamethrower | W::GrenadeLauncher),
                                    _ => false,
                                }
                            };
                            let slot = match named {
                                Some(def) => inv.slots.iter().position(|s| s.def == def),
                                None => inv.slots.iter().position(|s| kind(inv.defs[s.def].class)),
                            };
                            debug!("story: draw {:?} ({:?})", slot.map(|i| inv.defs[inv.slots[i].def].name), args);
                            if let Some(i) = slot.filter(|i| *i != inv.current) {
                                // (Put away and drawn as a switch is.)
                                let away = inv.def().holster;
                                inv.current = i;
                                inv.reloading = 0.0;
                                inv.switching = away + inv.def().draw;
                                inv.cooldown = inv.cooldown.max(inv.switching);
                                scripted.redraw = true;
                            }
                        }
                    }
                    // The player's field of view set, or given back (`player,
                    // degrees, seconds, on`).
                    // The player's stance (`player, stance`: 0 standing, 1
                    // crouched; the swimming and lying ones are the
                    // engine's own) and his sprint stopped.
                    "CAPI_Pawn.SetPawnStance" if a(0) == fc3_story::PLAYER.to_string() => match a(1).parse::<f32>().map(|s| s as u8) {
                        Ok(0) => scripted.stance = Some(false),
                        Ok(1) => scripted.stance = Some(true),
                        _ => {}
                    },
                    "CAPI_Player.SetSprinting" if a(0) == fc3_story::PLAYER.to_string() && matches!(a(1).as_str(), "false" | "0") => {
                        scripted.break_sprint = true;
                    }
                    // The player's air (`player, use oxygen, level 0..1`).
                    "CAPI_Player.SetOxygenLevel" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.no_drowning = a(1) == "false" || a(1) == "0";
                        scripted.oxygen = Some(a(2).parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0));
                        debug!("story: oxygen {:?}{}", scripted.oxygen, if scripted.no_drowning { " (no drowning)" } else { "" });
                    }
                    "CAPI_Player.SetPlayerFOV" if a(0) == fc3_story::PLAYER.to_string() => {
                        let on = a(3) == "1" || a(3) == "true";
                        scripted.fov = (on.then(|| a(1).parse::<f32>().ok()).flatten(), a(2).parse().unwrap_or(0.0));
                    }
                    // The player shown elsewhere on the maps (`on, x, y, z`).
                    "OverridePlayerPosition" => {
                        let f = |i: usize| a(i).parse::<f32>().unwrap_or(0.0);
                        scripted.map_position = (a(0) == "true" || a(0) == "1").then(|| to_bevy([f(1), f(2), f(3)]));
                    }
                    "CAPI_Pawn.SetWeaponVisibility" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.weapon_hidden = !(a(1) == "true" || a(1) == "1");
                    }
                    // A placed object's light switch: an outpost's flag in
                    // the rebels' colours as it's taken.
                    "SetEnableSaveGame" => host.save_disabled = !(a(0) == "1" || a(0) == "true"),
                    // A character set alight (`pawn`: the `Burn` box,
                    // CIT_050's reinforcements; `burning`).
                    "StartBurning" => ignitions.0.extend(a(0).parse::<u64>().ok()),
                    // A combat helper's target switched on or off (`marker,
                    // 0|1`: `staged_fire`).
                    "SetTargetActive" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            target_markers.switched.insert(id, a(1) == "1" || a(1) == "true");
                        }
                    }
                    "CAPI_Entity.LightMaterialOveride" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            if a(1) == "true" || a(1) == "1" {
                                light_switches.0.insert(id);
                            } else {
                                light_switches.0.remove(&id);
                            }
                        }
                    }
                    // A script's success screen (an outpost's flag
                    // controller, as it's taken): the game's string as a card.
                    "DisplaySuccessScreenUI" => {
                        if let Ok(text) = a(0).parse::<u32>() {
                            ui.cards.push(MissionCard::Success { text });
                        }
                    }
                    "CAPI_Pawn.SetNoWeaponMode" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.no_weapon = a(1) == "true" || a(1) == "1";
                        debug!("story: weapon {}", if scripted.no_weapon { "put away" } else { "back" });
                    }
                    "CAPI_Pawn.SetAutoDraw" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.auto_draw = a(1) == "1" || a(1) == "true";
                        if let (true, Some(def), Ok(mut inv)) = (scripted.auto_draw, scripted.last_granted.take(), inventory.single_mut()) {
                            if let Some(i) = inv.slots.iter().position(|s| s.def == def) {
                                inv.current = i;
                            }
                            scripted.redraw = true;
                        }
                    }
                    "CAPI_Player.AddArmor" if a(0) == fc3_story::PLAYER.to_string() => {
                        progress.armour = progress.armour.max(a(1).parse::<f32>().unwrap_or(0.0));
                    }
                    "CAPI_Player.EnableWholeTattoo" if a(0) == fc3_story::PLAYER.to_string() => progress.whole_tattoo = true,
                    // Abilities lent for a while, by their bonus plan.
                    "CAPI_Player.AddBonusPlan" if a(0) == fc3_story::PLAYER.to_string() => {
                        progress.removed_plans.remove(&a(1).to_ascii_lowercase());
                        progress.bonus_plans.insert(a(1).to_ascii_lowercase());
                    }
                    "CAPI_Player.RemoveBonusPlan" if a(0) == fc3_story::PLAYER.to_string() => {
                        progress.bonus_plans.remove(&a(1).to_ascii_lowercase());
                        progress.removed_plans.insert(a(1).to_ascii_lowercase());
                    }
                    // Loot a mission needs kept back from the shop (`player,
                    // item, how many`), and let go.
                    "CAPI_Pawn.AddProtectedLootItem" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let (Ok(id), Ok(n)) = (a(1).parse::<f64>(), a(2).parse::<f64>()) {
                            progress.protected_loot.insert(id as u32, n.max(0.0) as u32);
                        }
                    }
                    "CAPI_Pawn.RemoveProtectedLootItem" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(id) = a(1).parse::<f64>() {
                            progress.protected_loot.remove(&(id as u32));
                        }
                    }
                    "CAPI_Player.RemoveLootItem" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let (Ok(id), Ok(n)) = (a(1).parse::<f64>(), a(2).parse::<f64>()) {
                            let id = id as u32;
                            let left = progress.loot.get(&id).copied().unwrap_or(0).saturating_sub(n.max(0.0) as u32);
                            if left == 0 {
                                progress.loot.remove(&id);
                            } else {
                                progress.loot.insert(id, left);
                            }
                        }
                    }
                    "CAPI_Player.GiveAmmoToPlayer" if a(0) == fc3_story::PLAYER.to_string() => {
                        // Magazines for every gun carried.
                        if let Ok(mut inv) = inventory.single_mut() {
                            let clips = a(1).parse::<f64>().unwrap_or(1.0).max(0.0) as u32;
                            let classes: Vec<(crate::weapons::WeaponClass, u32)> = inv.slots.iter().map(|s| (inv.defs[s.def].class, inv.defs[s.def].magazine)).collect();
                            for (class, magazine) in classes {
                                inv.add_ammo(class, magazine * clips);
                            }
                        }
                    }
                    "CAPI_Player.RefillGadgetAmmo" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(mut inv) = inventory.single_mut() {
                            match a(1).to_ascii_lowercase().as_str() {
                                "grenade" => inv.grenades = inv.grenades.max(perks.grenade_cap),
                                "molotov" => inv.molotovs = inv.molotovs.max(crate::weapons::MOLOTOV_CAP),
                                "c4" => inv.c4 = inv.c4.max(perks.explosive_cap),
                                "mine" => inv.mines = inv.mines.max(perks.explosive_cap),
                                _ => {}
                            }
                        }
                    }
                    "CAPI_Pawn.HealPawn" if a(0) == fc3_story::PLAYER.to_string() => {
                        heal = true;
                    }
                    // The player's ammunition topped up: every weapon's
                    // (no weapon named), else that weapon's, to the count
                    // given or its most.
                    "CAPI_Pawn.RefillWeaponAmmo" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(mut inv) = inventory.single_mut() {
                            let only = Some(a(1)).filter(|w| !w.is_empty()).and_then(|w| host.weapon_def(&inv, &w));
                            let count = a(2).parse::<u32>().ok().filter(|&n| n > 0);
                            let inv = &mut *inv;
                            for slot in inv.slots.iter_mut().filter(|s| only.is_none_or(|d| s.def == d)) {
                                let d = &inv.defs[slot.def];
                                slot.mag = d.magazine;
                                slot.reserve = count.unwrap_or(d.max_reserve).min(d.max_reserve.max(1));
                            }
                        }
                    }
                    "CAPI_Pawn.RemoveAllInventory" | "CAPI_Pawn.RemoveAllWeapon" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(mut inv) = inventory.single_mut() {
                            inv.slots.clear();
                            inv.current = 0;
                            if name.ends_with("RemoveAllInventory") {
                                (inv.grenades, inv.molotovs, inv.c4, inv.mines) = (0, 0, 0, 0);
                                scripted.gadgets.clear();
                            }
                            crate::weapons::settle_unarmed(&mut inv);
                        }
                    }
                    "CAPI_Pawn.SpawnWeapon" if a(0) == fc3_story::PLAYER.to_string() => {
                        if a(1).starts_with("gadgets:") {
                            scripted.gadgets.insert(a(1));
                        }
                        if let Ok(mut inv) = inventory.single_mut() {
                            // (By the shop's models too: a trial's
                            // `weapons:FC3/STGW-90`, the game's STG-90.)
                            if let Some(def) = host.weapon_def(&inv, &a(1)) {
                                let wname = inv.defs[def].name;
                                crate::weapons::grant_weapon(&mut inv, wname, 4);
                                scripted.last_granted = Some(def);
                                if scripted.auto_draw {
                                    if let Some(i) = inv.slots.iter().position(|s| s.def == def) {
                                        inv.current = i;
                                    }
                                }
                                // (Known to the story by the script's name:
                                // what waits for it to spawn hears it.)
                                if a(1).contains('.') {
                                    scripted.granted.insert(def, a(1));
                                }
                            } else {
                                // One the game carries as no weapon of its own
                                // (the IED's remote: the charges it sets off):
                                // carried as far as the story can tell, so what
                                // waits for it to spawn hears it.
                                if a(1).to_ascii_lowercase().contains("ied") {
                                    inv.c4 = (inv.c4 + 1).min(perks.explosive_cap.max(1));
                                }
                                scripted.gadgets.insert(a(1));
                            }
                        }
                    }
                    // A weapon the player lets go of (the `DropWeapon` box:
                    // WIL_020's briefing makes room for the flamethrower so;
                    // by the id scripts know it by), as one taken back.
                    "CAPI_Pawn.RemoveWeapon" | "CAPI_Pawn.DropWeapon" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(mut inv) = inventory.single_mut() {
                            if let Some(def) = weapon_def(&inv, &host.story.item_name(&a(1)), &data) {
                                inv.slots.retain(|w| w.def != def);
                                inv.current = inv.current.min(inv.slots.len().saturating_sub(1));
                                crate::weapons::settle_unarmed(&mut inv);
                            }
                        }
                    }
                    "CAPI_Entity.SetPhysicsEnabled" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            placements.set_physics(id, a(1) != "false" && a(1) != "0");
                        }
                    }
                    // A prop set loose (`entity`: the `PhysicsModifier`
                    // box's StartPhysics, to each of its group).
                    "CAPI_Entity.StartPhysOnEntity" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            placements.loose.insert(id);
                        }
                    }
                    // A script's Flash movie over the game (JAS_030's title,
                    // `fc3_logo`, over the logo's video): its player made,
                    // its movie loaded (`player, path id, ...`), the player
                    // taken away.
                    "UICreatePlayer" => {}
                    "UILoadMovie" => {
                        if let (Ok(id), Ok(movie)) = (a(0).parse::<u64>(), a(1).parse::<u64>()) {
                            ui.movies.push((id, Some(movie)));
                        }
                    }
                    "CFCXDominoUiManager:DestroyPlayer" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            ui.movies.push((id, None));
                        }
                    }
                    // A prop pushed toward an entity (`entity, amplitude,
                    // toward, ...`: SAM_020's barrels rolled down at the
                    // player, JAS_200's): set loose and given the push.
                    "CAPI_Entity.AddPhysicsImpulseToEntity" => {
                        let toward = a(2).parse::<u64>().ok().and_then(|t| data.position(t)).map(to_bevy);
                        if let (Ok(id), Ok(amp), Some(toward)) = (a(0).parse::<u64>(), a(1).parse::<f32>(), toward) {
                            placements.loose.insert(id);
                            placements.impulses.push((id, amp, toward));
                        }
                    }
                    // An entity resized (`entity, scale`).
                    "CAPI_Entity.SetScale" => {
                        if let (Ok(id), Ok(scale)) = (a(0).parse::<u64>(), a(1).parse::<f32>()) {
                            placements.set_scale(id, scale);
                        }
                    }
                    // The player's controls narrowed to an input action map.
                    "CAPI_Player.PushPlayerActionMap" if a(0) == fc3_story::PLAYER.to_string() => action_maps.push(&a(1)),
                    "CAPI_Player.RemovePlayerActionMap" if a(0) == fc3_story::PLAYER.to_string() => action_maps.remove(&a(1)),
                    "CAPI_Player.SetPlayerActionMap" if a(0) == fc3_story::PLAYER.to_string() => action_maps.set(&a(1)),
                    "CAPI_Player.LockPlayerActionMap" if a(0) == fc3_story::PLAYER.to_string() => action_maps.lock(&a(1)),
                    "CAPI_Player.UnlockPlayerActionMap" if a(0) == fc3_story::PLAYER.to_string() => action_maps.unlock(),
                    // A move played on a character by name, and stopped.
                    "CAPI_AI.StartPlayAnim" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            pawn_anims.requests.push(crate::pawn_anims::Request::Play { pawn, name: a(1), looping: a(2) == "true", quiet: false, done: None });
                        }
                    }
                    "CAPI_AI.StopPlayAnim" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            pawn_anims.requests.push(crate::pawn_anims::Request::Stop { pawn });
                        }
                    }
                    // A move the player plays by name: the arms' own, where
                    // the first-person set has it (a mission's bomb placed
                    // and set off: `MissionBomb`, the remote's first-person
                    // moves; its holster before has none).
                    "CAPI_Pawn.PlayAnimation" if a(0) == fc3_story::PLAYER.to_string() => {
                        let gesture = [("PlaceMissionBomb", r"special\ied|place"), ("DetonateMissionBomb", r"special\ied|detonate")]
                            .into_iter()
                            .find(|(name, _)| fc3_domino::path_id(name) == a(1))
                            .map(|(_, g)| g);
                        if let Some(g) = gesture {
                            fp.gesture = Some(g);
                        }
                    }
                    // A move on a character (`pawn, move's path id, layer,
                    // ...`: JAS_030's first struggle's pirate after it, a
                    // warrior's guard loop, Riley after her torture).
                    "CAPI_Pawn.PlayAnimation" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            host.actor_moves.push((pawn, a(1)));
                        }
                    }
                    // A character set at an anchor (`pawn, anchor`), for the
                    // move he plays there.
                    "CAPI_Pawn.AttachAnchor" => {
                        let anchor = a(1).parse::<u64>().ok().and_then(|id| data.entities.get(&id)).map(|e| Transform {
                            translation: to_bevy(e.pos),
                            rotation: Quat::from_array(fc3_formats::world::angles_to_bevy_quat(e.angles)),
                            scale: Vec3::ONE,
                        });
                        if let (Ok(pawn), Some(at)) = (a(0).parse::<u64>(), anchor) {
                            placements.place(pawn, at);
                        }
                    }
                    // The player turned to look at an entity.
                    "CAPI_Player.SetPlayerLookAngles" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Some(at) = a(1).parse::<u64>().ok().and_then(|id| data.position(id)).map(to_bevy) {
                            let d = at - (t.translation + Vec3::Y * (p.eye - crate::player::HALF_HEIGHT));
                            p.yaw = (-d.x).atan2(-d.z);
                            p.pitch = d.y.atan2(Vec2::new(d.x, d.z).length());
                        }
                    }
                    // Turned to angles (`player, pitch, roll, yaw`, degrees;
                    // the yaw as an entity's, about up from north).
                    "CAPI_Player.SetPlayerLookAnglesFromAngles" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let (Ok(pitch), Ok(yaw)) = (a(1).parse::<f32>(), a(3).parse::<f32>()) {
                            p.pitch = pitch.to_radians().clamp(-1.5, 1.5);
                            p.yaw = yaw.to_radians();
                        }
                    }
                    // A character's army: the player's foe (red), on his
                    // side (grey) or out of the fight (neutral).
                    "CAPI_NPC.SwitchArmy" => {
                        if let (Ok(id), Ok(army)) = (a(0).parse::<u64>(), a(1).parse::<u8>()) {
                            debug!("story: {id} to army {army}");
                            host.armies.insert(id, army);
                        }
                    }
                    // A pawn's hostility or alliance with armies set or
                    // cleared (`pawn, mask`: blue 1, red 2, grey 4, neutral
                    // 8, green 16, yellow 32).
                    "CAPI_NPC.SetHostileWithArmyMask"
                    | "CAPI_NPC.ClearHostileWithArmyMask"
                    | "CAPI_NPC.SetAlliedWithArmyMask"
                    | "CAPI_NPC.ClearAlliedWithArmyMask" => {
                        if let (Ok(id), Ok(mask)) = (a(0).parse::<u64>(), a(1).parse::<f32>()) {
                            let hostile = name.contains("Hostile");
                            let set = name.starts_with("CAPI_NPC.Set");
                            host.relations.entry(id).or_default().change(hostile, set, mask as u8);
                        }
                    }
                    // How much of other characters' gunfire a group takes
                    // (`group, level`: 0 none to 4 at once; 5 the level
                    // again, 6 all of it).
                    "NPC_SetDamage" => {
                        let level = a(1).parse::<f32>().unwrap_or(3.0) as u8;
                        for id in host.story.group_members(&a(0)) {
                            let entry = host.npc_damage.entry(id).or_insert((3, true));
                            match level {
                                5 => entry.1 = true,
                                6 => entry.1 = false,
                                l => *entry = (l, true),
                            }
                        }
                    }
                    // A usable thing a script makes unusable, or usable again
                    // (`entity, on`: JAS_060's radio tower zip line).
                    "CAPI_Entity.SetUsableEntityUsability" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            if matches!(a(1).as_str(), "true" | "1") {
                                host.unusable.remove(&id);
                            } else if let Some(at) = host.story.data().entities.get(&id).map(|e| to_bevy(e.pos)) {
                                host.unusable.insert(id, at);
                            }
                        }
                    }
                    // A character vehicles can't hurt by ramming (`pawn, on`).
                    "CAPI_Entity.SetImmuneToCollisions" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            if matches!(a(1).as_str(), "true" | "1") {
                                host.collision_immune.insert(id);
                            } else {
                                host.collision_immune.remove(&id);
                            }
                        }
                    }
                    // An order called out by someone of an army (`army,
                    // group, action`: 0 regroup, 1 disperse).
                    "PlayAIContextDialog" => {
                        let army = a(0).parse::<f32>().unwrap_or(1.0) as u8;
                        let group = if a(1) == fc3_domino::INVALID_ID { Vec::new() } else { host.story.group_members(&a(1)) };
                        let stimulus = if a(2).parse::<f32>().unwrap_or(0.0) as u8 == 1 { "inform_order_disperse" } else { "inform_order_regroup" };
                        host.order_calls.push((army, group, stimulus));
                    }
                    // The bodies lying beyond a range of the player cleared.
                    "FindAndRemoveEntitiesOutOfRange" => {
                        if let Ok(range) = a(0).parse::<f32>() {
                            host.body_cleanup = Some(range);
                        }
                    }
                    // A threatening action shown to whoever sees its maker
                    // (`SetVisualStim`'s emitter: the player).
                    "RegisterThreateningAction" => {
                        if a(0).parse::<u64>().ok() == Some(fc3_story::PLAYER) {
                            host.player_threat = true;
                        } else {
                            debug!("story: a threatening action by {}, not the player's, isn't shown", a(0));
                        }
                    }
                    // A group told to look for cover afresh
                    // (`SetReEvaluateCover`: `group, fact, true`).
                    "SetAIFactBool" if a(1) == "ReEvaluateCover" => {
                        let members = host.story.group_members(&a(0));
                        host.recover.extend(members);
                    }
                    // A group that takes its hurt without flinching or
                    // turning on whoever hurt it (`SetNPCFact`, `group,
                    // Domino_IgnoreHurt, on`).
                    "SetAIFactBool" if a(1) == "Domino_IgnoreHurt" => {
                        let on = a(2) == "true" || a(2) == "1";
                        for id in host.story.group_members(&a(0)) {
                            host.ignore_hurt.insert(id, on);
                        }
                    }
                    // An alarm box a script switched (`id, state`).
                    "SetAlarmState" => {
                        if let (Ok(id), Ok(state)) = (a(0).parse::<u64>(), a(1).parse::<u8>()) {
                            host.alarm_sets.push((id, state));
                        }
                    }
                    // A group's senses held (`PawnSetImpairedState`: 0 not,
                    // 1 fully, a captive tied up; 2 minimally, one held at
                    // gunpoint).
                    "SetImpairedState" => {
                        let state = a(1).parse::<f32>().unwrap_or(0.0) as u8;
                        for id in host.story.group_members(&a(0)) {
                            debug!("story: {id} impaired {state}");
                            host.impaired.insert(id, state);
                        }
                    }
                    // A burnable region kept burnt from now on (WIL_020's
                    // fields, through a reload; `fire::keep_burnt_ground`).
                    "CAPI_Entity.SaveBurnedRegionEntity" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            progress.burnt_regions.insert(id);
                        }
                    }
                    // A character's own loot group's chance (`entity, group
                    // name, percent`: HOY_020's VIP who has the note).
                    "CAPI_Entity.UpdateLootItemDropPercentage" => {
                        if let (Ok(pawn), Ok(percent)) = (a(0).parse::<u64>(), a(2).parse::<f32>()) {
                            host.loot_chances.insert((pawn, a(1)), percent);
                        }
                    }
                    // How a group makes its way to its fight
                    // (`SetProgressionMode`: `group, perProgressionMode, n`).
                    "SetAIFactInt" if a(1) == "perProgressionMode" => {
                        let mode = a(2).parse::<f32>().unwrap_or(1.0) as u8;
                        for id in host.story.group_members(&a(0)) {
                            host.progression.insert(id, mode);
                        }
                    }
                    // Tagging allowed on a character (1) or not (0, its tag
                    // taken off), or its tag put on at once.
                    "CAPI_Entity.ChangeTagActivation" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            let on = !matches!(a(1).as_str(), "0" | "false");
                            debug!("story: {id} taggable {on}");
                            host.taggable.insert(id, on);
                            if !on {
                                host.tag_now.remove(&id);
                            }
                        }
                    }
                    "CAPI_Entity.ValidateTag" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            debug!("story: {id} tagged");
                            host.tag_now.insert(id);
                        }
                    }
                    // The throwable the player holds ready: a trial's.
                    "CAPI_Player.SelectThrowGadget" if a(0) == fc3_story::PLAYER.to_string() => {
                        let gadget = a(1).to_ascii_lowercase();
                        host.throw_choice = if gadget.contains("molotov") {
                            Some(crate::controls::Action::Molotov)
                        } else if gadget.contains("grenade") {
                            Some(crate::controls::Action::Grenade)
                        } else {
                            host.throw_choice
                        };
                    }
                    // A static breakable broken outright (the
                    // `StaticBreakableBreaker` box: BAM_040's temple
                    // collapsing, DEN_040's caches).
                    "CAPI_Entity.DestroyCompoundObject" | "BreakMetaBreakable" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            breaks.break_now(id);
                        }
                    }
                    // A compound object forced to a state (`entity, state`:
                    // 0 its whole one, the first; past it broken, as
                    // SAM_020's door blown by its C4 and DOC_020's windows
                    // are).
                    "CAPI_Entity.SendForceState" => {
                        if let (Ok(id), Ok(state)) = (a(0).parse::<u64>(), a(1).parse::<f32>()) {
                            if state >= 1.0 {
                                breaks.break_now(id);
                            }
                        }
                    }
                    // Breakables kept whole (`MetaBreakableModifier`: a group
                    // switched off or made undamageable, and back).
                    "SetMetaBreakableEnabled" | "SetMetaBreakableImmuneToDamage" => {
                        let on = matches!(a(1).as_str(), "true" | "1");
                        let immune = if name == "SetMetaBreakableEnabled" { !on } else { on };
                        for id in host.story.group_members(&a(0)) {
                            breaks.set_immune(id, immune);
                        }
                    }
                    // A placed RealTree sized, grown or stopped.
                    "CAPI_Entity.UpdateRealTreeRegen" => {
                        if let (Ok(id), Ok(size)) = (a(0).parse::<u64>(), a(1).parse::<f32>()) {
                            debug!("tree growth: {id} sized {size}");
                            trees.set(id, size);
                        }
                    }
                    "CAPI_Entity.SetRealTreeGrowthSpeed" => {
                        if let (Ok(id), Ok(size), Ok(speed), Ok(growth)) = (a(0).parse::<u64>(), a(1).parse::<f32>(), a(2).parse::<f32>(), a(3).parse::<u64>())
                        {
                            debug!("tree growth: {id} to {size} at {speed} a second");
                            trees.grow(id, size, speed, growth);
                        }
                    }
                    "CAPI_Entity.StopRealTreeGrowth" => {
                        if let (Ok(id), Ok(growth)) = (a(0).parse::<u64>(), a(1).parse::<u64>()) {
                            trees.stop(id, growth);
                        }
                    }
                    "CAPI_Player.AddGadget" if a(0) == fc3_story::PLAYER.to_string() => {
                        let item = host.story.item_name(&a(1));
                        // (A throwable given is a full stack of it: a trial's
                        // grenades.)
                        if let Ok(mut inv) = inventory.single_mut() {
                            let lower = item.to_ascii_lowercase();
                            if lower.contains("frag_grenade") {
                                inv.grenades = inv.grenades.max(perks.grenade_cap);
                            } else if lower.contains("molotov") {
                                inv.molotovs = inv.molotovs.max(crate::weapons::MOLOTOV_CAP);
                            }
                        }
                        scripted.gadgets.insert(item);
                    }
                    "CAPI_Player.EnableAnimalLooting" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.animal_looting = a(1) != "false" && a(1) != "0";
                    }
                    "CAPI_Player.EnablePlantLooting" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.plant_looting = a(1) != "false" && a(1) != "0";
                    }
                    "CAPI_Vehicle.VehicleUseTakeSeat" | "CAPI_Vehicle.VehicleUseExit" => seat_requests.native(&name, &args),
                    // The player put out of a vehicle (`ForceExitVehicle`:
                    // `vehicle, pawn`; SAM_015's road, JAS_220's runway), as a
                    // script's exit.
                    "CAPI_Vehicle.ForceLeaveVehicle" | "CAPI_Vehicle.TryLeaveVehicle" => {
                        seat_requests.native("CAPI_Vehicle.VehicleUseExit", &[a(0), a(1)]);
                    }
                    "CAPI_Player.ForceSetPlayerInVehicle" => seat_requests.force_player(&args),
                    "CAPI_Vehicle.StartVehicleFollowPath" | "CAPI_Vehicle.StopVehicleFollowPath" | "CAPI_Vehicle.SetVehicleSpeed" => {
                        vehicle_paths.native(&name, &args, &host.story.data());
                    }
                    "CAPI_Player.GiveMedpacksToPlayer" | "CAPI_Player.RemoveMedpacksToPlayer" => {
                        if let Ok(mut stats) = stats.single_mut() {
                            apply_medpack_command(&mut stats.medkits, perks.medkit_cap, &name, &args);
                        }
                    }
                    "CAPI_Player.RemoveGadget" if a(0) == fc3_story::PLAYER.to_string() => {
                        let name = host.story.item_name(&a(1));
                        scripted.gadgets.retain(|g| !g.eq_ignore_ascii_case(&name));
                    }
                    "CAPI_Player.RemoveAllGadget" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.gadgets.clear();
                        if let Ok(mut inv) = inventory.single_mut() {
                            (inv.grenades, inv.molotovs, inv.c4, inv.mines) = (0, 0, 0, 0);
                        }
                    }
                    "CAPI_Pawn.BackupInventory" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(inv) = inventory.single() {
                            scripted.backup_inventory(inv);
                        }
                    }
                    "CAPI_Pawn.RestoreBackupInventory" if a(0) == fc3_story::PLAYER.to_string() => {
                        if let Ok(mut inv) = inventory.single_mut() {
                            scripted.restore_inventory(&mut inv);
                        }
                    }
                    // A character's weapons taken away and given back (the
                    // narrative's companion holstering for a talk: backed
                    // up, removed, restored): hidden from his hand meanwhile
                    // (`holster_characters`).
                    "CAPI_Pawn.RemoveAllWeapon" | "CAPI_Pawn.RemoveAllInventory" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            host.holstered.insert(pawn);
                        }
                    }
                    "CAPI_Pawn.RestoreBackupInventory" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            host.holstered.remove(&pawn);
                        }
                    }
                    "CAPI_Pawn.BackupInventory" => {}
                    // A character's weapon put away or hidden (`pawn, on`, and
                    // `pawn, visible`: WIL_050's Oliver, a prisoner, unarmed
                    // in the convoy), as when they're taken from him.
                    "CAPI_Pawn.SetNoWeaponMode" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            if a(1) == "true" || a(1) == "1" {
                                host.holstered.insert(pawn);
                            } else {
                                host.holstered.remove(&pawn);
                            }
                        }
                    }
                    "CAPI_Pawn.SetWeaponVisibility" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            if a(1) == "false" || a(1) == "0" {
                                host.holstered.insert(pawn);
                            } else {
                                host.holstered.remove(&pawn);
                            }
                        }
                    }
                    // A group at ease or on its guard at its posts (`group,
                    // 0|1`: an outpost's defenders turn cautious once they
                    // fight, 35 graphs).
                    "SetIdleSubState" => {
                        let cautious = a(1) == "1";
                        let members = host.story.group_members(&a(0));
                        info!("story: group {} {} ({} members)", a(0), if cautious { "cautious" } else { "at ease" }, members.len());
                        for id in members {
                            if cautious {
                                host.cautious.insert(id);
                            } else {
                                host.cautious.remove(&id);
                            }
                        }
                    }
                    // A companion's harm (`companion, share`): JAS_130's
                    // riders deal none, the trucks behind left to the player.
                    "CAPI_Companion.CompanionSetDamage" => {
                        if let (Ok(id), Ok(share)) = (a(0).parse::<u64>(), a(1).parse::<f32>()) {
                            host.companion_damage.insert(id, share.max(0.0));
                        }
                    }
                    // A storm brought on, or the sky left fair, for a while
                    // (`<factor> <seconds>`), and let go (`<seconds>`).
                    "SetScriptedStormFactorOverride" => {
                        env_overrides.storm = Some((a(0).parse().unwrap_or(1.0), a(1).parse().unwrap_or(0.0)));
                    }
                    "RemoveScriptedStormFactorOverride" => env_overrides.storm = None,
                    // A preset put over the world's environment, or taken off
                    // (`Set<Kind>Override <guid or name> <seconds>`,
                    // `Remove<Kind>Override` with the same).
                    n if n.starts_with("Set") && n.ends_with("Override") && !a(0).trim().is_empty() => {
                        env_overrides.active.insert(n["Set".len()..n.len() - "Override".len()].to_string(), a(0));
                        env_overrides.seconds = a(1).parse().unwrap_or(0.0);
                    }
                    n if n.starts_with("Remove") && n.ends_with("Override") => {
                        let kind = &n["Remove".len()..n.len() - "Override".len()];
                        if env_overrides.active.get(kind).is_some_and(|g| g.trim().eq_ignore_ascii_case(a(0).trim())) {
                            env_overrides.active.remove(kind);
                            env_overrides.seconds = a(1).parse().unwrap_or(0.0);
                        }
                    }
                    // An effect on a character's bone (`pawn, effect, bone,
                    // handle, tag, turn, offset`), and stopped by its tag.
                    "CAPI_Pawn.SpawnParticle" => {
                        if let (Ok(pawn), Ok(effect)) = (a(0).parse::<u64>(), a(1).parse::<u64>()) {
                            let f = |i: usize| a(i).parse::<f32>().unwrap_or(0.0);
                            let (bone, tag) = (a(2).parse().unwrap_or(0), a(4).parse().unwrap_or(0));
                            pawn_fx.requests.push(crate::pawn_fx::Request { pawn, effect, bone, tag, offset: [f(6), f(7), f(8)] });
                        }
                    }
                    // Something flashing for the player's eye (`entity, on,
                    // r, g, b, flashes a second`), or not.
                    "CAPI_Entity.SetShimmerOnEntity" => {
                        if let Ok(id) = a(0).parse::<u64>() {
                            let f = |i: usize| a(i).parse::<f32>().unwrap_or(-1.0);
                            let on = a(1) == "true" || a(1) == "1";
                            shimmers.script.insert(id, on.then(|| ([f(2), f(3), f(4)], f(5))));
                        }
                    }
                    // The sky turned about another axis for a scene's light
                    // (`ChangeSunOrientation`), and back.
                    "SetSunYaw" => {
                        let yaw = a(0).parse::<f32>().unwrap_or(fc3_story::SKY_YAW as f32);
                        clock.axis_yaw = (yaw != fc3_story::SKY_YAW as f32).then_some(yaw);
                    }
                    // An effect played once where the script puts it (`id,
                    // effect, "x y z", angles`); none where it knew no place.
                    "CreateParticle" => {
                        let at: Vec<f32> = a(2).split_whitespace().filter_map(|v| v.parse().ok()).collect();
                        if let (Ok(effect), [x, y, z]) = (a(1).parse::<u64>(), at.as_slice()) {
                            if [*x, *y, *z] != [0.0; 3] {
                                pawn_fx.placed.push((effect, [*x, *y, *z]));
                            }
                        }
                    }
                    "CAPI_Pawn.StopToDestroyParticle" | "CAPI_Pawn.DestroyParticle" => {
                        if let Ok(pawn) = a(0).parse::<u64>() {
                            pawn_fx.stops.push((pawn, a(1).parse().unwrap_or(0)));
                        }
                    }
                    // A character's or vehicle's health on the HUD, by the
                    // name given (`show, entity, name id`), or taken off.
                    "DisplayHealthBar" => {
                        scripted.health_bar =
                            (a(0) == "true").then(|| HealthBar { entity: a(1).parse().unwrap_or(0), name: a(2).parse().unwrap_or(0), fraction: 1.0 });
                    }
                    // The HUD's parts hidden and shown again (a tutorial's,
                    // a scene's): `<movie> HideUIElement|ShowUIElement <parts>`.
                    "UISendEventToPlayer" if a(0).eq_ignore_ascii_case("SINGLE HUD") && matches!(a(1).as_str(), "HideUIElement" | "ShowUIElement") => {
                        let hide = a(1) == "HideUIElement";
                        for part in a(2).split('|').map(|p| p.trim().to_ascii_lowercase()).filter(|p| !p.is_empty()) {
                            if hide {
                                scripted.hud_parts_hidden.insert(part);
                            } else {
                                scripted.hud_parts_hidden.remove(&part);
                            }
                        }
                    }
                    // Nothing for the host to do: kept by the story itself
                    // (who holds a character, a companion's orders, contextual
                    // actions' states), or already so here (a weapon a script
                    // spawned is carried as it spawns; the camera's near
                    // plane is a centimetre already for close-ups; inputs
                    // aren't held over).
                    "CAPI_AI.AcquireControl"
                    | "CAPI_Companion.CompanionSetLead"
                    | "CAPI_Companion.CompanionSetFollow"
                    | "CAPI_Companion.CompanionSetWait"
                    | "ToggleContextualActionState"
                    | "CAPI_Pawn.AddWeapon"
                    | "CAPI_Player.SetCloseUpCamera"
                    | "CAPI_Player.ResetInputs" => {}
                    // (The engine's own budgets and streaming: nothing here
                    // limits entities or pauses the world's loading.)
                    "EnableHighPerfEntityLimiter" | "IgnoreEntityLimiter" | "WorldLoaderPause" => {}
                    // (An outpost's flag controller, as it's taken, puts away
                    // its safehouse's locked-state block, `mblockLockedState
                    // MissionBlock`: the engine's own outpost flow, which
                    // `outposts` plays here, alarms and reinforcements and
                    // all; the block never runs. A vehicle kept out of the
                    // motion blur, JAS_080's truck, isn't drawn apart: ours
                    // smears the whole view as it turns, and only while a
                    // clip asks for it.)
                    "SafeHouseDeactivateMissionBlock" | "SafeHouseDeactivateMissionBlockOnUnlock" | "CAPI_Pawn.SetMotionBlurExclusion" => {}
                    // (The bomb placing, `MissionBomb`: the player's state
                    // machine shut down and restored about the stun, which
                    // the story's own state callbacks play; and the view's
                    // near plane switched over as the bomb goes down, which
                    // ours keeps as it is.)
                    "CAPI_Pawn.ShutdownGOSM" | "CAPI_Pawn.RestoreGOSM" | "CAPI_Pawn.SetNearZ" => {}
                    // (The bomb's remote made ready and put away: its moves are
                    // played by name, `PlayAnimation`.)
                    "CAPI_Pawn.SetupMissionIED" => {}
                    // (No movie of the interface has a `ShowUIEvent`: JAS_240
                    // B30's "interaction".)
                    "UISendEventToPlayer" if a(1) == "ShowUIEvent" => {}
                    "CAPI_NPC.WriteBlackBoardFloat" if a(1) == "ObserverEyeSpeed" => {}
                    // (JAS_130's chase, as the player goes to the back seat:
                    // the engine's passenger aim, worked in the seat's frame,
                    // turned round to face back. Ours aims from the view, up
                    // as the mouse goes up, facing any way.)
                    "CAPI_Player.AddBoolFact" if a(1) == "Domino_PassengerVehicleShooterInvertPitch" => {}
                    // (An encounter's people marked as in it, and out again,
                    // for the engine's behaviour trees, which nothing here
                    // reads: our encounters keep their own.)
                    "SetAIFactBool" if a(1) == "Domino_IsInEncounterFact" => {}
                    // (JAS_150_B20, as it begins, takes the "swim"
                    // beautifier off the player's view: ours swims with its
                    // own, nothing to take off.)
                    "CAPI_Pawn.PopBeautifier" if a(1).eq_ignore_ascii_case("swim") => {}
                    // (No HUD movie listens for the Bangkok flashbacks' own
                    // event: BNG_010's and BNG_030's `ShowBangkok`.)
                    "UISendEventToPlayer" if a(1) == "ShowBangkok" => {}
                    // (A minigame's resources, loaded with its keeper: the
                    // race and the table are the host's own.)
                    "CreateSpecificGameplay" if a(1).ends_with("ResourceContainer") => {}
                    // (The minigames that find their gameplay among those
                    // running themselves: the drinking game, poker, knives.)
                    "CreateSpecificGameplay" if played_gameplay(&host, a(0).parse().unwrap_or(0), &a(1)) => {}
                    // (A prop's own simple animation: already looping it
                    // plays, `prop_anims`; the flag controller sets the
                    // outpost's flag waving again.)
                    "CAPI_Entity.PlaySimpleAnimation" => {}
                    // The player's weapon drawn by a script (`WieldInventory`'s
                    // LuaDraw): heard drawn again.
                    "CAPI_Pawn.Draw" if a(0) == fc3_story::PLAYER.to_string() => {
                        scripted.camera_drawn = false;
                        scripted.redraw = true;
                    }
                    // The machete drawn as JAS_240's ceremonial knife (`player,
                    // IsChineseSwordEquipped, on`: the hallucination's
                    // burning knife, drawn and held up), and put back. The
                    // weapon slots the same scene sets (`equippedweapon`,
                    // `desiredweapon` 0) are the blade's.
                    "CAPI_Pawn.SetPMSValueBool" if a(0) == fc3_story::PLAYER.to_string() && a(1) == "IsChineseSwordEquipped" => {
                        scripted.ceremonial_knife = a(2) == "true" || a(2) == "1";
                        debug!("story: the ceremonial knife {}", if scripted.ceremonial_knife { "in hand" } else { "put away" });
                        if scripted.ceremonial_knife {
                            if let Ok(mut inv) = inventory.single_mut() {
                                let blade = inv.slots.iter().position(|s| inv.defs[s.def].class == crate::weapons::WeaponClass::Melee);
                                if let Some(i) = blade.filter(|i| *i != inv.current) {
                                    let away = inv.def().holster;
                                    inv.current = i;
                                    inv.reloading = 0.0;
                                    inv.switching = away + inv.def().draw;
                                    inv.cooldown = inv.cooldown.max(inv.switching);
                                    scripted.redraw = true;
                                }
                            }
                        }
                    }
                    "CAPI_Pawn.SetPMSValueEnum" if a(0) == fc3_story::PLAYER.to_string() && matches!(a(1).as_str(), "equippedweapon" | "desiredweapon") => {}
                    // (A pawn made usable or not: kept by the story, its
                    // `use_target`s.)
                    "SendCommandEventToEntity" if a(1) == "SetUsability" => {}
                    // (Told once a run, for finding what scripts ask that
                    // nothing plays: RUST_LOG=story_unplayed=debug.)
                    other => {
                        static TOLD: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
                        if TOLD.lock().is_ok_and(|mut t| t.get_or_insert_default().insert(other.to_string())) {
                            debug!(target: "story_unplayed", "story: native {other} not played ({:?})", args.iter().take(4).collect::<Vec<_>>());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if heal {
        if let Some(h) = health.as_mut() {
            h.current = h.max;
        }
    }
    // (`FC3_STORY_CONSOLE`, tests: the scripts' own console lines too.)
    let console = std::env::var_os("FC3_STORY_CONSOLE").is_some();
    for line in host.story.take_log() {
        // (A script's error said aloud: one in a box's callback leaves its
        // graph waiting for good, as SAM_015's bomb's remote did.)
        if line.starts_with("script error") {
            warn!("story: {line}");
        } else if line.starts_with("called-in") {
            info!("story: {line}");
        } else if !line.starts_with("console:") {
            debug!("story: {line}");
        } else if console {
            info!("story {line}");
        }
    }
    let unknown = host.story.take_unknown_calls();
    if std::env::var("FC3_DOMINO_TRACE").is_ok() {
        for call in unknown {
            info!("script native not provided: {call}");
        }
    }
}

#[derive(Component)]
struct BoxPanel(u64);

/// The story's boxes on the original interface (`original_ui`'s
/// `MessageBox.feu`): whether it shows them now (ours stands down), and an
/// answer given there (its buttons clicked: true to accept).
#[derive(Resource, Default)]
pub struct BoxMovie {
    pub shown: bool,
    pub answer: Option<bool>,
}

const USE_HOLD_SECONDS: f32 = 0.5;

#[derive(Default)]
pub(crate) struct StoryInteraction {
    target: Option<u64>,
    held: f32,
    latched: bool,
}

/// Script inventory adjustments aren't crafting or looting: they change the
/// carried count without generating a recipe callback or consuming leaves.
fn apply_medpack_command(count: &mut u32, capacity: u32, name: &str, args: &[String]) -> bool {
    if args.first().and_then(|a| a.parse::<u64>().ok()) != Some(fc3_story::PLAYER) { return false; }
    let Some(amount) = args.get(1).and_then(|a| a.parse::<u32>().ok()) else { return false; };
    match name {
        "CAPI_Player.GiveMedpacksToPlayer" => *count = count.saturating_add(amount).min(capacity),
        "CAPI_Player.RemoveMedpacksToPlayer" => *count = count.saturating_sub(amount),
        _ => return false,
    }
    true
}

impl StoryInteraction {
    fn advance(&mut self, target: Option<u64>, pressed: bool, dt: f32) -> bool {
        if !pressed {
            *self = Self::default();
            return false;
        }
        if self.latched {
            return false;
        }
        if self.target != target {
            self.target = target;
            self.held = 0.0;
        }
        if target.is_none() {
            self.held = 0.0;
            return false;
        }
        self.held += dt.max(0.0);
        if self.held >= USE_HOLD_SECONDS {
            self.latched = true;
            return true;
        }
        false
    }
}

/// Mission use triggers are driven by the player's real interact control,
/// before ordinary pickups, reloads and vehicles can claim the same press.
#[allow(clippy::too_many_arguments)]
pub(crate) fn story_interactions(
    host: Option<NonSendMut<StoryHost>>,
    state: Res<State<GameState>>,
    time: Res<Time>,
    virtual_time: Res<Time<Virtual>>,
    ui: Res<StoryUi>,
    cinema: Res<crate::cinema::Cinema>,
    qtes: Res<crate::qte::Qtes>,
    cinematic: Res<crate::fp::Cinematic>,
    players: Query<(&Transform, &Player, &crate::combat::Health)>,
    mut actions: ResMut<crate::controls::ActionState>,
    settings: Res<crate::settings::Settings>,
    mut hud: ResMut<crate::hud::HudState>,
    mut hold: Local<StoryInteraction>,
) {
    let Some(mut host) = host else { return };
    if *state.get() != GameState::Playing || virtual_time.is_paused() || !ui.boxes.is_empty()
        || cinema.view.is_some() || qtes.active() || cinematic.0 > 0.0 {
        hold.held = 0.0;
        return;
    }
    let Ok((at, player, health)) = players.single() else { return };
    if health.dead || player.driving {
        *hold = StoryInteraction::default();
        return;
    }
    let pressed = actions.pressed(crate::controls::Action::Interact);
    let look = Quat::from_euler(EulerRot::YXZ, player.yaw, player.pitch, 0.0) * Vec3::NEG_Z;
    let eye = at.translation + Vec3::Y * (crate::player::EYE_HEIGHT - crate::player::HALF_HEIGHT);
    let target = host.story.use_target(to_dunia(at.translation), to_dunia(eye), to_dunia(look));
    // FC3_USE_DEBUG (tests): the usable pawns within 30 m, once a second.
    if std::env::var_os("FC3_USE_DEBUG").is_some() && time.elapsed_secs() as u32 != (time.elapsed_secs() - time.delta_secs()) as u32 {
        let here = to_dunia(at.translation);
        let near: Vec<_> = host.story.usable_pawns().into_iter().filter(|(_, p, _)| p.is_some_and(|p| (p[0] - here[0]).hypot(p[1] - here[1]) < 30.0)).collect();
        info!("use: pawns {near:?}, target {:?}", target.as_ref().map(|t| t.entity));
    }
    let used = hold.advance(target.as_ref().map(|t| t.entity), pressed, time.delta_secs());
    if target.is_some() || hold.latched {
        if pressed {
            actions.suppress(crate::controls::Action::Interact);
            if actions.gamepad_active {
                actions.suppress(crate::controls::Action::Reload);
            }
        }
    }
    let Some(target) = target else { return };
    let key = actions.label(crate::controls::Action::Interact, &settings);
    let progress = (hold.held / USE_HOLD_SECONDS).clamp(0.0, 1.0);
    hud.prompt = Some(if pressed && !hold.latched {
        format!("[{key}]  {}  {:.0}%", plain(&target.text), progress * 100.0)
    } else {
        format!("Hold [{key}]  {}", plain(&target.text))
    });
    if used {
        host.story.entity_event(target.entity, "Use", vec![Arg::id(fc3_story::PLAYER)]);
    }
}

/// The line a script holds in the interaction prompt (`ScriptedPlayer::message`),
/// unless something nearer to hand has it.
fn script_message(
    host: Option<NonSend<StoryHost>>,
    scripted: Res<ScriptedPlayer>,
    mut hud: ResMut<crate::hud::HudState>,
    (actions, settings): (Res<crate::controls::ActionState>, Res<crate::settings::Settings>),
) {
    let (Some(host), Some(id)) = (host, scripted.message) else { return };
    if hud.prompt.is_none() {
        if let Some(text) = host.story.data().strings.get(id) {
            hud.prompt = Some(prompt_text(&plain(text), &actions, &settings));
        }
    }
}

/// How near a door a script waits to see opened a trigger must be for the
/// autopilot to walk through the door rather than step into the trigger.
const DOOR_REACH: f32 = 12.0;

/// How near something a script waits to see destroyed must be for the
/// autopilot to go and break it (not across the island).
const DESTROY_REACH: f32 = 80.0;

/// A mission failing this soon after the autopilot stepped into a trigger
/// failed for it.
const FATAL_WITHIN: f32 = 2.0;
/// A step taken this soon (s) before a death is passed over for the one
/// before (`StoryHost::culprit`), unless it stepped into a trigger.
const CULPRIT_AT_ONCE: f32 = 0.25;
/// A script's killing blow this soon (s) after a step was the step's.
const SCRIPT_KILL_WITHIN: f32 = 5.0;
/// How near (m) the autopilot swings the machete from (its reach is 2.4).
const MACHETE_REACH: f32 = 1.8;
/// How long (s) the companion's leash keeps the player, dry, from going
/// after foes beyond it with the machete.
const DRY_LEASH_FOR: f32 = 45.0;
/// How long (s) after going after a foe beyond the leash the companion step
/// leaves the player be.
const LEASH_LET_GO_FOR: f32 = 5.0;
/// A pawn put to another action within this (s) of its last is on its
/// rounds: the story isn't stirred by it.
const ROUNDS_WITHIN: f32 = 180.0;
/// How near (m) a trigger no mission owns must be for the autopilot, on a
/// mission, to step into it.
const UNOWNED_REACH: f32 = 150.0;
/// As soon after (s), a mission failing; its scripts may warn a while first.
const FAILED_WITHIN: f32 = 6.0;
/// How quiet (s) the story is before the autopilot, with nothing else to do
/// on a mission, goes to an objective marker further than `MARKER_WALK_NEAR`
/// (m), to `MARKER_WALK_SHORT` (m) short of it.
const MARKER_WALK_AFTER: f32 = 30.0;
const MARKER_WALK_NEAR: f32 = 30.0;
const MARKER_WALK_SHORT: f32 = 8.0;
/// How near (m) the autopilot goes to something a mission waits on to come
/// into the world before it waits for it there.
const SPAWN_WALK_NEAR: f32 = 60.0;
/// The map markers' kinds that aren't objectives: activities, shops, the
/// challenge boards, missions' and quests' givers.
const NOT_OBJECTIVES: [u64; 5] = [0x058d_6bbd, 0x1350_8ab1, 0x0375_88d5, 0x82ca_abbe, 0x7d8e_4092];
/// How long (s) the autopilot stands by a man to take down before it is
/// set behind him again.
const TAKEDOWN_AGAIN: f32 = 5.0;
/// The givers' kinds among those: a mission's brief, a quest's giver.
const GIVERS: [u64; 2] = [0x82ca_abbe, 0x7d8e_4092];
/// How long (s) the autopilot has gone nowhere, nothing to do and no
/// mission on, before it goes to a giver; and how quiet the story is then
/// (a giver's poster comes into the world, its script with it, meanwhile).
const GIVER_WALK_AFTER: f32 = 30.0;
const GIVER_WALK_QUIET: f32 = 8.0;
/// How quiet (s) the story is before the autopilot goes after a character
/// only a health listener watches who has the mission's marker within this
/// far (m) of him, across the ground (SQC_070's first privateer stands
/// 6.2 m off his marker's foot).
const MARKED_FOE_AFTER: f32 = 15.0;
const MARKED_FOE_WITHIN: f32 = 12.0;
/// As near (m) an area's marker (its sub-kind `Area`: a place to search, a
/// camp) as a foe watched alone is to be gone after.
const MARKED_FOE_IN_AREA: f32 = 30.0;

/// The markers' sub-kinds that mark an area (`map_objectives`, `Area`).
fn area_subtypes() -> &'static std::collections::HashSet<u64> {
    static AREAS: std::sync::OnceLock<std::collections::HashSet<u64>> = std::sync::OnceLock::new();
    AREAS.get_or_init(|| {
        let text = std::fs::read_to_string(fc3_formats::cache::default_cache_root().join(fc3_formats::map_objectives::MAP_OBJECTIVES_REL)).unwrap_or_default();
        fc3_formats::map_objectives::from_text(&text)
            .unwrap_or_default()
            .iter()
            .flat_map(|t| t.subtypes.iter())
            .filter(|s| s.name.eq_ignore_ascii_case("Area"))
            .map(|s| s.id)
            .collect()
    })
}
/// How long (s) the autopilot has gone after a vehicle before a mission
/// failing is put down to it.
const WRECK_BLAMED_AFTER: f32 = 3.0;
/// How soon (s) after the autopilot first goes after a vehicle a mission
/// failing is put down to that first step.
const WRECK_AT_ONCE: f32 = 0.5;
/// How soon (s) after the autopilot shot at a foe not yet fighting a
/// mission failing is put down to that.
const PROVOKED_WITHIN: f32 = 3.0;
/// How soon (s) after a foe near saw the player, and how near (m), a
/// mission failing is put down to his being seen.
const SPOTTED_WITHIN: f32 = 1.5;
const SPOTTED_FROM: f32 = 80.0;
/// How long (s) the story may go quiet before the autopilot, creeping
/// through, shoots foes not yet fighting after all.
const HOLD_FIRE_GIVE_UP: f32 = 60.0;
/// What the fatal list keeps for an objective to creep through (shooting
/// foes not yet fighting, or being seen, failed it).
const PROVOKE: u64 = 0;
const PROVOKE_EVENT: &str = "provoke";
/// And for one under which it doesn't go off for rounds.
const ROUNDS_EVENT: &str = "rounds";
/// How soon (s) after going off for rounds a mission failing is put down to
/// it (the water tower's took 0.03), and how long the story may go quiet
/// before it goes off for them after all.
const FETCH_AT_ONCE: f32 = 0.15;
const STAY_DRY_GIVE_UP: f32 = 60.0;
/// How long the story is quiet before the autopilot leaves a region a
/// mission waits for the player to leave (short of the 25 s after which
/// it steps into triggers it used again).
const LEAVE_AFTER: f32 = 20.0;
/// How long (s) after a script last hurt the player the autopilot hurries.
const SCORCHED_FOR: f32 = 0.6;
/// How long the story is quiet before the autopilot goes near a place a
/// script waits for with a fight on still.
const NEAR_DESPITE_FIGHT: f32 = 60.0;
/// How long (s) no block has completed before the autopilot takes the next
/// step though the story isn't quiet (foes called in without end).
const ADVANCE_DESPITE_FIGHT: f32 = 90.0;

/// Just outside a region (Dunia), the nearest a few metres' steps away from
/// `from` in one of 16 directions, on the ground `ground` gives.
fn exit_point(shape: &fc3_story::triggers::Shape, from: [f32; 3], ground: impl Fn(f32, f32) -> Option<f32>) -> Option<[f32; 3]> {
    (0..16)
        .filter_map(|k| {
            let (s, c) = (k as f32 * std::f32::consts::TAU / 16.0).sin_cos();
            (1..100).map(|i| i as f32 * 4.0).find_map(|d| {
                let (x, y) = (from[0] + c * d, from[1] + s * d);
                let z = ground(x, y).unwrap_or(from[2]);
                // (And the spot itself, a step on, on its own ground: a
                // step past a corner went back into BAM_055's hot pool,
                // whose floor is below the ledge it found, and the player
                // was put in it again every frame.)
                let (ex, ey) = (x + c * 2.0, y + s * 2.0);
                let ez = ground(ex, ey).unwrap_or(z);
                (!shape.contains([x, y, z + 0.5]) && !shape.contains([ex, ey, ez + 0.5])).then_some((d, [ex, ey, ez]))
            })
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
}
/// How long (s) the story stays quiet, a companion leading, before the
/// autopilot steps into the triggers ahead itself.
const LED_STEP_AFTER: f32 = 15.0;
/// How near (m) the leader a trigger the autopilot then steps into is.
const LED_STEP_NEAR: f32 = 40.0;
/// How far an objective marker may be for the autopilot at the wheel to
/// drive to it, nothing else to drive into: not one beside it (on a
/// passenger), nor one across the island (a quest giver's).
const MARKER_DRIVE_NEAR: f32 = 15.0;
const MARKER_DRIVE_FAR: f32 = 400.0;

/// The triggers the autopilot learned to leave alone in earlier runs, kept
/// in the file `FC3_STORY_FATAL` names (one `id event` a line), if any: a
/// run from a checkpoint need not fail the mission again to learn them.
fn fatal_learned() -> Fatal {
    let Some(text) = std::env::var_os("FC3_STORY_FATAL").and_then(|p| std::fs::read_to_string(p).ok()) else { return Default::default() };
    parse_fatal(&text)
}

/// The triggers the autopilot leaves alone: those that killed the player,
/// always; those that failed the mission, while the objective then up is up
/// (JAS_200's trigger under the bridge lets the pirate boss go while he is
/// to be stopped, and ends the block once he's dead).
#[derive(Default)]
struct Fatal {
    always: std::collections::HashSet<(u64, String)>,
    under: std::collections::HashSet<(u64, String, u32)>,
    /// The objective up for the mission in progress.
    objective: Option<u32>,
}

impl Fatal {
    fn contains(&self, key: &(u64, String)) -> bool {
        self.always.contains(key) || self.objective.is_some_and(|o| self.under.contains(&(key.0, key.1.clone(), o)))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.always.len() + self.under.len()
    }
}

/// `id event` a line, or `id event<tab>objective` for one left alone while
/// that objective is up.
fn parse_fatal(text: &str) -> Fatal {
    let mut fatal = Fatal::default();
    for line in text.lines() {
        let (head, objective) = line.split_once('\t').map_or((line, None), |(h, o)| (h, Some(o.trim().parse::<u32>().ok())));
        let Some((id, event)) = head.trim().split_once(' ') else { continue };
        let (Ok(id), event) = (id.parse::<u64>(), event.trim().to_string()) else { continue };
        match objective {
            None => {
                fatal.always.insert((id, event));
            }
            Some(Some(o)) => {
                fatal.under.insert((id, event, o));
            }
            Some(None) => {}
        }
    }
    fatal
}

/// Leaves a trigger alone from now (while `objective` is up, if one is
/// given), and keeps it in `FC3_STORY_FATAL`'s file.
fn learn_fatal(fatal: &mut Fatal, id: u64, event: String, objective: Option<u32>) {
    let new = match objective {
        Some(o) => fatal.under.insert((id, event.clone(), o)),
        None => fatal.always.insert((id, event.clone())),
    };
    if new {
        if let Some(path) = std::env::var_os("FC3_STORY_FATAL") {
            use std::io::Write;
            let file = std::fs::OpenOptions::new().create(true).append(true).open(&path);
            let line = match objective {
                Some(o) => format!("{id} {event}\t{o}"),
                None => format!("{id} {event}"),
            };
            if let Err(e) = file.and_then(|mut f| writeln!(f, "{line}")) {
                warn!("story autopilot: can't keep the trigger left alone in {path:?}: {e}");
            }
        }
    }
}
/// A trigger and the others of its name on its layer about it, the trigger
/// first: a prefab's copies (the temple path's pieces,
/// `BAM_040_B70_fallingPath_Trigger`), or a numbered run of them
/// (`ProximityTrigger_fallingPathTest01`..`15`), though not the editor's
/// own numbering of nameless ones (`ProximityTrigger_31`).
fn fatal_namesakes(data: &fc3_story::data::StoryData, id: u64) -> Vec<u64> {
    let mut ids = vec![id];
    if let Some(me) = data.entities.get(&id) {
        let near = |p: [f32; 3]| (p[0] - me.pos[0]).hypot(p[1] - me.pos[1]) < NAMESAKES_WITHIN;
        let stem = |n: &str| {
            let s = n.trim_end_matches(|c: char| c.is_ascii_digit());
            let leaf = s.rsplit('/').next().unwrap_or(s).trim_end_matches('_');
            let named = !["ProximityTrigger", "TriggerRegionShape", "Trigger", "Region"].iter().any(|d| leaf.eq_ignore_ascii_case(d));
            (named && s.len() < n.len()).then(|| s.to_string())
        };
        let mine = stem(&me.name);
        let alike = |n: &str| n == me.name || mine.as_ref().is_some_and(|m| stem(n).as_ref() == Some(m));
        let mut more: Vec<u64> = data.entities.values().filter(|e| e.id != id && e.layer == me.layer && near(e.pos) && alike(&e.name)).map(|e| e.id).collect();
        more.sort_unstable();
        ids.extend(more);
    }
    ids
}

/// A fall killing the player this soon (s) after a step was the step's.
const FALL_FATAL_WITHIN: f32 = 12.0;
/// How long (s) the story is quiet, nothing else to step into, before the
/// autopilot tries a mission's trigger it learned to leave alone again.
const FATAL_RETRY_AFTER: f32 = 150.0;
/// Whether a trigger's own name says it fails the mission (CIT_060's
/// `OutOfZone`, stepped into seven times running; JAS_190's `NoSuitFail`).
fn names_a_failure(name: &str) -> bool {
    let leaf = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    leaf.contains("outofzone") || leaf.contains("fail")
}

/// Whether it is time to stir a foe out of cover from a fixed gun: the story
/// quiet a while (s), for some seconds of each stretch.
fn stirs_now(quiet: f32, now: f32) -> bool {
    const QUIET: f32 = 20.0;
    const EVERY: f32 = 40.0;
    const FOR: f32 = 8.0;
    quiet > QUIET && now.rem_euclid(EVERY) < FOR
}

/// How near (m) a trigger's namesakes are left alone with it.
const NAMESAKES_WITHIN: f32 = 150.0;

/// How long before the autopilot goes near a place again, gone out of reach.
const NEAR_AGAIN: f32 = 20.0;

/// How near (m) the player a briefing's triggers bring it into the
/// autopilot's focus beside the missions running.
const BRIEF_NEAR: f32 = 20.0;

/// How near (m) a flying helicopter a foe is shot rather than taken down.
const HELI_KEEP_OFF: f32 = 10.0;

/// How long (s) after a script's killing blow the autopilot takes no step.
const KILLING_BLOW_HOLD: f32 = 3.0;

/// How long (s) after a reload that followed a scripted kill the autopilot
/// goes on at once, without stopping to fight.
const HURRY_FOR: f32 = 10.0;
/// How long (s) after a reload, and how near (m) where a step got the
/// player killed, the autopilot goes on at once.
const HURRY_NEAR_FOR: f32 = 120.0;
/// How long (s) the missions in focus may go nowhere, the story stirring all
/// the while, before the triggers stepped into go again (and between such
/// goes).
const USED_RETRY_AFTER: f32 = 90.0;
/// How far (m) an objective's marker leads from a mounted gun taken up
/// under another objective for the autopilot to get off it.
const OFF_GUN_FOR_MARKER: f32 = 30.0;
const HURRY_NEAR: f32 = 60.0;

/// A man set behind for a takedown this many times within this long (s)
/// won't hold still, and is left a while.
const CHASE_MOST: u32 = 4;
const CHASE_WINDOW: f32 = 3.0;

/// The player, set by a foe a moment ago on what has since gone from under
/// him (a helicopter he stood on lifting off from HUR_040's beach), put down
/// on the ground below rather than left to fall 20 m to his death, as the
/// foe is given up on.
fn set_down_if_aloft(spatial: &avian3d::prelude::SpatialQuery, heights: &crate::terrain::Heightfield, me: Entity, at: &mut Transform, player: &mut Player) {
    let mine = at.translation.y - crate::player::HALF_HEIGHT;
    if let Some(ground) = heights.height_at(at.translation).filter(|g| mine - g > 3.0) {
        let below = floor_near(spatial, heights, me, at.translation.with_y(mine), mine - 2.0).filter(|f| mine - f < 2.5).unwrap_or(ground);
        let down = to_dunia(at.translation.with_y(below));
        teleport(at, player, down, 0.0);
    }
}

/// One more time the player is set by a man (`chased`: the man, since when,
/// how often): whether that's `CHASE_MOST` within `CHASE_WINDOW` (then the
/// count starts over).
fn chase_trips(chased: &mut (u64, f32, u32), id: u64, now: f32) -> bool {
    if chased.0 == id && now - chased.1 < CHASE_WINDOW {
        chased.2 += 1;
        if chased.2 >= CHASE_MOST {
            *chased = (0, 0.0, 0);
            return true;
        }
    } else {
        *chased = (id, now, 1);
    }
    false
}

/// How long (s) the autopilot's trigger step waits on the player being set
/// down after a step before going on regardless.
const SPAWN_WAIT: f32 = 30.0;

/// A side activity's block (a lost expedition, a supply run, a hunt, a
/// side quest), as the autopilot ranks the running missions.
fn side_mission(block: &str) -> bool {
    let b = block.to_ascii_uppercase();
    dlc_mission(&b) || b.starts_with("SQ")
}

/// The Lost Expeditions' missions (the DLC's labs).
fn dlc_mission(name: &str) -> bool {
    name.to_ascii_uppercase().starts_with("ULC_")
}
/// How long the running missions may go nowhere (no block completing)
/// before the autopilot, with nothing of theirs left to do, takes the
/// others' triggers too.
const FOCUS_GIVE_UP: f32 = 240.0;
/// Harm a script deals that kills whoever takes it.
const KILLING_BLOW: f32 = 1000.0;

/// A story character's body searched: scripts waiting for it hear
/// `OnLooting` (HOY_020's VIPs, searched for evidence).
fn story_searches(host: Option<NonSendMut<StoryHost>>, searched: Query<&crate::story_actors::StoryActor, Added<crate::pickups::Searched>>) {
    let Some(mut host) = host else { return };
    for a in &searched {
        debug!("story: {} searched", a.id);
        host.story.entity_event(a.id, "OnLooting", vec![]);
    }
}

/// Harm scripts deal lands on the player or the story's character it names.
fn story_damage(
    host: Option<NonSendMut<StoryHost>>,
    players: Query<Entity, With<Player>>,
    actors: Query<(Entity, &crate::story_actors::StoryActor)>,
    mut healths: Query<&mut crate::combat::Health>,
    mut damage: MessageWriter<crate::combat::DamageEvent>,
) {
    let Some(mut host) = host else { return };
    // Health a script sets: so much left (as much as it holds), or none, a
    // death as the harm below is.
    for (pawn, health) in std::mem::take(&mut host.health_sets) {
        let target = if pawn == fc3_story::PLAYER { players.single().ok() } else { actors.iter().find(|(_, a)| a.id == pawn).map(|(e, _)| e) };
        let Some(target) = target else { continue };
        let Ok(mut h) = healths.get_mut(target) else { continue };
        if h.dead {
            continue;
        }
        debug!("story: a script sets {pawn}'s health to {health}");
        if health > 0.0 {
            h.current = health.min(h.max);
        } else {
            host.damages.push((pawn, h.current + 1.0));
        }
    }
    let reloading = host.reload_at.is_some();
    for (pawn, amount) in std::mem::take(&mut host.damages) {
        // (Not on a player who died and is to be taken back to the last
        // checkpoint: what hurt him there doesn't follow him to where he
        // comes to meanwhile.)
        if pawn == fc3_story::PLAYER && reloading {
            continue;
        }
        let target = if pawn == fc3_story::PLAYER { players.single().ok() } else { actors.iter().find(|(_, a)| a.id == pawn).map(|(e, _)| e) };
        let Some(target) = target else { continue };
        debug!("story: a script deals {amount} to {pawn}");
        damage.write(crate::combat::DamageEvent {
            target,
            amount,
            kind: crate::combat::DamageKind::Fall,
            source: None,
            instigator: None,
            headshot: false,
            hit: crate::combat::Hit::Whole,
        });
    }
}

/// How far back from a spot to be seen the autopilot stops the vehicle it
/// drives, facing it.
const FOV_DRIVE_BACK: f32 = 10.0;

/// Explosives scripts set off go off where they are (a mission's bomb: a
/// C4 charge's blast), and blasts reach what scripts wait to see destroyed:
/// within the blast's reach it breaks, and the scripts hear
/// `CDestroyEvent`. Whatever else breaks (a script's
/// `DestroyCompoundObject`, a nearby breakable) they hear of too.
fn story_blasts(
    host: Option<NonSendMut<StoryHost>>,
    mut explosions: ParamSet<(MessageWriter<crate::weapons::Explosion>, MessageReader<crate::weapons::Explosion>)>,
    mut breaks: ResMut<crate::breakables::Breaks>,
) {
    let Some(mut host) = host else { return };
    for id in std::mem::take(&mut host.detonations) {
        let Some(at) = host.story.pose(id).map(|p| p.position) else { continue };
        info!("story: explosive {id} detonated");
        let (radius, damage) = crate::explosives::C4;
        explosions.p0().write(crate::weapons::Explosion { at: to_bevy(at), radius, damage, instigator: None, effect: Some(crate::authored_fx::blast::C4) });
    }
    let watched = host.story.watched_destructibles();
    for x in explosions.p1().read() {
        for (id, at) in &watched {
            if !breaks.is_immune(*id) && to_bevy(*at).distance(x.at) < x.radius * 0.5 + 2.0 {
                breaks.break_now(*id);
            }
        }
    }
    for id in std::mem::take(&mut breaks.news) {
        host.story.destroyed(id);
    }
}

/// The first waiting box: the game stops (time and input) until the player
/// accepts, or cancels one that asks.
#[allow(clippy::too_many_arguments)]
fn story_boxes(
    host: Option<NonSendMut<StoryHost>>,
    mut ui: ResMut<StoryUi>,
    mut actions: ResMut<crate::controls::ActionState>,
    settings: Res<crate::settings::Settings>,
    state: Res<State<GameState>>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    gamepads: Query<&Gamepad>,
    mut time: ResMut<Time<Virtual>>,
    mut paused: Local<bool>,
    panels: Query<(Entity, &BoxPanel)>,
    mut commands: Commands,
    mut accepted: Local<HashMap<String, u32>>,
    mut movie: ResMut<BoxMovie>,
) {
    let _slow = crate::story::Slow::new("story_boxes");
    let shown = ui.boxes.front().map(|b| b.id);
    // (Ours stands down while the original interface shows the box.)
    let elsewhere = movie.shown && *state.get() == GameState::Playing;
    for (e, panel) in &panels {
        if Some(panel.0) != shown || elsewhere {
            commands.entity(e).despawn();
        }
    }
    let Some(b) = ui.boxes.front() else {
        if std::mem::take(&mut *paused) && matches!(state.get(), GameState::Playing | GameState::MainMenu) {
            time.unpause();
        }
        return;
    };
    if !*paused || !time.is_paused() {
        time.pause();
        *paused = true;
    }
    let pad = actions.gamepad_active;
    let pad_pressed = |button| gamepads.iter().any(|g| g.just_pressed(button));
    // (The autopilot accepts whatever is asked.)
    // Raw edges preserve release-to-press semantics while the modal clears
    // ActionState every frame, and work even when a menu releases the cursor.
    let interact = match settings.binding(crate::controls::Action::Interact) {
        Some(crate::controls::Binding::Key(key)) => keys.just_pressed(key),
        Some(crate::controls::Binding::Mouse(button)) => mouse.just_pressed(button),
        None => false,
    };
    let accept = interact
        || keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter, KeyCode::Space])
        || pad_pressed(GamepadButton::South)
        || std::env::var("FC3_STORY_AUTOPILOT").is_ok()
        || std::env::var("FC3_STORY_RETRY_TEST").is_ok()
        || std::env::var("FC3_TRIAL_TEST").is_ok()
        || std::env::var("FC3_OUTPOST_FIRE_TEST").is_ok();
    // (Escape backs out of a question, and closes a box that asks nothing:
    // it doesn't pause the game under one, `menu`.)
    let escape = keys.just_pressed(KeyCode::Escape) && *state.get() == GameState::Playing;
    if escape {
        keys.clear_just_pressed(KeyCode::Escape);
    }
    let accept = accept || (escape && !b.choice);
    let mut cancel = b.choice && (keys.any_just_pressed([KeyCode::Backspace, KeyCode::KeyQ]) || escape || pad_pressed(GamepadButton::East));
    // (Its buttons clicked on the original interface.)
    let (accept, cancel_clicked) = match movie.answer.take() {
        Some(yes) => (yes, !yes),
        None => (accept, false),
    };
    cancel |= cancel_clicked;
    // (The autopilot, asked the same thing twice already, declines it the
    // third time: a supply run's `Do you want to retry?` after it can't
    // make the drop in time, which only ever reloaded it.)
    let mut accept = accept;
    if accept && b.choice && std::env::var("FC3_STORY_AUTOPILOT").is_ok() {
        let asked = accepted.entry(b.body.clone()).or_insert(0);
        if *asked >= 2 {
            info!("story autopilot: declines {:?} ({} times accepted)", b.title, asked);
            *asked = 0;
            accept = false;
            cancel = true;
        } else if !panels.iter().any(|(_, p)| p.0 == b.id) {
            *asked += 1;
        }
    }
    actions.clear();
    if !elsewhere && !panels.iter().any(|(_, p)| p.0 == b.id) {
        let fallback = match (b.choice, pad) {
            (true, false) => "[Enter]  Accept        [Esc]  Cancel",
            (true, true) => "A  Accept        B  Cancel",
            (false, false) => "[Enter]  Continue",
            (false, true) => "A  Continue",
        };
        // Authored tutorial captions (e.g. "New Tutorial") are not dismissal
        // instructions. Always expose the controls that this modal accepts.
        let prompt = b.prompt.as_ref().map(|p| prompt_text(p, &actions, &settings))
            .filter(|p| !p.trim().is_empty() && p != fallback)
            .map(|p| format!("{p}\n{fallback}")).unwrap_or_else(|| fallback.to_string());
        commands.spawn((
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.45)),
            GlobalZIndex(12),
            BoxPanel(b.id),
            children![(
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(16.0),
                    padding: UiRect::all(Val::Px(28.0)),
                    max_width: Val::Px(680.0),
                    border: UiRect::top(Val::Px(3.0)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.04, 0.05, 0.05, 0.92)),
                BorderColor::all(Color::srgb(1.0, 0.75, 0.2)),
                children![
                    (
                        Text::new(b.title.to_uppercase()),
                        TextFont { font_size: bevy::text::FontSize::Px(28.0), ..default() },
                        TextColor(Color::srgb(1.0, 0.82, 0.35))
                    ),
                    (
                        Text::new(prompt_text(&b.reward.as_ref().map_or_else(|| b.body.clone(), |r| format!("{}\n\n{}", b.body, r.line())), &actions, &settings)),
                        TextFont { font_size: bevy::text::FontSize::Px(19.0), ..default() },
                        TextColor(Color::srgb(0.93, 0.93, 0.9)),
                    ),
                    (Text::new(prompt), TextFont { font_size: bevy::text::FontSize::Px(16.0), ..default() }, TextColor(Color::srgba(0.85, 0.85, 0.8, 0.85))),
                ],
            )],
        ));
    }
    if !(accept || cancel) {
        return;
    }
    let id = b.id;
    ui.boxes.pop_front();
    ui.answered = Some(accept);
    if let Some(mut host) = host {
        // (The pause menu's own question: the mission given up, if he's
        // sure.)
        if id == ABANDON_BOX {
            if accept {
                host.story.abandon_mission();
            }
        } else if id == TRAVEL_BOX {
            // (Travelling gives up the mission he is on, as the question
            // said.)
            let to = host.travel_asked.take();
            if accept {
                if host.story.mission_in_progress().is_some() {
                    host.story.abandon_mission();
                }
                host.travel_due = to;
            }
        } else {
            host.story.box_answered(id, accept);
        }
    }
}

/// The box asking whether to give up the mission (the pause menu's Abandon
/// mission): no story box's id.
pub const ABANDON_BOX: u64 = u64::MAX - 0xAB;

/// The box asking whether to fast travel (the map's): no story box's id.
pub const TRAVEL_BOX: u64 = u64::MAX - 0xAC;

/// Asks whether to fast travel there, in the game's own words ("Fast travel
/// to this location?", and on a mission "... (This will abandon the current
/// mission.)", a quest's "... quest."); one he can't give up now he is told
/// so, and goes nowhere.
pub fn ask_travel(ui: &mut StoryUi, host: &mut StoryHost, to: crate::map::TravelTo) {
    let text = |id: u32, or: &str| host.story.data().strings.get(id).map_or_else(|| or.to_string(), str::to_string);
    let title = text(93093, "Fast Travel");
    let on = host.story.mission_in_progress();
    if on.is_some() && host.story.abandonable().is_none() {
        ui.boxes.push_back(StoryBox { id: TRAVEL_BOX, title, body: text(155592, "Cannot abandon the mission at this time."), choice: false, prompt: None, ..Default::default() });
        host.travel_asked = None;
        return;
    }
    let body = match on {
        Some(name) if side_mission(&name) => text(167577, "Fast travel to this location? (This will abandon the current quest.)"),
        Some(_) => text(152874, "Fast travel to this location? (This will abandon the current mission.)"),
        None => text(93272, "Fast travel to this location?"),
    };
    ui.boxes.push_back(StoryBox { id: TRAVEL_BOX, title, body, choice: true, prompt: None, ..Default::default() });
    host.travel_asked = Some(to);
}

/// Asks whether to give up the mission the player is on, in the game's own
/// words ("Abandon the mission? All unsaved progress will be lost.").
pub fn ask_abandon(ui: &mut StoryUi, story: &fc3_story::Story) {
    let text = |id: u32, or: &str| story.data().strings.get(id).map_or_else(|| or.to_string(), str::to_string);
    ui.boxes.push_back(StoryBox {
        id: ABANDON_BOX,
        title: text(119083, "Abandon mission"),
        body: text(119085, "Abandon the mission? All unsaved progress will be lost."),
        choice: true,
        ..Default::default()
    });
}

/// Puts the player at a place (Dunia space) facing a heading (degrees).
/// A radio tower taken at its panel (Bevy space): the panel's start and
/// finish, on the player and on the panel; the panel.
fn tower_taken(story: &mut Story, at: Vec3) -> Option<u64> {
    let at = to_dunia(at);
    let panel = story
        .data()
        .entities
        .values()
        .filter(|e| e.has("CRadioTowerPanelComponent"))
        .map(|e| (e.id, (0..3).map(|i| (e.pos[i] - at[i]).powi(2)).sum::<f32>()))
        .filter(|(_, d)| *d < 40.0 * 40.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id);
    panel.filter(|&p| story.take_radio_tower(p))
}

/// The camera's flight a radio tower's panel plays once it is taken: its
/// scene (`entCinemaEntity`) and sequence (`fileCameraSequence`, its path
/// kept beside the hash), as the cinema plays them.
fn tower_flight(story: &Story, panel: u64) -> Option<(u64, String)> {
    let data = story.data();
    let c = data.entities.get(&panel)?.component("CRadioTowerPanelComponent")?;
    let scene = c.u64("entCinemaEntity").filter(|&s| s != u64::MAX && s != 0)?;
    let file = c.str_h(0xF6B7_FCD3).filter(|f| f.to_ascii_lowercase().ends_with(".cseq"))?;
    Some((scene, file))
}

/// `FC3_SLOW_SYSTEMS` (tests): logs a system that took longer than 20 ms
/// (held for its run: `let _slow = Slow::new("name")`).
pub(crate) struct Slow(&'static str, std::time::Instant);

impl Slow {
    pub(crate) fn new(name: &'static str) -> Option<Slow> {
        static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("FC3_SLOW_SYSTEMS").is_some());
        ON.then(|| Slow(name, std::time::Instant::now()))
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_secs_f32() * 1000.0;
        if ms > 20.0 {
            info!("slow system: {} took {ms:.0} ms", self.0);
        }
    }
}

/// Where feet go at a place (Bevy space) near a height (the foe's or the
/// player's feet): the surface just under that height there (a deck, a
/// floor), else the terrain's. (The fight's moves took the terrain alone, and
/// on BAM_020's ship, laid out 11 m over the ground, put the player under it.)
fn feet_near(spatial: &avian3d::prelude::SpatialQuery, heights: &crate::terrain::Heightfield, me: Entity, feet: Vec3, near: f32) -> f32 {
    let from = Vec3::new(feet.x, near + 2.0, feet.z);
    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities([me]);
    spatial.cast_ray(from, Dir3::NEG_Y, 6.0, true, &filter).map(|h| from.y - h.distance).or_else(|| heights.height_at(feet)).unwrap_or(near)
}

/// A floor to stand on near a height at a point: a surface within 2 m over
/// or 4 m under it, wide enough for the feet (not a rail's top), or the
/// terrain if that's near; none over a drop.
fn floor_near(spatial: &avian3d::prelude::SpatialQuery, heights: &crate::terrain::Heightfield, me: Entity, feet: Vec3, near: f32) -> Option<f32> {
    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities([me]);
    let floor_at = |x: f32, z: f32| {
        let from = Vec3::new(x, near + 2.0, z);
        spatial.cast_ray(from, Dir3::NEG_Y, 6.0, true, &filter).map(|h| from.y - h.distance)
    };
    if let Some(y) = floor_at(feet.x, feet.z) {
        let wide = [(0.35, 0.0), (-0.35, 0.0), (0.0, 0.35), (0.0, -0.35)]
            .into_iter()
            .all(|(dx, dz)| floor_at(feet.x + dx, feet.z + dz).is_some_and(|h| (h - y).abs() < 0.3));
        return wide.then_some(y);
    }
    heights.height_at(feet).filter(|g| (g - near).abs() < 2.0)
}

/// Where to stand to search a body: any side of it with a floor at about its
/// height, another each time (`go`), else right over it. (One side alone,
/// a ledge over it or a drop, was gone to for twenty minutes: JAS_200's boss.)
fn beside_body(spatial: &avian3d::prelude::SpatialQuery, heights: &crate::terrain::Heightfield, me: Entity, body: Vec3, go: u32) -> Vec3 {
    let feet = body.y - crate::player::HALF_HEIGHT;
    let sides: Vec<Vec3> = (0..16)
        .filter_map(|i| {
            let out = Quat::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_4) * Vec3::Z * if i < 8 { 0.9 } else { 1.3 };
            let at = body + out;
            floor_near(spatial, heights, me, at, feet).filter(|y| (y - feet).abs() < 1.2).map(|y| at.with_y(y))
        })
        .collect();
    if sides.is_empty() {
        return body.with_y(feet);
    }
    sides[go as usize % sides.len()]
}

/// The ground under a point at a height (Dunia `x, y`, under `top`): the
/// first surface below it (a deck, a floor), else the terrain's.
fn ground_under(spatial: &avian3d::prelude::SpatialQuery, heights: &crate::terrain::Heightfield, x: f32, y: f32, top: f32) -> Option<f32> {
    let from = to_bevy([x, y, top]);
    let terrain = heights.height_at(from);
    let floor = spatial.cast_ray(from, Dir3::NEG_Y, 40.0, true, &avian3d::prelude::SpatialQueryFilter::default()).map(|h| from.y - h.distance);
    match (floor, terrain) {
        (Some(f), Some(t)) => Some(f.max(t)),
        (f, t) => f.or(t),
    }
}

pub(crate) fn teleport(t: &mut Transform, p: &mut Player, pos: [f32; 3], yaw_deg: f32) {
    t.translation = to_bevy(pos) + Vec3::Y * 1.0;
    p.swimming = false;
    p.yaw = -yaw_deg.to_radians();
    p.pitch = 0.0;
    p.velocity = Vec3::ZERO;
    p.spawning = true;
    p.keep_height = true;
    p.noclip = false;
}

/// The observer's look: while the player is held still as one (the
/// "observer" beautifier) and a script has said how far he may look
/// (`ObserverEyeAngle` on his blackboard: the mission bomb's 40 degrees), his
/// view keeps within it of where it was as it was said; let go with him.
/// (Not over a gameplay's own hold on the view.)
fn observer_view(scripted: Res<ScriptedPlayer>, mut limits: ResMut<crate::player::ViewLimits>, players: Query<&Player>, mut ours: Local<bool>) {
    let held = scripted.observers > 0 && scripted.observer_angle.is_some();
    if held && !*ours && limits.0.is_none() {
        let Ok(p) = players.single() else { return };
        let a = scripted.observer_angle.unwrap_or(0.0).to_radians();
        limits.0 = Some(crate::player::ViewArc { yaw: p.yaw, pitch: p.pitch, yaw_range: [-a, a], pitch_range: [-a, a] });
        *ours = true;
    } else if !held && *ours {
        limits.0 = None;
        *ours = false;
    }
}

/// The full-screen black a mission fades in and out.
#[derive(Component)]
struct FadeOverlay;

fn fade_screen(time: Res<Time>, mut scripted: ResMut<ScriptedPlayer>, mut overlay: Query<&mut BackgroundColor, With<FadeOverlay>>) {
    // A black hold covers a scene being set up; a scene playing (or, failing
    // that, a few seconds) lifts it.
    if scripted.fade.1 > 0.0 {
        scripted.black_for += time.delta_secs();
        if scripted.black_for > 5.0 {
            scripted.fade = (scripted.fade.0, 0.0, 0.6);
        }
    } else {
        scripted.black_for = 0.0;
    }
    let (now, target, secs) = scripted.fade;
    if now != target {
        let step = if secs <= 0.0 { 1.0 } else { time.delta_secs() / secs };
        let next = if target > now { (now + step).min(target) } else { (now - step).max(target) };
        scripted.fade.0 = next;
    }
    for mut bg in &mut overlay {
        bg.0 = Color::srgba(0.0, 0.0, 0.0, scripted.fade.0);
    }
}

#[derive(Component)]
struct ObjectiveText;
#[derive(Component)]
struct SubtitleText;
#[derive(Component)]
struct BannerText;
#[derive(Component)]
struct HintText;
#[derive(Component)]
struct PhoneText;
#[derive(Component)]
struct PhonePanel;
#[derive(Component)]
struct TimerText;

fn story_text(size: f32) -> (Text, TextFont, TextColor) {
    (Text::new(""), TextFont { font_size: bevy::text::FontSize::Px(size), ..default() }, TextColor(Color::srgba(0.95, 0.95, 0.92, 0.95)))
}

fn setup_story_ui(mut commands: Commands) {
    commands.spawn((
        Node { position_type: PositionType::Absolute, top: Val::Px(72.0), width: Val::Percent(100.0), justify_content: JustifyContent::Center, ..default() },
        GlobalZIndex(2),
        crate::hud::HudElement,
        children![(story_text(26.0), TextLayout::justify(Justify::Center), TimerText)],
    ));
    commands.spawn((
        Node { position_type: PositionType::Absolute, width: Val::Percent(100.0), height: Val::Percent(100.0), ..default() },
        BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)),
        GlobalZIndex(10),
        FadeOverlay,
    ));
    // Objective: top left.
    commands.spawn((
        Node { position_type: PositionType::Absolute, top: Val::Px(24.0), left: Val::Px(24.0), max_width: Val::Percent(30.0), ..default() },
        GlobalZIndex(1),
        crate::hud::HudElement,
        children![(story_text(18.0), ObjectiveText)],
    ));
    // Subtitles: bottom centre.
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            bottom: Val::Percent(12.0),
            left: Val::Percent(7.0),
            width: Val::Percent(86.0),
            justify_content: JustifyContent::Center,
            ..default()
        },
        GlobalZIndex(2),
        children![(story_text(22.0), Node { width: Val::Percent(100.0), ..default() },
            TextLayout::justify(Justify::Center), TextShadow { offset: Vec2::splat(1.5), color: Color::BLACK }, SubtitleText)],
    ));
    // Banner: centre.
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            top: Val::Percent(36.0),
            width: Val::Percent(100.0),
            justify_content: JustifyContent::Center,
            ..default()
        },
        GlobalZIndex(2),
        children![(story_text(34.0), TextLayout::justify(Justify::Center), BannerText)],
    ));
    // A phone call: bottom right, over the HUD's weapon line. (The panel is
    // inside the HUD's element: the HUD, shown again, showed it with no call.)
    commands.spawn((
        Node { position_type: PositionType::Absolute, bottom: Val::Px(110.0), right: Val::Px(36.0), ..default() },
        GlobalZIndex(2),
        crate::hud::HudElement,
        children![(
            Node { padding: UiRect::axes(Val::Px(18.0), Val::Px(12.0)), border: UiRect::left(Val::Px(3.0)), ..default() },
            BackgroundColor(Color::srgba(0.03, 0.04, 0.04, 0.82)),
            BorderColor::all(Color::srgb(0.35, 0.8, 0.45)),
            Visibility::Hidden,
            PhonePanel,
            children![(story_text(18.0), PhoneText)],
        )],
    ));
    // Hints: left, under the objective.
    commands.spawn((
        Node { position_type: PositionType::Absolute, top: Val::Px(90.0), left: Val::Px(24.0), max_width: Val::Percent(30.0), ..default() },
        GlobalZIndex(1),
        crate::hud::HudElement,
        children![(story_text(16.0), HintText)],
    ));
}

#[allow(clippy::type_complexity)]
fn show_story_ui(
    time: Res<Time>,
    settings: Res<crate::settings::Settings>,
    actions: Res<crate::controls::ActionState>,
    mut ui: ResMut<StoryUi>,
    original: Res<crate::hud::OriginalHud>,
    mut texts: ParamSet<(
        Query<&mut Text, With<ObjectiveText>>,
        Query<&mut Text, With<SubtitleText>>,
        Query<&mut Text, With<BannerText>>,
        Query<&mut Text, With<HintText>>,
        Query<&mut Text, With<PhoneText>>,
        Query<&mut Text, With<TimerText>>,
    )>,
    mut phone_panel: Query<&mut Visibility, With<PhonePanel>>,
) {
    let dt = time.delta_secs();
    let ui = &mut *ui;
    for slot in [&mut ui.subtitle, &mut ui.banner] {
        if let Some((_, left)) = slot {
            *left -= dt;
            if *left <= 0.0 {
                *slot = None;
            }
        }
    }
    // (The original HUD shows these itself while it runs; without it, no
    // one takes its cards.)
    let own = !original.0;
    if own {
        ui.cards.clear();
    }
    let objective = ui.objective.as_ref().filter(|_| own).map(|s| prompt_text(s, &actions, &settings)).unwrap_or_default();
    let subtitle = if settings.subtitles && own { ui.subtitle.as_ref().map(|s| s.0.clone()).unwrap_or_default() } else { String::new() };
    let banner = ui.banner.as_ref().filter(|_| own).map(|s| s.0.clone()).unwrap_or_default();
    // (The original HUD's tutorial box shows the hints; checklists stay.)
    let mut hint_ids: Vec<_> = ui.hints.keys().copied().filter(|_| own).collect();
    hint_ids.sort_unstable();
    let joined: Vec<String> = hint_ids
        .iter()
        .map(|id| {
            let (title, text) = &ui.hints[id];
            [plain(title), plain(text)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
        })
        .collect();
    let hints = joined.iter().chain(ui.checklist.values()).map(|text| prompt_text(text, &actions, &settings)).collect::<Vec<_>>().join("\n\n");
    set_text(&mut texts.p0(), &objective);
    set_text(&mut texts.p1(), &subtitle);
    set_text(&mut texts.p2(), &banner);
    set_text(&mut texts.p3(), &hints);
    // (The original HUD has its own timer.)
    let timers = ui.timers.iter().filter(|_| own).map(timer_text).collect::<Vec<_>>().join("\n");
    set_text(&mut texts.p5(), &timers);
    // The call: ringing first, then its running time (it ends with the
    // scripts' `PhoneCallEnd`, or after two minutes at most).
    if let Some((_, _, age)) = &mut ui.phone {
        *age += dt;
        if *age > 120.0 {
            ui.phone = None;
        }
    }
    // (Not over the original HUD, which has none: the call is its voices
    // and subtitles.)
    let phone = ui.phone.as_ref().filter(|_| own).map(|(who, incoming, age)| {
        let state = if *age < 4.0 {
            if *incoming {
                "INCOMING CALL".to_string()
            } else {
                "CALLING...".to_string()
            }
        } else {
            format!("ON CALL  {:01}:{:02}", (*age as u32) / 60, (*age as u32) % 60)
        };
        format!("{state}\n{who}")
    });
    set_text(&mut texts.p4(), phone.as_deref().unwrap_or(""));
    for mut v in &mut phone_panel {
        let want = if phone.is_some() { Visibility::Inherited } else { Visibility::Hidden };
        if *v != want {
            *v = want;
        }
    }
}

fn set_text<F: bevy::ecs::query::QueryFilter>(q: &mut Query<&mut Text, F>, value: &str) {
    for mut t in q.iter_mut() {
        if t.0 != value {
            t.0 = value.to_string();
        }
    }
}

/// Tests: how far from a companion the autopilot steps into a trigger.
const COMPANION_REACH: f32 = 30.0;

/// Tests: seconds the autopilot tries to take a foe down without hurting
/// him before it shoots him instead (out of the knife's reach: in the
/// water, on a ledge).
const TAKEDOWN_PATIENCE: f32 = 6.0;

/// Tests: how far from a foe the autopilot shoots him from, when it has to
/// come nearer (m).
const SHOOT_FROM: f32 = 15.0;
/// Tests: how far (m) the autopilot goes to search a body for rounds once
/// its guns are dry.
const AMMO_SEARCH: f32 = 40.0;
/// Tests: as far (m), every gun dry.
const AMMO_SEARCH_DRY: f32 = 150.0;

/// Tests: beyond how far (m) the autopilot shoots through the sights.
const LONG_SHOT: f32 = 30.0;

/// Tests: how long (s) the autopilot lets a vehicle it set down settle before
/// the next place its distance checks wait for.
const VEHICLE_NEAR_AFTER: f32 = 2.0;

/// Tests: how far (m) the autopilot stands from a hunt's quarry, shooting
/// and with a blade.
const HUNT_FROM: f32 = 18.0;
const HUNT_MELEE: f32 = 1.4;
/// Tests: how long (s) the autopilot shoots at a hunt's quarry from one
/// spot before trying another, and the nearest it comes (m).
const HUNT_TRY: f32 = 12.0;
const HUNT_NEAREST: f32 = 6.0;

/// Our weapon class for a hunt's (`WeaponClass`).
pub(crate) fn hunt_class(class: &str) -> Option<crate::weapons::WeaponClass> {
    use crate::weapons::WeaponClass as W;
    Some(match class.to_ascii_lowercase().as_str() {
        "bow" => W::Bow,
        "shotgun" => W::Shotgun,
        "assault" => W::Rifle,
        "pistol" | "handgun" => W::Pistol,
        "smg" => W::Smg,
        "sniper" => W::Sniper,
        "lmg" => W::Lmg,
        "rpg" => W::Launcher,
        "flamethrower" => W::Flamethrower,
        "machete" | "melee" => W::Melee,
        _ => return None,
    })
}

/// Tests: how much nearer (m) another foe must be for the autopilot to turn
/// from the one it goes after (two about as near were swapped every frame).
const TARGET_STICK: f32 = 4.0;

/// Tests: how near (m) a foe must be for the autopilot to go after him,
/// and how long the story is quiet (s) before one a block counts down is
/// gone after wherever he is (HUR_040 B40's last boat crew, off the beach).
const FIGHT_REACH: f32 = 150.0;
/// How long (s) after the autopilot throws a rock to lure a guard it leaves
/// those not yet fighting alone (they've gone to look, as was wanted).
const LURE_GRACE: f32 = 20.0;
const FAR_FOE_AFTER: f32 = 30.0;

/// How far (m) from a battlefield's middle its strategic point may be.
const STRATEGIC_REACH: f32 = 15.0;

/// Tests: how far the autopilot keeps from a character it isn't fighting (a
/// captive) while it fights (m): the foes' grenades and firebombs come where
/// the player is.
const KEEP_CLEAR: f32 = 10.0;
/// Tests: how near the player's eye (m) someone not to be shot is beside
/// him rather than in the line of fire, unless right in front.
const BESIDE: f32 = 2.0;

/// Tests: how far the autopilot lets a companion leading the way get in a
/// fight (m), coming back to `KEEP_CLEAR` and a little more behind it: the
/// scripts want the player close (HOY_010's Sam).
const ESCORT_IN_FIGHT: f32 = 20.0;
/// Tests: how long (s) between the autopilot's long shots with a sniper
/// rifle.
const SNIPE_EVERY: f32 = 2.5;
/// Tests: how near (m) a companion is for the fight's moves to keep by it.
const TETHER_FROM: f32 = 45.0;
/// Tests: how long (s) the story is quiet before a waiting companion no
/// longer keeps the fight by it.
const UNTETHER_AFTER: f32 = 30.0;
/// Tests: how long (s) the story is quiet before any companion no longer
/// does (JAS_220's Riley, waiting by the chopper for the area to be
/// cleared: the last foes beyond the leash, the rifle dry and the rounds on
/// the bodies beyond it too, the autopilot stood by him for an hour).
const LEASH_GIVE_UP: f32 = 120.0;
/// Tests: how near (m) an animal after the player is shot before anything
/// else.
const DEFEND_WITHIN: f32 = 20.0;
/// Tests: the share of his health below which the autopilot heals.
const HEAL_BELOW: f32 = 0.5;
/// Tests: how long (s) the autopilot tries to search one body.
const SEARCH_FOR: f32 = 12.0;
/// How long (s) with no quarry of a hunt in the world before the autopilot
/// goes where the story has it.
const HUNT_FAR_AFTER: f32 = 15.0;

/// CIT_030's fight with the Ink Monster: played (`boss_fight`), not ended.
const BOSS_FIGHT: &str = "CCitraBossFight";
/// Being intoxicated: played (`intoxication`) until its script stops it.
const INTOXICATED: &str = "CIntoxicatedMiniGame";
/// A script's button prompts: shown (`input_prompts`) until it ends them.
const INPUT_PROMPTS: &str = "CGSFInputManager";
/// JAS_150's ride, shot from: played (`chopper_fight`) until its scene
/// stops it.
const CHOPPER_FIGHT: &str = "CChopperFightE3";
/// JAS_130's climb from the 4x4's bed to its front seat: played
/// (`car_chase`), ending once he's there.
const CAR_CHASE: &str = "CExoticCarChase";
/// A sharpshooter challenge's gallery (`CShootingGalleryPistol_E6`...):
/// played (`shooting_gallery`), not its entice system or its resources.
fn shooting_gallery(name: &str) -> bool {
    name.starts_with("CShootingGallery") && !name.ends_with("EnticeSystem") && !name.ends_with("ResourceContainer")
}
/// The scripts hear the player's weapon drawn and put away
/// (`CWeaponDrawFinishedEvent`, `CWeaponHolsteredEvent` on the player's
/// groups: the wielder, the weapon's name id, its class, its ammo); F3's
/// trial waits on each weapon it gives being drawn.
fn weapon_events(
    host: Option<NonSendMut<StoryHost>>,
    players: Query<&crate::weapons::Inventory, With<crate::player::Player>>,
    mut scripted: ResMut<ScriptedPlayer>,
    mut last: Local<Option<(usize, bool)>>,
) {
    let (Some(mut host), Ok(inv)) = (host, players.single()) else { return };
    let Some(slot) = inv.slots.get(inv.current) else { return };
    if std::mem::take(&mut scripted.redraw) && *last == Some((slot.def, true)) {
        *last = Some((slot.def, false));
    }
    let args = |def: usize, ammo: u32| {
        let name = fc3_formats::hash::crc32(inv.defs[def].name.to_ascii_lowercase().as_bytes());
        vec![Arg::id(fc3_story::PLAYER), Arg::Num(name as f64), Arg::Num(0.0), Arg::Num(ammo as f64)]
    };
    // (Put away by a script: heard so, as the original's holster ends. A
    // scene's set-up holsters the weapon and waits to hear it; unheard, it
    // took the weapon away for good, and CIT_030's bow never drew against
    // the Ink Monster.)
    if std::mem::take(&mut scripted.holstered) {
        host.story.group_event(fc3_story::PLAYER, "CWeaponHolsteredEvent", args(slot.def, 0));
    }
    match *last {
        Some((def, _)) if def == slot.def => {}
        Some((def, _)) => {
            host.story.group_event(fc3_story::PLAYER, "CWeaponHolsteredEvent", args(def, 0));
            *last = Some((slot.def, false));
        }
        None => *last = Some((slot.def, false)),
    }
    if *last == Some((slot.def, false)) && inv.switching == 0.0 {
        host.story.group_event(fc3_story::PLAYER, "CWeaponDrawFinishedEvent", args(slot.def, slot.mag + slot.reserve));
        *last = Some((slot.def, true));
    }
}

/// The scripts hear shots (`CFCXWeaponShootEvent` on the shooter's groups:
/// the wielder, the weapon's name, its class as `GetNoCaseStringID` gives
/// it, the rounds left in it), the player's and the story's characters'.
/// WIL_020's barks as the flamethrower runs low and over the burning fields
/// listen for the player's; WIL_040's stealth listener for its guards'.
fn shot_events(
    host: Option<NonSendMut<StoryHost>>,
    players: Query<&crate::weapons::Inventory, With<crate::player::Player>>,
    npcs: Query<(Entity, &crate::story_actors::StoryActor, &crate::npc::Npc)>,
    mut last: Local<(Option<u32>, HashMap<Entity, f32>)>,
) {
    let Some(mut host) = host else { return };
    let class = |c: &str| Arg::Num(fc3_formats::hash::crc32(c.to_ascii_lowercase().as_bytes()) as f64);
    let (shots, since) = &mut *last;
    if let Ok(inv) = players.single() {
        let fired = shots.is_some_and(|n| inv.shots_fired > n);
        *shots = Some(inv.shots_fired);
        let held = inv.slots.get(inv.current).map(|s| (&inv.defs[s.def], s.mag));
        if let Some((def, mag)) = held.filter(|_| fired) {
            if let Some(c) = shot_class(def.class) {
                let args = vec![Arg::id(fc3_story::PLAYER), Arg::Str(def.name.into()), class(c), Arg::Num(mag as f64)];
                host.story.group_event(fc3_story::PLAYER, "CFCXWeaponShootEvent", args);
            }
        }
    }
    // (A character's shot resets its time since firing.)
    let mut now = HashMap::new();
    for (e, actor, npc) in &npcs {
        now.insert(e, npc.since_fired);
        if since.get(&e).is_none_or(|&t| npc.since_fired >= t) {
            continue;
        }
        let Some((weapon, c)) = role_weapon(npc.role) else { continue };
        let args = vec![Arg::id(actor.id), Arg::Str(weapon.into()), class(c), Arg::Num(npc.mag as f64)];
        host.story.group_event(actor.id, "CFCXWeaponShootEvent", args);
    }
    *since = now;
}

/// A weapon class as the scripts' shot listeners name it (`classFilter`:
/// Pistol, Assault, SMG, Shotgun, Sniper, LMG, RPG, FlameThrower...); none
/// for a blade.
fn shot_class(class: crate::weapons::WeaponClass) -> Option<&'static str> {
    use crate::weapons::WeaponClass::*;
    Some(match class {
        Melee => return None,
        Pistol => "Pistol",
        Smg => "SMG",
        Rifle => "Assault",
        Shotgun => "Shotgun",
        Sniper => "Sniper",
        Lmg | Mounted => "LMG",
        Launcher => "RPG",
        Bow => "Bow",
        Flamethrower => "FlameThrower",
        GrenadeLauncher => "GrenadeLauncher",
    })
}

/// The weapon an enemy's role shoots with, and its class (none: a
/// firebomb's thrown, a machete's swung).
fn role_weapon(role: crate::npc::Role) -> Option<(&'static str, &'static str)> {
    use crate::npc::Role::*;
    match role {
        Assault => Some(("AK47", "Assault")),
        Shotgunner => Some(("M133", "Shotgun")),
        Sniper => Some(("SVD", "Sniper")),
        Heavy => Some(("PKM", "LMG")),
        Rocket => Some(("RPG7", "RPG")),
        Flamer => Some(("Flamethrower", "FlameThrower")),
        Molotov | Charger => None,
    }
}

/// Seconds a specific gameplay the game doesn't play runs before it ends.
const UNPLAYED_GRACE: f32 = 1.0;

/// The specific gameplays the game plays itself (QTEs, the sniping
/// challenge, poker, the Ink Monster, being drunk, button prompts, the
/// chopper ride, JAS_130's climb to the front seat, the shooting
/// galleries; the vines under their test).
fn played_gameplay(host: &StoryHost, id: u64, name: &str) -> bool {
    name == "QTEGSF"
        || host.story.is_qte_gameplay(id)
        || sniping_challenge(name)
        || crate::poker::poker_gameplay(name)
        || crate::knives::knives_gameplay(name)
        || crate::drinking::drinking_gameplay(name)
        || name == BOSS_FIGHT
        || name == INTOXICATED
        || name == INPUT_PROMPTS
        || name == CHOPPER_FIGHT
        || name == CAR_CHASE
        || shooting_gallery(name)
        || crate::races::race_gameplay(name)
        || crate::races::entice_gameplay(name)
        || (name == "CVineClimbingGameplay" && crate::vine::played())
}

/// A sniping set-piece (`CSnipingChallenge_...`): the player shoots its
/// targets from where they stand.
fn sniping_challenge(gameplay: &str) -> bool {
    gameplay.starts_with("CSnipingChallenge")
}

/// Tests: how far behind a character the autopilot keeps when tailing him
/// (it goes back there outside `TAIL_NEAR..TAIL_FAR` metres).
const TAIL_DISTANCE: f32 = 14.0;
/// Where the autopilot stands to photograph a thing.
#[derive(Default)]
struct PhotoStand {
    /// The thing, the feet, how often the player was put there, and how
    /// long the camera has been up at it from there.
    at: Option<(u64, Vec3, u8, f32)>,
    /// Stands that gave no photo (JAS_200's meeting, seen from a bridge
    /// beside it at first and then not: its people came between).
    tried: Vec<Vec3>,
    /// When the player last stood up or crouched for a view of it.
    flipped: f32,
}

/// How long (s) the camera stays up at a thing out of view before the
/// player crouches or stands for another look.
const PHOTO_FLIP_EVERY: f32 = 2.0;

/// How long the camera is held up at a thing from one stand before another.
const PHOTO_PATIENCE: f32 = 6.0;
/// As long where a script holds the player at the camera (the one to
/// photograph on his way there).
const HELD_PHOTO_PATIENCE: f32 = 60.0;
/// How long (s of quiet) a picture a running mission waits for holds the
/// autopilot's other steps back.
const PHOTOS_FIRST_FOR: f32 = 45.0;

const TAIL_NEAR: f32 = 8.0;
const TAIL_FAR: f32 = 30.0;

/// Smoke-test hunting/gathering uses the same controls, finite ammunition,
/// damage, carcasses and pickup transactions as a player. Repositioning still
/// makes this automation evidence, not manual traversal or UX validation.
#[allow(clippy::too_many_arguments)]
fn autopilot_loot(
    host: Option<NonSendMut<StoryHost>>,
    time: Res<Time<Virtual>>,
    ui: Res<StoryUi>,
    cinema: Res<crate::cinema::Cinema>,
    qtes: Res<crate::qte::Qtes>,
    busy: Res<crate::fp::HandsBusy>,
    mut scripted: ResMut<ScriptedPlayer>,
    catalog: Res<crate::progression::LootCatalog>,
    progress: Res<crate::progression::Progress>,
    (heights, stims, fires, startled, mut chased, helis): (
        Res<crate::terrain::Heightfield>,
        Res<crate::stims::Stims>,
        Res<crate::fire::Fires>,
        Res<crate::story_actors::Startled>,
        Local<(u64, f32, u32)>,
        Query<(&GlobalTransform, &crate::story_helis::Heli)>,
    ),
    mut players: Query<(Entity, &mut Transform, &mut Player, &crate::combat::Health, &crate::weapons::Inventory, Option<&crate::combat::PlayerStats>)>,
    animals: Query<(Entity, &Transform, &crate::wildlife::WildAnimal, &crate::combat::Health, Option<&crate::wildlife::Carcass>, Option<&crate::story_actors::StoryActor>), Without<Player>>,
    (plants, mut swap, world, driving, rides, guns): (
        Query<(&crate::pickups::Pickup, &GlobalTransform)>,
        ResMut<crate::pickups::AutopilotSwap>,
        Res<crate::pickups::WorldState>,
        Res<crate::vehicles::Driving>,
        Query<&crate::vehicles::Vehicle>,
        Query<&crate::turrets::Turret>,
    ),
    mut actions: ResMut<crate::controls::ActionState>,
    mut last: Local<Option<(u64, &'static str)>>,
    (
        npcs,
        crafting,
        mut next_press,
        mut shooting,
        mut skipped,
        story_actors,
        action_maps,
        mut came_near,
        mut blocked,
        mut kept_clear,
        mut far_pickups,
        taken,
        (placed, thing_models),
        spatial,
        mut photo_stand,
        mut hunting,
    ): (
        Query<
            (
                &Transform,
                &crate::combat::Health,
                Option<&crate::pickups::LootableBody>,
                Option<&crate::pickups::OwnLoot>,
                &crate::story_actors::StoryActor,
                &crate::npc::Npc,
                Option<&crate::npc::HeadPos>,
            ),
            Without<Player>,
        >,
        Option<Res<crate::crafting::CraftCatalog>>,
        Local<f32>,
        // A foe shot at from a seat without being hurt (out of sight, behind
        // cover): when the shooting at it began and the health it had then,
        // and foes left alone a while (until when).
        Local<Option<(u64, f32, f32)>>,
        Local<HashMap<u64, f32>>,
        // The story's characters, fighters or not (a companion to keep up with).
        Query<(&Transform, &crate::story_actors::StoryActor, Has<crate::story_actors::StoryCreature>), Without<Player>>,
        Res<crate::controls::ScriptActionMaps>,
        // Foes shot at in vain from afar, gone right up to since.
        Local<std::collections::HashSet<u64>>,
        // Since when someone not to be shot has stood in the line of fire.
        Local<Option<f32>>,
        // When the player last stepped away from someone to keep safe.
        Local<f32>,
        // Awaited pickups gone to from afar, so that they stream in.
        Local<std::collections::HashSet<u64>>,
        // What the camera has taken in, and things placed in the world (and
        // their models).
        Res<crate::stealth::CameraTargets>,
        (Query<(&crate::objects::PlacedId, &GlobalTransform, Option<&crate::objects::WorldObject>)>, Res<Assets<crate::cache_assets::Fc3Model>>),
        avian3d::prelude::SpatialQuery,
        Local<PhotoStand>,
        // The quarry being hunted, and since when.
        Local<Option<(u64, f32)>>,
    ),
) {
    let _slow = crate::story::Slow::new("autopilot_loot");
    if std::env::var("FC3_STORY_AUTOPILOT").is_err() { return }
    let Some(mut host) = host else { return };
    // (Never into a fire a script lit: CIT_020's fuel truck burns whoever
    // stands within 3 m of it, and a dropped gun beside it, or a foe gone up
    // to by it, put the player in it. Just out of it instead.)
    let teleport = |t: &mut Transform, p: &mut Player, pos: [f32; 3], yaw: f32| teleport(t, p, stims.out_of_harm(pos), yaw);
    let harmless = |at: Vec3| stims.harm_near(at, 1.0).is_none() && !fires.is_burning_at(at);
    // (Once the story has stalled a while: what holds this step back, if
    // anything.)
    let report = [8.0, 20.0].iter().any(|at| host.quiet > *at && host.quiet - time.delta_secs() <= *at);
    if report {
        if let Ok((_, pt, p, h, _, _)) = players.single() {
            info!(
                "story autopilot: loot step: paused {}, boxes {}, scene view {}, scene plays the player {}, qte {}, hands busy {}, dead {}, spawning {}, driving {}, landing awaited {}, reload due {}",
                time.is_paused(),
                ui.boxes.len(),
                cinema.view.is_some(),
                cinema.plays_player(),
                qtes.active(),
                busy.busy(),
                h.dead,
                p.spawning,
                p.driving && !p.armed_passenger,
                landing_awaited(&host, p, pt, &heights),
                host.reload_at.is_some()
            );
        }
    }
    // (The Ink Monster's fight plays itself: `boss_fight`. Nor while the
    // burn step sets a field alight: going after a pirate mid-burn took
    // the flamethrower off WIL_020's crops.)
    if host.story.gameplays().iter().any(|g| g.1 == BOSS_FIGHT) || host.autopilot_held() {
        return;
    }
    // (Nor while a scene plays the player through without its own view: a
    // quest giver's brief walked out of left its pickup untaken.)
    if time.is_paused() || !ui.boxes.is_empty() || cinema.view.is_some() || cinema.plays_player() || qtes.active() || busy.busy() {
        let t = time.elapsed_secs();
        if host.story.gameplays().iter().any(|g| sniping_challenge(&g.1)) && (t * 0.5) as u32 != ((t - time.delta_secs()) * 0.5) as u32 {
            info!(
                "story autopilot: sniping held: paused {}, boxes {}, scene view {}, scene plays the player {}, qte {}, hands busy {}",
                time.is_paused(),
                ui.boxes.len(),
                cinema.view.is_some(),
                cinema.plays_player(),
                qtes.active(),
                busy.busy()
            );
        }
        return;
    }
    let Ok((me, mut at, mut player, health, inventory, stats)) = players.single_mut() else { return };
    // (Sight lines pass through the vehicle he rides, as his rounds do:
    // JAS_130's ambush stood in plain view of the truck's front seat and was
    // never shot, each foe "out of sight" behind the cab's own body.)
    let sight: [Entity; 3] = {
        // (Or the one whose gun he mans: HUR_040's barge.)
        let gun_vehicle = player.mounted.and_then(|m| guns.get(m.turret).ok()).and_then(|g| g.on_vehicle());
        let riding = driving.vehicle.or(gun_vehicle).and_then(|v| rides.get(v).ok().map(|r| (v, r.body())));
        riding.map_or([me; 3], |(v, body)| [me, v, body])
    };
    // Shooting from where he is, not going after anyone: a passenger, gun in
    // hand, or on a mounted gun (HUR_040's barge).
    // (Or with a rifle lent where it was taken: a sniping challenge's.)
    let fixed = player.armed_passenger || inventory.mounted_from.is_some();
    // (On a mounted gun taken up under one objective, the next leading
    // elsewhere: off it, as a player would. HUR_040's "Go help the Rakyat on
    // the beach.", the barge's gun manned against its helicopter's crew,
    // failed with the player still on it.)
    let objective = host.story.objective_in_progress();
    match (player.mounted.is_some(), host.mounted_under) {
        (true, None) => host.mounted_under = Some(objective),
        (false, Some(_)) => host.mounted_under = None,
        _ => {}
    }
    if host.mounted_under.is_some_and(|o| o != objective) && time.elapsed_secs() - host.off_gun_at > 3.0 {
        let far = host.story.objective_markers().into_iter().any(|(_, p)| to_bevy(p).with_y(0.0).distance(at.translation.with_y(0.0)) > OFF_GUN_FOR_MARKER);
        if far {
            host.off_gun_at = time.elapsed_secs();
            info!("story autopilot: off the mounted gun, the objective gone on");
            actions.press(crate::controls::Action::Interact);
            return;
        }
    }
    // (Held up where a high trigger was stepped into, the player may still
    // go after a character: getting there sets him down.)
    if health.dead || player.spawning || (player.driving && !player.armed_passenger) || landing_awaited(&host, &player, &at, &heights) {
        return;
    }
    // (Not stopping to fight while hurrying on after a scripted kill.)
    if time.elapsed_secs() < host.hurry_until {
        return;
    }
    if host.reload_at.is_some() {
        return;
    }
    // Hurt, a medkit (or below the first segment, patched up), as a player
    // would between shots: the fights wore him down and the next hit killed
    // him with medkits in his pocket.
    let now_h = time.elapsed_secs();
    let can_heal = stats.is_some_and(|s| s.medkits > 0) || health.current < crate::combat::HEALTH_SEGMENT;
    if can_heal && health.current < health.max * HEAL_BELOW && now_h >= host.autopilot_heal_at {
        host.autopilot_heal_at = now_h + 1.0;
        info!("story autopilot: heal at {:.0} health", health.current);
        actions.press(crate::controls::Action::Medkit);
    }
    // Standing in flames (the grass his own flamethrower lit, a body still
    // burning, searched for rounds), out of them first, as a player would:
    // the autopilot burnt to death in its own fire.
    let feet_here = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
    if fires.is_burning_at(feet_here) && !fixed && !player.swimming {
        // (Well clear of it, where it can be: a grass fire's front kept
        // catching up with a step of a few metres, SQW_G4's for twenty
        // minutes.)
        let ring = |k: i32, r: f32, n: i32| (0..n).map(move |i| (k as f32 * r, i as f32 * std::f32::consts::TAU / n as f32));
        let at_ring = |(r, a): (f32, f32)| feet_here + Vec3::new(a.cos() * r, 0.0, a.sin() * r);
        let out = (1..=4)
            .flat_map(|k| ring(k, 3.0, 8))
            .chain((3..=7).flat_map(|k| ring(k, 6.0, 12)))
            .map(at_ring)
            .find(|p| !fires.is_burning_near(*p, 8.0) && harmless(*p))
            .or_else(|| (1..=4).flat_map(|k| ring(k, 3.0, 8)).map(at_ring).find(|p| !fires.is_burning_at(*p) && harmless(*p)));
        if let Some(mut p) = out {
            p.y = feet_near(&spatial, &heights, me, p, feet_here.y);
            info!("story autopilot: out of the flames");
            teleport(&mut at, &mut player, to_dunia(p), 0.0);
            host.reset_quiet();
            return;
        }
    }
    // An animal after the player, near: shot first, as a player would (a
    // crocodile by one of WIL_010's packages took him at the water's edge
    // again and again while he photographed them).
    // (Not one it hasn't hurt in a while: a crocodile hunting him from the
    // water, out of the shots' reach, held it for good.)
    let animal_id = |e: Entity, actor: Option<&crate::story_actors::StoryActor>| actor.map_or(e.to_bits(), |a| a.id);
    let now_t = time.elapsed_secs();
    skipped.retain(|_, until| *until > now_t);
    // (Not a hunt's quarry: the hunt goes after it with the weapon it asks
    // for. SQA_G4's albino crocodile, shot as it came at the player, failed
    // the machete hunt on every reload.)
    let hunted: std::collections::HashSet<u64> = match host.story.hunt_weapon() {
        Some(_) => host.story.counted_members().into_iter().chain(host.story.watched_singly()).collect(),
        None => Default::default(),
    };
    let threat = animals
        .iter()
        .filter(|(e, t, a, h, _, actor)| {
            !h.dead
                && a.after(at.translation)
                && t.translation.distance(at.translation) < DEFEND_WITHIN
                && !skipped.contains_key(&animal_id(*e, *actor))
                && actor.is_none_or(|a| !hunted.contains(&a.id))
        })
        .min_by(|a, b| a.1.translation.distance(at.translation).total_cmp(&b.1.translation.distance(at.translation)));
    if let Some((e, t, _, h, _, actor)) = threat.filter(|_| !scripted.camera_drawn && !fixed) {
        let id = animal_id(e, actor);
        if *last != Some((id, "defend")) {
            info!("story autopilot: an animal after the player; shoot it ({id})");
            *last = Some((id, "defend"));
            *shooting = None;
        }
        match *shooting {
            Some((was, hp, since)) if was == id => {
                if h.current < hp {
                    *shooting = Some((id, h.current, now_t));
                } else if now_t - since > 8.0 {
                    info!("story autopilot: {id} not hurt; another thing for a while");
                    skipped.insert(id, now_t + 60.0);
                    *shooting = None;
                    *last = None;
                    return;
                }
            }
            _ => *shooting = Some((id, h.current, now_t)),
        }
        let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
        let aim = t.translation + Vec3::Y * 0.2 - eye;
        player.yaw = (-aim.x).atan2(-aim.z);
        player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
        use crate::controls::Action;
        let now = time.elapsed_secs();
        if std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (now - time.delta_secs()) as u32 / 2 != now as u32 / 2 {
            let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
            let meets = Dir3::new(aim).ok().and_then(|d| spatial.cast_ray(eye, d, aim.length() + 2.0, true, &filter)).map(|h| (h.entity, h.entity == e, aim.length() - h.distance));
            info!(
                "story autopilot: defending from {id}: it at {:?} ({:.0} health), {} with {} in the magazine, aim blend {:.2}; the aim meets {meets:?}",
                to_dunia(t.translation),
                h.current,
                inventory.def().name,
                inventory.slot().mag,
                inventory.aim_blend
            );
        }
        if now >= *next_press {
            *next_press = now + 0.2;
            let loaded = |s: &crate::weapons::WeaponSlot| s.mag + s.reserve > 0 && inventory.defs[s.def].class != crate::weapons::WeaponClass::Melee;
            if inventory.slot().mag == 0 && inventory.slot().reserve > 0 {
                actions.press(Action::Reload);
            } else if !loaded(inventory.slot()) && inventory.slots.iter().any(loaded) {
                // (Dry: the next gun with rounds, as the wheel turns.)
                actions.cycle = 1;
            } else {
                actions.press(Action::Fire);
            }
        }
        host.reset_quiet();
        return;
    }
    // A camera a script drew and no longer holds the player in (no action
    // map left in force, or a sniping challenge on), with no one to
    // photograph: put away, as a player would.
    let sniping = host.story.gameplays().iter().any(|g| sniping_challenge(&g.1));
    if scripted.camera_drawn && (sniping || (action_maps.in_force().is_none() && host.quiet > 3.0)) && host.story.awaited_discoveries().is_empty() {
        info!("story autopilot: camera put away");
        actions.press(crate::controls::Action::Tag);
        return;
    }
    // A character to keep in sight (a tail: a look-at trigger riding on him
    // whose leaving the view a script watches): some way behind him, looking
    // at him, and nothing else meanwhile (a fight would give the player away).
    let tails = host.story.tail_targets();
    let nearest_tail = tails.iter().min_by(|a, b| to_bevy(a.1).distance(at.translation).total_cmp(&to_bevy(b.1).distance(at.translation)));
    if let Some(&(id, point, _)) = nearest_tail {
        let target = to_bevy(point);
        let flat = (at.translation - target).with_y(0.0);
        if *last != Some((id, "tail")) {
            info!("story autopilot: keep {} in sight", host.story.data().name_of(id).unwrap_or("?"));
            *last = Some((id, "tail"));
        }
        if !(TAIL_NEAR..TAIL_FAR).contains(&flat.length()) {
            let side = flat.normalize_or(Vec3::Z);
            let mut feet = target + side * TAIL_DISTANCE;
            feet.y = heights.height_at(feet).unwrap_or(target.y - crate::player::EYE_HEIGHT);
            teleport(&mut at, &mut player, to_dunia(feet), 0.0);
            return;
        }
        let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
        let aim = target - eye;
        player.yaw = (-aim.x).atan2(-aim.z);
        player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
        return;
    }
    // A companion leading the way: kept up with (back to a few metres
    // behind it when it gets away), so it doesn't stop to wait; fights on
    // the way are still the takedown step's. In a fight, kept within
    // `ESCORT_IN_FIGHT`, back to clear of it and not turned to it (the
    // player put beside it, facing it, as a shotgun went off killed Sam in
    // HOY_010).
    let leading = host.story.companions().into_iter().find(|c| matches!(c.1, fc3_story::Companion::Lead { .. }));
    if let Some((id, fc3_story::Companion::Lead { distance, .. })) = leading {
        if let Some((t, _, _)) = story_actors.iter().find(|(_, a, _)| a.id == id && !a.dead) {
            let flat = (at.translation - t.translation).with_y(0.0);
            let fight =
                npcs.iter().any(|q| !q.1.dead && q.5.hostile() && q.5.state != crate::npc::NpcState::Idle && q.0.translation.distance(at.translation) < 80.0);
            let keep = if fight { ESCORT_IN_FIGHT.min(distance) } else { distance.min(12.0) };
            // (Not while it's gone after foes, dry, the leash let go: a fight
            // or not, JAS_100's pirates gone back to their posts had the
            // player set by one and back by Dennis every frame.)
            let let_go = host.leash_let_go.is_some_and(|at| time.elapsed_secs() - at < LEASH_LET_GO_FOR);
            if flat.length() > keep && !let_go {
                if *last != Some((id, "escort")) {
                    info!("story autopilot: keep up with {}", host.story.data().name_of(id).unwrap_or("?"));
                    *last = Some((id, "escort"));
                }
                let back = (if fight { KEEP_CLEAR + 2.0 } else { 4.0 }).min(keep * 0.6);
                let mut feet = t.translation + flat.normalize_or(Vec3::Z) * back;
                feet.y = feet_near(&spatial, &heights, me, feet, t.translation.y - crate::player::HALF_HEIGHT);
                teleport(&mut at, &mut player, to_dunia(feet), 0.0);
                if !fight {
                    let aim = t.translation - at.translation;
                    player.yaw = (-aim.x).atan2(-aim.z);
                }
                return;
            }
        }
    }
    // A mission's character carrying one of its items (a radio operator and
    // his codes): once the story has stalled, taken down from behind with an
    // ordinary melee press, then searched; not while the player is on a
    // scripted line (a mission's opening call), as a player would still be
    // sneaking up: a line the search sets off would cut the call, whose next
    // line cuts that one in turn.
    // (An item a script waits to see looted: JAS_200's visitor carries one
    // from the start, looted only at the end, and taking him down while the
    // meeting was to be watched unseen gave the player away.)
    let looted_wanted =
        crafting.as_ref().map_or_else(|| host.story.watched_loot_filters(), |c| c.still_wanted(host.story.watched_loot_filters(), &progress.loot));
    let carries_quest = |own: &crate::pickups::OwnLoot| {
        crafting.as_ref().is_some_and(|c| {
            let quest_name = |id| c.item(id).filter(|i| i.key.starts_with(fc3_formats::progression::QUEST_ITEMS)).map(|i| i.name_id);
            own.gives(&c.groups, quest_name, &looted_wanted)
        })
    };
    let engaged = last.is_some_and(|l| l.1 == "take down" || l.1 == "search");
    let quest_of = |own: Option<&crate::pickups::OwnLoot>| own.is_some_and(|o| carries_quest(o));
    // (One carrying a mission's item no script waits for yet isn't searched
    // for rounds: JAS_200's boss was, before the next block listened for
    // his role sheet, and it never heard it taken.)
    let keeps_quest_item = |own: Option<&crate::pickups::OwnLoot>| {
        own.is_some_and(|o| crafting.as_ref().is_some_and(|c| o.gives_quest_item(c)) && !carries_quest(o))
    };
    let near = |t: &Transform| t.translation.distance(at.translation);
    // (Or one a script waits to see searched: HOY_020's VIPs. Not one it
    // waits to see photographed first: JAS_200's meeting, watched unseen.)
    let to_photograph = host.story.awaited_discoveries();
    let quest = npcs
        .iter()
        .filter(|(_, h, body, own, actor, _, _)| {
            (quest_of(*own) || host.story.awaits_event(actor.id, "OnLooting")) && (!h.dead || body.is_some()) && !to_photograph.contains(&actor.id)
        })
        .min_by(|a, b| b.1.dead.cmp(&a.1.dead).then(near(a.0).total_cmp(&near(b.0))));
    if report {
        let carriers: Vec<(u64, bool, bool)> = npcs.iter().filter(|q| quest_of(q.3)).map(|q| (q.4.id, q.1.dead, q.2.is_some())).collect();
        info!("story autopilot: items looked for {looted_wanted:?}, their carriers (id, dead, body) {carriers:?}, to go after {:?}", quest.map(|q| q.4.id));
    }
    // Then the story's hostile characters out after the player, or in a
    // group a block counts down (the reinforcements and guards it waits on
    // to die), taken down the same way.
    let counted = host.story.counted_members();
    let singly = host.story.watched_singly();
    // (Gone after unprovoked only when a block counts its group down: one
    // a health listener watches is fought once he fights, JAS_200's
    // visitor not before the meeting is photographed.)
    let mut to_kill = host.story.size_counted_members();
    // (And one it watches with the mission's marker on him, once the story
    // has gone quiet: SQC_070's privateers, "Eliminate the first
    // privateer.", each a health listener's alone.)
    if host.quiet > MARKED_FOE_AFTER {
        // (An area's marker over the place he keeps to, the further: JAS_110's
        // camp operator walks his camp 14 m from its marker's middle, "Kill
        // the camp operator", and was left alone for good.)
        let data = host.story.data();
        let marks: Vec<(Vec3, f32)> = host
            .story
            .objective_markers_shown()
            .into_iter()
            .map(|(id, p, sub)| {
                let area = sub.eq_ignore_ascii_case("Area") || data.markers.get(&id).is_some_and(|m| area_subtypes().contains(&m.sub_kind));
                (to_bevy(p), if area { MARKED_FOE_IN_AREA } else { MARKED_FOE_WITHIN })
            })
            .collect();
        drop(data);
        for q in &npcs {
            // (Across the ground: SQC_070's first privateer stands 6 m
            // under his marker, 4 m to the side; a counter on him alone
            // watches him, `CCounterEvent`.)
            let watched = singly.contains(&q.4.id) || counted.contains(&q.4.id);
            if watched && marks.iter().any(|(m, within)| m.with_y(0.0).distance(q.0.translation.with_y(0.0)) < *within) {
                to_kill.insert(q.4.id);
                if report {
                    info!("story autopilot: marked foe {} (hostile {}, {:?}, seated {}, dead {})", q.4.id, q.5.hostile(), q.5.state, q.4.seated, q.1.dead);
                }
            }
        }
    }
    // (A wanted poster's target: gone after wherever he is, and taken down
    // or cut down, never shot: its death check takes only a blade's.)
    let wanted = host.story.wanted_dead();
    // (Not while a script waits for an alarm to be switched off: that comes
    // first, before a guard runs for it.)
    let alarm_first = !host.story.alarms_to_disable().is_empty();
    let now = time.elapsed_secs();
    skipped.retain(|_, until| *until > now);
    // The story's people not in the fight (a captive): where the autopilot
    // goes to fight is kept `KEEP_CLEAR` from them (the foes' grenades come
    // where the player is).
    let kept: Vec<Vec3> = {
        let hostile: std::collections::HashSet<u64> = npcs.iter().filter(|q| q.5.hostile()).map(|q| q.4.id).collect();
        story_actors.iter().filter(|(_, a, creature)| !a.dead && !creature && !hostile.contains(&a.id)).map(|(t, _, _)| t.translation).collect()
    };
    let clear_of_kept = |mut feet: Vec3| {
        for p in &kept {
            let off = (feet - *p).with_y(0.0);
            if off.length() < KEEP_CLEAR {
                feet = *p + off.normalize_or(Vec3::X) * (KEEP_CLEAR + 2.0);
                feet.y = heights.height_at(feet).unwrap_or(feet.y);
            }
        }
        feet
    };
    // (Under an objective where shooting a foe not yet fighting failed the
    // mission, only those already fighting: JAS_190's cave, crept through.
    // Not once the story has long gone nowhere: a failure put down to a
    // shot by mistake, JAS_220's runway with Riley to be kept safe, left
    // its last pirate, idle, unshot for good.)
    let hold_fire = host.fatal.contains(&(PROVOKE, PROVOKE_EVENT.to_string())) && host.quiet < HOLD_FIRE_GIVE_UP;
    let quest = quest.or_else(|| {
        if alarm_first {
            return None;
        }
        // (The ones a block counts down first.)
        npcs.iter()
            .filter(|(t, h, _, own, actor, npc, _)| {
                !h.dead
                    && !quest_of(*own)
                    // (A seated one only when a block counts him: JAS_200's
                    // boss, fleeing in his 4x4, is shot at the wheel.)
                    && (!actor.seated || counted.contains(&actor.id))
                    && !skipped.contains_key(&actor.id)
                    && npc.hostile()
                    && (!hold_fire || matches!(npc.state, crate::npc::NpcState::Combat | crate::npc::NpcState::Search))
                    // (Not one it threw a rock to lure off, gone to look:
                    // JAS_020's guard by the window; nor, a while after a
                    // throw, any other the rock drew. Only those who fight.)
                    && (npc.state == crate::npc::NpcState::Combat
                        || (!host.used.contains(&(actor.id, "distract".to_string())) && now - host.distracted_at > LURE_GRACE))
                    // (Nor one idle, unless counted or a reinforcement the
                    // story brought in: WIL_040's, back at his scripted
                    // guard post between alerts, held Rongo's escort for
                    // good.)
                    && (to_kill.contains(&actor.id)
                        || wanted.contains(&actor.id)
                        || npc.state != crate::npc::NpcState::Idle
                        || sniping
                        || (fc3_story::spawned_id(actor.id) && (npc.awareness > 0.3 || npc.last_known.is_some())))
                    && (near(t) < FIGHT_REACH || wanted.contains(&actor.id) || (to_kill.contains(&actor.id) && host.quiet > FAR_FOE_AFTER))
            })
            // (And of those, one a script watches by himself first: JAS_200's
            // pirate boss got away in his 4x4 while his bodyguards were shot.)
            .min_by(|a, b| {
                let held = |id: u64| if last.is_some_and(|l| l.0 == id) { TARGET_STICK } else { 0.0 };
                (!singly.contains(&a.4.id))
                    .cmp(&!singly.contains(&b.4.id))
                    .then((!counted.contains(&a.4.id)).cmp(&!counted.contains(&b.4.id)))
                    .then((near(a.0) - held(a.4.id)).total_cmp(&(near(b.0) - held(b.4.id))))
            })
    });
    // (In the stall report: the hostile ones about, and what holds each.)
    if report {
        let foes: Vec<String> = npcs
            .iter()
            .filter(|q| !q.1.dead && near(q.0) < FIGHT_REACH * 1.5)
            .map(|q| {
                format!(
                    "{} {:.0} m hostile {} {:?} aware {:.2} known {} skipped {} counted {} seated {}",
                    q.4.id,
                    near(q.0),
                    q.5.hostile(),
                    q.5.state,
                    q.5.awareness,
                    q.5.last_known.is_some(),
                    skipped.contains_key(&q.4.id),
                    to_kill.contains(&q.4.id),
                    q.4.seated
                )
            })
            .collect();
        info!("story autopilot: foes about {foes:?}");
    }
    // (In a sniping challenge, every two seconds: whom it might shoot.)
    if sniping && (now * 0.5) as u32 != ((now - time.delta_secs()) * 0.5) as u32 {
        let foes: Vec<(u64, f32, bool, bool)> =
            npcs.iter().filter(|q| !q.1.dead && q.5.hostile()).map(|q| (q.4.id, near(q.0), q.4.seated, skipped.contains_key(&q.4.id))).collect();
        info!("story autopilot: sniping: camera {}, target {:?}, foes (id, m, seated, skipped) {foes:?}", scripted.camera_drawn, quest.map(|q| q.4.id));
    }
    // (Held in the camera by a script, the player watches: a scene plays out
    // before him that needs its characters.)
    let quest = quest.filter(|_| !scripted.camera_drawn);
    let on_call = host.story.is_speaking(fc3_story::PLAYER);
    // (With a companion near, the fight's moves keep within
    // `ESCORT_IN_FIGHT` of it, else that foe is shot from there or left a
    // while: going off after one left WIL_040's Rongo 40 m behind, and the
    // mission failed.)
    // (Not one told to wait, the story long quiet: HOY_010's Sam waits at
    // the last bomb, and its last pirates, beyond the leash, were left for
    // good while the block counted them down.)
    let companions = host.story.companions();
    let tethers = |id: u64| companions.iter().any(|c| c.0 == id && host.quiet < LEASH_GIVE_UP && (c.1 != fc3_story::Companion::Wait || host.quiet < UNTETHER_AFTER));
    let tether = story_actors
        .iter()
        .filter(|(t, a, _)| !a.dead && tethers(a.id) && t.translation.distance(at.translation) < TETHER_FROM)
        .map(|(t, _, _)| t.translation)
        .min_by(|a, b| a.distance(at.translation).total_cmp(&b.distance(at.translation)));
    let leashed = |feet: Vec3| tether.is_some_and(|c| c.with_y(0.0).distance(feet.with_y(0.0)) > ESCORT_IN_FIGHT);
    // A take-down that hasn't hurt him in a while (`shooting` keeps when it
    // began and his health then), or one too far from a companion: he is
    // shot instead.
    let stubborn = quest.is_some_and(|q| {
        !q.1.dead
            && !wanted.contains(&q.4.id)
            && (*last == Some((q.4.id, "shoot"))
                || leashed(q.0.translation)
                || player.swimming
                // (One on his guard can't be taken down: shot at once.)
                || q.5.state != crate::npc::NpcState::Idle
                // (Nor one seated in a vehicle or aboard a helicopter: HUR_040
                // B40's reinforcements, their helicopter coming down to the
                // beach, had the player set behind one in the air each frame
                // till he fell to his death.)
                || q.4.seated
                // (Nor one by a helicopter in the air, come into the world
                // there before he's boarded: set behind him, the player stood
                // on its body and fell 20 m as it moved off.)
                || helis.iter().any(|(ht, h)| h.flying() && ht.translation().distance(q.0.translation) < HELI_KEEP_OFF)
                || (*last == Some((q.4.id, "take down")) && shooting.is_some_and(|(id, _, since)| id == q.4.id && now - since > TAKEDOWN_PATIENCE)))
    });
    // Riding as a passenger: the foe nearest is shot from the seat, gun in
    // hand (the knife put away); in a sniping challenge, from where he
    // stands.
    // Out of rounds (every gun under a magazine): the bodies of those it has
    // fought searched for theirs, the nearest first, as a player would
    // between fights (WIL_020's rifle ran dry for good, and the drug boat had
    // to be burnt); in a fight too once they are empty (WIL_040's escort
    // fired an empty rifle at Rongo's foes for minutes).
    let guns = || {
        inventory.slots.iter().filter(|s| matches!(inventory.defs[s.def].class, c if c != crate::weapons::WeaponClass::Melee && c != crate::weapons::WeaponClass::Flamethrower))
    };
    let out_of_rounds = guns().all(|s| s.mag + s.reserve < inventory.defs[s.def].magazine.max(1));
    let dry = guns().all(|s| s.mag + s.reserve == 0);
    if out_of_rounds && (host.quiet > 4.0 || dry) && !on_call && !fixed && (host.quiet > STAY_DRY_GIVE_UP || !host.left_alone(PROVOKE, ROUNDS_EVENT)) {
        // (Dry, further: CIT_020's chase ended with the rifle empty and the
        // convoy's dead well off.)
        let ammo_reach = if dry { AMMO_SEARCH_DRY } else { AMMO_SEARCH };
        // (A gun dropped of a kind it carries first: walked over, its
        // rounds are taken.)
        let carried = |name: &str| {
            inventory.defs.iter().find(|d| d.name == name).is_some_and(|d| d.class != crate::weapons::WeaponClass::Melee && inventory.slots.iter().any(|s| inventory.defs[s.def].class == d.class))
        };
        let off = |t: &GlobalTransform| t.translation().distance(at.translation);
        let gun = plants
            .iter()
            .filter(|(p, t)| {
                crate::pickups::is_dropped(p.id)
                    && matches!(p.kind, crate::pickups::PickupKind::Weapon(n) if carried(n))
                    && off(t) < ammo_reach
                    && !leashed(t.translation())
                    && harmless(t.translation())
                    && !skipped.contains_key(&p.id)
            })
            .min_by(|a, b| off(a.1).total_cmp(&off(b.1)));
        // (Stood on and still there, it gave nothing: JAS_220's dropped
        // rocket launchers, none to take for one with no rockets, were gone
        // to again and again. Another for a while.)
        if let Some((p, _)) = gun.filter(|(p, t)| off(t) < 1.5 && *last == Some((p.id, "rounds"))) {
            skipped.insert(p.id, now + 60.0);
            *last = None;
            return;
        }
        if let Some((p, gt)) = gun {
            if *last != Some((p.id, "rounds")) {
                info!("story autopilot: out of rounds; to a dropped gun");
                *last = Some((p.id, "rounds"));
            }
            teleport(&mut at, &mut player, to_dunia(gt.translation()), 0.0);
            host.last_fetch = Some(now);
            host.reset_quiet();
            return;
        }
        let body = npcs
            .iter()
            .filter(|(t, h, body, own, actor, ..)| {
                h.dead
                    && body.is_some_and(|b| !b.skin)
                    && near(t) < ammo_reach
                    && !leashed(t.translation)
                    && !skipped.contains_key(&actor.id)
                    && harmless(t.translation)
                    && !keeps_quest_item(*own)
            })
            .min_by(|a, b| near(a.0).total_cmp(&near(b.0)));
        if let Some((nt, _, _, _, actor, _, _)) = body {
            if *last != Some((actor.id, "search for rounds")) {
                info!("story autopilot: search {} for rounds", actor.id);
                *last = Some((actor.id, "search for rounds"));
            }
            // (One that won't be searched, another for a while: a body on
            // BAM_020's ship, by a door whose use was on offer, was gone to
            // again and again for a minute and the dry rifle never filled.)
            match host.autopilot_search {
                Some((id, since)) if id == actor.id => {
                    if now - since > SEARCH_FOR {
                        info!("story autopilot: {} not searched; another for a while", actor.id);
                        skipped.insert(actor.id, now + 120.0);
                        host.autopilot_search = None;
                        return;
                    }
                }
                _ => host.autopilot_search = Some((actor.id, now)),
            }
            let delta = nt.translation - at.translation;
            if Vec2::new(delta.x, delta.z).length() > 1.6 || delta.y.abs() > 1.5 {
                let mut feet = nt.translation + (at.translation - nt.translation).with_y(0.0).normalize_or(Vec3::Z) * 0.9;
                feet.y = feet_near(&spatial, &heights, me, feet, nt.translation.y).max(nt.translation.y - crate::player::HALF_HEIGHT - 0.5);
                teleport(&mut at, &mut player, to_dunia(feet), 0.0);
                host.last_fetch = Some(now);
                host.reset_quiet();
                return;
            }
            player.yaw = (-delta.x).atan2(-delta.z);
            if now >= *next_press {
                *next_press = now + 0.6;
                actions.press(crate::controls::Action::Interact);
            }
            return;
        }
        // (Dry, and no rounds for its own guns about: a fallen foe's gun
        // picked up, as a player would. BAM_020's heavy, armoured, was
        // fired at with an empty rifle beside his men's dropped guns. Or one
        // lying where the world has it: JAS_200's escaping boss is to be
        // stopped with the RPGs left by the mine, the sniper rifle spent.)
        let other = plants
            .iter()
            .filter(|(p, t)| {
                dry && matches!(p.kind, crate::pickups::PickupKind::Weapon(_))
                    && off(t) < ammo_reach
                    && !leashed(t.translation())
                    && !skipped.contains_key(&p.id)
                    && harmless(t.translation())
            })
            .min_by(|a, b| off(a.1).total_cmp(&off(b.1)));
        if let Some((p, gt)) = other {
            // (Swapped for one carried, every holster full: the autopilot
            // swaps only for the gun it means to.)
            swap.0 = Some(p.id);
            if *last != Some((p.id, "pick up")) {
                info!("story autopilot: dry; pick up a {} {:?}", if crate::pickups::is_dropped(p.id) { "dropped" } else { "lying" }, p.kind);
                *last = Some((p.id, "pick up"));
            }
            match host.autopilot_search {
                Some((id, since)) if id == p.id => {
                    if now - since > SEARCH_FOR {
                        skipped.insert(p.id, now + 120.0);
                        host.autopilot_search = None;
                        return;
                    }
                }
                _ => host.autopilot_search = Some((p.id, now)),
            }
            let delta = gt.translation() - (at.translation - Vec3::Y * crate::player::HALF_HEIGHT);
            if Vec2::new(delta.x, delta.z).length() > 1.0 || delta.y.abs() > 1.5 {
                teleport(&mut at, &mut player, to_dunia(gt.translation()), 0.0);
                // (JAS_160 B30 failed at once for it, 14 reloads running.)
                host.last_fetch = Some(now);
                host.reset_quiet();
                return;
            }
            player.pitch = -0.9;
            // (Every holster full, the gun swapped is the one in hand: never
            // the flamethrower, a mission's to burn with, which these
            // pickups leave out of the reckoning. WIL_020's was swapped for a
            // dropped rifle, and its fields were never burnt.)
            // (Nor with the machete in hand, which has the first gun go.)
            use crate::weapons::WeaponClass as W;
            let spare = |c: W| !matches!(c, W::Flamethrower | W::Melee);
            if !spare(inventory.def().class) && inventory.slots.iter().any(|s| spare(inventory.defs[s.def].class)) {
                actions.cycle = 1;
                return;
            }
            if now >= *next_press {
                *next_press = now + 0.6;
                actions.press(crate::controls::Action::Interact);
            }
            return;
        }
    }
    if fixed || stubborn || sniping {
        let Some((nt, nh, _, _, actor, foe, head)) = quest.filter(|q| (stubborn || sniping || host.quiet > 3.0) && !q.1.dead) else { return };
        if matches!(foe.state, crate::npc::NpcState::Idle | crate::npc::NpcState::Suspicious) {
            host.provoked = Some((actor.id, now));
        }
        if *last != Some((actor.id, "shoot")) {
            info!("story autopilot: shoot {} ({})", host.story.data().name_of(actor.id).unwrap_or("?"), actor.id);
            *last = Some((actor.id, "shoot"));
            *shooting = None;
        }
        // Not hurt after a while of shooting: another one for a time.
        match *shooting {
            Some((id, hp, since)) if id == actor.id => {
                if nh.current < hp {
                    *shooting = Some((id, nh.current, now));
                } else if now - since > 8.0 {
                    // On foot, the first time: right up to him (a cliff or
                    // the water's edge between), on the ground beside him,
                    // where nothing stands between (CIT_020's last two
                    // privateers keep to a shack, and from beside it the
                    // shots met its walls), the nearest such, else his side.
                    let flat = (at.translation - nt.translation).with_y(0.0).normalize_or(Vec3::Z);
                    let chest = nt.translation + Vec3::Y * 0.4;
                    let his_feet = nt.translation.y - crate::player::HALF_HEIGHT;
                    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
                    // (A flamethrower in hand, from its reach's end: close
                    // up, its fire took the shack and the player with it.)
                    // (Nor up to a flamer, whose tank goes up as he falls:
                    // BAM_040's, shot from 2 m, took the player with him.)
                    let radii = if inventory.def().class == crate::weapons::WeaponClass::Flamethrower || foe.role == crate::npc::Role::Flamer {
                        [8.0f32, 6.0, 10.0, 12.0]
                    } else {
                        [2.0, 3.0, 5.0, 8.0]
                    };
                    let clear = radii.into_iter().flat_map(|r| (0..12).map(move |i| (r, i as f32 * std::f32::consts::TAU / 12.0))).find_map(|(r, a)| {
                        let mut p = nt.translation + Quat::from_rotation_y(a) * flat * r;
                        p.y = floor_near(&spatial, &heights, me, p, his_feet)?;
                        let eye = p + Vec3::Y * crate::player::EYE_HEIGHT;
                        let to = chest - eye;
                        let open = Dir3::new(to).is_ok_and(|d| spatial.cast_ray(eye, d, to.length(), true, &filter).is_none_or(|h| h.distance > to.length() - 0.6));
                        (open && (p.y - his_feet).abs() < 2.0).then_some(p)
                    });
                    // (Else his side, on a floor there: set at his height over
                    // nothing, ULC_010's lab dropped the player 24 m from a
                    // catwalk, again and again.)
                    let feet = clear.or_else(|| {
                        let mut feet = nt.translation + flat * 3.0;
                        feet.y = floor_near(&spatial, &heights, me, feet, his_feet)?;
                        Some(feet)
                    });
                    // (Not up to one riding in the air: a helicopter's crew
                    // over HUR_040's beach, gone up to, set the player on
                    // the helicopter, and he fell 20 m as it moved on.)
                    let aloft = actor.seated && heights.height_at(nt.translation).is_some_and(|g| nt.translation.y - crate::player::HALF_HEIGHT - g > 3.0);
                    if let Some(feet) = feet.filter(|f| !fixed && !aloft && !leashed(*f) && came_near.insert(actor.id)) {
                        info!("story autopilot: {} out of reach; going up to him", actor.id);
                        teleport(&mut at, &mut player, to_dunia(clear_of_kept(feet)), 0.0);
                        host.reset_quiet();
                        *shooting = None;
                        return;
                    }
                    info!("story autopilot: {} out of reach; another for a while", actor.id);
                    skipped.insert(actor.id, now + 20.0);
                    *shooting = None;
                }
            }
            _ => *shooting = Some((actor.id, nh.current, now)),
        }
        // In the water no gun fires: out onto dry ground near him, the
        // nearest that sees him over the terrain (a foe at the waterline
        // under a cliff isn't seen from its top), else the highest.
        if player.swimming && !fixed {
            let chest = nt.translation + Vec3::Y * 0.4;
            let sees = |feet: Vec3| {
                let eye = feet + Vec3::Y * 1.6;
                (1..20).all(|i| {
                    let p = eye.lerp(chest, i as f32 / 20.0);
                    heights.height_at(p).is_none_or(|h| h < p.y - 0.2)
                })
            };
            let spots: Vec<(f32, Vec3)> = (0..8)
                .flat_map(|i| [6.0f32, 10.0, 15.0, 20.0].map(move |r| (i, r)))
                .filter_map(|(i, r)| {
                    let a = i as f32 * std::f32::consts::TAU / 8.0;
                    let p = nt.translation + Vec3::new(a.cos() * r, 0.0, a.sin() * r);
                    heights.height_at(p).filter(|h| *h > crate::water::surface(p, Some(*h)) + 0.2).map(|h| (r, p.with_y(h)))
                })
                .collect();
            let ground = spots
                .iter()
                .filter(|(_, p)| sees(*p))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .or_else(|| spots.iter().max_by(|a, b| a.1.y.total_cmp(&b.1.y)))
                .map(|(_, p)| *p);
            if let Some(feet) = ground {
                teleport(&mut at, &mut player, to_dunia(clear_of_kept(feet)), 0.0);
                host.reset_quiet();
                *shooting = None;
                return;
            }
        }
        // Nothing left to fire and nothing about to fire (no rounds, no gun
        // or body near): the machete, up close. (JAS_100's pirates, alert,
        // were fired at with an empty pistol for two hours.)
        let spent = inventory.slots.iter().all(|s| inventory.defs[s.def].class == crate::weapons::WeaponClass::Melee || s.mag + s.reserve == 0);
        let blade = inventory.slots.iter().any(|s| inventory.defs[s.def].class == crate::weapons::WeaponClass::Melee);
        if spent && blade && !fixed && !sniping && player.mounted.is_none() {
            let delta = nt.translation - at.translation;
            if Vec2::new(delta.x, delta.z).length() > MACHETE_REACH || delta.y.abs() > 1.5 {
                let mut feet = nt.translation - delta.with_y(0.0).normalize_or(Vec3::Z) * (MACHETE_REACH - 0.4);
                feet.y = feet_near(&spatial, &heights, me, feet, nt.translation.y - crate::player::HALF_HEIGHT);
                // (Kept by the companion only so long, every foe beyond him:
                // JAS_100's pirates stood out past Dennis, the player dry,
                // and the outpost was never taken.)
                let held_back = host.dry_leashed.get_or_insert(now);
                if leashed(feet) && now - *held_back < DRY_LEASH_FOR {
                    info!("story autopilot: {} too far from the companion for the machete; another for a while", actor.id);
                    skipped.insert(actor.id, now + 20.0);
                    *shooting = None;
                    return;
                }
                if leashed(feet) {
                    host.leash_let_go = Some(now);
                } else {
                    host.dry_leashed = None;
                }
                // (Nor one set beside again and again, out of reach still:
                // JAS_030's helicopter crew over the jungle, gone after with
                // the machete, had the player set under one every frame for
                // five minutes.)
                if chase_trips(&mut chased, actor.id, now) {
                    info!("story autopilot: {} out of the machete's reach; another for a while", actor.id);
                    skipped.insert(actor.id, now + 20.0);
                    *shooting = None;
                    *last = None;
                    return;
                }
                if *last != Some((actor.id, "machete")) {
                    info!("story autopilot: dry; the machete for {}", actor.id);
                    *last = Some((actor.id, "machete"));
                }
                teleport(&mut at, &mut player, to_dunia(feet), 0.0);
                host.reset_quiet();
                return;
            }
            let chest = nt.translation + Vec3::Y * 0.3 - (at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT));
            player.yaw = (-chest.x).atan2(-chest.z);
            player.pitch = chest.y.atan2(Vec2::new(chest.x, chest.z).length().max(0.3));
            // (Let go for as long as he is at it: called back after 5 s, a
            // pirate of JAS_100's not yet dead was gone after again for good.)
            if leashed(at.translation) {
                host.leash_let_go = Some(now);
            }
            if now >= *next_press && !player.spawning {
                *next_press = now + 0.35;
                use crate::controls::Action;
                // (Melee takes the machete out; fire swings it.)
                actions.press(if inventory.def().class == crate::weapons::WeaponClass::Melee { Action::Fire } else { Action::Melee });
            }
            return;
        }
        // On foot and beyond the guns' reach: nearer first.
        let reach = inventory
            .slots
            .iter()
            .map(|s| &inventory.defs[s.def])
            .filter(|d| d.class != crate::weapons::WeaponClass::Melee)
            .map(|d| d.range)
            .fold(0.0, f32::max);
        let flat = (nt.translation - at.translation).with_y(0.0);
        if !fixed && flat.length() > (reach * 0.6).max(SHOOT_FROM * 1.5) {
            let mut feet = nt.translation - flat.normalize_or(Vec3::Z) * SHOOT_FROM;
            feet.y = feet_near(&spatial, &heights, me, feet, nt.translation.y - crate::player::HALF_HEIGHT);
            if leashed(feet) {
                info!("story autopilot: {} too far from the companion; another for a while", actor.id);
                skipped.insert(actor.id, now + 20.0);
                *shooting = None;
                return;
            }
            teleport(&mut at, &mut player, to_dunia(clear_of_kept(feet)), 0.0);
            host.reset_quiet();
            *shooting = None;
            return;
        }
        let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
        // (Where on him: the head, else what of him can be hit: WIL_050's
        // guards stood behind barrels on the dock, chest high, and the
        // sniping challenge's rifle hit only the barrels.)
        let head_at = head.map_or(nt.translation + Vec3::Y * 0.6, |h| h.0 - Vec3::Y * 0.1);
        // (Clear: what the shot meets first is him, or nothing short of
        // him. His capsule is half a metre round.)
        let clear = |point: Vec3| {
            let to = point - eye;
            let Ok(dir) = Dir3::new(to) else { return true };
            let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
            spatial.cast_ray(eye, dir, to.length() + 0.5, true, &filter).is_none_or(|h| {
                let hit = eye + dir * h.distance;
                h.distance > to.length() - 0.45 || (hit - nt.translation).with_y(0.0).length() < 0.6
            })
        };
        let clear_point = [head_at, head_at + Vec3::Y * 0.12, nt.translation + Vec3::Y * 0.4, nt.translation - Vec3::Y * 0.3].into_iter().find(|p| clear(*p));
        // (Held where he is, none of him in sight: another, not a shot into
        // the wall in front of him. WIL_050's last three, behind the gas
        // station on the dock, were fired at for hours, and each shot's
        // crack kept them looking about where they stood. The story long
        // quiet, a few shots his way now and then all the same, to bring him
        // out: one of theirs, calm again behind cover and the last left, was
        // turned from in silence for good.)
        if clear_point.is_none() && fixed && !stirs_now(host.quiet, now) {
            skipped.insert(actor.id, now + 6.0);
            *shooting = None;
            *last = None;
            return;
        }
        let point = clear_point.unwrap_or(head_at);
        let aim = point - eye;
        player.yaw = (-aim.x).atan2(-aim.z);
        player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
        if std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (now - time.delta_secs()) as u32 / 3 != now as u32 / 3 {
            // (And what a shot along the aim meets first, how far short of
            // him.)
            let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
            let meets = Dir3::new(aim).ok().and_then(|d| spatial.cast_ray(eye, d, aim.length() + 2.0, true, &filter)).map(|h| {
                let name = placed.get(h.entity).ok().and_then(|(id, _, _)| host.story.data().name_of(id.0).map(str::to_string));
                (h.entity, name, aim.length() - h.distance)
            });
            info!(
                "story autopilot: shooting {}: him at {:?} ({:.0} health), the player at {:?} (swimming {}), {} with {} in the magazine; the aim meets {:?}",
                actor.id,
                to_dunia(nt.translation),
                nh.current,
                to_dunia(at.translation),
                player.swimming,
                inventory.def().name,
                inventory.slot().mag,
                meets
            );
        }
        let hostile: std::collections::HashSet<u64> = npcs.iter().filter(|q| q.5.hostile()).map(|q| q.4.id).collect();
        // Not beside someone to keep safe (`KEEP_CLEAR`; people, not the
        // story's animals): away from them first (now and then: a companion
        // keeps coming).
        // (Not a companion leading at close range: kept up with, it is near
        // by design, and stepping away from it then back to it went on for
        // all of WIL_040's escort.)
        let close_lead = |id: u64| companions.iter().any(|c| c.0 == id && matches!(c.1, fc3_story::Companion::Lead { distance, .. } if distance < KEEP_CLEAR * 2.0));
        let beside = story_actors
            .iter()
            .filter(|(_, a, creature)| !a.dead && !creature && a.id != actor.id && !hostile.contains(&a.id) && !close_lead(a.id))
            .map(|(t, a, _)| (t.translation, a.id))
            .find(|(p, _)| p.with_y(0.0).distance(at.translation.with_y(0.0)) < KEEP_CLEAR);
        if let Some((by, who)) = beside.filter(|_| !fixed && now - *kept_clear > 15.0) {
            *kept_clear = now;
            let away = (at.translation - by).with_y(0.0).normalize_or(Vec3::X);
            let mut feet = by + away * (KEEP_CLEAR + 4.0);
            feet.y = feet_near(&spatial, &heights, me, feet, at.translation.y - crate::player::HALF_HEIGHT);
            info!("story autopilot: {who}, someone to keep safe, beside the player; stepping away");
            teleport(&mut at, &mut player, to_dunia(feet), 0.0);
            host.reset_quiet();
            *shooting = None;
            return;
        }
        // No shot past someone not to be shot (a captive among his
        // guards): held, and after a while taken from the foe's other side.
        let target = aim + eye;
        let line_from = |eye: Vec3| {
            let aim = target - eye;
            story_actors.iter().filter(|(_, a, _)| !a.dead && a.id != actor.id && !hostile.contains(&a.id)).find_map(|(t, _, _)| {
                let p = t.translation + Vec3::Y * 0.3;
                let along = (p - eye).dot(aim.normalize_or_zero()).clamp(0.0, aim.length());
                // (Wider with range: the gun's spread. Right beside him, only
                // straight ahead: JAS_130's Liza at the wheel as he shoots
                // from the seat next to her.)
                let width = if along < BESIDE { 0.35 } else { 1.2 + along * 0.025 };
                ((eye + aim.normalize_or_zero() * along).distance(p) < width && along < aim.length() + 1.0).then_some(p)
            })
        };
        let in_line = line_from(eye);
        if let Some(bystander) = in_line {
            let since = *blocked.get_or_insert(now);
            if now - since > 3.0 && !fixed {
                let away = (target - bystander).with_y(0.0).normalize_or(Vec3::X);
                let mut feet = nt.translation + away * 6.0;
                feet.y = feet_near(&spatial, &heights, me, feet, nt.translation.y - crate::player::HALF_HEIGHT);
                // (Kept by a companion, as in an escort: a spot to its side
                // with a clear shot, rather than round the foe. The player
                // kept up behind Rongo, and Rongo was always in the way.)
                let beside_companion = tether.filter(|_| leashed(feet)).and_then(|c| {
                    (0..12)
                        .flat_map(|i| [KEEP_CLEAR + 2.0, ESCORT_IN_FIGHT - 3.0].map(move |r| (i, r)))
                        .filter_map(|(i, r)| {
                            let a = i as f32 * std::f32::consts::TAU / 12.0;
                            let mut spot = c + Vec3::new(a.cos(), 0.0, a.sin()) * r;
                            spot.y = heights.height_at(spot)?;
                            let spot_eye = spot + Vec3::Y * player.eye;
                            line_from(spot_eye).is_none().then_some(spot)
                        })
                        .min_by(|a, b| a.distance(at.translation).total_cmp(&b.distance(at.translation)))
                });
                if let Some(spot) = beside_companion {
                    info!("story autopilot: someone in the line of fire; to the companion's side for {}", actor.id);
                    teleport(&mut at, &mut player, to_dunia(spot), 0.0);
                    host.reset_quiet();
                } else if leashed(feet) {
                    info!("story autopilot: {} behind someone and too far from the companion; another for a while", actor.id);
                    skipped.insert(actor.id, now + 20.0);
                } else {
                    info!("story autopilot: {} in the line of fire; round to {}'s other side", "someone", actor.id);
                    teleport(&mut at, &mut player, to_dunia(clear_of_kept(feet)), 0.0);
                    host.reset_quiet();
                }
                *blocked = None;
            }
            return;
        }
        *blocked = None;
        use crate::controls::Action;
        // A long shot (a sniping challenge's guards, 80 m off): through the
        // sights, a sniper rifle's breath held, fired once they are up.
        let class = inventory.def().class;
        let long = aim.length() > LONG_SHOT && class != crate::weapons::WeaponClass::Melee;
        if long {
            actions.hold(Action::Aim);
            if class == crate::weapons::WeaponClass::Sniper {
                actions.hold(Action::Sprint);
            }
        }
        // (Not straight after being moved: the aim was taken from where the
        // player stood.)
        if now >= *next_press && !player.spawning && now - player.spawned_at >= 0.5 && (!long || inventory.aim_blend > 0.95) {
            // (A long shot with a sniper rifle, a breath between: a player
            // works the bolt and finds the next. Four of WIL_050's guards
            // fell in as many seconds, before any saw another fall and went
            // into combat, so the waves the group's combat brings never
            // came.)
            *next_press = now + if long && class == crate::weapons::WeaponClass::Sniper { SNIPE_EVERY } else { 0.25 };
            // The gun that harms him most from here, of those that reach him
            // (a heavy stood a pistol for minutes beside the rifle carried),
            // else the one that reaches furthest: the next weapon round, as
            // the wheel would turn it, until it's in hand.
            // (One with rounds first: CIT_020's last two privateers stood an
            // empty rifle, the flamethrower full beside it.)
            let dist = aim.length();
            let score = |slot: usize| {
                let s = &inventory.slots[slot];
                let d = &inventory.defs[s.def];
                let loaded = s.mag + s.reserve > 0;
                if d.class == crate::weapons::WeaponClass::Melee {
                    (false, false, 0.0)
                } else if d.range >= dist {
                    (loaded, true, d.damage * d.pellets.max(1) as f32 / d.interval.max(0.05))
                } else {
                    (loaded, false, d.range)
                }
            };
            let best = (0..inventory.slots.len()).max_by(|a, b| score(*a).partial_cmp(&score(*b)).unwrap_or(std::cmp::Ordering::Equal));
            // (On a mounted gun, that gun.)
            if player.mounted.is_none() && best.is_some_and(|b| b != inventory.current && score(b) > score(inventory.current)) {
                actions.cycle = 1;
            } else {
                actions.press(Action::Fire);
            }
        }
        return;
    }
    if let Some((nt, nh, _, _, actor, _, head)) = quest.filter(|q| (engaged || host.quiet > 6.0 || wanted.contains(&q.4.id)) && !on_call) {
        let kind = if nh.dead { "search" } else { "take down" };
        if *last != Some((actor.id, kind)) {
            info!("story autopilot: {kind} {}", host.story.data().name_of(actor.id).unwrap_or("?"));
            *last = Some((actor.id, kind));
            *shooting = None;
        }
        // (How long he has stood it: see `stubborn`.)
        match *shooting {
            Some((id, hp, _)) if id == actor.id && nh.current < hp => *shooting = Some((id, nh.current, now)),
            Some((id, ..)) if id == actor.id => {}
            _ => *shooting = Some((actor.id, nh.current, now)),
        }
        if std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (now - time.delta_secs()) as u32 / 3 != now as u32 / 3 {
            info!(
                "story autopilot: {kind} {}: him at {:?}, the player at {:?} (swimming {}, driving {})",
                actor.id,
                to_dunia(nt.translation),
                to_dunia(at.translation),
                player.swimming,
                player.driving
            );
        }
        // Behind him (the way he faces is his -z), or beside the body.
        let behind = nt.translation + (nt.rotation * Vec3::Z).with_y(0.0).normalize_or(Vec3::Z) * if nh.dead { 0.9 } else { 1.0 };
        let delta = nt.translation - at.translation;
        let off = Vec2::new(delta.x, delta.z).length();
        // (Near, walked up to rather than set behind him again: SQW_G4's
        // commanders walk their rounds, and set behind each as he had moved
        // on, the player never got his swing in.)
        // (Near him a while and no takedown, set behind him again: SQW_G2's
        // commander walks his rounds, turned on the player as he came up,
        // or a crate between them held the walk up.)
        let stuck = !nh.dead && shooting.is_some_and(|(id, _, since)| id == actor.id && now - since > TAKEDOWN_AGAIN);
        if stuck {
            *shooting = Some((actor.id, nh.current, now));
        }
        if off > if nh.dead { 1.6 } else { 4.0 } || delta.y.abs() > 1.5 || stuck {
            // (Set behind him again and again, he won't hold still: one
            // carried along, a helicopter's crew in the air over HUR_040's
            // beach, had the player set behind him every frame till he fell
            // to his death. Another for a while.)
            // (One a script waits to search, a mission's VIP, is shot
            // instead: being his to search, nothing else goes after him, and
            // HOY_020's second VIP, on a ledge with nothing to stand on behind
            // him, was gone for every frame for twenty minutes.)
            let shoot_instead = |last: &mut Option<(u64, &'static str)>| {
                if !nh.dead && !wanted.contains(&actor.id) {
                    *last = Some((actor.id, "shoot"));
                    true
                } else {
                    false
                }
            };
            if chase_trips(&mut chased, actor.id, now) {
                info!("story autopilot: {} won't hold still; another for a while", actor.id);
                if !shoot_instead(&mut *last) {
                    skipped.insert(actor.id, now + 20.0);
                    *last = None;
                }
                set_down_if_aloft(&spatial, &heights, me, &mut at, &mut player);
                return;
            }
            let mut feet = behind;
            let his_feet = nt.translation.y - crate::player::HALF_HEIGHT;
            // (Nothing to stand on behind him: he's off the ground, a
            // helicopter's crewman coming down to the beach. Not followed
            // into the air.)
            if !nh.dead && floor_near(&spatial, &heights, me, feet, his_feet).is_none() {
                info!("story autopilot: {} is off the ground; shot instead", actor.id);
                if !shoot_instead(&mut *last) {
                    skipped.insert(actor.id, now + 20.0);
                    *last = None;
                }
                set_down_if_aloft(&spatial, &heights, me, &mut at, &mut player);
                return;
            }
            if nh.dead {
                feet = beside_body(&spatial, &heights, me, nt.translation, chased.2 + (now / 6.0) as u32);
                debug!("story autopilot: {} lies at {:.1?}; beside him at {feet:.1?}", actor.id, nt.translation);
            } else {
                feet.y = feet_near(&spatial, &heights, me, feet, his_feet).max(his_feet - 0.5);
            }
            teleport(&mut at, &mut player, to_dunia(feet), 0.0);
            host.reset_quiet();
            return;
        }
        player.yaw = (-delta.x).atan2(-delta.z);
        // (Within a takedown's reach, taken down from there: SQW_D3's
        // commander stood 1.42 m off below a ledge the player couldn't
        // walk off, and the walk up to 1.4 m went on for good.)
        if off > 2.0 {
            actions.movement = Vec2::Y;
            return;
        }
        // At his head (a seated man's is low: a level swing goes over it).
        let eye = at.translation.y + player.eye - crate::player::HALF_HEIGHT;
        player.pitch = head.filter(|_| !nh.dead).map_or(0.0, |h| (h.0.y - 0.15 - eye).atan2(Vec2::new(delta.x, delta.z).length().max(0.3)));
        let now = time.elapsed_secs();
        if now >= *next_press {
            *next_press = now + 0.6;
            use crate::controls::Action;
            // (Melee takes the machete out, or takes him down with the
            // skill; fire swings it.)
            let blade = inventory.def().class == crate::weapons::WeaponClass::Melee && off <= 1.4;
            actions.press(if nh.dead {
                Action::Interact
            } else if blade {
                Action::Fire
            } else {
                Action::Melee
            });
        }
        return;
    }
    // One who doesn't fight a script waits to see in combat, scared (SQC_010:
    // "Shoot the ground at Senin's feet."): a shot into the ground a couple
    // of metres before him, from a few metres off, with a gun that puts its
    // round where it's aimed.
    if host.quiet > 8.0 {
        let scare = host.story.awaited_in_combat();
        let now_s = time.elapsed_secs();
        let fighters: std::collections::HashSet<u64> = npcs.iter().map(|q| q.4.id).collect();
        let him = story_actors
            .iter()
            .filter(|(_, a, creature)| !creature && !a.dead && scare.contains(&a.id) && !fighters.contains(&a.id) && !startled.now(a.id, now_s))
            .min_by(|a, b| a.0.translation.distance(at.translation).total_cmp(&b.0.translation.distance(at.translation)));
        if let Some((ht, him, _)) = him {
            if *last != Some((him.id, "scare")) {
                info!("story autopilot: scare {} with a shot at his feet", host.story.data().name_of(him.id).unwrap_or("?"));
                *last = Some((him.id, "scare"));
            }
            let his_feet = ht.translation - Vec3::Y * crate::player::HALF_HEIGHT;
            let feet = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
            let away = (feet - his_feet).with_y(0.0);
            let off = away.length();
            let toward_me = away.normalize_or(Vec3::Z);
            if !(3.0..=9.0).contains(&off) || (feet.y - his_feet.y).abs() > 2.0 {
                let mut stand = his_feet + toward_me * 6.0;
                stand.y = feet_near(&spatial, &heights, me, stand, his_feet.y);
                teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                return;
            }
            let spot = his_feet + toward_me * 2.0;
            let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
            let aim = spot - eye;
            player.yaw = (-aim.x).atan2(-aim.z);
            player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
            if now_s >= *next_press && !player.spawning {
                *next_press = now_s + 0.5;
                use crate::controls::Action;
                use crate::weapons::WeaponClass as W;
                let precise = |c: W| matches!(c, W::Pistol | W::Smg | W::Rifle | W::Sniper | W::Lmg);
                if !precise(inventory.def().class) && inventory.slots.iter().any(|s| precise(inventory.defs[s.def].class)) {
                    actions.cycle = 1;
                } else if inventory.slot().mag == 0 {
                    actions.press(Action::Reload);
                } else {
                    actions.hold(Action::Aim);
                    actions.press(Action::Fire);
                }
            }
            return;
        }
    }
    // One who doesn't fight a script has set against the player (SQC_060's
    // Roel, Nina's pimp husband: its block asks after him till he's dead,
    // listening for nothing): shot from a few metres off.
    if host.quiet > 8.0 {
        let player_army = crate::npc::army::bit(crate::npc::army::GREY);
        let fighters: std::collections::HashSet<u64> = npcs.iter().map(|q| q.4.id).collect();
        let foe = story_actors
            .iter()
            .filter(|(_, a, creature)| {
                !creature && !a.dead && !fighters.contains(&a.id) && host.relations.get(&a.id).is_some_and(|r| r.hostile_on & player_army != 0)
            })
            .min_by(|a, b| a.0.translation.distance(at.translation).total_cmp(&b.0.translation.distance(at.translation)));
        if let Some((ht, him, _)) = foe {
            if *last != Some((him.id, "shoot one set against")) {
                info!("story autopilot: shoot {}, set against the player", host.story.data().name_of(him.id).unwrap_or("?"));
                *last = Some((him.id, "shoot one set against"));
            }
            let away = (at.translation - ht.translation).with_y(0.0);
            if !(2.0..=12.0).contains(&away.length()) || (at.translation.y - ht.translation.y).abs() > 2.0 {
                let mut stand = ht.translation + away.normalize_or(Vec3::Z) * 5.0;
                let his_feet = ht.translation.y - crate::player::HALF_HEIGHT;
                stand.y = floor_near(&spatial, &heights, me, stand, his_feet).unwrap_or(his_feet);
                teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                return;
            }
            let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
            let aim = ht.translation + Vec3::Y * 0.4 - eye;
            player.yaw = (-aim.x).atan2(-aim.z);
            player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
            let now_s = time.elapsed_secs();
            if now_s >= *next_press && !player.spawning {
                *next_press = now_s + 0.3;
                use crate::controls::Action;
                if inventory.def().class == crate::weapons::WeaponClass::Melee && inventory.slots.len() > 1 {
                    actions.cycle = 1;
                } else if inventory.slot().mag == 0 && inventory.slot().reserve > 0 {
                    actions.press(Action::Reload);
                } else {
                    actions.hold(Action::Aim);
                    actions.press(Action::Fire);
                }
            }
            return;
        }
    }
    // A pickup a script waits on (a mission's diamonds): gone to and taken
    // (from wherever a high trigger held him up). And, a script counting
    // the player's collectibles, the ones a mission lays out (ULC_010's
    // document fragments, about its labs).
    let mut awaited = host.story.awaited_pickups();
    if host.quiet > 6.0 {
        awaited.extend(host.story.mission_collectibles());
        awaited.sort_unstable();
        awaited.dedup();
    }
    // (Not in a hunt with its quarry about and the weapon for it, with
    // ammo: its ammo laid out is spare.)
    let hunt_ready = host.story.hunt_weapon().and_then(|c| hunt_class(&c)).is_some_and(|w| {
        story_actors.iter().any(|(_, a, creature)| creature && !a.dead && (to_kill.contains(&a.id) || counted.contains(&a.id)))
            && inventory.slots.iter().any(|s| inventory.defs[s.def].class == w && s.mag + s.reserve > 0)
    });
    if !awaited.is_empty() && host.quiet > 6.0 && !hunt_ready {
        let now = time.elapsed_secs();
        // (One it can't take, out of reach on a shelf, is left a while.)
        let near = plants
            .iter()
            .filter(|(p, _)| awaited.contains(&p.id) && !world.unpickable.contains(&p.id) && !skipped.get(&p.id).is_some_and(|until| *until > now))
            .map(|(p, t)| (p.id, t.translation()))
            .min_by(|a, b| a.1.distance(at.translation).total_cmp(&b.1.distance(at.translation)));
        if let Some((id, spot)) = near {
            swap.0 = Some(id);
            if *last != Some((id, "pick up")) {
                info!("story autopilot: pick up {} at {spot:?} (the player at {:?})", host.story.data().name_of(id).unwrap_or("?"), at.translation);
                *last = Some((id, "pick up"));
            }
            match host.autopilot_search {
                Some((was, since)) if was == id => {
                    if now - since > SEARCH_FOR * 2.0 {
                        info!("story autopilot: {id} not taken; another for a while");
                        skipped.insert(id, now + 120.0);
                        host.autopilot_search = None;
                        return;
                    }
                }
                _ => host.autopilot_search = Some((id, now)),
            }
            let feet = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
            let to = spot - feet;
            if Vec2::new(to.x, to.z).length() > 1.2 || to.y < -1.5 || to.y > player.eye + 0.95 {
                // Beside it, on the floor under it (one on a shelf is
                // reached up to; set at its height, he fell to the floor and
                // was set there again and again).
                let side = Vec3::new(-to.x, 0.0, -to.z).normalize_or(Vec3::Z);
                let mut stand = spot + side * 0.8;
                stand.y = feet_near(&spatial, &heights, me, stand, spot.y).max(spot.y - player.eye - 0.9);
                teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                host.reset_quiet();
                return;
            }
            let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
            let aim = spot - eye;
            player.yaw = (-aim.x).atan2(-aim.z);
            player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
            let now = time.elapsed_secs();
            if now >= *next_press && !scripted.ignored.contains("use") {
                *next_press = now + 0.6;
                debug!(
                    "story autopilot: use at pickup {id}: {:.2} off, {:.2} up, noclip {}, spawning {}",
                    Vec2::new(to.x, to.z).length(),
                    to.y,
                    player.noclip,
                    player.spawning
                );
                actions.press(crate::controls::Action::Interact);
            }
            return;
        }
        if host.quiet - time.delta_secs() <= 20.0 && host.quiet > 20.0 {
            info!("story autopilot: awaited pickups {awaited:?} aren't in the world");
            // One across the island (WIL_010's tracking device, at Willis's
            // hut): beside it, so that it streams in.
            // (Not while a block still counts foes down: the fight first.)
            let fighting = npcs.iter().any(|(_, h, _, _, actor, npc, _)| !h.dead && counted.contains(&actor.id) && npc.hostile());
            let data = host.story.data();
            let far = awaited.iter().find(|id| !far_pickups.contains(*id)).and_then(|id| data.entities.get(id).map(|e| (*id, e.pos)));
            if let Some((id, pos)) = far.filter(|_| !fighting) {
                info!("story autopilot: go to pickup {}", data.name_of(id).unwrap_or("?"));
                far_pickups.insert(id);
                teleport(&mut at, &mut player, to_dunia(to_bevy(pos) + Vec3::Z * 1.5), 0.0);
                host.reset_quiet();
                return;
            }
        }
    }
    // A character or body a script waits to see through the camera (a VIP's
    // corpse to photograph): a few steps off, the camera raised at it.
    let photos: Vec<u64> = host.story.awaited_discoveries().into_iter().filter(|id| !taken.taken.contains(id)).collect();
    if !photos.is_empty() && host.quiet > 8.0 && host.quiet - time.delta_secs() <= 8.0 {
        let found: Vec<u64> = npcs.iter().filter(|q| photos.contains(&q.4.id)).map(|q| q.4.id).collect();
        info!("story autopilot: to photograph {photos:?} (in the world {found:?}, camera {}, alarms first {alarm_first})", scripted.has_camera());
    }
    // (Once begun, it keeps the camera up: the story stirring meanwhile, as
    // a script's timer does, mustn't drop it every few frames. An alarm to
    // switch off comes first, as for takedowns: its own autopilot goes there.)
    let photographing = last.is_some_and(|l| l.1 == "photograph");
    if !photos.is_empty() && !alarm_first && (host.quiet > 6.0 || photographing) && scripted.has_camera() {
        let by_distance = |a: &(u64, f32, Vec3), b: &(u64, f32, Vec3)| a.2.distance(at.translation).total_cmp(&b.2.distance(at.translation));
        // (Where to aim: a body's chest, a dead one's lower; a thing's
        // middle, WIL_010's packages' barcodes.)
        let near = npcs
            .iter()
            .filter(|(_, _, _, _, a, _, _)| photos.contains(&a.id))
            .map(|(t, _, _, _, a, _, _)| (a.id, if a.dead { -0.6 } else { 0.3 }, t.translation))
            .min_by(by_distance)
            .or_else(|| {
                // (Where it is now, if it is in the world: one on a truck
                // moves with it. Else where it was placed.)
                let data = host.story.data();
                photos
                    .iter()
                    .filter_map(|id| {
                        let live = placed.iter().find(|(p, _, _)| p.0 == *id).map(|(_, gt, _)| gt.translation());
                        live.or_else(|| data.entities.get(id).map(|e| to_bevy(e.pos))).map(|at| (*id, 0.1, at))
                    })
                    .min_by(by_distance)
            });
        if let Some((id, rise, spot)) = near {
            if *last != Some((id, "photograph")) {
                info!("story autopilot: photograph {}", host.story.data().name_of(id).unwrap_or("?"));
                *last = Some((id, "photograph"));
            }
            let flat = (at.translation - spot).with_y(0.0);
            // A thing (not a character): from where it can be seen, standing
            // on something (JAS_200's meeting, held on a catwalk over a
            // canyon: from the spot the player was sent to watch it from,
            // not off the catwalk's edge, down in the canyon under it).
            if !npcs.iter().any(|q| q.4.id == id) {
                let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
                // (Its look points as the camera has them, in the world: the
                // middle of its model, of its top, its origin.)
                let looks = placed
                    .iter()
                    .find(|(p, _, _)| p.0 == id)
                    .map(|(_, gt, obj)| crate::stealth::thing_points(gt, obj.and_then(|o| thing_models.get(&o.model))))
                    .unwrap_or([spot + Vec3::Y * rise; 3]);
                // (Not steeply up or down at it: the view's pitch has its
                // limits.)
                let visible = |eye: Vec3, reach: f32| {
                    looks.iter().copied().find(|aim| {
                        let to = *aim - eye;
                        let dist = to.length();
                        to.y.abs() < to.with_y(0.0).length() * 1.7
                            && dist < reach
                            && Dir3::new(to)
                                .is_ok_and(|dir| spatial.cast_ray(eye, dir, dist, true, &filter).is_none_or(|hit| hit.distance > dist - crate::stealth::THING_SEEN_NEAR))
                    })
                };
                let sees = |eye: Vec3, reach: f32| visible(eye, reach).is_some();
                // (Where a script holds the player at the camera, from there,
                // the camera on him till he comes into its reach: WIL_050's
                // vantage point over the convoy, left for a spot by Oliver,
                // was where the next block wanted the player to watch his
                // beating from.)
                let held_here = action_maps.in_force().is_some();
                let feet_now = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
                if photo_stand.at.is_none_or(|s| s.0 != id) {
                    if photo_stand.at.is_some() {
                        photo_stand.tried.clear();
                    }
                    let tried = &photo_stand.tried;
                    let fresh = |feet: Vec3| tried.iter().all(|t| t.distance(feet) > 3.0);
                    let toward = flat.normalize_or(Vec3::Z);
                    let stand = if !player.noclip && fresh(feet_now) && (held_here || sees(feet_now + Vec3::Y * player.eye, 60.0)) {
                        Some(feet_now)
                    } else {
                        [10.0f32, 16.0, 24.0, 32.0].into_iter().flat_map(|d| (0..8).map(move |k| (d, k))).find_map(|(d, k)| {
                            let side = Quat::from_rotation_y(k as f32 * std::f32::consts::FRAC_PI_4) * toward;
                            let probe = spot + side * d + Vec3::Y * 6.0;
                            let floor = spatial.cast_ray(probe, Dir3::NEG_Y, 80.0, true, &filter)?;
                            let feet = probe - Vec3::Y * floor.distance;
                            (fresh(feet) && sees(feet + Vec3::Y * player.eye, 60.0)).then_some(feet)
                        })
                    };
                    info!("story autopilot: photo stand {:?}", stand.map(to_dunia));
                    photo_stand.at = stand.map(|feet| (id, feet, 0, 0.0));
                }
                let PhotoStand { at: stand, tried, flipped } = &mut *photo_stand;
                if let Some((_, feet, tries, held)) = stand.as_mut() {
                    if feet_now.distance(*feet) > 2.0 && *tries < 2 {
                        *tries += 1;
                        teleport(&mut at, &mut player, to_dunia(*feet), 0.0);
                        host.reset_quiet();
                        return;
                    }
                    let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
                    // (At whichever of its look points shows from here; with
                    // none, up or down, a while each: crouched, the parapet
                    // of JAS_200's guard tower filled the view of the
                    // meeting, and standing, a scaffold's planks did from
                    // under them.)
                    let shown = visible(eye, f32::MAX);
                    let now = time.elapsed_secs();
                    // (No photo from there after a while: another stand. Soon,
                    // where a script holds him too, when it can't be seen.)
                    *held += time.delta_secs();
                    let patience = if held_here && shown.is_some() { HELD_PHOTO_PATIENCE } else { PHOTO_PATIENCE + PHOTO_FLIP_EVERY * 2.0 };
                    if *held > patience {
                        info!("story autopilot: no photo from {:?}; another stand", to_dunia(*feet));
                        tried.push(*feet);
                        *stand = None;
                        return;
                    }
                    if shown.is_none() && scripted.stance.is_none() && now - *flipped > PHOTO_FLIP_EVERY {
                        *flipped = now;
                        scripted.stance = Some(!player.crouching);
                    }
                    let aim = shown.unwrap_or(looks[0]);
                    let to = aim - eye;
                    player.yaw = (-to.x).atan2(-to.z);
                    player.pitch = to.y.atan2(Vec2::new(to.x, to.z).length().max(0.3));
                    actions.hold(crate::controls::Action::Tag);
                    // (Kept as it is meanwhile: no creeping.)
                    host.photo_at = now;
                    return;
                }
            }
            // (Held up in the air by a trigger, the camera won't come up.)
            if player.noclip || !(1.2..10.0).contains(&flat.length()) {
                if std::env::var("FC3_CAMERA_DEBUG").is_ok() {
                    info!("story autopilot: photo spot: {:.1} m off the body, noclip {}, spawning {}", flat.length(), player.noclip, player.spawning);
                }
                let side = flat.normalize_or(Vec3::Z);
                let mut feet = spot + side * 4.0;
                feet.y = feet_near(&spatial, &heights, me, feet, spot.y - crate::player::HALF_HEIGHT).max(spot.y - crate::player::HALF_HEIGHT - 0.5);
                teleport(&mut at, &mut player, to_dunia(feet), 0.0);
                host.reset_quiet();
                return;
            }
            let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
            let aim = spot + Vec3::Y * rise - eye;
            player.yaw = (-aim.x).atan2(-aim.z);
            player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
            actions.hold(crate::controls::Action::Tag);
            return;
        }
    }
    if player.noclip {
        return;
    }
    // A hunt (the animal quests): the quarry a block counts, with the weapon
    // it asks for in hand (another fails the hunt). Or, no hunt on, a
    // creature a block counts down, near, with what is in hand: JAS_100's
    // outpost dog, which its pirates' count waits on (the fighters' step
    // goes only after men).
    let counted_beast =
        story_actors.iter().any(|(t, a, creature)| creature && !a.dead && counted.contains(&a.id) && t.translation.distance(at.translation) < FIGHT_REACH);
    if let Some(class) = host.story.hunt_weapon().or_else(|| counted_beast.then(|| "any".to_string())) {
        // (The story's creatures: a rare one isn't one of the wildlife's. The
        // one whose harm is weighed, the rare target, as well as those a
        // block counts down.)
        let quarry = story_actors
            .iter()
            .filter(|(_, a, creature)| *creature && !a.dead && (to_kill.contains(&a.id) || counted.contains(&a.id)))
            // (The one being hunted kept while it lives.)
            .min_by(|a, b| {
                let held = |id: u64| hunting.is_some_and(|h| h.0 == id);
                held(b.1.id).cmp(&held(a.1.id)).then(a.0.translation.distance(at.translation).total_cmp(&b.0.translation.distance(at.translation)))
            });
        if let Some((qt, actor, _)) = quarry {
            let id = actor.id;
            if *last != Some((id, "hunt")) {
                info!("story autopilot: hunt {id} with a {class}");
                *last = Some((id, "hunt"));
            }
            let want = hunt_class(&class);
            // (Any weapon, and none with rounds left: up close, with the
            // machete.)
            let nothing = want.is_none()
                && !inventory.slots.iter().any(|s| s.mag + s.reserve > 0 && inventory.defs[s.def].class != crate::weapons::WeaponClass::Melee);
            let melee = want == Some(crate::weapons::WeaponClass::Melee) || nothing;
            if std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (now - time.delta_secs()) as u32 / 5 != now as u32 / 5 {
                let have = want.is_some_and(|w| inventory.slots.iter().any(|s| inventory.defs[s.def].class == w));
                info!(
                    "story autopilot: hunting {id} at {:?}, {:.0} m off; a {class} ({want:?}) asked for, {} ({:?}) in hand with {} loaded, one carried {have}",
                    to_dunia(qt.translation),
                    qt.translation.distance(at.translation),
                    inventory.def().name,
                    inventory.def().class,
                    inventory.slot().mag
                );
            }
            // The weapon asked for, not carried: one of its kind laid out for
            // the hunt (its bow, by the gear-up spot) taken first.
            let carried = |w| inventory.slots.iter().any(|s| inventory.defs[s.def].class == w);
            let to_take = want.filter(|w| !carried(*w)).and_then(|w| {
                plants
                    .iter()
                    .filter(
                        |(p, _)| matches!(p.kind, crate::pickups::PickupKind::Weapon(name) if inventory.defs.iter().any(|d| d.name == name && d.class == w)),
                    )
                    .min_by(|a, b| a.1.translation().distance(at.translation).total_cmp(&b.1.translation().distance(at.translation)))
            });
            if let Some((pickup, pt)) = to_take {
                swap.0 = Some(pickup.id);
                let spot = pt.translation();
                let feet = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
                if Vec2::new(spot.x - feet.x, spot.z - feet.z).length() > 1.5 || (spot.y - feet.y).abs() > 1.5 {
                    info!("story autopilot: to the {:?} for the hunt", pickup.kind);
                    let mut stand = spot + Vec3::X * 0.8;
                    stand.y = heights.height_at(stand).unwrap_or(spot.y).max(spot.y - 0.5);
                    teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                    host.reset_quiet();
                } else if now >= *next_press {
                    *next_press = now + 0.5;
                    let aim = spot - (at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT));
                    player.yaw = (-aim.x).atan2(-aim.z);
                    player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
                    actions.press(crate::controls::Action::Interact);
                }
                return;
            }
            // (Nor without it, its pickup not in the world yet: back at the
            // checkpoint SQA_G3's flamethrower hunt went on with the pistol,
            // failing it, before the flamethrower laid out had come in.)
            if want.is_some_and(|w| w != crate::weapons::WeaponClass::Melee && !carried(w)) {
                if (now - time.delta_secs()) as u32 / 10 != now as u32 / 10 {
                    info!("story autopilot: no {class} for the hunt yet");
                }
                return;
            }
            // (The weapon asked for carried but empty, nothing to shoot with:
            // the hunt waits while arrows are taken or bought. SQA_D6's bow,
            // its arrows spent, was reloaded for good, the spare arrows laid
            // out never reached: each step to them, the hunt took it back.)
            let empty = want.is_some_and(|w| !melee && carried(w) && inventory.slots.iter().filter(|s| inventory.defs[s.def].class == w).all(|s| s.mag + s.reserve == 0));
            if empty {
                if (now - time.delta_secs()) as u32 / 10 != now as u32 / 10 {
                    info!("story autopilot: the {class} for the hunt has nothing to shoot; arrows first");
                }
                return;
            } else {
            let target = qt.translation + Vec3::Y * 0.3;
            // Not down after a while from one side (a rock in the way): from
            // another, a quarter round and nearer.
            let since = match *hunting {
                Some((hid, s)) if hid == id => s,
                _ => {
                    *hunting = Some((id, now));
                    now
                }
            };
            let tries = ((now - since) / HUNT_TRY) as u32;
            host.hunted_at = now;
            let reach = if melee { HUNT_MELEE } else { (HUNT_FROM / (1.0 + tries as f32 * 0.5)).max(HUNT_NEAREST) };
            let side = Quat::from_rotation_y(tries as f32 * std::f32::consts::FRAC_PI_2) * Vec3::Z;
            // (The floor by it at its height, not the terrain over it:
            // SQA_G2's bear waits in a mine, 56 m under the hill the
            // autopilot was set on.)
            let floor = |p: Vec3| feet_near(&spatial, &heights, me, p, qt.translation.y);
            let mut stand = qt.translation + side * reach;
            stand.y = floor(stand);
            // (Under the ground, a floor about its height with it in sight,
            // nearer and nearer, else by it: set on the terrain over the mine
            // he fell through a hole into it.)
            // (Or a stand far above or below it: SQA_F3's tigers in a ravine,
            // gone after from the hill over it, the player sent off its edge.)
            let under_ground = heights.height_at(qt.translation).is_some_and(|g| g > qt.translation.y + 3.0);
            if (under_ground && (stand.y - qt.translation.y).abs() > 2.0) || (stand.y - qt.translation.y).abs() > 6.0 {
                let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
                let sight = |p: Vec3| {
                    let eye = p + Vec3::Y * 1.6;
                    let to = target - eye;
                    Dir3::new(to).ok().is_none_or(|d| spatial.cast_ray(eye, d, to.length(), true, &filter).is_none_or(|h| h.distance > to.length() - 1.0))
                };
                let found = [reach, reach * 0.6, reach * 0.35, 2.5]
                    .into_iter()
                    .flat_map(|r| (0..8).map(move |i| (r, i)))
                    .filter_map(|(r, i)| {
                        let p = qt.translation + Quat::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_4) * side * r;
                        floor_near(&spatial, &heights, me, p, qt.translation.y).map(|y| p.with_y(y))
                    })
                    .find(|p| sight(*p));
                stand = found.unwrap_or(qt.translation + side * 1.5);
            }
            // (In the water, shot from dry ground with it in sight, as near
            // as there is: SQA_D7's maneater, hunted with a bow from the
            // water it swam in, and its kin, bit the player to death.)
            let wet = |p: Vec3| heights.height_at(p).is_some_and(|g| crate::water::surface(p, Some(g)) > g + 0.5);
            if !melee && wet(qt.translation) && wet(stand) {
                let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(sight);
                let sight = |p: Vec3| {
                    let eye = p + Vec3::Y * 1.6;
                    let to = target - eye;
                    Dir3::new(to).ok().is_none_or(|d| spatial.cast_ray(eye, d, to.length(), true, &filter).is_none_or(|h| h.distance > to.length() - 1.0))
                };
                let dry = [0.5, 1.0, 1.5, 2.0, 3.0]
                    .into_iter()
                    .flat_map(|k| (0..16).map(move |i| (k, i)))
                    .filter_map(|(k, i)| {
                        let p = qt.translation + Quat::from_rotation_y(i as f32 * std::f32::consts::TAU / 16.0) * side * HUNT_FROM * k;
                        heights.height_at(p).filter(|g| *g > crate::water::surface(p, Some(*g)) + 0.3).map(|g| p.with_y(g))
                    })
                    .find(|p| sight(*p));
                if let Some(p) = dry {
                    stand = p;
                }
            }
            // (Up close, on dry ground by it where there's some: SQA_G4's
            // albino crocodile, at the surface, was gone after from the
            // river bed under it, the machete swung under water.)
            if melee && stand.y < qt.translation.y - 1.0 {
                let ground = |p: Vec3| Some(p.with_y(floor(p)));
                let near = (1..=3)
                    .flat_map(|k| (0..8).map(move |i| (k, i)))
                    .filter_map(|(k, i)| ground(qt.translation + Quat::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_4) * Vec3::Z * reach * k as f32))
                    .find(|p| p.y >= qt.translation.y - 1.0);
                if let Some(p) = near {
                    stand = p;
                }
            }
            let feet = at.translation - Vec3::Y * crate::player::HALF_HEIGHT;
            if Vec2::new(stand.x - feet.x, stand.z - feet.z).length() > if melee { 1.0 } else { 3.0 } {
                teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                host.reset_quiet();
                return;
            }
            let eye = at.translation + Vec3::Y * (player.eye - crate::player::HALF_HEIGHT);
            let aim = target - eye;
            player.yaw = (-aim.x).atan2(-aim.z);
            player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length().max(0.3));
            if now >= *next_press && !player.spawning {
                *next_press = now + 0.25;
                use crate::controls::Action;
                let held = inventory.def().class;
                let has = |c| inventory.slots.iter().any(|s| inventory.defs[s.def].class == c);
                // (Any weapon will do, and this one's spent: another with
                // rounds, or the machete. HUR_050's counted dog was reloaded
                // at with an empty LMG till the sub pen's clock ran out.)
                let spent = inventory.slot().mag + inventory.slot().reserve == 0 && held != crate::weapons::WeaponClass::Melee;
                let other = inventory.slots.iter().any(|s| s.mag + s.reserve > 0 || inventory.defs[s.def].class == crate::weapons::WeaponClass::Melee);
                if want.is_some_and(|w| w != held && has(w)) || (want.is_none() && spent && other) {
                    actions.cycle = 1;
                } else if want.is_none() && spent {
                    actions.press(Action::Melee);
                } else if inventory.slot().mag == 0 && !melee {
                    actions.press(Action::Reload);
                } else {
                    if !melee {
                        actions.hold(Action::Aim);
                    }
                    actions.press(Action::Fire);
                }
            }
            return;
            }
        } else if host.story.hunt_weapon().is_some() && now - host.hunted_at > HUNT_FAR_AFTER {
            // The quarry out of the world (left far off): near where the
            // story has it, so that it comes in.
            let far = counted
                .iter()
                .chain(to_kill.iter())
                .filter_map(|id| host.story.entity_position(*id).map(|p| (*id, to_bevy(p))))
                .filter(|(_, p)| p.distance(at.translation) > HUNT_FROM * 3.0)
                .min_by(|a, b| a.1.distance(at.translation).total_cmp(&b.1.distance(at.translation)));
            if let Some((id, p)) = far {
                info!("story autopilot: to the hunt's quarry {id}, out of the world at {:.0?}", to_dunia(p));
                let side = (at.translation - p).with_y(0.0).normalize_or(Vec3::Z);
                let mut stand = p + side * HUNT_FROM * 2.0;
                stand.y = heights.height_at(stand).unwrap_or(p.y);
                teleport(&mut at, &mut player, to_dunia(stand), 0.0);
                host.hunted_at = now;
                host.reset_quiet();
                return;
            }
        }
        // The quarry down, skinned (its looting awaited).
        let skin = story_actors
            .iter()
            .filter(|(_, a, creature)| *creature && a.dead && host.story.awaits_event(a.id, "OnLooting"))
            .min_by(|a, b| a.0.translation.distance(at.translation).total_cmp(&b.0.translation.distance(at.translation)));
        if let Some((bt, body, _)) = skin {
            if *last != Some((body.id, "skin")) {
                info!("story autopilot: skin {}", body.id);
                *last = Some((body.id, "skin"));
            }
            let flat = (bt.translation - at.translation).with_y(0.0);
            // (One in the water, swum down to and kept by: SQA_D7's maneater,
            // dead 5 m down, had the player put on the sea bed under it and
            // float up past it, over and over.)
            let under = heights.height_at(bt.translation).is_some_and(|g| crate::water::surface(bt.translation, Some(g)) > bt.translation.y + 0.5);
            if under {
                actions.hold(crate::controls::Action::SwimDown);
            }
            if std::env::var("FC3_STORY_WAIT_DEBUG").is_ok() && (now - time.delta_secs()) as u32 / 5 != now as u32 / 5 {
                info!(
                    "story autopilot: skinning {} at {:?}, the player at {:?} ({:.1} m), under water {under}, swimming {}, hands busy {}, looting allowed {}",
                    body.id,
                    bt.translation,
                    at.translation,
                    bt.translation.distance(at.translation),
                    player.swimming,
                    busy.busy(),
                    scripted.animal_looting
                );
            }
            if flat.length() > 1.6 || (bt.translation.y - at.translation.y).abs() > 1.5 {
                let mut feet = bt.translation - flat.normalize_or(Vec3::Z) * 1.0;
                if under {
                    // (Put there swimming: a move sets the player down on
                    // the ground under him.)
                    at.translation = feet.with_y(bt.translation.y);
                    player.velocity = Vec3::ZERO;
                    player.swimming = true;
                } else {
                    feet.y = feet_near(&spatial, &heights, me, feet, bt.translation.y);
                    teleport(&mut at, &mut player, to_dunia(feet), 0.0);
                }
                host.reset_quiet();
            } else if now >= *next_press {
                *next_press = now + 0.6;
                actions.press(crate::controls::Action::Interact);
            }
            return;
        }
    }
    if looted_wanted.is_empty() {
        *last = None;
        return;
    }
    let wanted = looted_wanted.clone();
    let regions = host.story.watched_exit_regions();
    let inside = |at: Vec3| regions.iter().all(|r| r.contains(to_dunia(at)));
    // A persistent listener need not disable after its checklist is satisfied.
    // Balance actual carried ingredients instead of hunting every boar before
    // ever considering a leaf. This changes target choice, not mission state.
    let available = animals.iter().filter(|(_, t, _, h, carcass, actor)| {
        scripted.animal_looting && inside(t.translation) && actor.is_none_or(|a| !a.script_driven())
            && (!h.dead || carcass.is_some_and(|c| c.can_skin()))
    }).filter_map(|(_, _, a, _, _, _)| catalog.item(crate::progression::LootKind::Skin(a.animal())).map(|i| i.name_id))
        .chain(plants.iter().filter_map(|(p, t)| {
            let crate::pickups::PickupKind::Plant(plant) = p.kind else { return None };
            if !scripted.plant_looting || !inside(t.translation()) { return None }
            catalog.item(crate::progression::LootKind::Plant(plant)).map(|i| i.name_id)
        }));
    let quantities = catalog.quantities(&progress);
    let chosen = available.filter(|id| wanted.contains(id))
        .min_by_key(|id| (quantities.get(id).copied().unwrap_or(0), *id));
    let wants = |kind| catalog.item(kind).is_some_and(|i| Some(i.name_id) == chosen);
    // Take existing carcasses before shooting another animal. Script-driven
    // animals remain under their action/scene's ownership.
    let target = animals.iter().filter(|(_, at, animal, h, carcass, actor)| {
        wants(crate::progression::LootKind::Skin(animal.animal())) && scripted.animal_looting
            && inside(at.translation)
            && actor.is_none_or(|a| !a.script_driven())
            && (!h.dead || carcass.is_some_and(|c| c.can_skin()))
    }).min_by(|a, b| b.3.dead.cmp(&a.3.dead)
        .then(a.1.translation.distance(at.translation).total_cmp(&b.1.translation.distance(at.translation))))
        .map(|(e, t, _, h, _, actor)| (actor.map_or(e.to_bits(), |a| a.id), t.translation,
            if h.dead { "skin" } else { "hunt" }, if h.dead { 1.3 } else { 6.0 }));
    let target = target.or_else(|| plants.iter().filter_map(|(pickup, t)| {
        let crate::pickups::PickupKind::Plant(plant) = pickup.kind else { return None };
        (scripted.plant_looting && inside(t.translation()) && wants(crate::progression::LootKind::Plant(plant)))
            .then_some((pickup.id, t.translation() + Vec3::Y * crate::player::HALF_HEIGHT, "gather", 1.0))
    }).min_by(|a, b| a.1.distance(at.translation).total_cmp(&b.1.distance(at.translation))));
    let Some((id, target, kind, distance)) = target else { return };
    if *last != Some((id, kind)) {
        info!("story autopilot: {kind} {id}");
        *last = Some((id, kind));
    }
    let delta = target - at.translation;
    let range = Vec2::new(delta.x, delta.z).length();
    if range > if kind == "hunt" { 12.0 } else { 1.8 } || delta.y.abs() > 2.0 {
        let away = Vec3::new(-delta.x, 0.0, -delta.z).normalize_or(Vec3::Z);
        let mut feet = target + away * distance;
        feet.y = heights.height_at(feet).unwrap_or(target.y - crate::player::HALF_HEIGHT);
        if !inside(feet) { return }
        teleport(&mut at, &mut player, to_dunia(feet), 0.0);
        host.reset_quiet();
        return;
    }
    let eye = at.translation + Vec3::Y * (crate::player::EYE_HEIGHT - crate::player::HALF_HEIGHT);
    let aim = target - eye;
    player.yaw = (-aim.x).atan2(-aim.z);
    player.pitch = aim.y.atan2(Vec2::new(aim.x, aim.z).length());
    use crate::controls::Action;
    if kind == "hunt" {
        if scripted.ignored.contains("updateshooting") { return }
        if inventory.slot().mag == 0 { actions.press(Action::Reload); }
        else { actions.hold(Action::Aim); actions.press(Action::Fire); }
    } else if !scripted.ignored.contains("use") {
        actions.press(Action::Interact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::{Action, ActionState, Binding};
    use crate::settings::Settings;

    /// A region is left by its nearest side, a step beyond it, on the ground.
    #[test]
    fn a_region_is_left_by_its_nearest_side() {
        let shape = fc3_story::triggers::Shape::Box { centre: [0.0, 0.0, 0.0], half: [10.0, 50.0, 20.0], yaw: 0.0 };
        let at = exit_point(&shape, [0.0, 0.0, 0.0], |_, _| Some(1.0)).unwrap();
        assert!(!shape.contains([at[0], at[1], 1.5]));
        assert!(at[0].abs() > 10.0 && at[0].abs() < 16.0 && at[1].abs() < 1.0 && at[2] == 1.0, "{at:?}");
    }

    /// A ledge over the region's top isn't a way out when the step past it
    /// goes back down into the region.
    #[test]
    fn a_region_is_not_left_by_a_ledge_over_it() {
        let shape = fc3_story::triggers::Shape::Box { centre: [0.0, 0.0, 0.0], half: [11.0, 50.0, 2.0], yaw: 0.0 };
        let ground = |x: f32, _: f32| Some(if (7.0..9.0).contains(&x) { 3.0 } else { 0.0 });
        let at = exit_point(&shape, [0.0, 0.0, 0.0], ground).unwrap();
        assert!(!shape.contains([at[0], at[1], at[2] + 0.5]) && at[0].abs() > 11.0, "{at:?}");
    }

    /// A trigger that let the player fall is left alone with a numbered run
    /// of its namesakes about it on its layer, not the editor's numbered
    /// nameless ones, nor those far off or on another layer.
    #[test]
    fn a_fatal_trigger_takes_its_numbered_run_with_it() {
        let mut data = fc3_story::data::StoryData::default();
        let mut put = |id: u64, name: &str, x: f32, layer: u64| {
            data.entities.insert(id, fc3_story::data::Entry {
                id,
                name: name.into(),
                class: "CEntity".into(),
                pos: [x, 0.0, 0.0],
                angles: [0.0; 3],
                layer,
                origin: fc3_story::data::Origin::Global,
                components: Default::default(),
                fields: Default::default(),
            });
        };
        put(1, "Triggers/ProximityTrigger_fallingPathTest05", 0.0, 7);
        put(2, "Triggers/ProximityTrigger_fallingPathTest06", 10.0, 7);
        put(3, "Triggers/ProximityTrigger_fallingPathTest07", 500.0, 7);
        put(4, "Triggers/ProximityTrigger_fallingPathTest08", 20.0, 8);
        put(5, "Triggers/MB07_finished", 30.0, 7);
        put(6, "Triggers/ProximityTrigger_31", 0.0, 7);
        put(7, "Triggers/ProximityTrigger_32", 5.0, 7);
        assert_eq!(fatal_namesakes(&data, 1), [1, 2]);
        assert_eq!(fatal_namesakes(&data, 6), [6]);
        assert!(stirs_now(30.0, 81.0) && !stirs_now(30.0, 100.0) && !stirs_now(5.0, 81.0));
        assert!(names_a_failure("CIT_060_BRIEF_OutOfZone") && names_a_failure("Triggers/JAS_190_NoSuitFail"));
        assert!(!names_a_failure("Triggers/ProximityTrigger_44") && !names_a_failure("Fails/ProximityTrigger_44"));
    }

    #[test]
    fn triggers_left_alone_are_read_back_a_line_each() {
        let fatal = parse_fatal("2075603644094367013 Enter\n\nnot-an-id Enter\n2077037199833972030 Enter \n12\n");
        assert_eq!(fatal.len(), 2);
        assert!(fatal.contains(&(2075603644094367013, "Enter".to_string())));
        assert!(fatal.contains(&(2077037199833972030, "Enter".to_string())));
        // (One that failed the mission: alone while its objective is up.)
        let mut fatal = parse_fatal("2077037199833972030 Enter\t436474\n5 near 40\n6 Use\tnot-an-objective\n");
        assert_eq!(fatal.len(), 2);
        let under_bridge = (2077037199833972030, "Enter".to_string());
        assert!(!fatal.contains(&under_bridge));
        fatal.objective = Some(436474);
        assert!(fatal.contains(&under_bridge) && fatal.contains(&(5, "near 40".to_string())));
        fatal.objective = Some(436475);
        assert!(!fatal.contains(&under_bridge));
        assert!(!fatal.contains(&(6, "Use".to_string())));
    }

    #[test]
    fn script_medpack_adjustments_obey_capacity_underflow_and_player_identity() {
        let player = fc3_story::PLAYER.to_string();
        let mut count = 0;
        let give = "CAPI_Player.GiveMedpacksToPlayer";
        let remove = "CAPI_Player.RemoveMedpacksToPlayer";
        assert!(apply_medpack_command(&mut count, 3, give, &[player.clone(), "2".into()]));
        assert_eq!(count, 2);
        assert!(apply_medpack_command(&mut count, 3, give, &[player.clone(), u32::MAX.to_string()]));
        assert_eq!(count, 3);
        assert!(apply_medpack_command(&mut count, 3, remove, &[player.clone(), "1".into()]));
        assert_eq!(count, 2);
        assert!(apply_medpack_command(&mut count, 3, remove, &[player.clone(), "5".into()]));
        assert_eq!(count, 0);
        for args in [vec!["123".into(), "2".into()], vec![player.clone(), "-1".into()], vec![player.clone(), "NaN".into()], vec![player]] {
            assert!(!apply_medpack_command(&mut count, 3, give, &args));
            assert_eq!(count, 0);
        }
    }

    #[test]
    #[ignore = "requires FC3_TEST_CACHE pointing at converted installed-game assets"]
    fn installed_medpack_controller_changes_inventory_without_recipe_events() {
        let cache = std::path::PathBuf::from(std::env::var("FC3_TEST_CACHE").expect("set FC3_TEST_CACHE"));
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&std::fs::read(cache.join(fc3_formats::scripts::DOMINO_PACK_REL)).unwrap()).unwrap();
        let mut story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        let controller = story.domino().create("Domino/System/Player/ManageInventory_v4.lua").unwrap();
        controller.set("Finished", story.domino().lua().globals().get::<mlua::Function>("DummyFunction").unwrap()).unwrap();
        let mut count = 0;
        for (method, amount, expected) in [("AddMedPack", Some(2), 2), ("AddMedPack", None, 3), ("RemoveMedPack", Some(1), 2), ("RemoveMedPack", None, 0)] {
            controller.set("ammoCount", amount).unwrap();
            story.domino().call(&controller, method).unwrap();
            let commands = story.take_commands();
            assert_eq!(commands.len(), 1);
            let Command::Native { name, args } = &commands[0] else { panic!("expected a medical inventory command") };
            assert!(apply_medpack_command(&mut count, 3, name, args));
            assert_eq!(count, expected);
            let mut view = View::default();
            view.player_state.medpacks = count;
            story.update(0.0, view);
            assert_eq!(story.domino().lua().load(r#"return CAPI_Player.GetPlayerMedPackCount("1")"#).eval::<u32>().unwrap(), expected);
            assert!(story.take_commands().is_empty());
        }
        assert_eq!(story.errors(), 0);
    }

    #[test]
    fn paused_menu_events_are_retained_and_exit_callbacks_see_committed_crafts_once() {
        use crate::progression::{JournalPage, PauseMenu};
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&fc3_formats::scripts::pack(&[])).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        story.domino().lua().load(r#"
            menus = { exit = 0, opened = 0, crafting = 0, skills = 0, crafts = 0 }
            menus._type = {
                Exit = function(self) assert(self.crafts == 3); self.exit = self.exit + 1 end,
                Open = function(self) self.opened = self.opened + 1 end,
                Crafting = function(self) self.crafting = self.crafting + 1 end,
                Skills = function(self) self.skills = self.skills + 1 end,
                Crafted = function(self) self.crafts = self.crafts + 1 end
            }
            local c = CScriptCallbackSystem_GetInstance()
            c:RegisterGenericCallback(menus, "Exit", "CDominoExitPauseMenuEvent")
            c:RegisterGenericCallback(menus, "Open", "CDominoOpenPauseMenuEvent")
            c:RegisterGenericCallback(menus, "Crafting", "CDominoCraftingPageOpenedEvent")
            c:RegisterGenericCallback(menus, "Skills", "CDominoSkillPageOpenedEvent")
            c:RegisterEventCallback("1", menus, "Crafted", "DominoEvent_CraftRecipe")
        "#).exec().unwrap();
        fn resume(mut host: NonSendMut<StoryHost>, mut menu: ResMut<StoryMenuEvents>, mut crafts: ResMut<StoryCrafts>) {
            host.forward_crafts(&mut crafts);
            host.forward_menu_events(&mut menu);
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(State::new(GameState::Playing)).init_resource::<PauseMenu>()
            .init_resource::<StoryMenuEvents>().init_resource::<StoryCrafts>().add_message::<crate::crafting::ItemCrafted>()
            .insert_non_send(StoryHost::new(story, None)).add_systems(PreUpdate, (collect_menu_events, collect_crafts))
            .add_systems(Update, resume.run_if(in_state(GameState::Playing)));
        app.update();
        app.insert_resource(State::new(GameState::Journal));
        app.update();
        for _ in 0..4 { app.update(); }
        assert_eq!(app.world().resource::<StoryMenuEvents>().0, ["CDominoOpenPauseMenuEvent", "CDominoCraftingPageOpenedEvent"]);
        app.world_mut().resource_mut::<PauseMenu>().page = JournalPage::Skills;
        app.update();
        for label in ["Medkit small", "Medkit small", "Loot pouch small"] {
            app.world_mut().write_message(crate::crafting::ItemCrafted { kind: if label == "Medkit small" { 3 } else { 2 }, label: label.into() });
            app.update();
        }
        for _ in 0..5 { app.update(); }
        app.insert_resource(State::new(GameState::Playing));
        app.update();
        let menus = app.world().non_send::<StoryHost>().story.domino().lua().globals().get::<mlua::Table>("menus").unwrap();
        assert_eq!(menus.get::<u32>("opened").unwrap(), 1);
        assert_eq!(menus.get::<u32>("crafting").unwrap(), 1);
        assert_eq!(menus.get::<u32>("skills").unwrap(), 1);
        assert_eq!(menus.get::<u32>("exit").unwrap(), 1);
        for _ in 0..4 { app.update(); }
        assert_eq!(menus.get::<u32>("exit").unwrap(), 1);
        assert!(app.world().resource::<StoryMenuEvents>().0.is_empty());
        assert_eq!(app.world().non_send::<StoryHost>().story.errors(), 0);
    }

    #[test]
    #[ignore = "requires FC3_TEST_CACHE pointing at converted installed-game assets"]
    fn installed_ui_listener_receives_menu_page_and_exit_events_once() {
        let cache = std::path::PathBuf::from(std::env::var("FC3_TEST_CACHE").expect("set FC3_TEST_CACHE"));
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&std::fs::read(cache.join(fc3_formats::scripts::DOMINO_PACK_REL)).unwrap()).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        let listener = story.domino().create("Domino/System/UI/UIListener.lua").unwrap();
        let lua = story.domino().lua();
        for output in ["Enabled", "Disabled", "OpenPhotoMap"] {
            listener.set(output, lua.globals().get::<mlua::Function>("DummyFunction").unwrap()).unwrap();
        }
        for (output, field) in [("OpenWorldMap", "map"), ("OpenPauseMenu", "open"), ("OpenCraftingPage", "crafting"), ("OpenSkillPage", "skills"), ("ExitPauseMenu", "exit")] {
            listener.set(output, lua.load(format!("return function(self) self.{field} = (self.{field} or 0) + 1 end")).eval::<mlua::Function>().unwrap()).unwrap();
        }
        story.domino().call(&listener, "Enable").unwrap();
        let mut host = StoryHost::new(story, None);
        let mut events = StoryMenuEvents(vec!["CDominoWorldMapOpenedEvent", "CDominoOpenPauseMenuEvent", "CDominoCraftingPageOpenedEvent",
            "CDominoSkillPageOpenedEvent", "CDominoExitPauseMenuEvent"]);
        host.forward_menu_events(&mut events);
        host.forward_menu_events(&mut events);
        for field in ["map", "open", "crafting", "skills", "exit"] { assert_eq!(listener.get::<u32>(field).unwrap(), 1); }
        host.story.generic_event("CDominoExitPauseMenuEvent", vec![]);
        assert_eq!(listener.get::<u32>("exit").unwrap(), 1, "authored auto-disable must unregister the exit callback");
        assert_eq!(host.story.errors(), 0);
    }

    #[test]
    fn crafted_items_survive_journal_frames_and_reach_the_story_once() {
        use crate::crafting::ItemCrafted;
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&fc3_formats::scripts::pack(&[])).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        story.domino().lua().load(r#"
            crafts = { count = 0 }
            crafts._type = { Got = function(self, kind, name)
                assert(kind == 3 and name == "Medkit small")
                self.count = self.count + 1
            end }
            CScriptCallbackSystem_GetInstance():RegisterEventCallback("1", crafts, "Got", "DominoEvent_CraftRecipe")
        "#).exec().unwrap();
        fn forward(mut host: NonSendMut<StoryHost>, mut pending: ResMut<StoryCrafts>) { host.forward_crafts(&mut pending); }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(State::new(GameState::Journal))
            .insert_non_send(StoryHost::new(story, None)).init_resource::<StoryCrafts>()
            .add_message::<ItemCrafted>().add_systems(PreUpdate, collect_crafts)
            .add_systems(Update, forward.run_if(in_state(GameState::Playing)));
        app.world_mut().write_message(ItemCrafted { kind: 3, label: "Medkit small".into() });
        for _ in 0..8 { app.update(); }
        assert_eq!(app.world().resource::<StoryCrafts>().0.len(), 1);
        let count = |app: &App| app.world().non_send::<StoryHost>().story.domino().lua().globals()
            .get::<mlua::Table>("crafts").unwrap().get::<u32>("count").unwrap();
        assert_eq!(count(&app), 0);
        app.insert_resource(State::new(GameState::Playing));
        for _ in 0..4 { app.update(); }
        assert_eq!(count(&app), 1);
        assert!(app.world().resource::<StoryCrafts>().0.is_empty());
    }

    #[test]
    #[ignore = "requires FC3_TEST_CACHE pointing at converted installed-game assets"]
    fn installed_crafting_listener_receives_authored_type_and_recipe_name() {
        let cache = std::path::PathBuf::from(std::env::var("FC3_TEST_CACHE").expect("set FC3_TEST_CACHE"));
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&std::fs::read(cache.join(fc3_formats::scripts::DOMINO_PACK_REL)).unwrap()).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        let listener = story.domino().create("Domino/System/Player/CraftingListener.lua").unwrap();
        let lua = story.domino().lua();
        for output in ["Enabled", "Disabled"] {
            listener.set(output, lua.globals().get::<mlua::Function>("DummyFunction").unwrap()).unwrap();
        }
        listener.set("typeFilter", 3).unwrap();
        listener.set("nameFilter", "Medkit small").unwrap();
        listener.set("OnCrafted", lua.load("return function(self) self.received = (self.received or 0) + 1 end")
            .eval::<mlua::Function>().unwrap()).unwrap();
        story.domino().call(&listener, "Enable").unwrap();
        let mut host = StoryHost::new(story, None);
        let mut pending = StoryCrafts(vec![crate::crafting::ItemCrafted { kind: 3, label: "Medkit small".into() }]);
        host.forward_crafts(&mut pending);
        assert_eq!(listener.get::<u32>("received").unwrap(), 1);
        host.forward_crafts(&mut pending);
        assert_eq!(listener.get::<u32>("received").unwrap(), 1);
        assert_eq!(host.story.errors(), 0);
    }

    #[test]
    #[ignore = "requires FC3_TEST_CACHE pointing at converted installed-game assets"]
    fn installed_loot_listener_receives_the_authored_three_argument_event() {
        use crate::progression::{ItemLooted, LootCatalog, LootKind, Progress, Animal};
        let cache = std::path::PathBuf::from(std::env::var("FC3_TEST_CACHE").expect("set FC3_TEST_CACHE"));
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&std::fs::read(cache.join(fc3_formats::scripts::DOMINO_PACK_REL)).unwrap()).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        let listener = story.domino().create("Domino/System/LootItemListener.lua").unwrap();
        let lua = story.domino().lua();
        for output in ["Enabled", "Disabled"] {
            listener.set(output, lua.globals().get::<mlua::Function>("DummyFunction").unwrap()).unwrap();
        }
        let filter = lua.create_table().unwrap();
        filter.set("section", "Name").unwrap();
        filter.set("id", "126007").unwrap();
        listener.set("filterItemID", filter).unwrap();
        listener.set("ItemLooted", lua.load(r#"return function(self)
            assert(self.lootedItemID.id == "126007")
            assert(CAPI_Pawn.GetLootQuantity("1", "126007") == 2)
            self.received = (self.received or 0) + 1
        end"#).eval::<mlua::Function>().unwrap()).unwrap();
        story.domino().call(&listener, "Enable").unwrap();
        let metadata = fc3_formats::progression::Crafting::from_text(&std::fs::read_to_string(cache.join("progression/recipes.txt")).unwrap()).unwrap();
        let catalog = LootCatalog::from_metadata(&metadata);
        let mut host = StoryHost::new(story, None);
        let mut progress = Progress::default();
        progress.skins.insert(Animal::Boar, 2);
        let mut view = View::default();
        view.player_state.loot = catalog.quantities(&progress);
        host.story.update(0.0, view);
        let mut pending = StoryLoot(vec![ItemLooted(LootKind::Skin(Animal::Boar))]);
        host.forward_loot(&mut pending, &catalog);
        assert_eq!(listener.get::<u32>("received").unwrap(), 1);
        host.forward_loot(&mut pending, &catalog);
        assert_eq!(listener.get::<u32>("received").unwrap(), 1);
        host.story.domino().call(&listener, "Disable").unwrap();
        assert!(host.story.watched_loot_filters().is_empty());
        assert_eq!(host.story.errors(), 0);
    }

    #[test]
    fn gathered_loot_survives_paused_frames_and_callbacks_read_the_updated_inventory_once() {
        use crate::progression::{ItemLooted, LootCatalog, LootKind, Progress, Animal};
        use crate::syringes::Plant;
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&fc3_formats::scripts::pack(&[])).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        story.domino().lua().load(r#"
            loot = { count = 0, quantities = {} }
            loot._type = { Got = function(self, item, field, id)
                assert(item ~= nil and item ~= "Name")
                assert(field == "Name")
                self.count = self.count + 1
                self.quantities[tonumber(id)] = CAPI_Pawn.GetLootQuantity("1", id)
            end }
            CScriptCallbackSystem_GetInstance():RegisterEventCallback("1", loot, "Got", "CPawnLootItemEvent")
        "#).exec().unwrap();
        fn forward(mut host: NonSendMut<StoryHost>, mut pending: ResMut<StoryLoot>, catalog: Res<LootCatalog>, progress: Res<Progress>) {
            let mut view = View::default();
            view.player_state.loot = catalog.quantities(&progress);
            host.story.update(0.0, view);
            host.forward_loot(&mut pending, &catalog);
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(State::new(GameState::Journal))
            .insert_non_send(StoryHost::new(story, None))
            .insert_resource(LootCatalog::from_metadata(&crate::progression::loot_tests::metadata()))
            .init_resource::<Progress>()
            .init_resource::<StoryLoot>()
            .add_message::<ItemLooted>()
            .add_systems(PreUpdate, collect_loot)
            .add_systems(Update, forward.run_if(in_state(GameState::Playing)));
        app.world_mut().resource_mut::<Progress>().skins.insert(Animal::Boar, 2);
        app.world_mut().resource_mut::<Progress>().plants[Plant::ScrewPine.index()] = 1;
        for kind in [LootKind::Skin(Animal::Boar), LootKind::Plant(Plant::ScrewPine), LootKind::Skin(Animal::Chicken)] {
            app.world_mut().write_message(ItemLooted(kind));
        }
        let count = |app: &App| app.world().non_send::<StoryHost>().story.domino().lua()
            .globals().get::<mlua::Table>("loot").unwrap().get::<u32>("count").unwrap();
        for _ in 0..8 { app.update(); }
        assert_eq!(count(&app), 0);
        assert_eq!(app.world().resource::<StoryLoot>().0.len(), 3);
        app.insert_resource(State::new(GameState::Playing));
        app.update();
        assert_eq!(count(&app), 2);
        assert!(app.world().resource::<StoryLoot>().0.is_empty());
        let quantities = app.world().non_send::<StoryHost>().story.domino().lua().globals()
            .get::<mlua::Table>("loot").unwrap().get::<mlua::Table>("quantities").unwrap();
        assert_eq!(quantities.get::<u32>(900).unwrap(), 2);
        assert_eq!(quantities.get::<u32>(901).unwrap(), 1);
        for _ in 0..4 { app.update(); }
        assert_eq!(count(&app), 2);
        // Consumed loot leaves the inventory without fabricating another event.
        app.world_mut().resource_mut::<Progress>().skins.clear();
        app.update();
        assert_eq!(app.world().non_send::<StoryHost>().story.domino().lua()
            .load(r#"return CAPI_Pawn.GetLootQuantity("1", "900")"#).eval::<u32>().unwrap(), 0);
        assert_eq!(count(&app), 2);
    }

    #[test]
    fn a_shop_purchase_survives_paused_frames_and_reaches_the_mission_once() {
        let pack = fc3_formats::scripts::ScriptPack::from_bytes(&fc3_formats::scripts::pack(&[])).unwrap();
        let story = Story::new(pack, fc3_story::data::StoryData::default()).unwrap();
        story.domino().lua().load(r#"
            purchase = { count = 0 }
            purchase._type = { Got = function(self, archetype, field, id)
                self.count = self.count + 1
                self.archetype, self.field, self.id = archetype, field, id
            end }
            CScriptCallbackSystem_GetInstance():RegisterEventCallback("1", purchase, "Got", "CPawnBuyItemEvent")
        "#).exec().unwrap();
        let mut host = StoryHost::new(story, None);
        host.shop_items.insert("pistol.xbg".into(), ("weapons:TestPistol".into(), 999));
        fn forward(mut host: NonSendMut<StoryHost>, mut pending: ResMut<StoryPurchases>) {
            host.forward_purchases(&mut pending);
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(State::new(GameState::Shop))
            .insert_non_send(host)
            .init_resource::<StoryPurchases>()
            .add_message::<crate::progression::ItemBought>()
            .add_systems(PreUpdate, collect_shop_purchases)
            .add_systems(Update, forward.run_if(in_state(GameState::Playing)));
        app.world_mut().write_message(crate::progression::ItemBought { model: Some("pistol.xbg".into()) });
        app.world_mut().write_message(crate::progression::ItemBought { model: None });
        for _ in 0..8 { app.update(); }
        assert_eq!(app.world().resource::<StoryPurchases>().0.len(), 2);
        let count = |app: &App| app.world().non_send::<StoryHost>().story.domino().lua()
            .globals().get::<mlua::Table>("purchase").unwrap().get::<u32>("count").unwrap();
        assert_eq!(count(&app), 0);
        app.insert_resource(State::new(GameState::Playing));
        app.update();
        assert!(app.world().resource::<StoryPurchases>().0.is_empty());
        assert_eq!(count(&app), 1);
        let purchase = app.world().non_send::<StoryHost>().story.domino().lua().globals().get::<mlua::Table>("purchase").unwrap();
        assert_eq!(purchase.get::<String>("archetype").unwrap(), "weapons:TestPistol");
        assert_eq!(purchase.get::<String>("field").unwrap(), "Name");
        assert_eq!(purchase.get::<String>("id").unwrap(), "999");
        for _ in 0..4 { app.update(); }
        assert_eq!(count(&app), 1);
    }

    #[test]
    fn campaign_prompts_follow_rebinding_and_device() {
        let mut settings = Settings::default();
        settings.rebind(Action::Interact, Binding::Key(KeyCode::KeyV));
        let mut actions = ActionState::default();
        settings.rebind(Action::NextWeapon, Binding::Key(KeyCode::KeyT));
        assert_eq!(prompt_text("[GadgetWheel] / [WeaponWheelSelect] / [SwitchWeapon]", &actions, &settings), "[T] / [Mouse] / [T]");
        assert_eq!(prompt_text("[Interact] Use — [ThrowRock] Distract [unknown] [unfinished", &actions, &settings),
            "[V] Use — [MMB] Distract [unknown] [unfinished");
        // (The game's other names for the keys, and those for several.)
        assert_eq!(prompt_text("[Shoot] Detonate, [IronSight] Aim, [Move] Walk, [Look]", &actions, &settings), "[LMB] Detonate, [RMB] Aim, [W]/[A]/[S]/[D] Walk, [Mouse]");
        actions.gamepad_active = true;
        assert_eq!(prompt_text("[GadgetWheel] / [WeaponWheelSelect] / [SwitchWeapon]", &actions, &settings), "[Y] / [Right stick] / [Y]");
        assert_eq!(prompt_text("[Interact] Use / [Crouch] Hide", &actions, &settings), "[X] Use / [B] Hide");
        assert_eq!(prompt_text("[WorldMap] Map / [MapFastTravel] Travel", &actions, &settings), "[Select] Map / [A] Travel");
    }

    #[test]
    fn mission_timer_rounding_and_zero() {
        let mut timer = fc3_story::Timer { id: 1, label: "Escape".into(), seconds: 60.2, increasing: false, append_time: true };
        assert_eq!(timer_text(&timer), "Escape  1:01");
        timer.increasing = true;
        assert_eq!(timer_text(&timer), "Escape  1:00");
        timer.seconds = -5.0;
        assert_eq!(timer_text(&timer), "Escape  0:00");
        timer.seconds = 3601.0;
        assert_eq!(timer_text(&timer), "Escape  1:00:01");
        timer.append_time = false;
        assert_eq!(timer_text(&timer), "Escape");
    }

    #[test]
    fn script_inventory_uses_archetypes_and_excludes_empty_hands() {
        let defs = crate::weapons::weapon_defs();
        let index = |name| defs.iter().position(|d| d.name == name).unwrap();
        let slots = vec![
            crate::weapons::WeaponSlot { def: index("Machete"), mag: 0, reserve: 0 },
            crate::weapons::WeaponSlot { def: index("1911"), mag: 7, reserve: 21 },
            crate::weapons::WeaponSlot { def: index(crate::weapons::UNARMED), mag: 0, reserve: 0 },
        ];
        let shop = [(defs[index("1911")].model_path(), ("weapons:FC3/Kimber".to_string(), 123))].into_iter().collect();
        let (items, held) = story_weapons(&defs, &slots, 1, &shop, &HashMap::new());
        assert_eq!(items.len(), 2);
        assert_eq!(held.as_deref(), Some("weapons:FC3/Kimber"));
        assert_eq!(items[1].count, 1);
        assert_eq!(items[1].category, "handgun");
        assert!(story_weapons(&defs, &slots, 2, &shop, &HashMap::new()).1.is_none());
        // One a script gave by its own archetype goes by that name.
        let granted = [(index("1911"), "weapons:FC3/Kimber.Special".to_string())].into_iter().collect();
        assert_eq!(story_weapons(&defs, &slots, 1, &shop, &granted).1.as_deref(), Some("weapons:FC3/Kimber.Special"));
    }

    #[test]
    fn scripts_show_the_player_elsewhere_on_the_maps() {
        // BAM_020's sunken ship: on the maps where it lies, turned as the
        // player is.
        let mut scripted = ScriptedPlayer::default();
        let t = Transform::from_xyz(1.0, -20.0, 3.0).with_rotation(Quat::from_rotation_y(0.5));
        assert_eq!(scripted.on_map(&t), t);
        scripted.map_position = Some(to_bevy([3382.0, 2316.0, 108.0]));
        let shown = scripted.on_map(&t);
        assert_eq!(shown.translation, Vec3::new(3382.0, 108.0, -2316.0));
        assert_eq!(shown.rotation, t.rotation);
    }

    /// An observer told how far he may look is held within it of where he
    /// looked, and let go with the beautifier (or a reload's reset).
    #[test]
    fn observer_look_is_held_within_its_angle() {
        let mut app = App::new();
        app.init_resource::<ScriptedPlayer>().init_resource::<crate::player::ViewLimits>().add_systems(Update, observer_view);
        app.world_mut().spawn(Player {
            velocity: Vec3::ZERO, yaw: 1.0, pitch: 0.2, grounded: true, crouching: false,
            swimming: false, noclip: false, spawning: false, keep_height: false,
            last_landing_speed: 0.0, sprinting: false, spawned_at: 0.0, driving: false, armed_passenger: false,
            eye: 1.7, air: default(), mantle: None, mounted: None, sliding: None, dragging: false,
        });
        app.update();
        assert!(app.world().resource::<crate::player::ViewLimits>().0.is_none());
        {
            let mut s = app.world_mut().resource_mut::<ScriptedPlayer>();
            s.observers = 1;
            s.observer_angle = Some(40.0);
        }
        app.update();
        let arc = app.world().resource::<crate::player::ViewLimits>().0.unwrap();
        assert_eq!((arc.yaw, arc.pitch), (1.0, 0.2));
        let (yaw, pitch) = arc.clamp(2.5, -1.0);
        assert!((yaw - (1.0 + 40f32.to_radians())).abs() < 1e-4 && (pitch - (0.2 - 40f32.to_radians())).abs() < 1e-4);
        *app.world_mut().resource_mut::<ScriptedPlayer>() = ScriptedPlayer::default();
        app.update();
        assert!(app.world().resource::<crate::player::ViewLimits>().0.is_none());
    }

    #[test]
    fn mission_inventory_backup_restores_gadgets_ammo_and_the_selected_weapon_once() {
        let defs = crate::weapons::weapon_defs();
        let machete = defs.iter().position(|d| d.name == "Machete").unwrap();
        let pistol = defs.iter().position(|d| d.name == "1911").unwrap();
        let slots = vec![
            crate::weapons::WeaponSlot { def: machete, mag: 0, reserve: 0 },
            crate::weapons::WeaponSlot { def: pistol, mag: 4, reserve: 19 },
        ];
        let mut inv = crate::weapons::Inventory {
            defs, models: Vec::new(), slots, current: 1,
            grenades: 2, molotovs: 1, c4: 3, mines: 2,
            cooldown: 0.0, reloading: 0.0, switching: 0.0, aiming: false,
            aim_blend: 0.0, recoil_kick: 0.0, spread_bloom: 0.0, shots_fired: 0,
            recoil_offset: 0.0, since_shot: 0.0, reserve_scale: 1.0,
            attachments: Vec::new(), attachment_models: Vec::new(), mounted_from: None,
            auto_tail: 0, arrow_kind: 0, special_arrows: [0; 2],
            paints: Vec::new(), paint_options: Vec::new(),
        };
        let mut scripted = ScriptedPlayer::default();
        scripted.backup_inventory(&inv);
        // (Kept with a checkpoint, and back from it after a reload.)
        let saved = scripted.saved_backup(&inv).unwrap();
        assert_eq!(saved.current, "1911");
        assert_eq!(saved.explosives, [2, 1, 3, 2]);
        scripted = ScriptedPlayer::default();
        scripted.load_backup(&inv, Some(&saved));
        assert_eq!(scripted.saved_backup(&inv), Some(saved.clone()));
        // (The block the checkpoint starts puts the inventory aside again as
        // it replays, holding what the mission gave: the checkpoint's stays.)
        let given = inv.slots.clone();
        inv.slots.truncate(1);
        scripted.backup_inventory(&inv);
        assert_eq!(scripted.saved_backup(&inv), Some(saved));
        inv.slots = given;
        scripted.gadgets.clear();
        inv.slots.clear();
        inv.current = 0;
        (inv.grenades, inv.molotovs, inv.c4, inv.mines) = (0, 0, 0, 0);
        crate::weapons::settle_unarmed(&mut inv);
        scripted.restore_inventory(&mut inv);
        assert!(scripted.has_gadget("gadgets:FC3/Rock"));
        assert!(scripted.has_gadget("gadgets:Equipped/Tablet"));
        assert_eq!(inv.slots.len(), 2);
        assert_eq!(inv.current, 1);
        assert_eq!((inv.slots[1].def, inv.slots[1].mag, inv.slots[1].reserve), (pistol, 4, 19));
        assert_eq!((inv.grenades, inv.molotovs, inv.c4, inv.mines), (2, 1, 3, 2));
        scripted.gadgets.clear();
        inv.slots[1].mag = 1;
        scripted.restore_inventory(&mut inv);
        assert!(scripted.gadgets.is_empty());
        assert_eq!(inv.slots[1].mag, 1);
    }

    fn modal_app() -> App {
        let mut app = App::new();
        app.init_resource::<StoryUi>().init_resource::<ActionState>()
            .init_resource::<Settings>().init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<Time<Virtual>>().init_resource::<BoxMovie>()
            .insert_resource(State::new(GameState::Playing))
            .add_systems(Update, story_boxes);
        app.world_mut().resource_mut::<StoryUi>().boxes.push_back(StoryBox {
            id: 1, title: "Tutorial".into(), body: "[Interact] Continue".into(), choice: false, prompt: None, ..Default::default()
        });
        app
    }

    #[test]
    fn closing_tutorial_does_not_unpause_pause_menu() {
        let mut app = modal_app();
        app.update();
        assert!(app.world().resource::<Time<Virtual>>().is_paused());
        app.world_mut().resource_mut::<StoryUi>().boxes.clear();
        app.insert_resource(State::new(GameState::Paused));
        app.update();
        assert!(app.world().resource::<Time<Virtual>>().is_paused());
    }

    #[test]
    fn tutorial_consumes_interact_and_resumes_after_closing() {
        let mut app = modal_app();
        app.world_mut().resource_mut::<Settings>().rebind(Action::Interact, Binding::Key(KeyCode::KeyV));
        app.update();
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::KeyV);
        app.world_mut().resource_mut::<ActionState>().press(Action::Interact);
        app.update();
        assert!(app.world().resource::<StoryUi>().boxes.is_empty());
        assert!(!app.world().resource::<ActionState>().just_pressed(Action::Interact));
        app.update();
        assert!(!app.world().resource::<Time<Virtual>>().is_paused());
    }

    /// Escape closes a box that asks nothing, and backs out of a question,
    /// without reaching the pause menu; a click on the original box's
    /// buttons answers too.
    #[test]
    fn escape_and_the_movies_buttons_answer_boxes() {
        let mut app = modal_app();
        app.world_mut().resource_mut::<StoryUi>().boxes.push_back(StoryBox {
            id: 2, title: "Retry".into(), body: "Do you want to retry?".into(), choice: true, prompt: None, ..Default::default()
        });
        app.world_mut().resource_mut::<StoryUi>().boxes.push_back(StoryBox {
            id: 3, title: "Travel".into(), body: "Fast travel?".into(), choice: true, prompt: None, ..Default::default()
        });
        app.update();
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        app.update();
        assert!(!app.world().resource::<ButtonInput<KeyCode>>().just_pressed(KeyCode::Escape));
        assert_eq!(app.world().resource::<StoryUi>().boxes.front().unwrap().id, 2);
        assert_eq!(app.world().resource::<StoryUi>().answered, Some(true));
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().clear();
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().release(KeyCode::Escape);
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        app.update();
        assert_eq!(app.world().resource::<StoryUi>().boxes.front().unwrap().id, 3);
        assert_eq!(app.world().resource::<StoryUi>().answered, Some(false));
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().clear();
        app.world_mut().resource_mut::<BoxMovie>().answer = Some(true);
        app.update();
        assert!(app.world().resource::<StoryUi>().boxes.is_empty());
        assert_eq!(app.world().resource::<StoryUi>().answered, Some(true));
    }

    #[test]
    fn holding_interact_does_not_dismiss_the_next_tutorial() {
        let mut app = modal_app();
        app.world_mut().resource_mut::<StoryUi>().boxes.push_back(StoryBox {
            id: 2, title: "Next".into(), body: "Release and press again".into(), choice: false, prompt: None, ..Default::default()
        });
        app.update();
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::KeyE);
        app.update();
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().clear();
        app.world_mut().resource_mut::<ActionState>().press(Action::Interact);
        app.update();
        assert_eq!(app.world().resource::<StoryUi>().boxes.front().unwrap().id, 2);
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().release(KeyCode::KeyE);
        app.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::KeyE);
        app.update();
        assert!(app.world().resource::<StoryUi>().boxes.is_empty());
    }

    #[test]
    fn scripted_prop_teleports_preserve_scale_and_apply_once_per_revision() {
        let mut app = App::new();
        app.init_resource::<EntityPlacements>().init_resource::<crate::nav::NavMesh>()
            .add_systems(Update, apply_entity_poses);
        let parent_pose = Transform::from_xyz(10.0, 0.0, 0.0).with_rotation(Quat::from_rotation_y(0.5));
        let parent = app.world_mut().spawn((parent_pose, GlobalTransform::from(parent_pose))).id();
        let root = app.world_mut().spawn((crate::objects::PlacedId(10), Transform::default().with_scale(Vec3::splat(2.0)), ChildOf(parent))).id();
        app.world_mut().resource_mut::<EntityPlacements>().set(10, fc3_story::Pose { position: [20.0, 30.0, 5.0], angles: [0.0; 3] });
        app.update();
        let local = *app.world().get::<Transform>(root).unwrap();
        assert_eq!(local.scale, Vec3::splat(2.0));
        assert!((parent_pose.transform_point(local.translation) - to_bevy([20.0, 30.0, 5.0])).length() < 1e-4);
        app.world_mut().get_mut::<Transform>(root).unwrap().translation = Vec3::ZERO;
        app.update();
        assert_eq!(app.world().get::<Transform>(root).unwrap().translation, Vec3::ZERO);
        // An identical later teleport is a fresh command, not a no-op.
        app.world_mut().resource_mut::<EntityPlacements>().set(10, fc3_story::Pose { position: [20.0, 30.0, 5.0], angles: [0.0; 3] });
        app.update();
        assert!((app.world().get::<Transform>(root).unwrap().translation - local.translation).length() < 1e-4);
        let streamed = app.world_mut().spawn((crate::objects::PlacedId(10), Transform::default())).id();
        app.update();
        assert_eq!(app.world().get::<Transform>(streamed).unwrap().translation, to_bevy([20.0, 30.0, 5.0]));
    }

    #[test]
    fn mission_use_hold_cancels_on_release_or_target_change_and_requires_a_fresh_press() {
        let mut hold = StoryInteraction::default();
        assert!(!hold.advance(Some(10), true, 0.3));
        assert!(!hold.advance(Some(20), true, 0.3));
        assert!(hold.advance(Some(20), true, 0.2));
        assert!(!hold.advance(Some(20), true, 1.0));
        assert!(!hold.advance(Some(30), true, 1.0));
        assert!(!hold.advance(None, false, 0.0));
        assert!(!hold.advance(Some(20), true, 0.0));
        assert!(hold.advance(Some(20), true, USE_HOLD_SECONDS));
        hold.advance(None, false, 0.0);
        hold.advance(Some(20), true, 0.3);
        hold.advance(None, true, 0.2);
        assert!(!hold.advance(Some(20), true, 0.3));
    }

    #[test]
    fn scripted_collision_control_survives_streaming_and_can_be_reenabled() {
        use avian3d::prelude::{Collider, ColliderDisabled};
        let mut app = App::new();
        app.init_resource::<EntityPlacements>().add_systems(Update, apply_entity_physics);
        app.world_mut().resource_mut::<EntityPlacements>().set_physics(10, false);
        // The disable can arrive before either the entity or its collider.
        let root = app.world_mut().spawn(crate::objects::PlacedId(10)).id();
        app.update();
        assert!(app.world().get::<ColliderDisabled>(root).is_some());
        app.world_mut().entity_mut(root).insert(Collider::cuboid(1.0, 1.0, 1.0));
        app.update();
        assert!(app.world().get::<ColliderDisabled>(root).is_some());
        let later = app.world_mut().spawn((crate::objects::PlacedId(10), Collider::cuboid(1.0, 1.0, 1.0))).id();
        app.update();
        assert!(app.world().get::<ColliderDisabled>(later).is_some());
        app.world_mut().resource_mut::<EntityPlacements>().set_physics(10, true);
        app.update();
        assert!(app.world().get::<ColliderDisabled>(root).is_none());
        assert!(app.world().get::<ColliderDisabled>(later).is_none());
    }
}
