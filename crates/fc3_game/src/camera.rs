//! Scripted screenshots for automated visual checks (`--screenshot <png>`).

use bevy::prelude::*;
use bevy::render::view::window::screenshot::{save_to_disk, Screenshot};

use crate::Args;

pub struct ScreenshotPlugin;

impl Plugin for ScreenshotPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (auto_screenshot, capture_near, tour, perf_log, burst));
        if std::env::var_os("FC3_VIEW_MESH_DEBUG").is_some() {
            app.add_systems(PostUpdate, view_mesh_debug.after(bevy::transform::TransformSystems::Propagate));
        }
        app.init_resource::<FrameWork>().add_systems(First, log_freezes).add_systems(Last, end_frame_work);
        add_stretches(app);
        app.add_systems(Last, physics_census);
        if std::env::var("FC3_HITCH").is_ok() {
            app.add_systems(Last, hitch_log.before(end_frame_work));
        }
        if std::env::var_os("FC3_GROUND_MAP").is_some() {
            app.add_systems(Update, ground_map);
        }
        if std::env::var_os("FC3_ASSET_CHURN").is_some() {
            app.add_systems(Last, asset_churn);
            app.init_resource::<ChurnUsers>();
            app.add_systems(PostUpdate, tell_churn_users);
            app.add_systems(
                Last,
                (
                    material_churn::<StandardMaterial>,
                    material_churn::<crate::original_shaders::OriginalMaterial>,
                    material_churn::<crate::particles::ParticleMaterial>,
                    material_churn::<crate::particles::HazeMaterial>,
                    material_churn::<crate::cache_assets::TerrainMaterial>,
                    material_churn::<crate::clouds::CloudMaterial>,
                    material_churn::<crate::far_terrain::FarMaterial>,
                    material_churn::<crate::metal::MetalMaterial>,
                    material_churn::<crate::splines::RoadMaterial>,
                    material_churn::<crate::splines::RiverMaterial>,
                    material_churn::<crate::tattoo::TattooMaterial>,
                    material_churn::<crate::unlit_effects::UnlitEffect>,
                    material_churn::<crate::vegetation::FoliageMaterial>,
                    material_churn::<crate::vista::VistaMaterial>,
                    material_churn::<crate::water::WaterMaterial>,
                    material_churn::<crate::shimmer::ShimmerMaterial>,
                ),
            );
        }
        if std::env::var_os("FC3_HIERARCHY_CHECK").is_some() {
            app.add_systems(Last, hierarchy_check);
        }
    }
}

/// `FC3_HIERARCHY_CHECK`: the first few entities shown in the world whose
/// parent isn't (Bevy's B0004, which names no one), with both's components,
/// so whatever hangs a visible child off a bare entity can be found.
fn hierarchy_check(world: &mut World, mut told: Local<u32>) {
    if *told >= 6 {
        return;
    }
    let mut q = world.query_filtered::<(Entity, &ChildOf), With<InheritedVisibility>>();
    let bad: Vec<(Entity, Entity)> = q
        .iter(world)
        .filter(|(_, c)| world.get::<InheritedVisibility>(c.parent()).is_none())
        .map(|(e, c)| (e, c.parent()))
        .take(6 - *told as usize)
        .collect();
    for (child, parent) in bad {
        *told += 1;
        let names = |e: Entity| -> Vec<String> {
            world.inspect_entity(e).map(|it| it.map(|i| i.name().shortname().to_string()).collect()).unwrap_or_default()
        };
        warn!("hierarchy: {child:?} {:?} {:?} under {parent:?} {:?} {:?}", world.get::<Name>(child), names(child), world.get::<Name>(parent), names(parent));
    }
}

/// `FC3_ASSET_CHURN`: every five seconds, how many meshes were added and
/// changed a frame, and the meshes changed most often. (Any mesh changed in
/// a frame has every material's entities looked over again for their
/// pipelines, `check_entities_needing_specialization`.)
fn asset_churn(
    time: Res<Time<Real>>,
    mut events: MessageReader<AssetEvent<Mesh>>,
    mut counts: Local<(f32, u32, u32, u32, std::collections::HashMap<AssetId<Mesh>, u32>, u32)>,
    parents: Query<(Entity, &Mesh3d, Option<&Name>)>,
) {
    let (since, frames, added, modified, by_mesh, frames_with) = &mut *counts;
    *since += time.delta_secs();
    *frames += 1;
    let mut any = false;
    for ev in events.read() {
        match ev {
            AssetEvent::Added { .. } => *added += 1,
            AssetEvent::Modified { id } => {
                *modified += 1;
                *by_mesh.entry(*id).or_default() += 1;
            }
            _ => continue,
        }
        any = true;
    }
    *frames_with += u32::from(any);
    if *since < 5.0 {
        return;
    }
    let mut top: Vec<(AssetId<Mesh>, u32)> = by_mesh.drain().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    let named: Vec<String> = top
        .iter()
        .take(6)
        .map(|(id, n)| {
            let who = parents.iter().find(|(_, m, _)| m.id() == *id).map(|(e, _, name)| format!("{e:?} {}", name.map(|n| n.as_str()).unwrap_or(""))).unwrap_or_default();
            format!("{id:?} x{n} {who}")
        })
        .collect();
    info!("asset churn over {frames} frames: {frames_with} with a mesh event, {added} added, {modified} changed; most changed {named:?}");
    (*since, *frames, *added, *modified, *frames_with) = (0.0, 0, 0, 0, 0);
}

/// Entities wearing the materials changed most (`material_churn`), to be
/// told with their components and their parents'.
#[derive(Resource, Default)]
struct ChurnUsers(Vec<Entity>);

fn tell_churn_users(world: &mut World) {
    let users = std::mem::take(&mut world.resource_mut::<ChurnUsers>().0);
    let names = |world: &World, e: Entity| -> Vec<String> {
        world.inspect_entity(e).map(|it| it.map(|i| i.name().shortname().to_string()).collect()).unwrap_or_default()
    };
    for e in users {
        let mut line = format!("{e:?} {:?}", names(world, e));
        let mut at = e;
        for _ in 0..4 {
            let Some(p) = world.get::<ChildOf>(at).map(|c| c.parent()) else { break };
            line += &format!(" under {p:?} {:?} {:?}", world.get::<Name>(p), names(world, p));
            at = p;
        }
        info!("material churn user: {line}");
    }
}

