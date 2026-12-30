//! Static collision for terrain and world objects.
//!
//! Terrain sectors near the player get heightfield colliders; placed objects
//! get trimesh colliders built once per model and shared between instances:
//! from the game's own collision where the model ships one (its `.hkx`,
//! converted to `collision/<hash>.col`, see `docs/physics.md`), else from the
//! render mesh's coarsest detail level without its see-through, undrawn,
//! water and foliage parts.

use std::collections::{HashMap, HashSet};

use avian3d::physics_transform::{PhysicsTransformConfig, PhysicsTransformSystems};
use avian3d::prelude::*;
use avian3d::schedule::LastPhysicsTick;
use bevy::prelude::*;
use bevy::transform::systems::{mark_dirty_trees, propagate_parent_transforms, sync_simple_transforms};
use fc3_formats::terrain::{SectorCoord, TerrainSector, GRID, SECTOR_SIZE};

use crate::cache_assets::Fc3Model;
use crate::data::to_dunia;
use crate::objects::WorldObject;
use crate::terrain::{StreamingAnchor, TerrainChunk};

/// Terrain sectors within this Chebyshev radius of the player get colliders.
pub const TERRAIN_PHYSICS_RADIUS: i32 = 2;
/// Objects smaller than this (bounding radius, m) never block movement.
const MIN_COLLIDER_RADIUS: f32 = 0.35;

pub struct WorldPhysicsPlugin;

impl Plugin for WorldPhysicsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(PhysicsPlugins::default())
            .insert_resource(Gravity(Vec3::NEG_Y * 9.81))
            // (The collider trees mended in place: a clone of each mended
            // held every physics step up 5 ms with the island's thousands of
            // colliders and the story's people about. Our spatial queries
            // run outside the physics step.)
            .insert_resource(collider_tree_optimization())
            .insert_resource(narrow_phase_config())
            .insert_resource(PhysicsTransformConfig { transform_to_position: sync_all(), propagate_before_physics: propagate_all(), ..default() })
            .init_resource::<FirstStep>()
            .add_systems(First, |mut first: ResMut<FirstStep>| first.0 = true)
            .add_systems(
                FixedPostUpdate,
                (
                    (mark_dirty_trees, propagate_parent_transforms, sync_simple_transforms).chain().run_if(|first: Res<FirstStep>| first.0),
                    roots_follow.run_if(|first: Res<FirstStep>| !first.0),
                    |mut first: ResMut<FirstStep>| first.0 = false,
                )
                    .chain()
                    .in_set(PhysicsTransformSystems::Propagate)
                    .run_if(|| !propagate_all()),
            )
            .add_systems(FixedPostUpdate, moved_to_position.in_set(PhysicsTransformSystems::TransformToPosition).run_if(|| !sync_all()))
            .add_systems(FixedPostUpdate, check_synced.in_set(PhysicsTransformSystems::TransformToPosition).after(moved_to_position).run_if(|| std::env::var_os("FC3_SYNC_CHECK").is_some()))
            .init_resource::<ModelColliders>()
            .add_systems(OnExit(crate::menu::GameState::Loading), load_intangible)
            .add_systems(
                Update,
                (terrain_colliders, object_colliders)
                    .after(crate::terrain::TerrainStreaming)
                    .after(crate::objects::ObjectStreaming)
                    .after(crate::vegetation::VegStreaming),
            );
    }
}

fn collider_tree_optimization() -> avian3d::collider_tree::ColliderTreeOptimization {
    avian3d::collider_tree::ColliderTreeOptimization { optimize_in_place: true, ..default() }
}

/// `FC3_PROPAGATE_ALL=1` (to compare): transforms passed down the whole tree
/// before every physics step, as Avian does.
fn propagate_all() -> bool {
    static ALL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("FC3_PROPAGATE_ALL").is_some());
    *ALL
}

/// Whether the frame's first physics step is still to come.
#[derive(Resource, Default)]
struct FirstStep(bool);

/// The frame's later steps: the roots that moved, on one thread. (Bevy's pass
/// down the tree has workers on every core, which spin while one of them is
/// held up; run for each of a slow frame's 16 steps it took seconds. What
/// hangs off them follows at the next frame's first step, and to be drawn.)
fn roots_follow(mut roots: Query<(&Transform, &mut GlobalTransform), (Changed<Transform>, Without<ChildOf>)>) {
    for (at, mut global) in &mut roots {
        global.set_if_neq(GlobalTransform::from(*at));
    }
}

