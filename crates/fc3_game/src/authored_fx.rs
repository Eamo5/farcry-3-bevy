//! The game's own particle effects (`particle_effects::AUTHORED_EFFECTS`),
//! played as authored: an entity with [`AuthoredFx`] plays its effect where
//! it stands, each emitter as its definition has it.
//!
//! An emitter takes part in a play by its chance (`ActiveChance`), waits its
//! delay, then emits for its duration (again and again when it loops): a
//! burst at its start (`NbInitPart`, or between `NbInitPartMin` and `...Max`)
//! and a rate
//! (`EmitRateKF`, its value times its ratio curve over the emitter's time,
//! give or take its variant). Each particle is born with its life, speed,
//! size, gravity, angle and spin (each `Init...KF`'s value give or take its
//! variant), heading along the emitter's axis (`RotOffset`, from Dunia's +Y)
//! within its spreads; over its life its speed, size, gravity, spin and alpha
//! follow their `Part...KF` curves and its colour its gradient
//! (`PartColorKF`; one point of it picked at birth with `RandomColor`). Its
//! sheet is the emitter's texture and grid (`FrameCount` by `FrameCountY`),
//! shown at `FramePerSecond` (a random start with `FrameRandomStart`; still
//! without a rate); `BlendType` 1 adds light, `RedAsAlpha` takes brightness
//! as coverage, else the alpha blends. A particle sized unevenly
//! (`UniformSize` 0: sparks) is a streak along its motion on screen. The
//! emitter's HDR multiplier brightens what it adds (compressed: our
//! brightness isn't the engine's), lit sheets (`SHLighting`) darken with the
//! daylight, and the near and far fades (`NearClipping...`,
//! `FarClipping...`) apply. An emitter with a light (`LightActive`) burns a
//! point light, flickering as authored. A heat haze's particles
//! (`DistortionEnabled`) bend the view behind them through their distortion
//! map instead (`particles::HazeMaterial`). A mesh emitter's (`Geometry`:
//! bullet impacts' chips, explosions' debris) are its model, turned at
//! random as they're born, sized by their size.
//!
//! A child emitter (`PartChildEmitUnit`: the trails of sparks the
//! explosions' guide particles leave) emits from each of its parent's
//! particles as an emitter would, its clock the particle's age, heading
//! about the way the particle goes and taking on its speed.
//!
//! Particles are born in the emitter's volume as its `EmitFlag`'s type says
//! (see [`Volume`]): a point, a sphere, a box, a level disc, or a plotted
//! lattice or ring whose points a burst goes round in turn.
//!
//! Curves are Béziers through their keys' handles
//! (`vine_puff::curve`). An emitter's sound plays as its particles are
//! born, as they die, or once as it starts (see [`FxSound`]).

use std::collections::HashMap;

use bevy::image::{ImageAddressMode, ImageFilterMode, ImageLoaderSettings, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy::transform::TransformSystems;
use fc3_formats::particle_effects::{Effect, Emitter};
use fc3_formats::xml::Element;

use crate::particles::{frame_uv, ParticleMaterial, QuadStore, Quads};
use crate::player::PlayerCamera;
pub use fc3_formats::particle_effects::blast;

pub struct AuthoredFxPlugin;

impl Plugin for AuthoredFxPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Library>()
            .init_resource::<BulletImpacts>()
            .add_systems(Update, (fx_test, emit, simulate).chain())
            .add_systems(PostUpdate, draw.before(TransformSystems::Propagate));
    }
}

/// `FC3_AUTHORED_FX=<name>[,<metres>]` (tests): that effect played as an
/// impact's on the ground that far (4 m) before the player, once he has
/// stood a while (the loading screen down); with
/// `FC3_AUTHORED_FX_SHOTS=<dir>`, the screen captured through it.
fn fx_test(
    time: Res<Time>,
    heights: Res<crate::terrain::Heightfield>,
    players: Query<(&Transform, &crate::player::Player)>,
    mut state: Local<(bool, f32, Option<f32>, usize)>,
    mut commands: Commands,
) {
    const WAIT: f32 = 15.0;
    const SHOTS: [f32; 6] = [0.05, 0.2, 0.5, 1.0, 2.0, 4.0];
    let (done, stood, fired, shot) = &mut *state;
    if *done {
        return;
    }
    let Ok(spec) = std::env::var("FC3_AUTHORED_FX") else {
        *done = true;
        return;
    };
    if let Some(at) = *fired {
        let dir = std::env::var("FC3_AUTHORED_FX_SHOTS").ok();
        match (dir, SHOTS.get(*shot)) {
            (Some(dir), Some(&when)) if time.elapsed_secs() - at >= when => {
                crate::camera::capture(&mut commands, format!("{dir}/fx_{when:.2}.png"));
                *shot += 1;
            }
            (Some(_), Some(_)) => {}
            _ => *done = true,
        }
        return;
    }
    let Ok((t, p)) = players.single() else { return };
    *stood = if p.spawning { 0.0 } else { *stood + time.delta_secs() };
    if *stood < WAIT {
        return;
    }
    let (name, far) = spec.split_once(',').map_or((spec.as_str(), 4.0), |(n, m)| (n, m.trim().parse().unwrap_or(4.0)));
    let ahead = Quat::from_rotation_y(p.yaw) * Vec3::NEG_Z * far;
    let mut at = t.translation + ahead - Vec3::Y * crate::player::HALF_HEIGHT;
    at.y = heights.height_at(at).unwrap_or(at.y);
    let name: &'static str = Box::leak(name.to_string().into_boxed_str());
    commands.spawn((Transform::from_translation(at).with_rotation(IMPACT_FRAME), AuthoredFx(name)));
    *fired = Some(time.elapsed_secs());
    info!("authored fx test: {name} at {at:.1?}");
}

/// Whether an authored effect is in the cache (else what would play it
/// does its own way); looked for once.
pub fn available(name: &str) -> bool {
    static SEEN: std::sync::Mutex<Option<HashMap<String, bool>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(HashMap::new);
    if let Some(&known) = seen.get(name) {
        return known;
    }
    let there = fc3_formats::cache::default_cache_root().join(fc3_formats::particle_effects::authored_rel(name)).exists();
    seen.insert(name.to_string(), there);
    there
}

/// Plays an authored effect once where it's asked for, as an impact's
/// (the blasts'): its +Y (Dunia's) along the ground's normal, up. False
/// when it isn't cached, for the caller's own stand-in.
pub fn play(commands: &mut Commands, name: &'static str, at: Vec3) -> bool {
    play_along(commands, name, at, Vec3::Y)
}

/// Plays an authored effect once as an impact on a surface with normal
/// `normal` (its +Y along it). False when it isn't cached.
pub fn play_along(commands: &mut Commands, name: &'static str, at: Vec3, normal: Vec3) -> bool {
    if !available(name) {
        return false;
    }
    commands.spawn((Transform::from_translation(at).with_rotation(surface_turn(normal)), AuthoredFx(name), Once));
    true
}

/// An effect's turn on a surface with normal `normal`, as an impact's: its
/// +Y (Dunia's) along the normal.
pub fn surface_turn(normal: Vec3) -> Quat {
    if normal.y > 0.999 {
        IMPACT_FRAME
    } else {
        Quat::from_rotation_arc(Vec3::NEG_Z, normal.normalize_or(Vec3::Y))
    }
}

/// Plays a weapon's muzzle effect once on its muzzle (`muzzle`, the gun's
/// muzzle node: its -Z down the barrel), moving with it: the effect's frame
/// the muzzle bone's (Dunia's +Z down the barrel, its +Y to the right).
/// False when it isn't cached.
pub fn play_muzzle(commands: &mut Commands, name: &'static str, muzzle: Entity) -> bool {
    if !available(name) {
        return false;
    }
    commands.spawn((Transform::from_rotation(MUZZLE_FRAME), AuthoredFx(name), Once, ChildOf(muzzle)));
    true
}

/// Plays an effect on an entity (a joint) as it stands, for as long as it's
/// kept: despawning what it returns stops it. None when it isn't cached.
pub fn attach(commands: &mut Commands, name: &'static str, parent: Entity) -> Option<Entity> {
    available(name).then(|| commands.spawn((Transform::IDENTITY, AuthoredFx(name), ChildOf(parent))).id())
}

/// Plays an effect on a gun's muzzle for as long as it's kept (a
/// flamethrower's nozzle): despawning what it returns stops it. None when
/// it isn't cached.
pub fn attach_muzzle(commands: &mut Commands, name: &'static str, muzzle: Entity) -> Option<Entity> {
    available(name).then(|| commands.spawn((Transform::from_rotation(MUZZLE_FRAME), AuthoredFx(name), ChildOf(muzzle))).id())
}

/// Plays a weapon's muzzle effect once where a shot leaves a gun that isn't
/// drawn with its own muzzle node (the characters'), heading `forward`, its
/// right level. False when it isn't cached.
pub fn play_muzzle_at(commands: &mut Commands, name: &'static str, at: Vec3, forward: Vec3) -> bool {
    if !available(name) {
        return false;
    }
    commands.spawn((Transform::from_translation(at).with_rotation(muzzle_frame(forward)), AuthoredFx(name), Once));
    true
}

/// A muzzle effect's frame for a shot heading `forward`, its right level:
/// Dunia's +Z down the barrel, its +Y to the right.
pub fn muzzle_frame(forward: Vec3) -> Quat {
    let forward = forward.normalize_or(Vec3::NEG_Z);
    let right = forward.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
    Quat::from_mat3(&Mat3::from_cols(right.cross(forward), forward, -right))
}