/// `FC3_ASSET_CHURN`, materials: how many frames in five seconds changed a
/// material of this type (any changed in a frame has Bevy look over every
/// entity of the type again, for its meshes and its pipelines).
fn material_churn<M: bevy::pbr::Material>(
    time: Res<Time<Real>>,
    mut events: MessageReader<AssetEvent<M>>,
    mut counts: Local<(f32, u32, u32, u32, std::collections::HashMap<AssetId<M>, u32>)>,
    users: Query<(Entity, &MeshMaterial3d<M>, Option<&Name>, Option<&ChildOf>)>,
    names: Query<&Name>,
    mut churn_users: ResMut<ChurnUsers>,
) {
    let (since, frames, frames_with, modified, by) = &mut *counts;
    *since += time.delta_secs();
    *frames += 1;
    let mut n = 0;
    for e in events.read() {
        if let AssetEvent::Added { id } | AssetEvent::Modified { id } = e {
            n += 1;
            *by.entry(*id).or_default() += 1;
        }
    }
    *modified += n;
    *frames_with += u32::from(n > 0);
    if *since < 5.0 {
        return;
    }
    if *frames_with > 0 {
        let name = std::any::type_name::<M>();
        let mut top: Vec<(AssetId<M>, u32)> = by.drain().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1));
        // (Who wears the most changed: its name, else its parent's.)
        let who: Vec<String> = top
            .iter()
            .take(4)
            .map(|(id, k)| {
                let user = users.iter().filter(|u| u.1.id() == *id).map(|(e, _, n, p)| {
                    n.map(|n| n.to_string()).or_else(|| p.and_then(|p| names.get(p.parent()).ok()).map(|n| format!("under {n}"))).unwrap_or_else(|| format!("{e:?}"))
                });
                format!("x{k} {} users, e.g. {:?}", users.iter().filter(|u| u.1.id() == *id).count(), user.take(2).collect::<Vec<_>>())
            })
            .collect();
        info!("material churn {}: {frames_with} of {frames} frames, {modified} added or changed; {who:?}", name.rsplit("::").next().unwrap_or(name));
        for (id, _) in top.iter().take(4) {
            if let Some((e, ..)) = users.iter().find(|u| u.1.id() == *id) {
                churn_users.0.push(e);
            }
        }
    }
    (*since, *frames, *frames_with, *modified) = (0.0, 0, 0, 0);
    by.clear();
}

/// `FC3_GROUND_MAP=<x>,<z>,<half>,<step>,<top>,<secs>` (Bevy, metres;
/// elapsed seconds; several separated by `|`): once each, what stands under
/// a grid round that point, by rays straight down from `top` through the
/// physics the player walks on: a row per line of z, each cell its height
/// (`----` for nothing, `*` after a slope too steep to stand on, `!` where
/// the player's capsule wouldn't fit standing there (a wall, which a ray
/// starting inside it doesn't see); `top` itself where the ray starts inside
/// something).
fn ground_map(time: Res<Time>, mut done: Local<Vec<usize>>, spatial: avian3d::prelude::SpatialQuery, players: Query<Entity, With<crate::player::Player>>) {
    let Ok(maps) = std::env::var("FC3_GROUND_MAP") else { return };
    for (k, map) in maps.split('|').enumerate() {
        let v: Vec<f32> = map.split(',').filter_map(|v| v.trim().parse::<f32>().ok()).collect();
        let [x, z, half, step, top, at] = v[..] else { continue };
        if done.contains(&k) || time.elapsed_secs() < at || step <= 0.0 {
            continue;
        }
        done.push(k);
        ground_map_at(&spatial, &players, x, z, half, step, top);
    }
}

#[allow(clippy::too_many_arguments)]
fn ground_map_at(
    spatial: &avian3d::prelude::SpatialQuery,
    players: &Query<Entity, With<crate::player::Player>>,
    x: f32,
    z: f32,
    half: f32,
    step: f32,
    top: f32,
) {
    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(players.iter());
    let capsule = avian3d::prelude::Collider::capsule(crate::player::CAPSULE_RADIUS, crate::player::CAPSULE_LENGTH);
    let n = (half / step).round() as i32;
    info!("ground map round ({x}, {z}) from {top}, every {step} m, x from {} to {}", x - n as f32 * step, x + n as f32 * step);
    for j in -n..=n {
        let cz = z + j as f32 * step;
        let row: Vec<String> = (-n..=n)
            .map(|i| {
                let from = Vec3::new(x + i as f32 * step, top, cz);
                match spatial.cast_ray(from, Dir3::NEG_Y, 20.0, true, &filter) {
                    Some(h) => {
                        let ground = from.y - h.distance;
                        let stand = from.with_y(ground + crate::player::HALF_HEIGHT + 0.05);
                        let mark = if !spatial.shape_intersections(&capsule, stand, Quat::IDENTITY, &filter).is_empty() {
                            "!"
                        } else if h.normal.y < crate::player::MIN_GROUND_NORMAL_Y {
                            "*"
                        } else {
                            " "
                        };
                        format!("{ground:7.2}{mark}")
                    }
                    None => "   ---- ".into(),
                }
            })
            .collect();
        info!("ground map z {cz:9.2}: {}", row.join(""));
    }
}

