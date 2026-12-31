# Physics and collision

Notes on the collision data as this project reads it, and how the world's
static colliders are built from it.

## What collides

* Terrain: a heightfield per sector near the player (a triangle mesh where a
  sector has cave mouths), see `fc3_game::physics`.
* Placed objects, solid vegetation meshes (rocks) and tree trunks: one static
  triangle-mesh collider per model, shared by its instances. The triangles
  come from the game's own collision when the model ships an `.hkx` (below),
  else from the render mesh: its coarsest detail level without alpha-tested,
  undrawn, water or foliage materials.
* Models drawn entirely as foliage, and models whose bounds are under 0.35 m
  in radius, never block, whatever their collision.
* A RealTree, planted or placed (`CRealtreeComponent`), blocks by its trunk
  alone: the trunk's tube (level-0 branches) at the coarsest detail. Its
  branches are walked under or through, and a RealTree bush (by its file
  name) doesn't block at all. Until 2026-10-12 every branch tube collided,
  so low boughs and bushes stopped the player. The converter rewrote the
  RealTree models once (`models/stamp-realtree-trunks.txt`).
* Placed entities with no physics component (only a graphic) never block,
  whatever their model: the engine gives a body only through a component
  such as `CStaticPhysComponent`, `CCompoundPhysComponent` or
  `CRigidPhysComponent` (`world::h::BODY_COMPONENTS`). The converter lists
  them in `collision/intangible.txt` (about 14,000: collectible plants,
  vines, wires, tarps, decals, litter, waterfall planes).
* Models whose `.hkx` surfaces are all the logic material that leaves no
  impact (found by its name in `logicmaterials.lib`) and whose render
  mesh has nothing solid stay walk-through: the medicinal plant pickups, kelp
  and some volumes. Their shapes are cones round the plant's stem that look
  like targets for the use prompt; the file has no flag saying whether a body blocks
  characters (the collision filter info is zero everywhere). The same
  material on models that were solid already (invisible player walls, some
  volumes) keeps them solid.