/// A muzzle effect's frame in its gun's: Bevy's local +Y (Dunia's +Z) down
/// the barrel (-Z), local -Z (Dunia's +Y) to the right (+X).
const MUZZLE_FRAME: Quat = Quat::from_xyzw(-0.5, -0.5, 0.5, 0.5);

/// An effect's name kept for the program's life (the weapons' are read at
/// load; each is kept once).
pub fn intern(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.iter().find(|n| **n == name) {
        return n;
    }
    let n: &'static str = Box::leak(name.to_string().into_boxed_str());
    names.push(n);
    n
}

/// Its emitters' lights left to others (the world's placed effects: the
/// converter puts their lights among the world's).
#[derive(Component)]
pub struct NoLights;

/// Played once: what loops in it runs its time once (a splash's ring).
#[derive(Component)]
struct Once;

/// The game's bullet impacts (`particle_effects::BULLET_IMPACTS_REL`): each
/// logic material's effect, and by material name.
#[derive(Resource)]
pub struct BulletImpacts {
    by_material: HashMap<u8, &'static str>,
    by_name: HashMap<String, &'static str>,
}

impl FromWorld for BulletImpacts {
    fn from_world(_: &mut World) -> Self {
        let path = fc3_formats::cache::default_cache_root().join(fc3_formats::particle_effects::BULLET_IMPACTS_REL);
        let impacts = std::fs::read_to_string(path).map(|t| fc3_formats::particle_effects::impacts_from_text(&t)).unwrap_or_default();
        let mut by_material = HashMap::new();
        let mut by_name = HashMap::new();
        for i in impacts {
            let effect: &'static str = Box::leak(i.effect.into_boxed_str());
            by_material.insert(i.material, effect);
            by_name.insert(i.name, effect);
        }
        BulletImpacts { by_material, by_name }
    }
}

impl BulletImpacts {
    /// A bullet's impact on what was hit.
    pub fn of(&self, material: crate::surfaces::Material) -> Option<&'static str> {
        use crate::surfaces::Material;
        match material {
            Material::Logic(id) => self.by_material.get(&id).copied().or_else(|| self.named("Base/Default")),
            Material::Flesh => self.named("Base/Flesh_P"),
            Material::Vehicle => self.named("Base/Metal_Vehicle"),
        }
    }

    /// A bullet's impact on a logic material, by name (`Base/Water_P_Deep`).
    pub fn named(&self, material: &str) -> Option<&'static str> {
        self.by_name.get(material).copied()
    }
}

/// An impact effect's frame: its +Y (Dunia's; Bevy's -Z) up.
const IMPACT_FRAME: Quat = Quat::from_xyzw(std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2);

/// Plays an authored effect (by its name) where the entity stands, turned
/// as it is; taken off (or despawned), it stops emitting and what it has
/// emitted lives out. An effect none of whose emitters loop goes when the
/// last has had its time.
#[derive(Component, Clone)]
#[require(Transform, Visibility)]
pub struct AuthoredFx(pub &'static str);

/// An effect's emitters' clocks.
#[derive(Component, Default)]
struct FxClock {
    age: f32,
    carry: Vec<f32>,
    burst: Vec<bool>,
    /// Which emitters take part in this play (by their chance).
    active: Vec<bool>,
    lights: Vec<Option<Entity>>,
    /// Where the effect was last frame, and so how fast it goes (what its
    /// particles take on: `InitExtSpdRatioKF`).
    last: Option<Vec3>,
    velocity: Vec3,
}

/// A light an effect burns.
#[derive(Component)]
struct FxLight;

/// A curve sampled over [0, 1].
#[derive(Clone)]
struct Lut([f32; 33]);

impl Lut {
    fn of(e: &Element, name: &str, fallback: f32) -> Lut {
        let mut v = [fallback; 33];
        for (i, s) in v.iter_mut().enumerate() {
            *s = crate::vine_puff::curve(e, name, i as f32 / 32.0, fallback);
        }
        Lut(v)
    }

    fn at(&self, t: f32) -> f32 {
        let x = t.clamp(0.0, 1.0) * 32.0;
        let i = (x as usize).min(31);
        let f = x - i as f32;
        self.0[i] + (self.0[i + 1] - self.0[i]) * f
    }
}

/// A value given or taken (`ValueKF` and `VariantKF`).
#[derive(Clone, Copy, Default)]
struct Ranged {
    value: f32,
    variant: f32,
}

impl Ranged {
    fn of(e: &Emitter, name: &str) -> Ranged {
        let kf = e.source.child(name);
        let value = kf.and_then(|k| k.child("ValueKF")).and_then(|v| v.f32("Value")).unwrap_or(0.0);
        let variant = kf.and_then(|k| k.child("VariantKF")).and_then(|v| v.f32("Value")).unwrap_or(0.0);
        Ranged { value, variant }
    }

    fn roll(self, rng: &mut crate::weapons::Rng) -> f32 {
        self.value + self.variant * rng.range(-1.0, 1.0)
    }
}

/// What a batch draws: a texture, its grid, how it blends, how soft it is
/// (`Soft`'s `SoftRange`, in cm; 0 hard) and whether it dissolves as it
/// fades (`AlphaDissolve`); or, for heat haze, how it bends the view.
#[derive(Clone, PartialEq, Eq, Hash)]
struct BatchKey {
    texture: String,
    mode: u8,
    soft: u16,
    dissolve: bool,
    haze: Option<HazeKey>,
}

/// A heat haze's distortion map and how it bends the view through it: its
/// scroll a second, its tiling, its strength and blur (`Distortion...`, as
/// bits), and whether its shape is the sheet's red (`RedAsAlpha`).
#[derive(Clone, PartialEq, Eq, Hash)]
struct HazeKey {
    map: String,
    numbers: [u32; 6],
    red: bool,
}

impl HazeKey {
    fn of(e: &Emitter) -> Option<HazeKey> {
        let s = &e.source;
        let f = |n: &str, d: f32| s.f32(n).unwrap_or(d);
        let map = e.texture_of("DistortionTexture")?.ok()?;
        Some(HazeKey {
            map: fc3_formats::cache::texture_rel(&map),
            numbers: [
                f("DistortionSpeedU", 0.0),
                f("DistortionSpeedV", 0.0),
                f("DistortionTilingU", 1.0),
                f("DistortionTilingV", 1.0),
                f("DistortionStrength", 0.0),
                f("DistortionBlurStrength", 0.0),
            ]
            .map(f32::to_bits),
            red: s.f32("RedAsAlpha").is_some_and(|v| v != 0.0),
        })
    }

    /// (`FC3_HAZE_SCALE=<times>`, tests: bent that much more, to be seen.)
    fn material(&self, shape: Handle<Image>, map: Handle<Image>, soft: f32) -> crate::particles::HazeMaterial {
        let n = self.numbers.map(f32::from_bits);
        let scale = std::env::var("FC3_HAZE_SCALE").ok().and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
        crate::particles::HazeMaterial::new(
            shape,
            map,
            Vec4::new(n[0], n[1], n[2], n[3]),
            Vec4::new(n[4] * scale, n[5], soft, if self.red { 1.0 } else { 0.0 }),
        )
    }
}

/// An emitter made ready to play.
struct Compiled {
    batch: Option<BatchKey>,
    /// A mesh emitter's model (cached), its particles shown as it.
    mesh: Option<String>,
    /// Its child emitter (an index among the emitters), emitting from each
    /// of its particles.
    child: Option<usize>,
    frames: [u32; 2],
    fps: Ranged,
    random_start: bool,
    play_once: bool,
    duration: f32,
    delay: f32,
    looping: bool,
    burst: u32,
    /// Its burst drawn between two counts instead (`NbInitPartMin`,
    /// `NbInitPartMax`, when the latter is set).
    burst_range: Option<[u32; 2]>,
    /// The share of the effect's plays it takes part in (`ActiveChance`).
    chance: f32,
    max: usize,
    offset: Vec3,
    /// The emitter's axis (Bevy space, the effect's own frame).
    axis: Quat,
    /// The heading's base angles and spreads (`EmitDir...`, radians).
    axis_angle: f32,
    axis_spread: f32,
    plane_angle: f32,
    plane_spread: f32,
    /// Where particles are born about the emitter (`EmitVol...`), its
    /// shape facing the camera (`ShapeTowardCamera`), and whether they head
    /// out from it (`DirFromVolumeSurface`).
    volume: Volume,
    toward_camera: bool,
    from_surface: bool,
    rate: Ranged,
    rate_ratio: Lut,
    /// How much of the effect's own speed a particle takes on at birth (its
    /// share, over the emitter's time) and keeps over its life.
    ext_speed: Ranged,
    ext_speed_ratio: Lut,
    part_ext_speed: Lut,
    life: Ranged,
    speed: Ranged,
    size: Ranged,
    gravity: Ranged,
    gravity_dir: Vec3,
    local_gravity: bool,
    angle: Ranged,
    spin: Ranged,
    part_speed: Lut,
    part_size: Lut,
    part_length: Lut,
    part_alpha: Lut,
    part_spin: Lut,
    part_gravity: Lut,
    alpha: f32,
    colours: Vec<(f32, Vec3)>,
    random_colour: bool,
    brightness: f32,
    uniform: bool,
    /// Where a sized-unevenly particle's quad hangs from its point (across,
    /// along: `PartSizeOffsetX`, `...Y`, in half its width and length).
    pivot: Vec2,
    /// Its particles move with the effect (`LocalEmitterSpace`: a muzzle's
    /// flames go with the gun).
    local: bool,
    /// Oriented in the effect's frame (`Orientation` 1): one sized evenly
    /// lies in the frame's plane (foam, rings of smoke on the ground, water
    /// ripples), turned by its angle; one sized unevenly that hardly moves
    /// (a flame, a standing wisp) stands along the frame's Z (Dunia's).
    oriented: bool,
    /// Standing upright (`Orientation` 16: the fires' flames, burning
    /// people's, heat haze over them): turned only about the vertical to
    /// face the camera, so it stays standing when seen from above.
    upright: bool,
    /// Standing along its emitter's axis (the way it emits: Dunia's Y
    /// turned by its `RotOffset`), turned only about it to face the camera
    /// (`Orientation` 4: columns of smoke rising from a blast, smoke out of
    /// a bullet hole, sand kicked up by a step, water running down a wall,
    /// a wheel's spray thrown back at its tilt): as `upright`, whose axis
    /// is the world's, and as 8, whose is the particle's heading.
    axial: bool,
    /// Facing along its emitter's axis, standing along the frame's Z
    /// (`Orientation` 131072: blood spurting back along a shot, a boat's
    /// wake turned to lie on the water): fixed, not turned to the view.
    sheet: bool,
    /// Lying in its emitter's plane turned by its `OrientationX`, `Y`, `Z`
    /// (degrees) (`Orientation` 262144: embers on the ground, ripples on a
    /// river, god rays crossed upright): fixed, not turned to the view.
    fixed: bool,
    /// The emitter's frame for these: its whole `RotOffset` (X, then Y,
    /// then Z, the Y about its axis), and a fixed one's `Orientation`.
    basis: Quat,
    /// Fading out as it's seen edge-on (`FadeAngle`, degrees): one lying in
    /// the frame's plane as the view nears the plane, a stretched one as it
    /// nears its heading (sparks coming at the camera).
    fade_angle: f32,
    lit: bool,
    near: Option<(f32, f32)>,
    far: Option<(f32, f32)>,
    /// Shrunk nearing the camera (`CameraScalingDistance`,
    /// `CameraScaling`): from its size that far off to so much of it at the
    /// eye (a flamethrower's flames, fires' smoke, the sea's motes).
    camera_scale: Option<(f32, f32)>,
    light: Option<(Vec3, f32, f32, f32, f32)>,
    /// Its sound (`SoundEffectFile`, the event's id): 21 emitters have one.
    sound: Option<FxSound>,
}

/// An emitter's sound, played where it emits as each particle is born
/// (`SoundEffectOnEveryEmit`: falling dust, lightning's crackle, thunder
/// with each flash), where each dies (`...OnEveryDeath`: the cavern's flying
/// mushrooms coming down), or with neither, once as it starts (a bulb's
/// sparks).
#[derive(Clone, Copy, Debug, PartialEq)]
struct FxSound {
    event: u32,
    on_emit: bool,
    on_death: bool,
}

impl FxSound {
    /// (The file is the event's id in decimal; -1 for none.)
    fn of(file: Option<&str>, on_emit: bool, on_death: bool) -> Option<FxSound> {
        let event = file?.trim().parse::<i64>().ok().filter(|&f| f > 0 && f <= u32::MAX as i64)? as u32;
        Some(FxSound { event, on_emit, on_death })
    }
}

/// The least time (s) between one emitter's sounds in one effect (a
/// repair tool's dust puffs five a second, each authored with it).
const SOUND_GAP: f32 = 0.15;

fn dunia(v: &str) -> Vec3 {
    let p: Vec<f32> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if p.len() == 3 {
        crate::data::to_bevy([p[0], p[1], p[2]])
    } else {
        Vec3::ZERO
    }
}

fn gradient(colours: &[(f32, Vec3)], t: f32) -> Vec3 {
    let Some(first) = colours.first() else { return Vec3::ONE };
    if t <= first.0 {
        return first.1;
    }
    for pair in colours.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if t <= b.0 && b.0 > a.0 {
            return a.1.lerp(b.1, (t - a.0) / (b.0 - a.0));
        }
    }
    colours.last().unwrap().1
}