/// `FC3_SYNC_ALL=1` (to compare): Avian's own copying of transforms to the
/// bodies, over every one of them each step.
fn sync_all() -> bool {
    static ALL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("FC3_SYNC_ALL").is_some());
    *ALL
}

/// Copies the transforms that changed since the last step to their bodies, in
/// place of Avian's `transform_to_position`, which looks at every body each
/// step (some 19,600 at the pier, 24 of them moving). As there, a position or
/// rotation set directly since the last step is left as it was set.
#[allow(clippy::type_complexity)]
fn moved_to_position(
    mut bodies: Query<(&GlobalTransform, &mut Position, &mut Rotation), Or<(Changed<GlobalTransform>, Added<Position>)>>,
    last_step: Res<LastPhysicsTick>,
    ticks: bevy::ecs::system::SystemChangeTick,
) {
    // (Avian's: 0.01 mm, a tenth of a degree.)
    const MOVED: f32 = 1e-5;
    let turned = 0.1f32.to_radians();
    let first = last_step.0.get() == 0;
    for (transform, mut position, mut rotation) in &mut bodies {
        let (_, to_rotation, to) = transform.to_scale_rotation_translation();
        let set = |added: bool, changed: bevy::ecs::change_detection::Tick| !first && !added && changed.is_newer_than(last_step.0, ticks.this_run());
        if !set(position.is_added(), position.last_changed()) && position.0.distance_squared(to) > MOVED * MOVED {
            position.0 = to;
        }
        let to_rotation = Rotation::from(to_rotation);
        if !set(rotation.is_added(), rotation.last_changed()) && rotation.angle_between(to_rotation).abs() > turned {
            *rotation = to_rotation;
        }
    }
}