/// One-shot crosshair inspection of CPU render triangles, including meshes
/// without physics colliders. The value is elapsed gameplay seconds.
fn view_mesh_debug(time: Res<Time>, mut done: Local<bool>, server: Res<AssetServer>, meshes: Res<Assets<Mesh>>,
    cameras: Query<(&GlobalTransform, &Projection), With<crate::player::PlayerCamera>>,
    parts: Query<(Entity, &Mesh3d, &GlobalTransform, &InheritedVisibility)>,
    owners: Query<(Option<&crate::objects::PlacedId>, Option<&ChildOf>)>,
    kinds: Query<DrawnAs>,
    aabbs: Query<&bevy::camera::primitives::Aabb>) {
    let Some(at) = std::env::var("FC3_VIEW_MESH_DEBUG").ok().and_then(|s| s.parse::<f32>().ok()).filter(|v| v.is_finite()) else { return };
    if *done || time.elapsed_secs() < at { return; }
    let Ok((camera, projection)) = cameras.single() else { return };
    *done = true;
    let origin = camera.translation();
    // (`FC3_VIEW_MESH_DEBUG_AT=<x>,<y>`: through that point of the view
    // instead, -1..1 rightward and upward; GPU-only meshes by their bounds
    // out to 2 km then.)
    let at: Vec<f32> = std::env::var("FC3_VIEW_MESH_DEBUG_AT").unwrap_or_default().split(',').filter_map(|v| v.trim().parse().ok()).collect();
    let (direction, reach) = match at[..] {
        [x, y] => {
            let world_from_clip = camera.to_matrix() * projection.get_clip_from_view().inverse();
            let point = |z: f32| world_from_clip.project_point3(Vec3::new(x, y, z));
            ((point(0.01) - point(1.0)).normalize(), 2000.0)
        }
        _ => (camera.forward().as_vec3(), 10.0),
    };
    let mut hits = Vec::new();
    let mut inspected = 0;
    let mut boxed = Vec::new();
    for (entity, handle, transform, visible) in &parts {
        if !visible.get() { continue; }
        let cpu = meshes.get(&handle.0).filter(|m| m.asset_usage.contains(bevy::asset::RenderAssetUsages::MAIN_WORLD));
        let Some(mesh) = cpu else {
            // (A mesh only the GPU holds: by its bounds, within 10 m.)
            if let Ok(aabb) = aabbs.get(entity) {
                let inverse = transform.affine().inverse();
                let (o, d) = (inverse.transform_point3(origin), inverse.transform_vector3(direction));
                let (lo, hi) = (Vec3::from(aabb.center - aabb.half_extents), Vec3::from(aabb.center + aabb.half_extents));
                let (t1, t2) = ((lo - o) / d, (hi - o) / d);
                let (near, far) = (t1.min(t2).max_element(), t1.max(t2).min_element());
                if near <= far && far >= 0.0 && near < reach {
                    boxed.push((near.max(0.0), entity, server.get_path(handle.0.id()).map(|p| p.to_string())));
                }
            }
            continue;
        };
        if mesh.primitive_topology() != bevy::mesh::PrimitiveTopology::TriangleList { continue; }
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(positions)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION) else { continue };
        inspected += 1;
        let inverse = transform.affine().inverse();
        let o = inverse.transform_point3(origin);
        let d = inverse.transform_vector3(direction);
        if !o.is_finite() || !d.is_finite() { continue; }
        let indices: Vec<usize> = mesh.indices().map(|i| i.iter().collect()).unwrap_or_else(|| (0..positions.len()).collect());
        let mut closest = reach;
        let mut triangle = None;
        for tri in indices.chunks_exact(3) {
            let [a, b, c] = [Vec3::from_array(positions[tri[0]]), Vec3::from_array(positions[tri[1]]), Vec3::from_array(positions[tri[2]])];
            let (e1, e2) = (b - a, c - a);
            let p = d.cross(e2);
            let det = e1.dot(p);
            if det.abs() < 1e-8 { continue; }
            let t = o - a;
            let u = t.dot(p) / det;
            let q = t.cross(e1);
            let v = d.dot(q) / det;
            let distance = e2.dot(q) / det;
            if u >= 0.0 && v >= 0.0 && u + v <= 1.0 && distance >= 0.0 && distance < closest {
                closest = distance;
                triangle = Some([a, b, c]);
            }
        }
        if let Some(triangle) = triangle {
            let mut owner = entity;
            let mut id = None;
            for _ in 0..32 {
                let Ok((placed, parent)) = owners.get(owner) else { break };
                if let Some(placed) = placed { id = Some(placed.0); break; }
                let Some(parent) = parent else { break };
                owner = parent.parent();
            }
            hits.push((closest, entity, id, server.get_path(handle.0.id()).map(|p| p.to_string()), triangle));
        }
    }
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    info!("view mesh inspection: origin {origin:?} direction {direction:?}, {inspected} meshes, {} hits", hits.len());
    for hit in hits.iter().take(12) {
        // (And how each is drawn: its material and its visibility range.)
        let kinds = kinds
            .get(hit.1)
            .map(|(s, o, r, l, t)| {
                let range = r.map(|r| (r.start_margin.clone(), r.end_margin.clone()));
                format!("standard {s} original {o} range {range:?} layers {l:?} at {:?} turned {:?}", t.translation(), t.rotation())
            })
            .unwrap_or_default();
        info!("view mesh inspection: {hit:?} {kinds}");
    }
    boxed.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (near, e, path) in boxed.iter().take(if reach > 10.0 { 40 } else { 12 }) {
        let kinds = kinds.get(*e).map(|(s, o, _, l, t)| format!("standard {s} original {o} layers {l:?} at {:?}", t.translation())).unwrap_or_default();
        info!("view mesh inspection: bounds from {near:.2} m: {e:?} {path:?} {kinds}");
    }
}

/// How a part is drawn, for `view_mesh_debug`.
type DrawnAs<'a> = (
    Has<MeshMaterial3d<StandardMaterial>>,
    Has<MeshMaterial3d<crate::original_shaders::OriginalMaterial>>,
    Option<&'a bevy::camera::visibility::VisibilityRange>,
    Option<&'a bevy::camera::visibility::RenderLayers>,
    &'a GlobalTransform,
);