impl Compiled {
    fn of(e: &Emitter) -> Compiled {
        let s = &e.source;
        let f = |n: &str, d: f32| s.f32(n).unwrap_or(d);
        let on = |n: &str| s.f32(n).is_some_and(|v| v != 0.0);
        // (Dunia's +Y turned by the offset: X first, -90 straight up.)
        let rx = s.attr("RotOffset").and_then(|r| r.split(',').next()).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0);
        let rz = s.attr("RotOffset").and_then(|r| r.split(',').nth(2)).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0);
        let axis = Quat::from_rotation_y(rz.to_radians()) * Quat::from_rotation_x((-rx).to_radians());
        let mode = if s.u32("BlendType") == Some(1) {
            0
        } else if on("RedAsAlpha") {
            2
        } else {
            1
        };
        // (Heat haze bends the view through its map; not drawn as sprites:
        // meshes, and haze without its map. A mesh's `.glm` is exported as
        // its `.xbg`.)
        let haze = if on("DistortionEnabled") { HazeKey::of(e) } else { None };
        let mesh = s
            .attr("Geometry")
            .filter(|g| !g.is_empty())
            .map(|g| fc3_formats::cache::model_rel(&format!("{}.xbg", g.rsplit_once('.').map_or(g, |(stem, _)| stem))));
        let drawn = mesh.is_none() && (haze.is_some() || !on("DistortionEnabled"));
        let soft = if on("Soft") { (s.f32("SoftRange").unwrap_or(0.0).max(0.0) * 100.0).round() as u16 } else { 0 };
        let batch = e.texture_path().ok().filter(|_| drawn && !e.texture.is_empty()).map(|t| BatchKey {
            texture: fc3_formats::cache::texture_rel(&t),
            mode,
            soft,
            dissolve: on("AlphaDissolve") && mode != 0,
            haze,
        });
        // The gradient's points (`Knot`s), else its even samples (`Key`s).
        let gradient = s.child("PartColorKF");
        let mut colours: Vec<(f32, Vec3)> = gradient
            .into_iter()
            .flat_map(|c| &c.children)
            .filter(|k| k.name == "Knot")
            .filter_map(|k| Some((k.f32("Position")?, dunia_colour(k.attr("Color")?)?)))
            .collect();
        if colours.is_empty() {
            let keys: Vec<Vec3> =
                gradient.into_iter().flat_map(|c| &c.children).filter(|k| k.name == "Key").filter_map(|k| dunia_colour(k.attr("Value")?)).collect();
            let last = keys.len().saturating_sub(1).max(1) as f32;
            colours = keys.into_iter().enumerate().map(|(i, c)| (i as f32 / last, c)).collect();
        }
        let initial = s.child("InitColorKF").and_then(|c| c.child("Key")).and_then(|k| k.attr("Value")).and_then(dunia_colour).unwrap_or(Vec3::ONE);
        let colours = if colours.is_empty() { vec![(0.0, initial)] } else { colours.into_iter().map(|(p, c)| (p, c * initial)).collect() };
        let hdr = crate::vine_puff::curve(s, "EmitterHDRMulKF", 0.0, 1.0).max(0.0);
        let rate_ratio = s.child("EmitRateKF").and_then(|k| k.child("ValueKF")).map_or(Lut([1.0; 33]), |v| Lut::of(v, "RatioUI", 1.0));
        let ext_speed_ratio = s.child("InitExtSpdRatioKF").and_then(|k| k.child("ValueKF")).map_or(Lut([1.0; 33]), |v| Lut::of(v, "RatioUI", 1.0));
        Compiled {
            batch,
            mesh,
            child: None,
            frames: e.frames,
            fps: Ranged { value: e.fps, variant: e.fps_variant },
            random_start: on("FrameRandomStart"),
            play_once: on("FramePlayOnce"),
            duration: e.duration.max(0.01),
            delay: e.delay,
            looping: e.looping,
            burst: e.initial_count,
            burst_range: (f("NbInitPartMax", 0.0) >= 1.0).then(|| {
                let hi = f("NbInitPartMax", 0.0) as u32;
                [(f("NbInitPartMin", 0.0) as u32).min(hi), hi]
            }),
            chance: (f("ActiveChance", 100.0) / 100.0).clamp(0.0, 1.0),
            max: (f("StaticSize", 50.0) as usize).clamp(1, 400),
            offset: crate::data::to_bevy(e.offset),
            axis,
            axis_angle: f("EmitDirAxisAngle", 0.0).to_radians(),
            axis_spread: f("EmitDirAxisSpread", 0.0).to_radians(),
            plane_angle: f("EmitDirPlaneAngle", 0.0).to_radians(),
            plane_spread: f("EmitDirPlaneSpread", 0.0).to_radians(),
            volume: Volume::of(
                (f("EmitFlag", 0.0) as u32 >> 3) & 7,
                f("EmitVolRadius", 0.0),
                Vec3::new(f("EmitVolHalfSizeX", 0.0), f("EmitVolHalfSizeY", 0.0), f("EmitVolHalfSizeZ", 0.0)),
                [f("EmitVolPlotTriX", 0.0), f("EmitVolPlotTriY", 0.0), f("EmitVolPlotTriBase", 0.0), f("EmitVolPlotTriRows", 0.0)],
                [f("EmitVolPlotDiscRadius", 0.0), f("EmitVolPlotDiscCount", 0.0)],
            ),
            toward_camera: s.child("EmitFlag").is_some_and(|e| e.bool("ShapeTowardCamera") == Some(true)),
            from_surface: s.child("EmitFlag").is_some_and(|e| e.bool("DirFromVolumeSurface") == Some(true)),
            rate: Ranged::of(e, "EmitRateKF"),
            rate_ratio,
            ext_speed: Ranged::of(e, "InitExtSpdRatioKF"),
            ext_speed_ratio,
            part_ext_speed: Lut::of(s, "PartExtSpdRatioKF", 1.0),
            life: Ranged::of(e, "InitLifeTimeKF"),
            speed: Ranged::of(e, "InitSpeedKF"),
            size: Ranged::of(e, "InitSizeKF"),
            gravity: Ranged::of(e, "InitGravityIntensityKF"),
            gravity_dir: dunia(s.attr("InitGravityDir").unwrap_or("0,0,-1")),
            local_gravity: on("LocalGravity"),
            angle: Ranged::of(e, "InitAnglesYKF"),
            spin: Ranged::of(e, "InitRotSpeedYKF"),
            part_speed: Lut::of(s, "PartSpeedKF", 1.0),
            part_size: Lut::of(s, "PartSizeKF", 1.0),
            part_length: Lut::of(s, "PartSizeZKF", 1.0),
            part_alpha: Lut::of(s, "PartAlphaKF", 1.0),
            part_spin: Lut::of(s, "PartRotSpeedKF", 1.0),
            part_gravity: Lut::of(s, "PartGravityKF", 1.0),
            alpha: crate::vine_puff::curve(s, "InitAlphaKF", 0.0, 1.0).clamp(0.0, 1.0)
                * crate::vine_puff::curve(s, "EmitterAlphaMulKF", 0.0, 1.0).clamp(0.0, 1.0),
            colours,
            random_colour: on("RandomColor"),
            // (Our light isn't the engine's: an HDR multiplier of 100 is
            // a few times as bright here, not a hundred.)
            brightness: 1.0 + hdr.max(1.0).log10() * 1.5,
            uniform: s.f32("UniformSize").is_none_or(|v| v != 0.0),
            pivot: Vec2::new(f("PartSizeOffsetX", 0.0), f("PartSizeOffsetY", 0.0)),
            local: s.child("Flags").is_some_and(|f| f.bool("LocalEmitterSpace") == Some(true)),
            oriented: s.child("Flags").is_some_and(|f| f.bool("Orientation") == Some(true)),
            upright: s.child("Flags").and_then(|f| f.f32("Orientation")) == Some(16.0),
            axial: s.child("Flags").and_then(|f| f.f32("Orientation")) == Some(4.0),
            sheet: s.child("Flags").and_then(|f| f.f32("Orientation")) == Some(131072.0),
            fixed: s.child("Flags").and_then(|f| f.f32("Orientation")) == Some(262144.0),
            basis: {
                // (Dunia's X, Y, Z turned as `axis` is: X the other way, Y
                // about Bevy's -Z, Z about Bevy's Y.)
                let turned = |[x, y, z]: [f32; 3]| {
                    Quat::from_rotation_y(z.to_radians()) * Quat::from_rotation_z(-y.to_radians()) * Quat::from_rotation_x(-x.to_radians())
                };
                let offset: Vec<f32> = s.attr("RotOffset").map(|r| r.split(',').filter_map(|v| v.trim().parse().ok()).collect()).unwrap_or_default();
                let offset = turned([0, 1, 2].map(|i| offset.get(i).copied().unwrap_or(0.0)));
                let fixed = s.child("Flags").and_then(|f| f.f32("Orientation")) == Some(262144.0);
                offset * if fixed { turned(["OrientationX", "OrientationY", "OrientationZ"].map(|n| f(n, 0.0))) } else { Quat::IDENTITY }
            },
            fade_angle: f("FadeAngle", 0.0).clamp(0.0, 90.0),
            lit: on("SHLighting") && mode != 0,
            // (Faded near the camera by its alpha (`NearClippingAlpha`: a
            // flamethrower's fireballs, impacts' smoke); far off by its alpha
            // or its rate, both of which we fade.)
            near: (f("NearClippingAlpha", 0.0) > 0.0).then(|| (f("NearClippingStart", 0.0), f("NearClippingEnd", 0.0))),
            far: (f("FarClippingRate", 0.0) > 0.0 || f("FarClippingAlpha", 0.0) > 0.0).then(|| (f("FarClippingStart", 0.0), f("FarClippingEnd", 0.0))),
            camera_scale: Some((f("CameraScalingDistance", 0.0), f("CameraScaling", 1.0))).filter(|&(d, s)| d > 0.0 && s != 1.0),
            light: on("LightActive").then(|| {
                let colour = dunia_colour(s.attr("LightColor").unwrap_or("1,1,1")).unwrap_or(Vec3::ONE);
                (colour, f("LightIntensity", 1.0), f("LightOuterRadius", 2.0), f("LightFlickeringFrequency", 0.0), f("LightFlickeringAmplitude", 0.0))
            }),
            sound: FxSound::of(s.attr("SoundEffectFile"), on("SoundEffectOnEveryEmit"), on("SoundEffectOnEveryDeath")),
        }
    }
}