* Swing doors (`CDoor`, found in the story's entity data): the leaf is
  its own placed entity, hinged at its origin and lying along its model's
  x. Walked into (the player heading at it, within reach of the leaf), it
  swings a quarter turn away from them over about 0.4 s, its collision with
  it, plays its `sndPushDoor` and stays open (`doors.rs`). A script's
  `Door` box locks and unlocks it (`CDoor_Disable`, `CDoor_Enable`). Doors
  moved by cutscenes (the greenhouse's) are other entities, not `CDoor`s.
* `FC3_RENDER_COLLISION=1` ignores the game's collision and builds every
  collider from the render meshes, for comparisons.

The physics engine's collider trees (its bounding volume hierarchies, one per
kind of body) are mended after each step in place
(`physics::collider_tree_optimization`): by default avian mends a clone of
each, and with the island's tens of thousands of colliders streamed in and
out and the story's people about, cloning and mending held every physics
step up 5 to 6 ms (the step itself 7.6 ms a frame, now 2 to 4 ms, at
WIL_040's village). In place, the trees can't be queried during the step;
nothing of ours queries them then. (Mending by reinsertion alone, whatever
moved, was cheaper still from step to step, but a sector's colliders
streamed in at once took one step 0.9 s: avian's own choice, by how much
moved, of reinsertion, a partial rebuild or a full one, is kept.)

## Climbing

The player prototype's `CPawn` `Body` gives the climb, cached in
`characters/body.txt` (`body::Climb`):

* Standing, jump at a ledge `fGroundClimbMinHeight` to
  `fGroundClimbMaxHeight` over the feet (0.25 to 1.78 m) to climb it, or vault
  it when it's low with a drop beyond. A steep face has to be in front,
  between the knees and the head, and a top level enough to stand on
  (normal 0.7 or more) 0.15 m past it, or 0.45 or 0.8 m past a boulder's
  rounded lip. We start at 0.3 m (lower ones are steps). Without the figures
  the reach is 0.5 to 2.3 m.
* Jumping or falling, while pushing on, a ledge from `fJumpClimbMinHeight`
  to `fJumpClimbMaxHeight` off the head (-2 to 0.43 m) is caught and climbed,
  provided it stands `fJumpClimbMinHeightAboveGround` (2 m) over the ground.
  That reaches rocks a standing climb can't, about 3.5 m up from a jump. (We
  also ask for some vertical speed and a ledge over the feet, so landing on
  a slope isn't a catch.)
* Ladders run at `fLadderClimbingSpeed`: 2 m/s with hands on the side, 1.5
  hand over hand (vines and ropes, `CLadder`'s `selLadderType` 1, kept in
  the traversal cache). The slide-down speeds (4 and 3) are kept but not
  used yet. Walking onto a ladder at its top (within a metre of it, at its
  height, heading for it) gets on facing the rungs just under the top, to
  climb down; walking into it at its foot gets on as before.
* Over a ladder's top the climber steps onto the landing beyond it (or back
  on its own side). The landing may stand a little over the top: vine
  ladders up the coastal cliffs end about a metre under the lip they pull
  up over, so the landing is looked for from up to 1.2 m over the top.
* Ledges authored to be climbed: an entity's `CClimbableComponent` (when
  `bCanClimbFromLand` isn't off) lists `Lines`, each a ledge from
  `disVectorLineStart` to `disVectorLineEnd` and a `disVectorAnchor` on the
  side climbed onto, in the entity's own axes. The converter places them in
  the world (`climb` lines in `world/traversal.txt`, kept with the entity's
  mission layer). Jumping at one, facing across it towards its anchor and
  within reach, climbs onto it: standing, up to the head plus
  `fJumpClimbMaxHeight` plus the jump's height (3.5 m); in the air, the jump
  climb's reach. The climber ends on whatever is under the anchor. The lines
  sit on the rock's visible lip, a little outside its collision, so a
  climber pressed to the face may stand just past one. This is what gets
  the player out of the pit below the doctor's cliffs (DOC_020 B40): a
  boulder placed upside down whose top our probes find too steep.

The figures for `fJumpClimbMin/MaxVelocity` (1.65, 5) and
`fClimbWidthNeeded` (0.5 m) aren't used: what speed they bound is unknown.

## Steps

Walking into something low while on the ground, the capsule tries the move
again 0.45 m higher and, if that gets further, settles back down onto what is
there. A contact below the capsule's middle counts as ground when a short ray
just past it finds a walkable face (a threshold's lip). Settling onto the
rounded edge of a lip can still read steep; the step is then kept, though not
as ground, when it ended on something higher than it started (by 2 cm or
more), and the walk carries on over the lip. Before, it was undone, and the
capsule stuck against the second doorway of the doctor's greenhouse in some
runs.

Caught between steep faces, none of them ground, the player fell for good
without going anywhere, and couldn't jump out (one of BAM_040's falling
pieces held him twenty minutes). Touching something and falling, but within
5 cm of one place for 0.5 s, he now stands (`Wedge`), with no landing's hurt.

## A body gone wild

Avian stretches a body's bounds by its speed, with no end to it by default,
and takes a contact out of its graph by following the body's chain of contacts
from the start. In a campaign over an hour old, HOY_020 fell to frames of 10 to
30 s: sampled, the main thread was following such a chain in the narrow phase,
with some 27,000 contacts about. Which body had them isn't known, nor that its
speed was the cause; a fresh game from the same checkpoint doesn't do it. The
stretch now ends at 4 m a step (`MOST_STRETCH`: past 256 m/s, faster than
anything that is a body here). A body at 200 km/s in a row of 3,000 boxes has 3
contacts, where it had 1,438. In a freeze with over 4,000 contacts the log names
the three bodies with the most, with their bounds and speed.

That wasn't all of it: with the limit in, a ninth campaign had two frames of
15 s as JAS_100 ended, 17 minutes in, with fewer than 4,000 contacts. The eighth
had four of 10 to 15 s in its first stretch as well. So a freeze with a second
or more between the start and end of the main thread's frame now logs a second
line: what each stretch of the frame took, Avian's own timings, the contacts,
and the processor time the whole program used (next to none, and it was held
up rather than at work).

What it has shown so far: some are the machine's (the program used half a
second of processor time in six), and some are passing transforms down. One had
1.52 s of a 1.80 s physics stage in that, and 1.22 s more in Bevy's own pass,
with 12.5 s of processor time used. Bevy's workers there try a lock over and
over without giving up their processor (`propagation_worker`), so when the one
with the work is set aside by a busy system the rest spin. Another freeze bears
that out: 6.60 s of a 6.69 s stage in transforms, and 53 s of processor time
used, eight cores' worth, with 82 contacts and nothing else to do. Tried and taken out: having them yield after 64 tries and
sleep 50 us after 256. Transforms took longer in each of three pairs of runs
(1.3-2.1 ms a frame before, 2.5-3.3 after) and long freezes were no fewer.
Spinning 4,096 times and then only yielding, with no sleep, was no better:
transforms were slower in each of four pairs (1.8 ms a frame before, 2.7 after),
and long freezes too few either way (3 and 1) to tell. It is out too.