/// `FC3_HITCH`: every 5 s an ordinary frame's stretches (their middle
/// figures), and for each frame over 25 ms, where the main thread's time went
/// (named stretches of the schedules, the physics loop summed over its
/// steps) and what came in with it: entities spawned (by objects and
/// vegetation), images and meshes added. A frame's length is only known at
/// the next one's start, so each frame's figures are kept until then.
#[derive(Resource, Default)]
struct Hitch {
    /// When the current stretch began, and the stretch.
    mark: Option<(std::time::Instant, usize)>,
    /// Time per stretch this frame (ms).
    spent: [f32; STRETCHES],
    steps: u32,
    /// Avian's own timings, summed over this frame's steps (ms): broad
    /// phase, narrow phase, solver, collider trees.
    avian: [f32; 4],
    /// The physics stage's parts (ms, `PART_NAMES`), and when each began.
    parts: [f32; 4],
    begun: [Option<std::time::Instant>; 4],
}

const STRETCHES: usize = 8;
const STRETCH_NAMES: [&str; STRETCHES] = ["pre", "fixed gameplay", "avian", "fixed after", "update", "transforms", "visibility", "post rest"];

/// Entities each streaming spawner made this frame (for `FC3_HITCH`).
pub static SPAWNED_OBJECTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub static SPAWNED_VEGETATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Ends the current stretch and starts stretch `next`.
fn stretch(next: usize) -> impl FnMut(ResMut<Hitch>) {
    move |mut h: ResMut<Hitch>| end_stretch(&mut h, next)
}

fn end_stretch(h: &mut Hitch, next: usize) {
    let now = std::time::Instant::now();
    if let Some((t, i)) = h.mark {
        h.spent[i] += (now - t).as_secs_f32() * 1000.0;
    }
    h.mark = Some((now, next));
}

/// The physics stage's parts Avian has no timings of (`Hitch::parts`).
const PART_NAMES: [&str; 4] = ["preparing", "of it transforms", "stepping", "writing back"];

fn part_begins(i: usize) -> impl FnMut(ResMut<Hitch>) {
    move |mut h: ResMut<Hitch>| h.begun[i] = Some(std::time::Instant::now())
}

fn part_ends(i: usize) -> impl FnMut(ResMut<Hitch>) {
    move |mut h: ResMut<Hitch>| {
        if let Some(t) = h.begun[i].take() {
            h.parts[i] += t.elapsed().as_secs_f32() * 1000.0;
        }
    }
}

/// (Always on: a freeze tells its stretches too.)
fn add_stretches(app: &mut App) {
    use avian3d::physics_transform::PhysicsTransformSystems;
    use avian3d::schedule::PhysicsSystems;
    use bevy::camera::visibility::VisibilitySystems;
    use bevy::transform::TransformSystems;
    app.init_resource::<Hitch>()
        .add_systems(First, |mut h: ResMut<Hitch>| {
            h.spent = [0.0; STRETCHES];
            h.steps = 0;
            h.avian = [0.0; 4];
            h.parts = [0.0; 4];
            h.mark = Some((std::time::Instant::now(), 0));
        })
        .add_systems(FixedFirst, (stretch(1), |mut h: ResMut<Hitch>| h.steps += 1).chain())
        .add_systems(
            FixedLast,
            |mut h: ResMut<Hitch>,
             collision: Option<Res<avian3d::collision::CollisionDiagnostics>>,
             solver: Option<Res<avian3d::dynamics::solver::SolverDiagnostics>>,
             tree: Option<Res<avian3d::collider_tree::ColliderTreeDiagnostics>>| {
                let ms = |d: std::time::Duration| d.as_secs_f32() * 1000.0;
                if let Some(c) = collision {
                    h.avian[0] += ms(c.broad_phase);
                    h.avian[1] += ms(c.narrow_phase);
                }
                if let Some(s) = solver {
                    h.avian[2] += ms(s.prepare_constraints
                        + s.update_velocity_increments
                        + s.integrate_velocities
                        + s.warm_start
                        + s.solve_constraints
                        + s.integrate_positions
                        + s.relax_velocities
                        + s.apply_restitution
                        + s.finalize
                        + s.store_impulses
                        + s.swept_ccd);
                }
                if let Some(t) = tree {
                    h.avian[3] += ms(t.optimize + t.update);
                }
            },
        )
        .add_systems(FixedPostUpdate, (stretch(2).before(PhysicsSystems::First), stretch(3).after(PhysicsSystems::Last)))
        .add_systems(
            FixedPostUpdate,
            (
                part_begins(0).after(PhysicsSystems::First).before(PhysicsSystems::Prepare),
                part_ends(0).after(PhysicsSystems::Prepare).before(PhysicsSystems::StepSimulation),
                part_begins(1).in_set(PhysicsSystems::Prepare).before(PhysicsTransformSystems::Propagate),
                part_ends(1).in_set(PhysicsSystems::Prepare).after(PhysicsTransformSystems::Propagate).before(PhysicsTransformSystems::TransformToPosition),
                part_begins(2).after(PhysicsSystems::Prepare).before(PhysicsSystems::StepSimulation),
                part_ends(2).after(PhysicsSystems::StepSimulation).before(PhysicsSystems::Writeback),
                part_begins(3).after(PhysicsSystems::StepSimulation).before(PhysicsSystems::Writeback),
                part_ends(3).after(PhysicsSystems::Writeback).before(PhysicsSystems::Last),
            ),
        )
        .add_systems(Update, stretch(4).before(tour))
        .add_systems(
            PostUpdate,
            (
                stretch(5).before(TransformSystems::Propagate),
                stretch(6).after(TransformSystems::Propagate).before(VisibilitySystems::CheckVisibility),
                stretch(7).after(VisibilitySystems::CheckVisibility),
            ),
        );
}

/// A frame this long (s) is a freeze, logged whether or not anyone asked.
const FREEZE: f32 = 1.0;
/// More contacts than this in a freeze, and whose they are is logged too.
const MANY_CONTACTS: usize = 4000;

/// When this frame's work on the main thread began, and how long the last
/// one's took (s), with the pipelines then compiling.
#[derive(Resource, Default)]
struct FrameWork {
    began: Option<std::time::Instant>,
    /// The program's processor time then (s).
    used: Option<f64>,
    /// (And its stretches, if it was long.)
    last: Option<(f32, usize, String)>,
}