/// An emitter's volume (Dunia axes, metres), by the type its `EmitFlag`
/// carries in bits 3..5 (the other bits: 1 heading out from the volume's
/// surface, 2 its boundary, 4 smooth, 256 facing the camera). The volume's
/// sizes are left as they were for every type, so the type picks which
/// count: 0 a point (393 of them keep a radius), 1 a sphere (`EmitVolRadius`:
/// bubbles, chunks, clouds), 2 and 3 a box (`EmitVolHalfSize...`, 3's
/// mostly flat), 4 a level disc (the radius: the "Planar" and "Smoke_Hori"
/// sheets, a ground fire's flames, falling leaves), 5 a box as well, 6 a
/// plotted lattice of rows (`EmitVolPlotTri...`: an explosion's core) and
/// 7 a plotted ring (`EmitVolPlotDisc...`: a grenade's smoke shock wave, its
/// puffs heading out from the ring).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Volume {
    Point,
    Sphere(f32),
    Box(Vec3),
    Disc(f32),
    /// Level rows (the first `base` points, each next one more) `x` apart,
    /// `y` between rows, about the emitter.
    Lattice { x: f32, y: f32, base: u32, rows: u32 },
    /// `count` points evenly round a level circle.
    Ring { radius: f32, count: u32 },
}

/// The plotted volumes' next point, so a burst's particles go round them
/// in turn.
static PLOTTED_NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Volume {
    fn of(kind: u32, radius: f32, half: Vec3, tri: [f32; 4], disc: [f32; 2]) -> Volume {
        let sized = |v: Volume| match v {
            Volume::Sphere(r) | Volume::Disc(r) if r <= 0.0 => Volume::Point,
            Volume::Box(h) if h.max_element() <= 0.0 => Volume::Point,
            v => v,
        };
        match kind {
            0 => Volume::Point,
            1 => sized(Volume::Sphere(radius)),
            4 => sized(Volume::Disc(radius)),
            6 if tri[3] >= 1.0 => Volume::Lattice { x: tri[0], y: tri[1], base: tri[2].max(1.0) as u32, rows: tri[3] as u32 },
            7 if disc[1] >= 1.0 => Volume::Ring { radius: disc[0], count: disc[1] as u32 },
            _ if half.max_element() > 0.0 => Volume::Box(half),
            _ => sized(Volume::Sphere(radius)),
        }
    }

    /// A point in it, Dunia axes, and on its surface for a sphere or a disc
    /// whose particles head out from it.
    fn sample(self, rng: &mut crate::weapons::Rng, surface: bool) -> Vec3 {
        match self {
            Volume::Point => Vec3::ZERO,
            Volume::Sphere(r) => {
                let dir = Vec3::new(rng.range(-1.0, 1.0), rng.range(-1.0, 1.0), rng.range(-1.0, 1.0)).normalize_or(Vec3::Z);
                dir * if surface { r } else { r * rng.f32().cbrt() }
            }
            Volume::Box(h) => Vec3::new(rng.range(-h.x, h.x), rng.range(-h.y, h.y), rng.range(-h.z, h.z)),
            Volume::Disc(r) => {
                let a = rng.range(0.0, std::f32::consts::TAU);
                Vec3::new(a.cos(), a.sin(), 0.0) * if surface { r } else { r * rng.f32().sqrt() }
            }
            Volume::Ring { radius, count } => {
                let i = PLOTTED_NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % count.max(1);
                let a = i as f32 / count.max(1) as f32 * std::f32::consts::TAU;
                Vec3::new(a.cos(), a.sin(), 0.0) * radius
            }
            Volume::Lattice { x, y, base, rows } => {
                let total: u32 = (0..rows).map(|r| base + r).sum();
                let mut i = PLOTTED_NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % total.max(1);
                let mut row = 0;
                while row + 1 < rows && i >= base + row {
                    i -= base + row;
                    row += 1;
                }
                // (Level, as its X and Y name it: stood up, an explosion's
                // core put a fireball 6 m over a grenade.)
                let across = (base + row) as f32;
                Vec3::new((i as f32 - (across - 1.0) * 0.5) * x, (row as f32 - (rows as f32 - 1.0) * 0.5) * y, 0.0)
            }
        }
    }
}