/// `FC3_SYNC_CHECK=1`: after `moved_to_position`, the bodies Avian's own
/// would still have moved (none should be), every 10 s and as they come.
fn check_synced(
    bodies: Query<(Entity, &GlobalTransform, Ref<Position>, Option<&Name>)>,
    last_step: Res<LastPhysicsTick>,
    ticks: bevy::ecs::system::SystemChangeTick,
    mut seen: Local<(u64, u64)>,
) {
    let mut left = 0;
    for (e, transform, position, name) in &bodies {
        let set = !position.is_added() && position.last_changed().is_newer_than(last_step.0, ticks.this_run());
        let off = position.0.distance(transform.translation());
        if !set && off > 1e-4 {
            left += 1;
            if seen.1 + left <= 20 {
                warn!("sync check: {e} {name:?} left {off:.4} m behind at {:?}", position.0);
            }
        }
    }
    seen.0 += 1;
    seen.1 += left;
    if seen.0 % 640 == 0 {
        info!("sync check: {} steps over {} bodies, {} left behind", seen.0, bodies.iter().len(), seen.1);
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    /// Each way's time a step over the pier's still bodies (`--ignored`).
    #[test]
    #[ignore]
    fn time_of_each_way() {
        for ours in [false, true] {
            let mut app = App::new();
            app.init_resource::<LastPhysicsTick>().init_resource::<PhysicsLengthUnit>();
            if ours {
                app.add_systems(Update, moved_to_position);
            } else {
                app.add_systems(Update, avian3d::physics_transform::transform_to_position);
            }
            app.add_systems(Last, |mut last: ResMut<LastPhysicsTick>, t: bevy::ecs::system::SystemChangeTick| last.0 = t.this_run());
            for i in 0..19_600 {
                let t = Transform::from_xyz(i as f32, 2.0, 3.0).with_rotation(Quat::from_rotation_y(i as f32));
                app.world_mut().spawn((GlobalTransform::from(t), Position(t.translation), Rotation::from(t.rotation)));
            }
            (0..50).for_each(|_| app.update());
            let start = std::time::Instant::now();
            (0..500).for_each(|_| app.update());
            println!("{}: {:.4} ms a step", if ours { "moved only" } else { "every body" }, start.elapsed().as_secs_f64() * 2.0);
        }
    }
    /// A long session's comings and goings (bodies made, moved, held, let go,
    /// put to sleep, switched off and taken away) leave no contact behind in
    /// the graph that no pair stands for.
    #[test]
    fn the_contact_graph_keeps_nothing_no_pair_stands_for() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::mesh::MeshPlugin, bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_micros(15625)))
            .insert_resource(narrow_phase_config());
        app.finish();
        app.cleanup();
        let mut seed = 7u32;
        let mut roll = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        for i in 0..200 {
            app.world_mut().spawn((RigidBody::Static, Collider::cuboid(3.0, 1.0, 3.0), Transform::from_xyz((i % 20) as f32 * 2.5, 0.0, (i / 20) as f32 * 2.5)));
        }
        let mut live: Vec<Entity> = Vec::new();
        for step in 0..4000 {
            let at = Transform::from_xyz(roll(50) as f32, 0.5 + roll(3) as f32, roll(25) as f32);
            let world = app.world_mut();
            if live.len() < 60 {
                let body = if roll(3) == 0 { RigidBody::Kinematic } else { RigidBody::Dynamic };
                live.push(world.spawn((body, Collider::cuboid(1.0, 1.0, 1.0), at)).id());
            }
            let e = live[roll(live.len() as u32) as usize];
            match roll(9) {
                0 => {
                    world.despawn(e);
                    live.retain(|l| *l != e);
                }
                1 => *world.get_mut::<Transform>(e).unwrap() = at,
                2 => drop(world.entity_mut(e).insert(RigidBody::Kinematic)),
                3 => drop(world.entity_mut(e).insert(RigidBody::Dynamic)),
                4 => drop(world.entity_mut(e).insert(Sleeping)),
                5 => drop(world.entity_mut(e).remove::<Sleeping>()),
                6 => drop(world.entity_mut(e).insert(ColliderDisabled)),
                7 => drop(world.entity_mut(e).remove::<ColliderDisabled>()),
                _ => drop(world.entity_mut(e).insert(Collider::cuboid(1.0, 1.5, 1.0))),
            }
            app.update();
            let graph = app.world().resource::<ContactGraph>();
            let (kept, pairs) = (graph.edges.all_edge_weights().count(), graph.active_pairs().len() + graph.sleeping_pairs().len());
            assert_eq!(kept, pairs, "at step {step}, {} bodies about", live.len());
            assert!(pairs < 60 * 40, "{pairs} pairs of {} bodies at step {step}", live.len());
        }
    }

    /// A body at a senseless speed among a field of still ones.
    #[test]
    fn a_runaway_body_does_not_touch_everything() {
        let most = |config: NarrowPhaseConfig| {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::mesh::MeshPlugin, bevy::transform::TransformPlugin, PhysicsPlugins::default()))
                .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(20)))
                .insert_resource(config)
                .insert_resource(Gravity(Vec3::ZERO));
            for i in 0..3000 {
                app.world_mut().spawn((RigidBody::Static, Collider::cuboid(1.0, 1.0, 1.0), Transform::from_xyz(i as f32 * 2.0, 0.0, 0.0)));
            }
            app.finish();
            app.cleanup();
            app.update();
            app.world_mut().spawn((RigidBody::Dynamic, Collider::sphere(0.4), Transform::from_xyz(-1.5, 0.0, 0.0), LinearVelocity(Vec3::X * 2.0e5)));
            // (3 km a step: within the 6 km of them after the first.)
            (0..4).map(|_| { app.update(); app.world().resource::<ContactGraph>().active_pairs().len() }).max().unwrap()
        };
        let (without, with) = (most(NarrowPhaseConfig::default()), most(narrow_phase_config()));
        assert!(without > 1000, "{without}");
        assert!(with < 20, "{with}");
    }

    /// In a frame's later steps a root that moved is seen at once, what hangs
    /// off it at the next frame's first.
    #[test]
    fn roots_are_followed_every_step_and_children_every_frame() {
        let mut world = World::new();
        let root = world.spawn((Transform::default(), GlobalTransform::default())).id();
        let child = world.spawn((Transform::from_xyz(0.0, 1.0, 0.0), GlobalTransform::default(), ChildOf(root))).id();
        let mut later = Schedule::default();
        later.add_systems(roots_follow);
        world.get_mut::<Transform>(root).unwrap().translation.x = 5.0;
        later.run(&mut world);
        assert_eq!(world.get::<GlobalTransform>(root).unwrap().translation(), Vec3::new(5.0, 0.0, 0.0));
        assert_eq!(world.get::<GlobalTransform>(child).unwrap().translation(), Vec3::ZERO);
        world.init_resource::<bevy::transform::StaticTransformOptimizations>();
        let mut first = Schedule::default();
        first.add_systems((mark_dirty_trees, propagate_parent_transforms, sync_simple_transforms).chain());
        first.run(&mut world);
        assert_eq!(world.get::<GlobalTransform>(child).unwrap().translation(), Vec3::new(5.0, 1.0, 0.0));
    }

    #[test]
    fn bodies_follow_moved_transforms_and_keep_what_was_set() {
        let mut app = App::new();
        app.init_resource::<LastPhysicsTick>().add_systems(
            Update,
            (moved_to_position, |mut last: ResMut<LastPhysicsTick>, t: bevy::ecs::system::SystemChangeTick| last.0 = t.this_run()).chain(),
        );
        let at = |x: f32| GlobalTransform::from(Transform::from_xyz(x, 2.0, 3.0).with_rotation(Quat::from_rotation_y(x)));
        let e = app.world_mut().spawn((at(1.0), Position::default(), Rotation::default())).id();
        let x = |app: &App| app.world().get::<Position>(e).unwrap().0.x;
        app.update();
        assert_eq!(x(&app), 1.0, "a new body goes where it is");
        app.update();
        *app.world_mut().get_mut::<GlobalTransform>(e).unwrap() = at(1.5);
        app.update();
        assert_eq!(x(&app), 1.5, "a moved one follows");
        assert!(app.world().get::<Rotation>(e).unwrap().angle_between(Rotation::from(Quat::from_rotation_y(1.5))).abs() < 1e-3);
        // Set directly, with its transform moved too: as it was set.
        app.world_mut().get_mut::<Position>(e).unwrap().0.x = 9.0;
        *app.world_mut().get_mut::<GlobalTransform>(e).unwrap() = at(2.0);
        app.update();
        assert_eq!(x(&app), 9.0, "one set directly stays");
        *app.world_mut().get_mut::<GlobalTransform>(e).unwrap() = at(2.5);
        app.update();
        assert_eq!(x(&app), 2.5, "and follows again after");
    }
}