/// Always on: a frame over `FREEZE`, and how much of it the main thread was
/// at work (the rest it waited, for the GPU, its driver or the system).
fn log_freezes(
    time: Res<Time<Real>>,
    mut work: ResMut<FrameWork>,
    #[cfg(feature = "original-ui")] loading: Option<Res<crate::original_ui::LoadingUp>>,
    contacts: Option<Res<avian3d::prelude::ContactGraph>>,
    #[allow(clippy::type_complexity)] bodies: Query<(
        Option<&Name>,
        Option<&avian3d::prelude::RigidBody>,
        &avian3d::prelude::ColliderAabb,
        Option<&avian3d::prelude::LinearVelocity>,
        &GlobalTransform,
    )>,
    (colliders, movers): (Query<(&avian3d::prelude::ColliderAabb, &avian3d::prelude::ColliderOf)>, MovingBodies),
) {
    #[cfg(feature = "original-ui")]
    let loading = loading.is_some_and(|l| l.0);
    #[cfg(not(feature = "original-ui"))]
    let loading = false;
    if let Some((worked, compiling, stages)) = work.last.take() {
        if is_freeze(time.delta_secs(), time.elapsed_secs()) {
            let hidden = if loading { ", behind the loading screen" } else { "" };
            warn!("freeze: a frame of {:.1} s, the main thread at work for {worked:.2} s of it, {compiling} pipelines compiling{hidden}", time.delta_secs());
            if !stages.is_empty() {
                warn!("freeze: of that work, {stages}");
                // (Contacts made and let go again within a step aren't in
                // that count, only in how many there were ever room for.
                // One body's bounds over half the island would do it.)
                let most = contacts.as_ref().map_or(0, |c| c.edges.raw_edges().len());
                if most > MANY_CONTACTS {
                    let wide = widest_moving(&colliders, &movers, 3);
                    let (kept, asleep) = contacts.as_ref().map_or((0, 0), |c| (c.edges.all_edge_weights().count(), c.sleeping_pairs().len()));
                    warn!("freeze: {most} contacts at once at the most so far, {kept} in the graph now, {asleep} asleep; the widest moving bodies {wide:.1?}");
                }
            }
            // (Contacts by the thousand: the physics walks a body's one by
            // one for each it lets go. HOY_020 had 27,000, and frames of 20 s.)
            if let Some(contacts) = contacts.filter(|c| c.active_pairs().len() > MANY_CONTACTS) {
                let mut of: std::collections::HashMap<Entity, usize> = std::collections::HashMap::new();
                for pair in contacts.active_pairs() {
                    *of.entry(pair.collider1).or_default() += 1;
                    *of.entry(pair.collider2).or_default() += 1;
                }
                let mut most: Vec<_> = of.into_iter().collect();
                most.sort_by(|a, b| b.1.cmp(&a.1));
                for (e, n) in most.into_iter().take(3) {
                    if let Ok((name, body, aabb, velocity, at)) = bodies.get(e) {
                        warn!(
                            "freeze: {n} of {} contacts are of {e} {name:?} ({body:?}) at {:?}, its bounds {:?} m, its speed {:?}",
                            contacts.active_pairs().len(),
                            at.translation(),
                            aabb.max - aabb.min,
                            velocity.map(|v| v.0)
                        );
                    }
                }
            }
        }
    }
    work.began = Some(std::time::Instant::now());
    work.used = process_time();
}

fn end_frame_work(
    mut work: ResMut<FrameWork>,
    mut hitch: ResMut<Hitch>,
    compiling: Option<Res<crate::pipelines::CompilingPipelines>>,
    contacts: Option<Res<avian3d::prelude::ContactGraph>>,
) {
    let Some(began) = work.began.take() else { return };
    let worked = began.elapsed().as_secs_f32();
    end_stretch(&mut hitch, 0);
    let stages = if worked >= FREEZE {
        let parts: Vec<String> = STRETCH_NAMES.iter().zip(hitch.spent).filter(|(_, t)| *t >= 50.0).map(|(n, t)| format!("{n} {:.2}", t / 1000.0)).collect();
        let [broad, narrow, solver, trees] = hitch.avian.map(|t| t / 1000.0);
        let physics: Vec<String> = PART_NAMES.iter().zip(hitch.parts).map(|(n, t)| format!("{n} {:.2}", t / 1000.0)).collect();
        let used = process_time().zip(work.used).map_or(-1.0, |(now, then)| (now - then) as f32);
        format!(
            "{} s; {} physics steps ({}; broad {broad:.2}, narrow {narrow:.2}, solver {solver:.2}, trees {trees:.2}), {} contacts; the program used {used:.2} s of processor time",
            parts.join(", "),
            hitch.steps,
            physics.join(", "),
            contacts.map_or(0, |c| c.active_pairs().len()),
        )
    } else {
        String::new()
    };
    work.last = Some((worked, compiling.map_or(0, |c| c.count()), stages));
}

/// Processor time all the program's threads have used (s): next to none over
/// a long frame, and it was held up, not at work.
#[cfg(windows)]
fn process_time() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [made, gone, kernel, user] = &mut t;
    // SAFETY: the process's own handle, and four times to write to.
    if unsafe { GetProcessTimes(GetCurrentProcess(), made, gone, kernel, user) } == 0 {
        return None;
    }
    let secs = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1.0e7;
    Some(secs(t[2]) + secs(t[3]))
}

#[cfg(not(windows))]
fn process_time() -> Option<f64> {
    None
}

/// The moving bodies' colliders with the widest bounds, widest first: how
/// wide (m; one that isn't a number counts as endless), whose, and where and
/// how fast that body is. (By collider: a vehicle's hull is a piece of its
/// own, hung on its body.)
type Wide = (f32, String, avian3d::prelude::RigidBody, Option<Vec3>, Vec3);

type MovingBodies<'w, 's> = Query<
    'w,
    's,
    (Option<&'static Name>, &'static avian3d::prelude::RigidBody, Option<&'static avian3d::prelude::LinearVelocity>, &'static GlobalTransform),
>;