/// An sRGB colour, linear.
fn linear(c: Vec3) -> Vec3 {
    let l = LinearRgba::from(Color::srgb(c.x, c.y, c.z));
    Vec3::new(l.red, l.green, l.blue)
}

fn dunia_colour(v: &str) -> Option<Vec3> {
    let p: Vec<f32> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    (p.len() == 3).then(|| Vec3::new(p[0], p[1], p[2]))
}

/// The effects read so far, their emitters, and the batches drawing them.
#[derive(Resource, Default)]
struct Library {
    effects: HashMap<&'static str, Option<Vec<usize>>>,
    emitters: Vec<Compiled>,
    batches: HashMap<BatchKey, Entity>,
    particles: Vec<Particle>,
    /// Mesh particles' models (by cache path), each with the entities that
    /// show them (as many as have lived at once; hidden when not needed).
    meshes: HashMap<String, (Handle<crate::cache_assets::Fc3Model>, Vec<Entity>)>,
    /// When each effect's emitter last sounded (`SOUND_GAP`).
    sounded: HashMap<(Entity, usize), f32>,
}

impl Library {
    /// An emitter's sound at `at`, unless it sounded just now.
    fn sound(&mut self, owner: Entity, emitter: usize, at: Vec3, now: f32, sfx: &mut MessageWriter<crate::sound::PlaySfx>) {
        let Some(sound) = self.emitters[emitter].sound else { return };
        let last = self.sounded.entry((owner, emitter)).or_insert(f32::MIN);
        if now - *last < SOUND_GAP {
            return;
        }
        *last = now;
        sfx.write(crate::sound::PlaySfx { event: sound.event, at: Some(at), volume: 1.0 });
    }

    fn effect(&mut self, name: &'static str) -> Option<&Vec<usize>> {
        if !self.effects.contains_key(name) {
            let path = fc3_formats::cache::default_cache_root().join(fc3_formats::particle_effects::authored_rel(name));
            let read = std::fs::read_to_string(&path).map_err(anyhow::Error::from).and_then(|x| Effect::parse(&x));
            let ids = match read {
                Ok(effect) => {
                    let mut ids = Vec::new();
                    for e in effect.emitters.iter().filter(|e| e.active) {
                        let id = self.emitters.len();
                        ids.push(id);
                        self.emitters.push(Compiled::of(e));
                        // (Its child emits from its particles, not on the
                        // effect's clock.)
                        if let Some(child) = e.children().into_iter().find(|c| c.active) {
                            self.emitters[id].child = Some(self.emitters.len());
                            self.emitters.push(Compiled::of(&child));
                        }
                    }
                    debug!("authored effect {name}: {} emitters", ids.len());
                    Some(ids)
                }
                Err(e) => {
                    warn!("authored effect {name}: {e:#} (re-run the converter)");
                    None
                }
            };
            self.effects.insert(name, ids);
        }
        self.effects.get(name).and_then(|e| e.as_ref())
    }
}

struct Particle {
    emitter: usize,
    /// The effect that emitted it (each emitter's cap is its own).
    owner: Entity,
    /// For an emitter in its own space, where its effect is (its position,
    /// heading and fall then in the effect's frame), followed while the
    /// effect lasts.
    space: Option<bevy::math::Affine3A>,
    /// Its effect's Z (Dunia's; in the effect's frame for one in its own
    /// space), what an oriented one stands along.
    stand: Vec3,
    /// Its emitter's frame (`Compiled::basis`; in the effect's for one in
    /// its own space).
    basis: Quat,
    pos: Vec3,
    dir: Vec3,
    speed: f32,
    /// The effect's own motion it took on (`InitExtSpdRatioKF`).
    carried: Vec3,
    fall: Vec3,
    gravity: Vec3,
    life: f32,
    age: f32,
    size: f32,
    rot: f32,
    spin: f32,
    /// A mesh particle's turn as it was born (at random).
    turn: Quat,
    colour: Option<Vec3>,
    frame: f32,
    fps: f32,
    /// Its child emitter's count towards its next particle, and whether
    /// its burst has gone.
    child_carry: f32,
    child_burst: bool,
}

/// A particle born of an emitter, in a frame: turned `turn` at `place`
/// (with `space` the effect's whole transform, kept for an emitter in its
/// own space), taking on `carried`.
#[allow(clippy::too_many_arguments)]
fn birth(
    em: &Compiled,
    emitter: usize,
    owner: Entity,
    (turn, place, space): (Quat, Vec3, Option<bevy::math::Affine3A>),
    facing: Mat3,
    carried: Vec3,
    rng: &mut crate::weapons::Rng,
) -> Particle {
    // A heading within the spreads, about the emitter's axis (Dunia +Y,
    // Bevy -Z), or out from its volume.
    let cone = Quat::from_rotation_y(em.axis_angle + rng.range(-1.0, 1.0) * em.axis_spread)
        * Quat::from_rotation_x(em.plane_angle + rng.range(-1.0, 1.0) * em.plane_spread);
    let v = em.volume.sample(rng, em.from_surface);
    let born = if em.toward_camera { facing * v } else { turn * em.axis * Vec3::new(v.x, v.z, -v.y) };
    let dir = if em.from_surface && born.length_squared() > 1e-6 { born.normalize() } else { turn * em.axis * cone * Vec3::NEG_Z };
    let gravity = if em.local_gravity { turn * em.gravity_dir } else { em.gravity_dir } * em.gravity.roll(rng).max(0.0);
    let frames = (em.frames[0] * em.frames[1]).max(1) as f32;
    // (In its own space: kept in the effect's frame.)
    let back = turn.inverse();
    // (Dunia's Z is Bevy's local +Y.)
    let stand = em.axis * Vec3::Y;
    let basis = em.basis;
    let (space, pos, dir, gravity, stand, basis) = match space {
        Some(space) => (Some(space), em.offset + back * born, back * dir, back * gravity, stand, basis),
        None => (None, place + turn * em.offset + born, dir, gravity, turn * stand, turn * basis),
    };
    Particle {
        emitter,
        owner,
        space,
        stand,
        basis,
        pos,
        dir,
        speed: em.speed.roll(rng),
        carried,
        fall: Vec3::ZERO,
        gravity,
        life: em.life.roll(rng).max(0.02),
        age: 0.0,
        size: em.size.roll(rng).max(0.0),
        rot: em.angle.roll(rng).to_radians(),
        spin: em.spin.roll(rng).to_radians(),
        turn: if em.mesh.is_some() {
            let tau = std::f32::consts::TAU;
            Quat::from_euler(EulerRot::YXZ, rng.f32() * tau, rng.f32() * tau, rng.f32() * tau)
        } else {
            Quat::IDENTITY
        },
        colour: em.random_colour.then(|| gradient(&em.colours, rng.f32())),
        frame: if em.random_start { (rng.f32() * frames).floor() } else { 0.0 },
        fps: em.fps.roll(rng).max(0.0),
        child_carry: 0.0,
        child_burst: false,
    }
}

impl Particle {
    /// Where it is in the world (its effect's frame applied, in its own
    /// space).
    fn world_pos(&self) -> Vec3 {
        self.space.map_or(self.pos, |f| f.transform_point3(self.pos))
    }

    fn world_vector(&self, v: Vec3) -> Vec3 {
        self.space.map_or(v, |f| f.transform_vector3(v))
    }
}

/// How many of the particles an emitter owes (`carry`) are let out into
/// `room`. With none to spare one waits its turn, the rest are lost: thrown
/// away, an emitter of one a second that keeps one showed nothing for the
/// next second.
fn due(carry: &mut f32, room: usize) -> u32 {
    let n = ((*carry + 1.0 - DUE).max(0.0) as usize).min(room);
    *carry = (*carry - n as f32).clamp(0.0, 1.0);
    n as u32
}

/// How much of a particle owed counts as one (a whole one, but for the
/// rounding of many small frames).
const DUE: f32 = 0.999;

/// The age a particle owed by the rate starts this frame with, `after` more
/// let out behind it: below nothing, so that with the frame added it is as
/// old as it is late. Aged from the frame's start, one died a little before
/// the next was due, a blink each time.
fn born_at(carry: f32, after: usize, rate: f32, dt: f32) -> f32 {
    ((carry + after as f32) / rate.max(1e-6)).min(dt) - dt
}

/// `FC3_FX_DEBUG`: the time spent releasing and drawing (us), and the frames.
static SPENT: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

struct Spent(usize, std::time::Instant);