/// How far (m) a body's speed stretches its bounds in a step, at most: past
/// 256 m/s at 64 steps a second. Without an end to it, as Avian has it, one
/// body gone wild touches all there is for kilometres, and each contact let
/// go is looked for along the chain of all of them.
const MOST_STRETCH: f32 = 4.0;

fn narrow_phase_config() -> NarrowPhaseConfig {
    NarrowPhaseConfig { default_speculative_margin: MOST_STRETCH, ..default() }
}

/// Marks the child entity holding a terrain sector's heightfield.
#[derive(Component)]
pub struct TerrainCollider;

/// The placed object's collision has been considered, including models that
/// intentionally have no blocking geometry.
#[derive(Component)]
pub struct ObjectCollisionReady;

/// Builds the collider for one sector's ground: a heightfield, or a triangle
/// mesh with the cave mouths left open when the sector has any. The collider
/// entity must be placed at the sector centre, i.e. local `(32, 0, -32)` from
/// the terrain chunk.
pub fn sector_heightfield(s: &TerrainSector) -> Collider {
    if !s.holes.is_empty() {
        return sector_trimesh(s);
    }
    // Rows run along X, columns along Z (centred). Chunk-local z = -row.
    let heights: Vec<Vec<f32>> = (0..GRID).map(|i| (0..GRID).map(|j| s.height(i, GRID - 1 - j)).collect()).collect();
    Collider::heightfield(heights, Vec3::new(SECTOR_SIZE, 1.0, SECTOR_SIZE))
}

/// The sector's ground as triangles (same split as the render mesh), minus holes.
fn sector_trimesh(s: &TerrainSector) -> Collider {
    let half = SECTOR_SIZE * 0.5;
    let vertices: Vec<Vec3> = (0..GRID * GRID)
        .map(|i| {
            let (col, row) = (i % GRID, i / GRID);
            Vec3::new(col as f32 - half, s.height(col, row), half - row as f32)
        })
        .collect();
    let cells = fc3_formats::terrain::CELLS;
    let idx = |c: usize, r: usize| (r * GRID + c) as u32;
    let mut triangles = Vec::with_capacity(cells * cells * 2);
    for row in 0..cells {
        for col in 0..cells {
            if s.holes[row * cells + col] {
                continue;
            }
            let (a, b, c, d) = (idx(col, row), idx(col + 1, row), idx(col + 1, row + 1), idx(col, row + 1));
            triangles.push([a, b, c]);
            triangles.push([a, c, d]);
        }
    }
    Collider::trimesh(vertices, triangles)
}

pub fn heightfield_offset() -> Vec3 {
    Vec3::new(SECTOR_SIZE * 0.5, 0.0, -SECTOR_SIZE * 0.5)
}