fn widest_moving(colliders: &Query<(&avian3d::prelude::ColliderAabb, &avian3d::prelude::ColliderOf)>, bodies: &MovingBodies, most: usize) -> Vec<Wide> {
    let mut wide: Vec<Wide> = colliders
        .iter()
        .filter_map(|(aabb, of)| {
            let (name, body, velocity, at) = bodies.get(of.body).ok().filter(|b| !b.1.is_static())?;
            let width = (aabb.max - aabb.min).max_element();
            let name = name.map_or_else(|| of.body.to_string(), |n| n.to_string());
            Some((if width.is_nan() { f32::INFINITY } else { width }, name, *body, velocity.map(|v| v.0), at.translation()))
        })
        .collect();
    wide.sort_by(|a, b| b.0.total_cmp(&a.0));
    wide.truncate(most);
    wide
}

/// Once a minute, how the physics stands: the most contacts there have been
/// at once, those in the graph now, the moving bodies and the widest of them.
/// (HOY_020's crawl comes after hours, and a freeze's log only once it is
/// there: what grows towards it should show here first.)
fn physics_census(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    contacts: Option<Res<avian3d::prelude::ContactGraph>>,
    colliders: Query<(&avian3d::prelude::ColliderAabb, &avian3d::prelude::ColliderOf)>,
    bodies: MovingBodies,
) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 60.0;
    let Some(contacts) = contacts else { return };
    info!(
        "physics: {} contacts at once at the most so far, {} in the graph, {} asleep; {} moving bodies, the widest {:.1?}",
        contacts.edges.raw_edges().len(),
        contacts.edges.all_edge_weights().count(),
        contacts.sleeping_pairs().len(),
        bodies.iter().filter(|b| !b.1.is_static()).count(),
        widest_moving(&colliders, &bodies, 2),
    );
}

/// (Not as the game starts, its first frames long by nature.)
fn is_freeze(frame: f32, since_start: f32) -> bool {
    frame > FREEZE && since_start > 15.0
}

#[cfg(test)]
mod freeze_tests {
    use super::*;

    #[test]
    fn only_long_frames_once_under_way_are_freezes() {
        assert!(is_freeze(2.6, 60.0));
        assert!(!is_freeze(0.3, 60.0) && !is_freeze(2.6, 5.0));
    }
}

#[derive(Default)]
struct HitchState {
    entities: usize,
    /// The last frame's report.
    last: Option<String>,
    /// Each frame's stretches, and its length (ms), since the last summary.
    frames: Vec<([f32; STRETCHES], f32)>,
}