The transform freezes turned out to be the test runs' own: started from the
tools they run at a priority below normal, so on a busy machine the thread with
the work can wait seconds for its turn. Eight runs like that lost 14.8 s to
transforms in long freezes; eight at normal priority, as a player's game runs,
0.04 s. Frame times are best compared at normal priority. HOY_020's crawl in the
eighth campaign had its thread in the narrow phase, so this doesn't explain it.

The tree is now passed down only before a frame's first physics step; before
its others only the roots that moved are brought up to date, on one thread
(`roots_follow`). What hangs off them follows at the next frame's first step,
and to be drawn; no moving body does. At normal priority the physics stage was
shorter in each of four pairs of runs (4.6 ms to 9.3 on average, two of the
older way's runs being slow all round). `FC3_PROPAGATE_ALL=1` passes the tree
down before every step, to compare.

The crawl came again in the tenth campaign, three hours into a session, 13 s
after HOY_020 began and moved the player across the map. Every frame's 16 steps
took 1.8 s at first and up to 7.8 s minutes later, all in the narrow phase, one
core at work, with 66 to 71 contacts at each frame's end. Sampled, it was in
one short loop. A new session from the same checkpoint went through at once.
Ruled out: a priority below normal (it was at work, not waiting), contacts kept
by the thousand, bodies with swept detection (their stretch has no limit, but
nothing here uses it), and contacts left in the graph with no pair to them (a
test makes, moves, holds, sleeps, switches off and removes bodies for 4,000
steps, and none is left). Still open: contacts made and let go again within a
step, as one body with bounds over half the island would. A freeze now logs the
most contacts held at once, and the widest moving bodies, once that is past
4,000. A long session alone doesn't bring it: the eleventh campaign came to
HOY_020 86 minutes into one and went through with no slow step.
Once a minute the log now has the most contacts held at once so far, those in
the graph and the two widest moving bodies (`camera::physics_census`), to show
what grows before the crawl is there. In good order: 101 to 167 contacts at the
most, and nothing wider than a helicopter's 16.6 m.

The minute's log soon showed a stray: a mission's hang glider falling for good,
90 km down in ten minutes. A mission's vehicle stays as long as its mission,
however far the player goes, while the ground goes with its part of the map.
Left 150 m or more behind, empty, one on land is now held where it last stood
until its ground is there again (`vehicles::hold_left_behind`). Whether such a
body has to do with the crawl isn't known. With that in, the twelfth campaign's
last 100 minutes, HOY_020 among them, had 241 contacts at the most, no body under
the world and no slow step; but most runs had none before it either.

## Few bodies, one thread

A scene has some 70 bodies that move among 20,000 that don't. Avian went over
the 70 in the task pool, for each substep, and handing them out cost more than
the sums. The vendored copy goes over them on one thread. A step of 72 bodies
alone took 0.29 to 0.37 ms (middle figure, five runs) where it took 0.43 to 0.47,
and one in a hundred over 1.0 to 1.4 ms where it was 1.8 to 11. In play the gain
is near the noise: the physics stage was shorter in three pairs of runs of four
(3.3 ms to 4.0 on average), whole frames no shorter.

## Bodies and transforms

Avian copies every body's transform to its position before each step, moved or
not: at the pier, some 19,600 static bodies and 24 that move, two to five
times a frame. `moved_to_position` takes its place (Avian's is turned off by
`PhysicsTransformConfig`) and looks only at those whose transform changed since
the last step, and new ones; a position set directly is left as set, as there.
Over 19,600 still bodies a step's copying takes 0.09 ms, where it took 0.6
(`time_of_each_way`, an ignored test). `FC3_SYNC_ALL=1` goes back to Avian's to
compare. `FC3_SYNC_CHECK=1` looks at every body after each step and names any
Avian's would still have moved: none in 45,440 steps of CIT_020 and JAS_200.

Its walk of the colliders' trees (`propagate_collider_transforms`) also goes
over every one each step, and is left as it is: a profiling build put it at
over 1 ms a frame, but timed by itself over as many still bodies it takes less
than 0.1 ms a step, and what it goes by (`AncestorMarker`) is private to Avian.

## Havok packfiles (`<model stem>.hkx`)

Most world models ship a Havok 2010.2 binary packfile beside the `.xbg`
(`fc3_formats::havok`). Layout: a 16-byte Dunia prefix, then a standard
packfile with 32-bit pointers, little endian:

| Offset | Size | Meaning |
|--------|------|---------|
| 0x00   | 8    | magic `57 E0 E0 57 10 C0 C0 10` |
| 0x10   | 4    | layout rules: pointer size (4), little endian (1), reuse padding, empty base class |
| 0x14   | u32  | section count (three: `__classnames__`, `__types__`, `__data__`) |
| 0x28   | str  | `hk_2010.2.0-r1` |
| 0x40   | 0x30 each | section headers: name[20], then absolute data start and, relative to it, local fixups, global fixups, virtual fixups, exports, imports, end |

Within `__data__`:

* local fixups, 8 bytes `(src, dst)`: pointers to plain data in the section
  (array contents, strings);
* global fixups, 12 bytes `(src, section, dst)`: pointers to objects (child
  shapes, a body's shape, storage objects);
* virtual fixups, 12 bytes `(object, section, class name offset)`: every
  object and its class. The class name offset is into `__classnames__`.

Each table is padded to 16 bytes with `0xFF`; some files end the virtual table
at the section's end without a terminator. Pointer fields hold 0 in the file;
only the fixups say where they point, which is how the layouts below were
found and are checked (an array's data or a child shape must have a fixup, and
the child must be an object of a shape class). An `hkArray` is 12 bytes:
data pointer, size, capacity with flags in the top bits.

### Rigid bodies (`hkpRigidBody`, 0x200 bytes plus name)

| Offset | Meaning |
|--------|---------|
| 0x10   | root shape (global fixup) |
| 0x2C   | collision filter info (zero in model files) |
| 0x78   | name (`hkStringPtr`, local fixup) |
| 0xE8   | motion type (u8): fixed, or one of the dynamic kinds for loose parts |
| 0xF0   | motion state transform: three rotation columns (xyz, w unused), translation at 0x120 |
| 0x130  | swept transform (centre of mass, rotation quaternions), then object radius at 0x190 |

Bodies are placed by the motion state transform (not identity for some loose
and destruction parts). Rotations are stored as columns: reading them as rows
makes noticeably more models disagree with their render bounds.

Body names say what a body is for:

* `HIGH_<name>`: the detailed body shots hit;
* `NAV_<name>`: a simplified shape for building the AI's navigation mesh;
* `STATE01…`, `STATE02_A…` (also `St1`/`St2` tokens): destruction states, the
  first being the intact model;
* anything else: the coarse body characters collide with.

`havok::collision_geometry` takes the coarse bodies, drops navigation bodies
and states after the first (as the render conversion drops later states), and
takes the `HIGH_*` bodies only when a file has no coarse body. Every model file
read so far has a coarse body.

### Shapes

Every shape starts with `hkReferencedObject` (vtable, size and reference
count), user data at 0x08 and the shape type at 0x0C. Convex shapes have their
convex radius at 0x10: the surface is the inner shape grown by that radius.

| Class | Fields |
|-------|--------|
| `hkpMoppBvTreeShape` | 0x14 MOPP code, 0x34 child shape |
| `hkpListShape` | 0x18 array of 16-byte children: shape, filter info, shape size, child count; 0x30 AABB half extents, 0x40 centre |
| `hkpConvexTranslateShape` | 0x18 child, 0x20 translation |
| `hkpConvexTransformShape` | 0x18 child, 0x20 `hkTransform` (columns at 0x20, 0x30, 0x40; translation 0x50) |
| `hkpBoxShape` | 0x20 half extents; the box is half extents plus the convex radius. Some are flat (one extent zero): floor plates |
| `hkpSphereShape` | 0x10 radius |
| `hkpCapsuleShape` | 0x10 radius, 0x20 and 0x30 segment ends (w = radius) |
| `hkpCylinderShape` | 0x10 convex radius, 0x14 cylinder radius, 0x18 base radius factor, 0x20 and 0x30 cap centres (w = full radius), 0x40 and 0x50 perpendicular axes. Centres and radius are stored shrunk by the convex radius: the full cylinder is pushed out by it along the axis and round it |
| `hkpConvexVerticesShape` | 0x20 AABB half extents, 0x30 centre, 0x40 array of `hkFourTransposedPoints` (48 bytes: four x, four y, four z; unused lanes repeat a vertex), 0x4C vertex count, 0x58 array of plane equations (outward normal, w; `n·p + w = 0` on the face, offset outward by the convex radius), 0x64 optional connectivity |
| `hkpConvexVerticesConnectivity` | 0x08 array of u16 vertex indices, 0x14 array of u8 vertices per face |
| `hkpStorageExtendedMeshShape` | see below |

#### Extended mesh shapes

`hkpStorageExtendedMeshShape`: 0x20 an embedded copy of the first triangle
subpart, 0x90 AABB half extents, 0xA0 centre, 0xB4 bits for the subpart index,
0xB8 array of triangle subparts (0x70 bytes each), 0xC4 array of shape
subparts (0x40 bytes each), 0xD0 welding info (u16 per triangle), 0xF0 array
of mesh storage pointers (one per triangle subpart), 0xFC array of shape
storage pointers.

Triangle subpart (pointers are null in the file; the storage has the data):

| Offset | Meaning |
|--------|---------|
| 0x00 | subpart type (u8, 0 = triangles), material index striding type (u8) |
| 0x08 | material index striding (u16), material count (u16) |
| 0x14 | triangle count |
| 0x1C | vertex count |
| 0x24 | vertex striding (16: `hkVector4`) |
| 0x2C | index striding in bytes (u16), index type (u8: 1 = u8, 2 = u16, 3 = u32), flip alternate triangles (u8) |
| 0x30 | extrusion |
| 0x40 | `hkQsTransform`: translation 0x40, rotation quaternion 0x50, scale 0x60 |

Shape subpart: type (1) at 0x00, 0x14 array of convex child shapes, 0x20
rotation quaternion, 0x30 translation.

`hkpStorageExtendedMeshShapeMeshSubpartStorage`: 0x08 vertices
(`hkVector4`), 0x14 u8 indices, 0x20 u16 indices, 0x2C u32 indices, 0x38 u8
material per triangle, 0x44 materials (12 bytes; user data at +8 is the
surface palette entry, see `audio.md`), 0x50 named materials, 0x5C u16
material per triangle. The model files use u16 indices four apart (the fourth
is padding). `...ShapeSubpartStorage` holds only the shape subparts'
materials.

The subpart transforms and shape subpart placements are identity in every
model file, but are applied anyway.

### Not handled

* Shapes the model files don't use (`hkpTransformShape`, plain
  `hkpExtendedMeshShape`, simple mesh shapes and the like) are reported by
  class, not read.
* Rounded edges: boxes grow by the convex radius as boxes; convex-vertices
  shapes keep their vertices (their radius is small).
* Constraints, ragdolls and the surface palette don't affect the geometry.

## Destruction states

About 70 models break: they have nodes `STATE01…` (whole), `STATE02…` and on
(broken), each state's meshes hanging from its node. Examples are rock
bridges, shelters' drapes, fences, cage doors, explosive barrels, propane
tanks, alarm panels and windows, and vehicles' wheels, doors and
windscreens. In the `.hkx`, a broken state's bodies that stay put are fixed
(motion type 5): the remains. The loose pieces' bodies are dynamic (box or
sphere inertia: 3, 2).