fn terrain_colliders(
    mut commands: Commands,
    heights: Res<crate::terrain::Heightfield>,
    anchor: Query<&GlobalTransform, With<StreamingAnchor>>,
    vehicles: Query<&GlobalTransform, With<crate::vehicles::Vehicle>>,
    chunks: Query<(Entity, &TerrainChunk, Option<&Children>)>,
    colliders: Query<(), With<TerrainCollider>>,
) {
    let Ok(anchor) = anchor.single() else { return };
    let sector = |p: Vec3| {
        let d = to_dunia(p);
        SectorCoord::containing(d[0], d[1])
    };
    let center = sector(anchor.translation());
    // Vehicles out past the player's colliders (patrols) need ground too.
    let carried: Vec<SectorCoord> = vehicles.iter().map(|v| sector(v.translation())).collect();
    let within = |c: SectorCoord, o: SectorCoord, r: i32| (c.x - o.x).abs().max((c.y - o.y).abs()) <= r;
    for (entity, chunk, children) in &chunks {
        let near = within(chunk.coord, center, TERRAIN_PHYSICS_RADIUS) || carried.iter().any(|v| within(chunk.coord, *v, 1));
        let existing = children.and_then(|c| c.iter().find(|e| colliders.contains(*e)));
        match (near, existing) {
            (true, None) => {
                let Some(sector) = heights.sectors.get(&chunk.coord) else { continue };
                // (A sector cut away entirely has no ground at all.)
                if heights.cut_away(chunk.coord) {
                    continue;
                }
                commands.spawn((
                    RigidBody::Static,
                    sector_heightfield(sector),
                    Transform::from_translation(heightfield_offset()),
                    TerrainCollider,
                    ChildOf(entity),
                ));
            }
            (false, Some(e)) => commands.entity(e).despawn(),
            _ => {}
        }
    }
}

/// Trimesh colliders shared by every instance of a model, and the world
/// objects still waiting for theirs.
#[derive(Resource, Default)]
pub struct ModelColliders {
    by_model: HashMap<AssetId<Fc3Model>, Option<Collider>>,
    waiting: std::collections::VecDeque<Entity>,
    /// Placed entities with no body in the game (a model and no physics
    /// component: plants, vines, wires, decals): nothing to bump into.
    intangible: HashSet<u64>,
}

fn load_intangible(info: Res<crate::data::CacheInfo>, mut cache: ResMut<ModelColliders>) {
    let text = std::fs::read_to_string(info.root.join(fc3_formats::cache::INTANGIBLE_REL)).unwrap_or_default();
    cache.intangible = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
}

/// World objects given colliders per frame: a sector's worth at once (some
/// hundreds, each added to the broad phase) held up a frame by 8 ms. The
/// nearest are done first.
const COLLIDERS_PER_FRAME: usize = 150;

impl ModelColliders {
    pub fn get(&mut self, id: AssetId<Fc3Model>, model: &Fc3Model) -> Option<Collider> {
        self.by_model
            .entry(id)
            .or_insert_with(|| {
                if model.is_vegetation || model.radius() < MIN_COLLIDER_RADIUS {
                    return None;
                }
                let c = model.collision.as_ref()?;
                if c.triangles.is_empty() {
                    return None;
                }
                debug!("collider for {id:?}: {} triangles from the {}", c.triangles.len(), if c.from_havok { "game's collision" } else { "render mesh" });
                Some(Collider::trimesh(c.positions.clone(), c.triangles.clone()))
            })
            .clone()
    }
}