fn hitch_log(
    time: Res<Time<Real>>,
    mut hitch: ResMut<Hitch>,
    mut state: Local<HitchState>,
    entities: Query<Entity>,
    mut images: MessageReader<AssetEvent<Image>>,
    mut meshes: MessageReader<AssetEvent<Mesh>>,
) {
    // This frame's start-to-start length is the previous frame's.
    if let Some(report) = state.last.take() {
        if time.delta_secs() > 0.025 && time.elapsed_secs() > 15.0 {
            info!("hitch: {:.1} ms frame | {report}", time.delta_secs() * 1000.0);
        }
    }
    end_stretch(&mut hitch, 0);
    let n = entities.iter().count();
    let spawned = n as isize - state.entities as isize;
    state.entities = n;
    let new_images = images.read().filter(|e| matches!(e, AssetEvent::Added { .. })).count();
    let new_meshes = meshes.read().filter(|e| matches!(e, AssetEvent::Added { .. })).count();
    use std::sync::atomic::Ordering::Relaxed;
    let (objects, vegetation) = (SPAWNED_OBJECTS.swap(0, Relaxed), SPAWNED_VEGETATION.swap(0, Relaxed));
    let total: f32 = hitch.spent.iter().sum();
    // (Every 5 s an ordinary frame: the middle figure of each stretch, of
    // their sum and of the frame's length; what the last has over the sum
    // the main thread waited.)
    state.frames.push((hitch.spent, time.delta_secs() * 1000.0));
    if state.frames.iter().map(|f| f.1).sum::<f32>() >= 5000.0 {
        let frames = std::mem::take(&mut state.frames);
        let mid = |of: &dyn Fn(&([f32; STRETCHES], f32)) -> f32| {
            let mut v: Vec<f32> = frames.iter().map(of).collect();
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        let parts: Vec<String> = STRETCH_NAMES.iter().enumerate().map(|(k, n)| format!("{n} {:.1}", mid(&|f| f.0[k]))).collect();
        info!("ordinary frame: {:.1} ms, main thread {:.1} ({}) of {} frames", mid(&|f| f.1), mid(&|f| f.0.iter().sum()), parts.join(", "), frames.len());
    }
    let parts: Vec<String> = STRETCH_NAMES.iter().zip(hitch.spent).filter(|(_, t)| *t >= 1.0).map(|(n, t)| format!("{n} {t:.1}")).collect();
    state.last = Some(format!(
        "main thread {total:.1} ms ({}; {} physics steps: broad {:.1}, narrow {:.1}, solver {:.1}, trees {:.1}) | entities {spawned:+} (objects {objects}, vegetation {vegetation}) | images +{new_images} | meshes +{new_meshes}",
        parts.join(", "),
        hitch.steps,
        hitch.avian[0],
        hitch.avian[1],
        hitch.avian[2],
        hitch.avian[3]
    ));
}

/// Soak test: flies the player along a loop of waypoints over the main
/// islands, logging frame time and entity counts every few seconds, then exits.
#[allow(clippy::too_many_arguments)]
fn tour(
    args: Res<Args>,
    time: Res<Time<Real>>,
    mut state: Local<(f32, f32, u32, f32, f32)>,
    mut players: Query<(&mut Transform, &mut crate::player::Player)>,
    entities: Query<Entity>,
    meshes: Query<(), With<Mesh3d>>,
    npcs: Query<(), With<crate::npc::Npc>>,
    terrain: Res<crate::terrain::TerrainStreamer>,
    mut exit: MessageWriter<AppExit>,
) {
    if args.tour_secs <= 0.0 {
        return;
    }
    // Dunia (x, y) waypoints: north island, the channel, south island, back.
    const ROUTE: [[f32; 2]; 6] = [[40.0, 2060.0], [1500.0, 2400.0], [2900.0, 2900.0], [1200.0, 200.0], [-1600.0, -1400.0], [-300.0, 1700.0]];
    let (elapsed, last_log, frames, worst, accum) = &mut *state;
    let dt = time.delta_secs();
    *elapsed += dt;
    *frames += 1;
    *worst = worst.max(dt);
    *accum += dt;
    let Ok((mut t, mut p)) = players.single_mut() else { return };
    p.noclip = true;
    // Fly at ~60 m/s (FC3_TOUR_SPEED=m/s), 80 m above the terrain-ish altitude band.
    let total = ROUTE.len() as f32;
    let speed = std::env::var("FC3_TOUR_SPEED").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(60.0);
    let progress = (*elapsed * speed) / 1700.0; // waypoint legs are ~1.7 km
    let leg = (progress as usize) % ROUTE.len();
    let f = progress.fract();
    let a = ROUTE[leg];
    let b = ROUTE[(leg + 1) % ROUTE.len()];
    let pos = crate::data::to_bevy([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, 230.0]);
    let dir = crate::data::to_bevy([b[0] - a[0], b[1] - a[1], 0.0]).normalize_or_zero();
    t.translation = pos;
    p.yaw = (-dir.x).atan2(-dir.z);
    p.pitch = -0.35;
    let _ = total;
    if *elapsed - *last_log >= 5.0 {
        let avg = *accum / *frames as f32;
        info!(
            "tour t={:.0}s avg {:.1} ms ({:.0} fps) worst {:.1} ms | entities {} meshes {} npcs {} terrain {}",
            *elapsed,
            avg * 1000.0,
            1.0 / avg.max(1e-6),
            *worst * 1000.0,
            entities.iter().count(),
            meshes.iter().count(),
            npcs.iter().count(),
            terrain.loaded_count()
        );
        *last_log = *elapsed;
        *frames = 0;
        *worst = 0.0;
        *accum = 0.0;
    }
    if *elapsed > args.tour_secs {
        info!("tour complete");
        exit.write(AppExit::Success);
    }
}

/// `FC3_PERF`: logs frame times (average, worst, 99th percentile) and what's
/// about every five seconds, wherever the player is.
fn perf_log(
    time: Res<Time<Real>>,
    mut samples: Local<(Vec<f32>, f32)>,
    entities: Query<Entity>,
    meshes: Query<(), With<Mesh3d>>,
    npcs: Query<(), With<crate::npc::Npc>>,
    rigs: Query<(), With<crate::characters::CharacterRig>>,
    players: Query<&Transform, With<crate::player::Player>>,
    distinct: (
        Query<(&ViewVisibility, &MeshMaterial3d<StandardMaterial>, Has<bevy::light::NotShadowCaster>)>,
        Query<(&ViewVisibility, &MeshMaterial3d<crate::original_shaders::OriginalMaterial>, Has<bevy::light::NotShadowCaster>)>,
        Query<(&ViewVisibility, &MeshMaterial3d<crate::vegetation::FoliageMaterial>, Has<bevy::light::NotShadowCaster>)>,
        Query<(&ViewVisibility, &MeshMaterial3d<crate::cache_assets::TerrainMaterial>, Has<bevy::light::NotShadowCaster>)>,
    ),
    kinds: Query<
        (
            &ViewVisibility,
            Has<MeshMaterial3d<StandardMaterial>>,
            Has<MeshMaterial3d<crate::original_shaders::OriginalMaterial>>,
            Has<MeshMaterial3d<crate::vegetation::FoliageMaterial>>,
            Has<MeshMaterial3d<crate::cache_assets::TerrainMaterial>>,
            Has<MeshMaterial3d<crate::metal::MetalMaterial>>,
            Has<bevy::light::NotShadowCaster>,
        ),
        With<Mesh3d>,
    >,
    bodies: Query<(&avian3d::prelude::RigidBody, Has<avian3d::prelude::Sleeping>)>,
) {
    if std::env::var("FC3_PERF").is_err() {
        return;
    }
    let (frames, since) = &mut *samples;
    frames.push(time.delta_secs());
    *since += time.delta_secs();
    if *since < 5.0 {
        return;
    }
    let mut sorted = std::mem::take(frames);
    sorted.sort_by(|a, b| a.total_cmp(b));
    let avg = sorted.iter().sum::<f32>() / sorted.len().max(1) as f32;
    let p99 = sorted[(sorted.len() as f32 * 0.99) as usize % sorted.len().max(1)];
    info!(
        "perf at {:.0?}: avg {:.1} ms ({:.0} fps) p99 {:.1} ms worst {:.1} ms | entities {} meshes {} npcs {} rigs {}",
        players.single().map(|t| t.translation).unwrap_or_default(),
        avg * 1000.0,
        1.0 / avg.max(1e-6),
        p99 * 1000.0,
        sorted.last().copied().unwrap_or(0.0) * 1000.0,
        entities.iter().count(),
        meshes.iter().count(),
        npcs.iter().count(),
        rigs.iter().count(),
    );
    *since = 0.0;
    // The physics' bodies by kind, and the moving ones asleep.
    let (mut dynamic, mut asleep, mut kinematic, mut fixed) = (0, 0, 0, 0);
    for (body, sleeping) in &bodies {
        match body {
            avian3d::prelude::RigidBody::Dynamic => {
                dynamic += 1;
                asleep += sleeping as u32;
            }
            avian3d::prelude::RigidBody::Kinematic => kinematic += 1,
            avian3d::prelude::RigidBody::Static => fixed += 1,
        }
    }
    info!("perf: bodies {dynamic} dynamic ({asleep} asleep), {kinematic} kinematic, {fixed} static");
    // Meshes by material (all, visible to the camera) and shadow casters.
    let mut counts = [[0u32; 2]; 6];
    let mut casters = 0;
    for (vis, std_m, orig, foliage, terrain, metal, no_shadow) in &kinds {
        let k = [std_m, orig, foliage, terrain, metal].iter().position(|b| *b).unwrap_or(5);
        counts[k][0] += 1;
        counts[k][1] += vis.get() as u32;
        casters += !no_shadow as u32;
    }
    // Distinct materials among visible meshes (and visible shadow casters):
    // each is its own batch in every view unless the material is bindless.
    fn count_distinct<M: Asset>(q: impl Iterator<Item = (bool, AssetId<M>, bool)>) -> [usize; 2] {
        let (mut all, mut casting) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        for (vis, id, no_shadow) in q.filter(|x| x.0) {
            let _ = vis;
            all.insert(id);
            if !no_shadow {
                casting.insert(id);
            }
        }
        [all.len(), casting.len()]
    }
    info!(
        "distinct visible materials (all/casting): standard {:?} original {:?} foliage {:?} terrain {:?}",
        count_distinct(distinct.0.iter().map(|(v, m, n)| (v.get(), m.id(), n))),
        count_distinct(distinct.1.iter().map(|(v, m, n)| (v.get(), m.id(), n))),
        count_distinct(distinct.2.iter().map(|(v, m, n)| (v.get(), m.id(), n))),
        count_distinct(distinct.3.iter().map(|(v, m, n)| (v.get(), m.id(), n))),
    );
    info!(
        "meshes (all/visible): standard {:?} original {:?} foliage {:?} terrain {:?} metal {:?} other {:?}; shadow casters {casters}",
        counts[0], counts[1], counts[2], counts[3], counts[4], counts[5]
    );
}

/// Captures the window to `path` (tests that time their own shots).
pub fn capture(commands: &mut Commands, path: String) {
    info!("capturing screenshot to {path}");
    commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
}

/// Test: `FC3_BURST=<dir>,<seconds>` captures 24 frames 40 ms apart from
/// that long after start (real time): for what lasts a moment, a muzzle's
/// flash (`burst_<n>.png`).
fn burst(time: Res<Time<Real>>, mut taken: Local<usize>, mut commands: Commands) {
    if *taken >= 24 {
        return;
    }
    // (`<dir>,<secs>[,<step>]`: 40 ms apart unless a step is given.)
    let Some((dir, at, step)) = std::env::var("FC3_BURST").ok().and_then(|v| {
        let mut parts = v.split(',');
        let dir = parts.next()?.to_string();
        let at = parts.next()?.trim().parse::<f32>().ok()?;
        Some((dir, at, parts.next().and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(0.04)))
    }) else {
        *taken = 24;
        return;
    };
    if time.elapsed_secs() >= at + *taken as f32 * step {
        capture(&mut commands, format!("{dir}/burst_{}.png", *taken));
        *taken += 1;
    }
}

/// Test: `FC3_CAPTURE_NEAR=x,z,radius,path[|...]` captures the window once
/// when the player first comes within `radius` of each point (Bevy x, z),
/// to look at a place along a scripted walk.
fn capture_near(
    mut points: Local<Option<Vec<(Vec2, f32, String)>>>,
    player: Query<&Transform, With<crate::player::Player>>,
    mut commands: Commands,
) {
    let points = points.get_or_insert_with(|| {
        std::env::var("FC3_CAPTURE_NEAR")
            .unwrap_or_default()
            .split('|')
            .filter_map(|p| {
                let mut it = p.splitn(4, ',');
                let (x, z, r) = (it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?);
                Some((Vec2::new(x, z), r, it.next()?.trim().to_string()))
            })
            .collect()
    });
    let Ok(t) = player.single() else { return };
    let here = Vec2::new(t.translation.x, t.translation.z);
    points.retain(|(at, r, path)| {
        if here.distance(*at) > *r {
            return true;
        }
        info!("capturing {path} near {at}");
        commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path.clone()));
        false
    });
}