* The converter keeps every state's meshes. Each cached part carries its
  state (0 in every state, 1 whole, 2+ broken) and whether it's a loose
  piece (its node's coarse body is dynamic). A loose piece is its own part,
  pivoted on its node. The tags are a `STAT` chunk in the `.fcm`, which
  readers of old files simply lack. Models with states are rewritten once
  (`models/stamp-states.txt`). Broken parts stay out of the render-derived
  collision.
* `havok::broken_collision` takes the last state's fixed bodies and the
  stateless ones, coarse before detailed: `collision/<hash>.broken.col`, with
  `collision/broken.txt` as the index.
* The model loader puts broken parts aside (`ModelLod::broken`, LOD 0 only),
  so everything that spawns models shows them whole without knowing about
  states. Parts that exist only whole are marked `whole_only`.
* `fc3_game::breakables` breaks a placed object. The parts that exist only
  whole go, the remains come (in the placement's own material set), and the
  collider becomes the broken collision (or none). Loose pieces fall as
  dynamic bodies on their vertices' convex hull, pushed out and spun a
  little, and are cleared after 30 s. Broken ids are kept, so an object
  streamed in again comes back broken, without falling twice. A model with
  no broken state just goes.
* What breaks things: a script's `CAPI_Entity.DestroyCompoundObject`, a blast
  whose reach covers the object's middle (half the blast radius plus half
  the object's size), an explosive barrel going up, and a cage door shot
  open. A vehicle's wreck swaps its whole-only parts for all its broken parts
  (burnt wheels, hood), kept on the wreck.
* A vehicle below half its armour smokes, and below a quarter burns, then
  blows up 4.5 s later. These are its archetype's `EngineFire` effects:
  `engine_fire` (smoking), then `engine_fire_burning` (boats have the one),
  for the 4x4, quad, sedan, buggy, cargo truck, zodiac, jetski or patrol
  boat. Each plays from the vehicle's origin, since its emitters place the
  hood's and the cabin's fires themselves, and goes when it blows up. Our
  smoke and flames stand in when an effect isn't cached.
* Fire sets a vehicle alight: once flames (the flamethrower's stream, a
  firebomb, burning ground) have done it a tenth of its armour, it drops to
  the burning share and blows up as any burning vehicle does
  (`vehicles::catch_fire`). It burnt down at the flames' own rate before,
  about 25 s of the flamethrower on WIL_020's drug boat.
* A blast harms what it reaches unsheltered: a ray from it to each target in
  its radius that meets solid geometry first spares it. Neither the target's
  own colliders nor a hull the blast bursts inside count: a vehicle's hull is
  a collider of its own under it, so a rocket bursting on a 4x4 had its own
  hull in the way of its middle and did it no harm, and a vehicle going up,
  its blast inside its hull, harmed nobody, its riders least (JAS_200's boss
  escaping in his 4x4 lived through an RPG and the wreck).
* `FC3_BREAK_TEST=<id>:<secs>` breaks a placed entity that long into a run.

## Survey

`fc3tool hkx-collision [substr]` prints, per model, the bodies taken, shapes by
class, triangle count, and the collision and render bounds (both Bevy space),
with how far the collision reaches past the render box ("over") and how much
of it it leaves out ("short"). `--survey` prints totals and the worst
disagreements (`--worst N`), plus how many models stay non-solid anyway
(foliage, under the size floor).

`fc3tool col-ray <x> <y> <z> <dx> <dy> <dz> [length]` casts a ray (Dunia
coordinates) against the placed models' colliders as converted, and prints
where each model's render-derived mesh and its own collision are hit: handy
for "why did I stop here" and "why did I fall through".

Nearly all models agree with their render bounds to within a few centimetres
to a few tens of centimetres. The disagreements are expected ones: interior
and cave volumes and blockout pieces whose render mesh is a tiny placeholder,
collision-only models, models whose collision also covers a neighbouring
piece that is drawn by another model, and coarse bodies that leave out thin
decorative parts (antennas, rails, debris).

## Cache

* `collision/<hash>.col` (`cache::CachedCollision`, `cache::collision_rel`),
  `<hash>` being `hash_name` of the model path, like `models/<hash>.fcm`:
  the usual header (`FCOL`, cache version), then a `TRIS` chunk: u32 vertex
  count, u32 index count, `f32 ×3` positions in Bevy model space
  (`(x, z, -y)` of the Dunia coordinates, as the model meshes), u32 indices,
  three per triangle; then a `FLAG` chunk, a u32 whose bit 0 says every
  surface in the file's palette is the no-impact material.
* `collision/index.txt` (`cache::COLLISION_INDEX_REL`): the hashes of the
  models that have one, one per line.
* `collision/<hash>.broken.col` and `collision/broken.txt`: the same, for a
  breakable model's broken state.
* `collision/intangible.txt`: placed entities (decimal ids) with no body.

The converter step (`convert_collision`) runs whenever the index is missing
and keeps `.col` files already there, so it fits into an incremental
`fc3convert` run without reconverting models. Delete the `collision` folder
to rebuild it. The game reads the index once; `ModelLoader` then reads a
model's `.col` beside its `.fcm` (static loads only) and `physics` builds the
collider from it. A model without one, or whose file fails to load, keeps the
render-derived mesh stored in its `.fcm`.