impl Drop for Spent {
    fn drop(&mut self) {
        SPENT[self.0].fetch_add(self.1.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

#[allow(clippy::type_complexity)]
fn emit(
    time: Res<Time>,
    mut library: ResMut<Library>,
    mut rng: ResMut<crate::weapons::Rng>,
    mut effects: Query<(Entity, &AuthoredFx, &GlobalTransform, Option<&mut FxClock>, Has<Once>, Has<NoLights>)>,
    mut lights: Query<&mut PointLight, With<FxLight>>,
    cameras: Query<&GlobalTransform, With<PlayerCamera>>,
    mut commands: Commands,
    mut sfx: MessageWriter<crate::sound::PlaySfx>,
) {
    let dt = time.delta_secs();
    if dt <= 0.0 {
        return;
    }
    let _spent = Spent(0, std::time::Instant::now());
    let now = time.elapsed_secs();
    // (Those of effects gone, and long quiet, forgotten.)
    if library.sounded.len() > 64 {
        library.sounded.retain(|_, at| now - *at < 2.0);
    }
    // (Shapes facing the camera: its right, its way back, its up.)
    let facing = cameras.single().map_or(Mat3::IDENTITY, |c| Mat3::from_cols(c.right().as_vec3(), c.back().as_vec3(), c.up().as_vec3()));
    // (Once over the particles for all the effects: those that follow theirs
    // moved with it, and how many each emitter has that outlive this frame.
    // Gone over again for each effect, it took 6 ms in HOY_020's camp.)
    let mut alive: HashMap<(usize, Entity), usize> = HashMap::new();
    {
        let places: HashMap<Entity, bevy::math::Affine3A> = effects.iter().filter(|e| e.3.is_some()).map(|e| (e.0, e.2.affine())).collect();
        for p in library.particles.iter_mut() {
            if p.space.is_some() {
                if let Some(place) = places.get(&p.owner) {
                    p.space = Some(*place);
                }
            }
            if p.age + dt < p.life {
                *alive.entry((p.emitter, p.owner)).or_default() += 1;
            }
        }
    }
    for (entity, fx, at, clock, once, unlit) in &mut effects {
        let Some(ids) = library.effect(fx.0).cloned() else { continue };
        let Some(mut clock) = clock else {
            let active = ids.iter().map(|&id| rng.f32() < library.emitters[id].chance).collect();
            // (Its owner may take it away this same frame: a muzzle flash
            // with the gun put away.)
            commands.entity(entity).try_insert(FxClock {
                carry: vec![0.0; ids.len()],
                burst: vec![false; ids.len()],
                active,
                lights: vec![None; ids.len()],
                last: Some(at.translation()),
                ..default()
            });
            continue;
        };
        clock.age += dt;
        let here = at.translation();
        clock.velocity = clock.last.map_or(Vec3::ZERO, |last| (here - last) / dt);
        clock.last = Some(here);
        // A one-off done: what it emitted lives out on its own.
        let looping = |em: &Compiled| em.looping && !once;
        if ids.iter().enumerate().all(|(k, &id)| {
            let em = &library.emitters[id];
            !clock.active[k] || (!looping(em) && clock.age > em.delay + em.duration)
        }) {
            commands.entity(entity).try_despawn();
            continue;
        }
        let (_, turn, place) = at.to_scale_rotation_translation();
        for (k, &id) in ids.iter().enumerate() {
            if !clock.active[k] {
                continue;
            }
            // (How many of those let out were owed by the rate, and the rate.)
            let late;
            let (spawn, light, started) = {
                let em = &library.emitters[id];
                let t = clock.age - em.delay;
                if t < 0.0 {
                    continue;
                }
                let running = looping(em) || t <= em.duration;
                let phase = if looping(em) { (t % em.duration) / em.duration } else { (t / em.duration).min(1.0) };
                let mut n = 0;
                let started = !clock.burst[k];
                if !clock.burst[k] {
                    clock.burst[k] = true;
                    n += em.burst_range.map_or(em.burst, |[lo, hi]| (lo + (rng.f32() * (hi - lo + 1) as f32) as u32).min(hi));
                }
                let (mut owed, mut rate) = (0, 0.0);
                if running {
                    rate = (em.rate.roll(&mut rng) * em.rate_ratio.at(phase)).max(0.0);
                    clock.carry[k] += rate * dt;
                    if clock.carry[k] >= DUE {
                        // (Those whose life ends this frame make room.)
                        let alive = alive.get(&(id, entity)).copied().unwrap_or(0);
                        owed = due(&mut clock.carry[k], em.max.saturating_sub(alive + n as usize));
                    }
                }
                late = (owed as usize, rate);
                (n + owed, em.light.filter(|_| running), started)
            };
            // Its sound, where it emits: with what it emits now, else as it
            // starts.
            if let Some(sound) = library.emitters[id].sound {
                if (sound.on_emit && spawn > 0) || (started && !sound.on_emit && !sound.on_death) {
                    let from = place + turn * library.emitters[id].offset;
                    library.sound(entity, id, from, now, &mut sfx);
                }
            }
            // The emitter's light (the effect's child: it goes with it),
            // flickering as authored.
            if let Some((colour, intensity, radius, freq, amp)) = light.filter(|_| !unlit) {
                let flicker = 1.0 + amp * (clock.age * freq * std::f32::consts::TAU).sin() * rng.range(0.6, 1.0);
                match clock.lights[k].and_then(|l| lights.get_mut(l).ok()) {
                    Some(mut l) => l.intensity = intensity * LIGHT_SCALE * flicker.max(0.0),
                    None if clock.lights[k].is_none() => {
                        let l = commands
                            .spawn((
                                PointLight {
                                    color: Color::srgb(colour.x, colour.y, colour.z),
                                    intensity: intensity * LIGHT_SCALE,
                                    range: radius * 3.0,
                                    shadow_maps_enabled: false,
                                    ..default()
                                },
                                Transform::from_translation(library.emitters[id].offset),
                                FxLight,
                                ChildOf(entity),
                            ))
                            .id();
                        clock.lights[k] = Some(l);
                    }
                    None => {}
                }
            }
            let em = &library.emitters[id];
            if spawn == 0 || (em.batch.is_none() && em.mesh.is_none() && em.child.is_none()) {
                continue;
            }
            let alive = alive.get(&(id, entity)).copied().unwrap_or(0);
            let room = library.emitters[id].max.saturating_sub(alive);
            let count = (spawn as usize).min(room);
            for i in 0..count {
                let em = &library.emitters[id];
                // (Not in its own space: that follows the effect.)
                let carried = if em.local {
                    Vec3::ZERO
                } else {
                    let phase = ((clock.age - em.delay) / em.duration.max(1e-3)).clamp(0.0, 1.0);
                    clock.velocity * em.ext_speed.roll(&mut rng).max(0.0) * em.ext_speed_ratio.at(phase)
                };
                let mut p = birth(em, id, entity, (turn, place, em.local.then(|| at.affine())), facing, carried, &mut rng);
                let after = count - 1 - i;
                if after < late.0 {
                    p.age = born_at(clock.carry[k], after, late.1, dt);
                }
                library.particles.push(p);
            }
        }
    }
    // Child emitters: each of a parent's particles emits as its emitter
    // would (a burst, then its rate over its time), its clock the
    // particle's age, from where the particle is, heading about the way it
    // goes (the child's +Y, Dunia's) and taking on its speed.
    let mut born = Vec::new();
    {
        let Library { emitters, particles, .. } = &mut *library;
        for p in particles.iter_mut() {
            let Some(cid) = emitters[p.emitter].child else { continue };
            let c = &emitters[cid];
            let t = p.age.max(0.0) - c.delay;
            if t < 0.0 {
                continue;
            }
            let mut n = 0;
            if !p.child_burst {
                p.child_burst = true;
                n += c.burst;
            }
            if c.looping || t <= c.duration {
                let phase = if c.looping { (t % c.duration) / c.duration } else { (t / c.duration).min(1.0) };
                p.child_carry += (c.rate.roll(&mut rng) * c.rate_ratio.at(phase)).max(0.0) * dt;
                while p.child_carry >= 1.0 {
                    p.child_carry -= 1.0;
                    n += 1;
                }
            }
            if n > 0 {
                let em = &emitters[p.emitter];
                let s = (p.age / p.life).clamp(0.0, 1.0);
                let velocity = p.world_vector(p.dir * p.speed * em.part_speed.at(s) + p.carried * em.part_ext_speed.at(s) + p.fall);
                born.push((cid, p.owner, p.world_pos(), velocity, n));
            }
        }
    }
    for (cid, owner, at, velocity, n) in born {
        if library.emitters[cid].sound.is_some_and(|s| s.on_emit) {
            library.sound(owner, cid, at, now, &mut sfx);
        }
        // (As many as its pool holds for each of its parent's.)
        let alive = library.particles.iter().filter(|p| p.emitter == cid && p.owner == owner).count();
        let room = (library.emitters[cid].max * CHILD_POOLS).saturating_sub(alive);
        let turn = Quat::from_rotation_arc(Vec3::NEG_Z, velocity.normalize_or(Vec3::Y));
        for _ in 0..(n as usize).min(room) {
            let c = &library.emitters[cid];
            let carried = velocity * c.ext_speed.roll(&mut rng).max(0.0) * c.ext_speed_ratio.at(0.0);
            let p = birth(c, cid, owner, (turn, at, None), facing, carried, &mut rng);
            library.particles.push(p);
        }
    }
}

/// How many pools (`StaticSize`) of a child emitter's particles may live at
/// once in one effect: each parent particle has its own in the engine, and
/// an effect has a few parents at a time.
const CHILD_POOLS: usize = 8;

/// An authored light's intensity (the engine's units) in ours.
const LIGHT_SCALE: f32 = 2.0e4;

fn simulate(time: Res<Time>, mut library: ResMut<Library>, effects: Query<&AuthoredFx>, mut last: Local<f32>, mut sfx: MessageWriter<crate::sound::PlaySfx>) {
    SPENT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // `FC3_FX_DEBUG`: how many effects play and particles live, and what they
    // take, each 2 s.
    if std::env::var_os("FC3_FX_DEBUG").is_some() && time.elapsed_secs() - *last > 2.0 {
        *last = time.elapsed_secs();
        let mut by: HashMap<&str, usize> = HashMap::new();
        for p in &library.particles {
            *by.entry(library.effects.iter().find(|(_, ids)| ids.as_ref().is_some_and(|i| i.contains(&p.emitter))).map_or("?", |(n, _)| *n)).or_default() += 1;
        }
        let mut top: Vec<_> = by.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1));
        top.truncate(6);
        let [emit, draw, frames] = [0, 1, 2].map(|i| SPENT[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f32);
        let per = |us: f32| us / 1000.0 / frames.max(1.0);
        info!("authored fx: {} playing, {} particles, {:.2} ms a frame releasing, {:.2} drawing, most {:?}", effects.iter().count(), library.particles.len(), per(emit), per(draw), top);
    }
    let dt = time.delta_secs();
    if dt <= 0.0 {
        return;
    }
    let mut died = Vec::new();
    let Library { emitters, particles, .. } = &mut *library;
    particles.retain_mut(|p| {
        p.age += dt;
        if p.age >= p.life {
            // (Its emitter's sound where it dies, the mushrooms' thud.)
            if emitters[p.emitter].sound.is_some_and(|s| s.on_death) {
                died.push((p.owner, p.emitter, p.world_pos()));
            }
            return false;
        }
        let em = &emitters[p.emitter];
        let t = p.age / p.life;
        p.fall += p.gravity * em.part_gravity.at(t) * dt;
        p.pos += (p.dir * p.speed * em.part_speed.at(t) + p.carried * em.part_ext_speed.at(t) + p.fall) * dt;
        p.rot += p.spin * em.part_spin.at(t) * dt;
        true
    });
    let now = time.elapsed_secs();
    for (owner, emitter, at) in died {
        library.sound(owner, emitter, at, now, &mut sfx);
    }
}

fn load_sheet(server: &AssetServer, rel: &str) -> Handle<Image> {
    server
        .load_builder()
        .with_settings(|s: &mut ImageLoaderSettings| {
            s.is_srgb = true;
            s.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
                address_mode_u: ImageAddressMode::ClampToEdge,
                address_mode_v: ImageAddressMode::ClampToEdge,
                mag_filter: ImageFilterMode::Linear,
                min_filter: ImageFilterMode::Linear,
                mipmap_filter: ImageFilterMode::Linear,
                ..default()
            });
        })
        .load(crate::cache_assets::cache_path(rel))
}