/// Waits for streaming to settle, captures the window, then exits.
fn auto_screenshot(
    args: Res<Args>,
    // Real time: the map and pause screens stop virtual time.
    time: Res<Time<Real>>,
    mut taken: Local<bool>,
    mut quit_at: Local<Option<f32>>,
    mut burst_taken: Local<u32>,
    terrain: Res<crate::terrain::TerrainStreamer>,
    objects: Res<crate::objects::ObjectStreamer>,
    vegetation: Res<crate::vegetation::VegStreamer>,
    (heights, compiling): (Res<crate::terrain::Heightfield>, Res<crate::pipelines::CompilingPipelines>),
    player: Query<&crate::player::Player>,
    game_state: Res<State<crate::menu::GameState>>,
    mut commands: Commands,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(path) = args.screenshot.clone() else { return };
    if args.tour_secs > 0.0 {
        return;
    }
    if let Some(t) = *quit_at {
        // FC3_SHOT_BURST=<count>,<every s> (tests): that many more shots
        // after the first, `<stem>_burstN.png`, to see what moves.
        let burst: Vec<f32> = std::env::var("FC3_SHOT_BURST").unwrap_or_default().split(',').filter_map(|v| v.trim().parse().ok()).collect();
        if let [count, every] = burst[..] {
            let n = ((time.elapsed_secs() - (t - 2.0)) / every.max(0.05)) as u32;
            if n >= 1 && n <= count as u32 && *burst_taken < n {
                *burst_taken = n;
                let stem = path.strip_suffix(".png").unwrap_or(&path);
                commands.spawn(Screenshot::primary_window()).observe(save_to_disk(format!("{stem}_burst{n}.png")));
            }
            if time.elapsed_secs() > t - 2.0 + count * every.max(0.05) + 2.0 {
                exit.write(AppExit::Success);
            }
            return;
        }
        if time.elapsed_secs() > t {
            exit.write(AppExit::Success);
        }
        return;
    }
    let spawned = player.single().map(|p| !p.spawning).unwrap_or(true);
    // While converting on first launch, capture the progress screen itself.
    let loading = *game_state.get() == crate::menu::GameState::Loading;
    let settled =
        loading
            || spawned
                && compiling.count() == 0
                && terrain.pending_count() == 0
                && objects.pending_count() == 0
                && vegetation.pending_count() == 0
                && !heights.sectors.is_empty();
    if !*taken && ((settled && time.elapsed_secs() > args.settle) || time.elapsed_secs() > args.settle + 60.0) {
        *taken = true;
        info!("capturing screenshot to {path}");
        commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
        *quit_at = Some(time.elapsed_secs() + 2.0);
    }
}