/// Gives newly spawned world objects their static colliders, a slice per
/// frame, nearest the player first.
fn object_colliders(
    mut commands: Commands,
    mut cache: ResMut<ModelColliders>,
    models: Res<Assets<Fc3Model>>,
    added: Query<Entity, Added<WorldObject>>,
    // Placed under roots at the origin, so their own transform is where they are.
    objects: Query<(&WorldObject, &Transform, Option<&crate::objects::PlacedId>, Has<crate::breakables::Broken>)>,
    players: Query<&Transform, With<crate::player::Player>>,
) {
    let fresh: Vec<Entity> = added.iter().collect();
    if !fresh.is_empty() {
        cache.waiting.extend(fresh);
        // Nearest first (they may be underfoot).
        if let Ok(p) = players.single() {
            let at = |e: &Entity| objects.get(*e).map_or(f32::MAX, |(_, t, _, _)| t.translation.distance_squared(p.translation));
            cache.waiting.make_contiguous().sort_by(|a, b| at(a).total_cmp(&at(b)));
        }
    }
    for _ in 0..COLLIDERS_PER_FRAME {
        let Some(entity) = cache.waiting.pop_front() else { break };
        let Ok((obj, _, placed, broken)) = objects.get(entity) else { continue };
        if placed.is_some_and(|p| cache.intangible.contains(&p.0)) {
            commands.entity(entity).try_insert(ObjectCollisionReady);
            continue;
        }
        let Some(model) = models.get(&obj.model) else {
            cache.waiting.push_back(entity);
            continue;
        };
        // (Broken already: what's left of it.)
        let collider = if broken { crate::breakables::broken_collider(model) } else { cache.get(obj.model.id(), model) };
        if let Some(collider) = collider {
            commands.entity(entity).try_insert((RigidBody::Static, collider));
        }
        commands.entity(entity).try_insert(ObjectCollisionReady);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fc3_formats::terrain::SectorCoord;

    #[test]
    fn object_collision_readiness_waits_for_assets_and_accepts_nonblocking_models() {
        let mut app = App::new();
        app.init_resource::<ModelColliders>()
            .init_resource::<Assets<Fc3Model>>()
            .add_systems(Update, object_colliders);
        let handle = app.world().resource::<Assets<Fc3Model>>().reserve_handle();
        let entity = app.world_mut().spawn((WorldObject { model: handle.clone(), entity_index: 0 }, Transform::IDENTITY)).id();
        app.update();
        assert!(app.world().get::<ObjectCollisionReady>(entity).is_none());
        assert!(app.world().resource::<ModelColliders>().waiting.contains(&entity));
        let model = |collision| Fc3Model {
            broken_collision: None,
            lods: Vec::new(), aabb_min: Vec3::splat(-2.0), aabb_max: Vec3::splat(2.0), collision,
            bones: Vec::new(), is_vegetation: false, inverse_bindposes: None,
        };
        app.world_mut().resource_mut::<Assets<Fc3Model>>().insert(handle.id(), model(Some(std::sync::Arc::new(crate::cache_assets::CollisionMesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::Z], triangles: vec![[0, 2, 1]], from_havok: true,
        })))).unwrap();
        let empty = app.world_mut().resource_mut::<Assets<Fc3Model>>().add(model(None));
        let nonblocking = app.world_mut().spawn((WorldObject { model: empty, entity_index: 1 }, Transform::IDENTITY)).id();
        app.update();
        assert!(app.world().get::<ObjectCollisionReady>(entity).is_some());
        assert!(app.world().get::<Collider>(entity).is_some());
        assert!(app.world().get::<ObjectCollisionReady>(nonblocking).is_some());
        assert!(app.world().get::<Collider>(nonblocking).is_none());
        // A placed entity with no body in the game gets none, whatever its model.
        app.world_mut().resource_mut::<ModelColliders>().intangible.insert(7);
        let decoration = app.world_mut().spawn((WorldObject { model: handle.clone(), entity_index: 2 }, Transform::IDENTITY, crate::objects::PlacedId(7))).id();
        app.update();
        assert!(app.world().get::<ObjectCollisionReady>(decoration).is_some());
        assert!(app.world().get::<Collider>(decoration).is_none());
    }

    #[test]
    fn heightfield_matches_terrain_samples() {
        // A deliberately asymmetric surface so any axis flip is caught.
        let mut heights = Vec::with_capacity(GRID * GRID);
        for row in 0..GRID {
            for col in 0..GRID {
                heights.push(100.0 + col as f32 * 0.5 + row as f32 * 2.0);
            }
        }
        let s = TerrainSector {
            coord: SectorCoord::new(80, 80),
            min_height: 0.0,
            max_height: 300.0,
            material: String::new(),
            heights,
            normal_bytes: vec![],
            layers: [fc3_formats::terrain::NO_LAYER; 4],
            holes: vec![],
        };
        let collider = sector_heightfield(&s);
        let offset = heightfield_offset();
        for (col, row) in [(0.5f32, 0.5f32), (10.0, 50.0), (60.0, 3.0), (31.5, 31.5)] {
            // Chunk-local point for (col, row) is (col, h, -row).
            let origin = Vec3::new(col, 500.0, -row);
            let (dist, _) = collider.cast_ray(offset, Quat::IDENTITY, origin, Vec3::NEG_Y, 1000.0, true).expect("ray should hit heightfield");
            let hit_y = 500.0 - dist;
            let expected = s.sample(col, row);
            assert!((hit_y - expected).abs() < 0.05, "at ({col},{row}): collider {hit_y} vs terrain {expected}");
        }
    }
}