/// A heat haze's distortion map: its offsets as they are (not colour), tiled.
fn load_map(server: &AssetServer, rel: &str) -> Handle<Image> {
    server
        .load_builder()
        .with_settings(|s: &mut ImageLoaderSettings| {
            s.is_srgb = false;
            s.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
                address_mode_u: ImageAddressMode::Repeat,
                address_mode_v: ImageAddressMode::Repeat,
                mag_filter: ImageFilterMode::Linear,
                min_filter: ImageFilterMode::Linear,
                mipmap_filter: ImageFilterMode::Linear,
                ..default()
            });
        })
        .load(crate::cache_assets::cache_path(rel))
}

/// How much of its size a particle so far from the camera keeps (its
/// emitter's camera scaling: all of it from that distance on).
fn camera_scale(em: &Compiled, dist: f32) -> f32 {
    em.camera_scale.map_or(1.0, |(d, s)| s + (1.0 - s) * (dist / d).clamp(0.0, 1.0))
}

/// A batch's mesh: its particles as quads round the camera.
#[derive(Component)]
struct FxBatch(BatchKey);

/// One of a mesh particle model's entities.
#[derive(Component)]
struct FxMesh;

#[allow(clippy::too_many_arguments)]
fn draw(
    mut library: ResMut<Library>,
    cameras: Query<&GlobalTransform, With<PlayerCamera>>,
    mut batches: Query<(&FxBatch, &Mesh3d, &mut Transform, &mut Visibility, &mut QuadStore), Without<FxMesh>>,
    (mut shown, models): (Query<(&mut Transform, &mut Visibility), (With<FxMesh>, Without<FxBatch>)>, Res<Assets<crate::cache_assets::Fc3Model>>),
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ParticleMaterial>>,
    mut hazes: ResMut<Assets<crate::particles::HazeMaterial>>,
    mut buffers: ResMut<Assets<bevy::render::storage::ShaderBuffer>>,
    server: Res<AssetServer>,
    mut commands: Commands,
    mut lit: crate::interiors::SpriteLight,
) {
    let Ok(cam) = cameras.single() else { return };
    // Batches for sheets not yet drawn (from their storage buffers: their
    // quads change every frame).
    let wanted: Vec<BatchKey> = library.emitters.iter().filter_map(|e| e.batch.clone()).filter(|k| !library.batches.contains_key(k)).collect();
    for key in wanted {
        if library.batches.contains_key(&key) {
            continue;
        }
        let store = QuadStore::new(&mut buffers);
        let quads = store.buffer.clone();
        let mut batch = commands.spawn((
            FxBatch(key.clone()),
            Mesh3d(meshes.add(store.mesh())),
            store,
            Transform::default(),
            Visibility::Hidden,
            NotShadowCaster,
            NotShadowReceiver,
            bevy::camera::visibility::NoFrustumCulling,
            Name::new("authored fx"),
        ));
        let (shape, soft) = (load_sheet(&server, &key.texture), key.soft as f32 / 100.0);
        match &key.haze {
            Some(haze) => batch.insert(MeshMaterial3d(hazes.add(haze.material(shape, load_map(&server, &haze.map), soft).drawn_from(quads)))),
            None => batch.insert(MeshMaterial3d(materials.add(ParticleMaterial::plain(key.mode as f32, shape).soft(soft).dissolve(key.dissolve).drawn_from(quads)))),
        };
        let e = batch.id();
        library.batches.insert(key, e);
    }
    let _spent = Spent(1, std::time::Instant::now());
    let origin = cam.translation();
    let right = cam.right().as_vec3();
    let up = cam.up().as_vec3();
    let view = cam.forward().as_vec3();
    // (Sorted into their batches once, not looked through for each.)
    let mut sorted: HashMap<&BatchKey, Vec<(&Particle, Vec3)>> = HashMap::new();
    for p in &library.particles {
        if let Some(key) = library.emitters[p.emitter].batch.as_ref() {
            sorted.entry(key).or_default().push((p, p.world_pos()));
        }
    }
    for (batch, mesh, mut tr, mut vis, mut store) in &mut batches {
        tr.translation = origin;
        let mut live = sorted.remove(&batch.0).unwrap_or_default();
        if batch.0.mode != 0 {
            live.sort_by(|a, b| b.1.distance_squared(origin).total_cmp(&a.1.distance_squared(origin)));
        }
        let mut quads = Quads::default();
        for (p, pos) in live {
            let em = &library.emitters[p.emitter];
            let t = (p.age / p.life).clamp(0.0, 1.0);
            let dist = pos.distance(origin);
            let mut alpha = em.alpha * em.part_alpha.at(t).clamp(0.0, 1.0);
            if let Some((a, b)) = em.near {
                alpha *= crate::sky::smoothstep(a, b.max(a + 0.01), dist);
            }
            if let Some((a, b)) = em.far {
                alpha *= 1.0 - crate::sky::smoothstep(a, b.max(a + 0.01), dist);
            }
            if alpha <= 0.002 {
                continue;
            }
            // (Authored as the editor shows them, sRGB: blended so, then
            // made linear, as the sheets are. Taken as linear, a flame's
            // orange had shown as a pale salmon.)
            let colour = linear(p.colour.unwrap_or_else(|| gradient(&em.colours, t)));
            let light = if em.lit { lit.at(pos) } else { Vec3::ONE };
            // (What glows: light added, and brightness as coverage.)
            let colour = colour * light * if batch.0.mode != 1 { em.brightness } else { 1.0 };
            // (A size is the particle's half-extent, its radius.)
            let near = camera_scale(em, dist);
            let half = (p.size * em.part_size.at(t) * near).max(0.005);
            let mut centre = pos - origin;
            // (Edge-on: its plane's normal, or its heading, as the camera sees it.)
            let mut edge: Option<(Vec3, bool)> = None;
            // (Upright: the camera's side, levelled; standing along the
            // emitter's axis, square to it.)
            let axis = if em.axial { p.world_vector(p.basis * Vec3::NEG_Z).normalize_or(Vec3::Y) } else { Vec3::Y };
            let level = (right - axis * right.dot(axis)).normalize_or(view.cross(axis).normalize_or(Vec3::X));
            let (x, y) = if (em.upright || em.axial) && !em.uniform {
                // Its width across and its length up, hung from its point by
                // its pivot.
                edge = Some((axis, false));
                let (width, length) = (half.max(0.003), (p.size * em.part_length.at(t) * near).max(0.003));
                centre += level * (width * em.pivot.x) + axis * (length * em.pivot.y);
                (level * width, axis * length)
            } else if em.upright || em.axial {
                let (s, c) = p.rot.sin_cos();
                (level * (c * half) + axis * (s * half), axis * (c * half) - level * (s * half))
            } else if em.fixed || em.sheet {
                // Fixed in its emitter's frame: its width along the frame's
                // X; its height (or length) along the frame's Y (Dunia's,
                // lying in the plane) or Z (Dunia's, facing along the
                // axis); turned by its own angle, hung from its point by its
                // pivot.
                let a = p.world_vector(p.basis * Vec3::X).normalize_or(right);
                let b = p.world_vector(p.basis * if em.fixed { Vec3::NEG_Z } else { Vec3::Y }).normalize_or(up);
                edge = Some((a.cross(b), true));
                let (width, length) = if em.uniform { (half, half) } else { (half.max(0.003), (p.size * em.part_length.at(t) * near).max(0.003)) };
                let (s, c) = p.rot.sin_cos();
                let (x, y) = (a * c + b * s, b * c - a * s);
                centre += x * (width * em.pivot.x) + y * (length * em.pivot.y);
                (x * width, y * length)
            } else if !em.uniform {
                // Sized unevenly (sparks, streaks of smoke): its width
                // across and its length (`PartSizeZKF`) along its heading as
                // seen, hung from its point by its pivot.
                let vel = p.world_vector(p.dir * p.speed * em.part_speed.at(t) + p.fall);
                let heading = if em.oriented && vel.length_squared() < 0.25 {
                    p.world_vector(p.stand)
                } else if vel.length_squared() > 1e-4 {
                    vel
                } else {
                    p.world_vector(p.dir)
                };
                edge = Some((heading, false));
                let along = (heading - view * heading.dot(view)).normalize_or(up);
                let side = view.cross(along).normalize_or(right);
                let (width, length) = (half.max(0.003), (p.size * em.part_length.at(t) * near).max(0.003));
                centre += side * (width * em.pivot.x) + along * (length * em.pivot.y);
                (side * width, along * length)
            } else if em.oriented {
                // Lying in the effect's plane, turned by its angle.
                let normal = p.world_vector(p.stand).normalize_or(Vec3::Y);
                edge = Some((normal, true));
                let a = normal.any_orthonormal_vector();
                let b = normal.cross(a);
                let (s, c) = p.rot.sin_cos();
                (a * (c * half) + b * (s * half), b * (c * half) - a * (s * half))
            } else {
                let (s, c) = p.rot.sin_cos();
                (right * (c * half) + up * (s * half), up * (c * half) - right * (s * half))
            };
            let n = (em.frames[0] * em.frames[1]).max(1);
            let frame = if n <= 1 {
                0
            } else if p.fps <= 0.0 {
                p.frame as u32 % n
            } else if em.play_once {
                ((p.frame + p.age * p.fps) as u32).min(n - 1)
            } else {
                (p.frame + p.age * p.fps) as u32 % n
            };
            // (Faded as it's seen edge-on: the angle between the line of
            // sight and its plane, or its heading.)
            if let Some((axis, plane)) = edge.filter(|_| em.fade_angle > 0.0) {
                let sight = centre.normalize_or(view);
                let cos = sight.dot(axis.normalize_or(Vec3::Y)).abs().min(1.0);
                let angle = if plane { cos.asin() } else { cos.acos() }.to_degrees();
                alpha *= crate::sky::smoothstep(0.0, em.fade_angle, angle);
                if alpha <= 0.002 {
                    continue;
                }
            }
            quads.push(centre, x, y, frame_uv(frame, em.frames[0].max(1), em.frames[1].max(1)), -view, colour.extend(alpha));
        }
        let empty = quads.is_empty();
        let want = if empty { Visibility::Hidden } else { Visibility::Inherited };
        if *vis != want {
            *vis = want;
        }
        if !empty {
            quads.upload(&mut store, &mesh.0, &mut meshes, &mut buffers);
        }
    }
    // Mesh particles: their model where each is, turned as it was born and
    // sized by its size (a model a metre or so in radius), while it has a size
    // and isn't beyond its far fade.
    let mut places: HashMap<String, Vec<Transform>> = HashMap::new();
    for p in &library.particles {
        let em = &library.emitters[p.emitter];
        let Some(model) = &em.mesh else { continue };
        let pos = p.world_pos();
        let scale = p.size * em.part_size.at((p.age / p.life).clamp(0.0, 1.0)) * camera_scale(em, pos.distance(origin));
        if scale <= 0.002 || em.far.is_some_and(|(_, end)| pos.distance(origin) > end) {
            continue;
        }
        let up = p.world_vector(Vec3::Y).normalize_or(Vec3::Y);
        let rotation = Quat::from_axis_angle(up, p.rot) * p.turn;
        places.entry(model.clone()).or_default().push(Transform { translation: pos, rotation, scale: Vec3::splat(scale) });
    }
    for (model, (_, pool)) in &library.meshes {
        if !places.contains_key(model) {
            for e in pool {
                if let Ok((_, mut vis)) = shown.get_mut(*e) {
                    *vis = Visibility::Hidden;
                }
            }
        }
    }
    for (model, list) in places {
        let (handle, pool) = library.meshes.entry(model.clone()).or_insert_with(|| (server.load(crate::cache_assets::cache_path(&model)), Vec::new()));
        let Some(lod) = models.get(&*handle).and_then(|m| m.lods.first()) else { continue };
        while pool.len() < list.len() {
            let e = commands.spawn((FxMesh, Transform::default(), Visibility::Hidden, Name::new("authored fx mesh"))).id();
            for part in &lod.parts {
                commands.spawn((Mesh3d(part.mesh.clone()), MeshMaterial3d(part.material.clone()), NotShadowCaster, ChildOf(e)));
            }
            pool.push(e);
        }
        for (i, e) in pool.iter().enumerate() {
            match (list.get(i), shown.get_mut(*e)) {
                (Some(place), Ok((mut t, mut vis))) => {
                    *t = *place;
                    *vis = Visibility::Inherited;
                }
                (Some(place), Err(_)) => {
                    commands.entity(*e).try_insert((*place, Visibility::Inherited));
                }
                (None, Ok((_, mut vis))) => *vis = Visibility::Hidden,
                (None, Err(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An emitter's sound is its event's id in decimal; -1 is none.
    #[test]
    fn emitter_sounds_are_events_by_id() {
        assert_eq!(FxSound::of(Some("865769"), true, false), Some(FxSound { event: 0x000d_35e9, on_emit: true, on_death: false }));
        assert_eq!(FxSound::of(Some("-1"), true, false), None);
        assert_eq!(FxSound::of(None, false, true), None);
        assert_eq!(FxSound::of(Some(""), false, false), None);
    }

    /// The volume's type picks which of its sizes count; plotted rings and
    /// lattices go round their points in turn.
    /// One a second, each living a second, one kept: always one showing,
    /// however the frames fall.
    #[test]
    fn a_lone_particle_is_replaced_as_it_dies() {
        let (mut carry, mut age, mut gaps) = (0.0f32, None::<f32>, 0);
        for i in 0..2000 {
            let dt = [0.016, 0.031, 0.007, 0.094, 0.022][i % 5];
            let burst = usize::from(i == 0);
            carry += dt;
            let alive = usize::from(age.is_some_and(|a| a + dt < 1.0));
            let owed = due(&mut carry, 1usize.saturating_sub(alive + burst));
            age = age.map(|a| a + dt).filter(|a| *a < 1.0);
            if burst > 0 || owed > 0 {
                assert!(age.is_none(), "two at once");
                age = Some(dt + if owed > 0 { born_at(carry, 0, 1.0, dt) } else { 0.0 });
            }
            gaps += u32::from(age.is_none());
        }
        assert_eq!(gaps, 0, "frames with nothing showing");
        // A full pool holds one back, and no more.
        let mut carry = 5.4;
        assert_eq!(due(&mut carry, 2), 2);
        assert_eq!(carry, 1.0);
        assert_eq!(due(&mut carry, 0), 0);
        assert_eq!(due(&mut carry, 3), 1);
    }

    #[test]
    fn emitter_volumes_follow_their_type() {
        let none = Vec3::ZERO;
        assert_eq!(Volume::of(0, 2.5, none, [0.0; 4], [0.0; 2]), Volume::Point);
        assert_eq!(Volume::of(1, 2.0, none, [0.0; 4], [0.0; 2]), Volume::Sphere(2.0));
        assert_eq!(Volume::of(4, 2.5, none, [0.0; 4], [0.0; 2]), Volume::Disc(2.5));
        assert_eq!(Volume::of(2, 0.0, Vec3::splat(0.5), [0.0; 4], [0.0; 2]), Volume::Box(Vec3::splat(0.5)));
        assert_eq!(Volume::of(7, 5.0, none, [0.0; 4], [0.5, 20.0]), Volume::Ring { radius: 0.5, count: 20 });
        assert_eq!(Volume::of(6, 0.0, none, [1.0, 3.0, 1.0, 3.0], [0.0; 2]), Volume::Lattice { x: 1.0, y: 3.0, base: 1, rows: 3 });
        let mut rng = crate::weapons::Rng::seeded(7);
        // (A disc is level: Dunia's Z, up, stays 0.)
        for _ in 0..20 {
            let p = Volume::Disc(2.0).sample(&mut rng, false);
            assert!(p.z == 0.0 && p.truncate().length() <= 2.0 + 1e-4);
        }
        // (A ring's points all lie on it, four of them a quarter turn apart.)
        let ring = Volume::Ring { radius: 1.5, count: 4 };
        let points: Vec<Vec3> = (0..4).map(|_| ring.sample(&mut rng, true)).collect();
        for p in &points {
            assert!((p.length() - 1.5).abs() < 1e-4);
        }
        assert!((points[0].dot(points[1])).abs() < 1e-3);
        // (A lattice's rows lie level, 3 m apart about it, each one point
        // wider.)
        let lattice = Volume::Lattice { x: 1.0, y: 3.0, base: 1, rows: 3 };
        let points: Vec<Vec3> = (0..6).map(|_| lattice.sample(&mut rng, false)).collect();
        assert!(points.iter().all(|p| p.z == 0.0));
        let rows: std::collections::BTreeSet<i32> = points.iter().map(|p| p.y.round() as i32).collect();
        assert_eq!(rows.into_iter().collect::<Vec<_>>(), [-3, 0, 3]);
    }
}
