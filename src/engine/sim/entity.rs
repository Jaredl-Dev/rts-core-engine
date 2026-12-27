//! Sim entities (props, units, projectiles, ...).
//!
//! Storage is a sparse set: entities live packed in a dense `Vec` kept sorted
//! by id, and `slot[id]` gives each entity's dense index (O(1) lookup).
//! Ids are allocated monotonically and never reused, so a stale id finds an
//! empty slot rather than a newer entity (FAF keys Lua tables by entity id).
//! Freed entities are dropped by [`EntityWorld::compact`] once per tick
//! with an order-preserving `retain`, so iteration is always in id order on
//! every machine, with no sorting needed.
//!
//! Destroying is moho's three steps (MohoEngine.dll, static):
//! 1. `Destroy` ([`EntityWorld::destroy`]; `Entity::Destroy` 0x1025e420) only
//!    sets the destroy-queued flag (`destroyed`; `BeenDestroyed` reads it,
//!    0x102746d0) and queues the entity on the sim's destroy queue (`Sim`
//!    +0xa58). Systems skip it from then on.
//! 2. At the end of the beat the queue is drained in order
//!    ([`EntityWorld::next_destroyed`]; `Sim::AdvanceBeat` 0x103194a1): each
//!    entity's `OnDestroy` runs while it is still attached, then it is detached
//!    ([`EntityWorld::detach_destroyed`]). Destroys made meanwhile join the
//!    same drain, so `OnDestroy` never nests.
//! 3. The object is freed after the beat (`Sim::Sync` -> `EntityDB::Purge`
//!    0x10268270, deleting what `OnDestroy` marked ready, +0x1ba): `gone`
//!    ([`EntityWorld::free`]), which `IsDestroyed` reads. Compaction removes
//!    only freed entities.
//!
//! Hot / cold split: [`Entity`] holds only what per-tick systems and spatial
//! queries scan (id, kind, army, destroyed, build fraction, transform,
//! health, attachment) and is kept small (a test caps its size). Everything
//! else is behind `cold`, and unit-only state behind `unit`. Destroyed
//! entities stay flagged, so scripts can still query them (from `OnDestroy`
//! too), until compaction. Lua never sees this layout: script objects carry
//! `_c_object = EntityHandle(id)` and every native method looks the id up.
//! Why not an ECS: docs/architecture/sim.md, "Entity storage".

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::engine::assets::scm::Skeleton;
use crate::engine::sim::category::CategorySet;
use crate::engine::sim::intel::IntelMap;

use crate::engine::api::blueprints::BlueprintKind;
use crate::engine::sim::math::{Fx, FxQuat, FxVec3};
use crate::engine::sim::spatial::{CellRect, ReachIndex, SpatialGrid};

pub type EntityId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EntityKind {
    Prop,
    Unit,
    Projectile,
    /// Blueprint-less shield bubble (`_c_CreateShield`).
    Shield,
    /// Plain blueprint-less script entity (`_c_CreateEntity`).
    Script,
}

/// This entity rides on `parent` (`AttachBoneTo` / `AttachTo`): `self_bone`
/// is kept on `parent_bone` (`None` = entity origin, [`CENTRE_BONE`] = half
/// the parent's height above it), shifted by
/// `EntityCold::parent_offset` in the parent's frame (`SetParentOffset`;
/// cold, since only attached entities read it).
/// Parent bone -1 (`AttachBoneTo(-1, owner, -1)`, `AttachTo(owner, -1)`):
/// half the parent's `SizeY` above its origin, not the origin. FAF's shield
/// bubbles hang there: `ueb4202` (`SizeY` 2.5, `CollisionOffsetY` -0.25,
/// `ShieldVerticalOffset` -3) took every impact exactly 13 from origin +
/// (0, -1.75, 0), `uel0307` (`SizeY` 0.5) from (0, -2.75, 0)
/// (`probe_wpn_shield` `geo.*`): the collision offset plays no part, and an
/// origin-based bubble sat `SizeY/2` low.
pub const CENTRE_BONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Attachment {
    pub parent: EntityId,
    pub parent_bone: Option<u32>,
    pub self_bone: Option<u32>,
}

/// Script-set collision volume (`SetCollisionShape`), offsets relative to
/// the entity origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CollisionShape {
    /// Collides with nothing.
    None,
    Sphere { center: FxVec3, radius: Fx },
    /// `half` = half-extents per axis.
    Box { center: FxVec3, half: FxVec3 },
}

/// The edge of moho's rect-query cells (`GetUnitsInRect`,
/// `GetReclaimablesInRect`).
const QUERY_CELL: i32 = 4;
/// How far past a query's cells a box centre may lie and still reach them.
const CELL_QUERY_MARGIN: Fx = Fx::const_from_int(16);

/// XZ distance squared from (cx, cz), saturating.
fn xz_dist2(p: FxVec3, cx: Fx, cz: Fx) -> Fx {
    let (dx, dz) = (p.x - cx, p.z - cz);
    dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
}

fn query_cell(v: Fx) -> i32 {
    (v / Fx::from_num(QUERY_CELL)).floor().to_num::<i32>()
}

/// The last cell moho's rect lookup can address on an axis.
const LAST_QUERY_CELL: i32 = 0xffff;

/// The cells a query rectangle covers on one axis, first and last: moho
/// truncates both ends to whole units, starts at the cell holding `lo` and
/// ends before the cell `hi` rounds up into, at least one cell
/// (MohoEngine.dll 0x100e8c80). So a rect ending on a cell's first unit
/// (x 420 or 420.5) leaves that cell out: `Rect(360, 590, 420, 620)` lists
/// nothing whose box starts at x 424 or z 620 (dev/probes probe_reclaimrect).
fn query_span(lo: Fx, hi: Fx) -> (i32, i32) {
    let whole = |v: Fx| v.round_to_zero().to_num::<i32>();
    let first = whole(lo).div_euclid(QUERY_CELL).clamp(0, LAST_QUERY_CELL);
    let end = (whole(hi) + QUERY_CELL - 1).div_euclid(QUERY_CELL);
    let width = (end - first).clamp(1, LAST_QUERY_CELL - first);
    (first, first + width - 1)
}

/// The world bounds of the query cells under a rectangle.
fn cell_bounds(min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> (Fx, Fx, Fx, Fx) {
    let ((x0, x1), (z0, z1)) = (query_span(min_x, max_x), query_span(min_z, max_z));
    let c = |cell: i32| Fx::from_num(cell * QUERY_CELL);
    (c(x0), c(z0), c(x1 + 1), c(z1 + 1))
}

/// `e`'s footprint on the ground as centre and half extents: the world
/// bounds of its collision box turned by its orientation (or of its
/// sphere; a point without one). Seton's Clutch's tree groups, 10.7 long
/// and turned every way, are listed by where they reach once turned
/// (dev/probes probe_reclaimrect).
fn ground_bounds(e: &Entity) -> (Fx, Fx, Fx, Fx) {
    let (p, q) = (e.position, e.orientation);
    match e.collision_shape() {
        CollisionShape::Box { center, half } => {
            let c = p + q.rotate(center);
            let axes = [FxVec3 { x: half.x, y: Fx::ZERO, z: Fx::ZERO }, FxVec3 { x: Fx::ZERO, y: half.y, z: Fx::ZERO }, FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: half.z }];
            let (mut hx, mut hz) = (Fx::ZERO, Fx::ZERO);
            for a in axes {
                let r = q.rotate(a);
                hx += r.x.abs();
                hz += r.z.abs();
            }
            (c.x, c.z, hx, hz)
        }
        CollisionShape::Sphere { center, radius } => {
            let c = p + q.rotate(center);
            (c.x, c.z, radius, radius)
        }
        CollisionShape::None => (p.x, p.z, Fx::ZERO, Fx::ZERO),
    }
}

/// Whether `e`'s box ([`ground_bounds`]) touches a query cell the
/// rectangle covers ([`query_span`]), box edges inclusive. The real game
/// lists an object in every 4x4 cell its box touches and a rect returns
/// everything in the cells it overlaps, with no exact test after: a tank half a unit long at z 336.5 shows in rects
/// over z 332..340, a wall at 880 in 876..884 (dev/probes probe_re2_build
/// RECT).
fn touches_cells(e: &Entity, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> bool {
    touches_cells_with(e, min_x, min_z, max_x, max_z, false)
}

/// [`touches_cells`] with a prop's box: its top edges (max x, max z) are
/// open, so a 3-wide rock at x 18.5 (17..20) isn't in the cell past x 20,
/// while one at 18.6 is (dev/probes probe_entsinrect `edge`).
fn prop_touches_cells(e: &Entity, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> bool {
    touches_cells_with(e, min_x, min_z, max_x, max_z, true)
}

fn touches_cells_with(e: &Entity, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, open_top: bool) -> bool {
    let (cx, cz, hx, hz) = ground_bounds(e);
    let top = |hi: Fx, lo: Fx| if open_top && hi > lo { query_cell(hi - Fx::from_bits(1)) } else { query_cell(hi) };
    let overlaps = |lo: Fx, hi: Fx, qlo: Fx, qhi: Fx| {
        let (first, last) = query_span(qlo, qhi);
        query_cell(lo) <= last && first <= top(hi, lo)
    };
    overlaps(cx - hx, cx + hx, min_x, max_x) && overlaps(cz - hz, cz + hz, min_z, max_z)
}

/// When an army group sees an entity's mesh (`SetVizTo*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VisionMode {
    Never,
    Always,
    /// Only while covered by that army's intel.
    Intel,
}

impl VisionMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Never" => Some(Self::Never),
            "Always" => Some(Self::Always),
            "Intel" => Some(Self::Intel),
            _ => None,
        }
    }
}

/// Per-relationship mesh visibility of an entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VizModes {
    pub focus: VisionMode,
    pub allies: VisionMode,
    pub enemies: VisionMode,
    pub neutrals: VisionMode,
}

impl VizModes {
    /// No one ever sees the mesh: every relationship is `Never` (FAF's
    /// shield collider that falls with a dying plane hides itself so).
    pub fn hidden_from_all(&self) -> bool {
        [self.focus, self.allies, self.enemies, self.neutrals].iter().all(|&m| m == VisionMode::Never)
    }
}

impl Default for VizModes {
    fn default() -> Self {
        Self {
            focus: VisionMode::Always,
            allies: VisionMode::Always,
            enemies: VisionMode::Intel,
            neutrals: VisionMode::Intel,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReclaimValues {
    pub time_multiplier: Fx,
    pub mass: Fx,
    pub energy: Fx,
}

/// One entity. The struct is split by access pattern: hot fields (what the
/// per-tick systems and spatial queries scan) are inline in the dense array;
/// cold data (mostly read by Lua methods, one entity at a time) sits behind
/// `cold`, and unit-only state behind `unit`. Keep this part small: every
/// byte here is dragged through the cache by every system pass.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Entity {
    pub id: EntityId,
    pub kind: EntityKind,
    pub army: Option<u32>,
    /// `Destroy` has been called (moho's destroy-queued flag, which
    /// `BeenDestroyed` reads): systems skip the entity from here on.
    pub destroyed: bool,
    /// Its `OnDestroy` has run and the beat is over: moho has freed the object
    /// (`IsDestroyed` is true), and compaction may drop the record.
    pub gone: bool,
    /// Index of the blueprint in the category domain (cached at spawn so
    /// category filters are a bit test, not a string lookup).
    pub category_index: Option<u32>,
    /// Build progress 0..1 (`GetFractionComplete`); spawned complete.
    pub fraction_complete: Fx,
    /// Private: moves go through [`EntityWorld::set_position`] /
    /// [`EntityWorld::set_transform`] so the spatial grid stays in sync.
    position: FxVec3,
    pub orientation: FxQuat,
    /// Spatial grid cell, `NOT_INDEXED` for entities the grid doesn't track.
    grid_cell: u32,
    pub health: Fx,
    pub max_health: Fx,
    /// Scanned by `destroy` and (later) the attachment-follow system.
    pub attachment: Option<Attachment>,
    /// Unit-only state (`Some` for `EntityKind::Unit`).
    pub unit: Option<Box<UnitData>>,
    pub cold: Box<EntityCold>,
}

/// Per-entity data that no per-tick system scans.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EntityCold {
    pub blueprint_kind: BlueprintKind,
    pub blueprint_id: String,
    pub reclaim: ReclaimValues,
    /// LOD0 mesh skeleton (shared per mesh).
    #[serde(skip)]
    pub skeleton: Option<Arc<Skeleton>>,
    /// Hidden mesh bones (presentation; consumed by the renderer).
    pub hidden_bones: BTreeSet<u32>,
    /// Bones drawn where another entity (bone) is (`AttachBoneToEntityBone`:
    /// death debris): (own bone, other entity, its bone). Presentation.
    pub bone_links: Vec<(u32, EntityId, Option<u32>)>,
    /// Bones held in a pose copied from another entity (`TryCopyPose`: a
    /// wreck keeps its unit's death pose): (bone, mesh-space position before
    /// `scale`, rotation), by bone; only bones away from rest.
    #[serde(default)]
    pub copied_pose: Vec<(u32, (FxVec3, FxQuat))>,
    pub intel: IntelMap,
    /// Mesh scale (`Display.UniformScale`).
    pub scale: Fx,
    pub viz: VizModes,
    /// Overrides `base_collision` when `Some` (`SetCollisionShape`); set it
    /// through [`EntityWorld::set_collision_override`].
    pub collision: Option<CollisionShape>,
    /// Collision volume from the blueprint (unit `Size*`/`CollisionOffset*`).
    pub base_collision: CollisionShape,
    /// Per-axis mesh draw scale: the blueprint `scale` at spawn, replaced by
    /// `SetScale` / `SetDrawScale` (FAF scales a generic wreck prop to its
    /// unit this way). Render-only: bone positions use `scale`.
    pub draw_scale: FxVec3,
    /// Offset from the attach point in the parent's frame (`SetParentOffset`).
    pub parent_offset: FxVec3,
    /// Attached, it faces as its parent bone does (transport cargo), not as
    /// the parent does ([`EntityWorld::set_bone_facing`]).
    #[serde(default)]
    pub bone_facing: bool,
    /// Mesh blueprint replacing the blueprint's own (`SetMesh`), e.g. wrecks.
    pub mesh_override: Option<String>,
    /// What the renderer draws (`api::mesh::MeshRegistry` index of the
    /// current mesh blueprint); render-only.
    pub render_mesh: Option<u32>,
    /// A projectile's strategic-view icon (`sim::projectile::ProjectileIcons`
    /// index); render-only.
    pub strategic_icon: Option<u32>,
    /// `Kill` has run (its `OnKilled` fires once).
    pub killed: bool,
    /// Tree props (`/lua/proptree.lua`) that units knock over.
    pub tree: Option<Tree>,
    /// Texture scroller (tank treads; `sim::scroller`). Presentation.
    pub scroller: Option<crate::engine::sim::scroller::Scroller>,
}

/// A tree prop's script class, and whether a unit has hit it yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tree {
    /// `Tree`: `OnCollision(unit, nx, ny, nz, depth)`, then it falls.
    Single,
    /// `TreeGroup`: `OnCollision(unit, vector)`, then it breaks up.
    Group,
    /// Already told.
    Hit,
}

/// Movement multipliers set by scripts (layer changes, buffs, ...); all
/// default to 1 and scale the blueprint `Physics` values.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MotionMults {
    pub speed: Fx,
    pub accel: Fx,
    pub turn: Fx,
}

impl Default for MotionMults {
    fn default() -> Self {
        Self { speed: Fx::ONE, accel: Fx::ONE, turn: Fx::ONE }
    }
}

/// One quad of `Physics.RaisedPlatforms`: its four corners as (x, z,
/// height), top left, top right, bottom left, bottom right.
pub type RaisedQuad = [[Fx; 3]; 4];

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnitData {
    /// Overcharge auto-fire paused (UI state synced via `SetOverchargePaused`).
    pub overcharge_paused: bool,
    /// Resource flows per second (fixed-point).
    pub consumption_energy: Fx,
    pub consumption_mass: Fx,
    pub production_energy: Fx,
    pub production_mass: Fx,
    /// Production runs (`SetProductionActive`).
    pub production_active: bool,
    /// Consumption runs (`SetConsumptionActive`).
    pub consumption_active: bool,
    /// 0 = return fire, 1 = hold fire, 2 = hold ground (`SetFireState`).
    pub fire_state: i32,
    /// Unit statistics (`SetStat` / `GetStat`); values pass through untouched.
    pub stats: BTreeMap<String, f64>,
    pub capturable: bool,
    /// Missile silo ammo (`GiveNukeSiloAmmo` / `GiveTacticalSiloAmmo`).
    pub nuke_ammo: u32,
    pub tactical_ammo: u32,
    /// Blocks (economy ticks) of progress for the next missile to start
    /// with (`GiveNukeSiloAmmo(n, true)` while none is in progress).
    pub silo_blocks: u32,
    /// Categories this unit may not build (`Unit:AddBuildRestriction`).
    pub build_restrictions: Option<CategorySet>,
    /// Player-visible name (`SetCustomName`).
    pub custom_name: Option<String>,
    pub motion: MotionMults,
    /// Shield bar fill, 0..1 (`SetShieldRatio`).
    pub shield_ratio: Fx,
    /// It has a shield bar: FAF sets the ratio as the shield is made.
    pub has_shield: bool,
    /// Toggle bits (`SetScriptBit`), bit n = `RULEUTC_*` toggle n.
    pub script_bits: u16,
    /// Strategic icon drawn under the unit's own (`SetStrategicUnderlay`,
    /// the campaign's objective markers); empty: none.
    pub strategic_underlay: String,
    /// Entity this unit is working on or projecting (`SetFocusEntity`).
    pub focus: Option<EntityId>,
    /// Storage this unit adds to its army (blueprint `Economy.Storage*`).
    pub storage_mass: Fx,
    pub storage_energy: Fx,
    /// Fraction of its request served last tick (`GetResourceConsumed`).
    pub resource_consumed: Fx,
    /// `Economy.NaturalProducer` (commanders, SACUs, pods): its production
    /// isn't scaled down when its own consumption is short.
    pub natural_producer: bool,
    /// Moho unit states (`SetBusy`, `SetUnitState`, ...).
    pub states: crate::engine::sim::unit_state::UnitStates,
    /// Current layer (`GetCurrentLayer`, `OnLayerChange`).
    pub layer: crate::engine::sim::layer::Layer,
    /// Can be reclaimed (`SetReclaimable`); `None` = not set by script.
    pub reclaimable: Option<bool>,
    /// What this unit adds to the AI threat map, per threat type.
    pub threat: crate::engine::sim::threat::ThreatLevels,
    /// Unit-cap cost (blueprint `General.CapCost`, default 1).
    pub cap_cost: Fx,
    /// Blueprint motion limits and live motion (`sim::movement`).
    pub motion_params: crate::engine::sim::movement::MotionParams,
    pub motion_state: crate::engine::sim::movement::MotionState,
    /// Submarines: how far under the water surface it is (0 surfaced,
    /// `Elevation` submerged; moho's motion +0x5c), and the layer it's
    /// diving or surfacing to (moho's target layer, motion +0x74, while it's
    /// `MovingDown` / `MovingUp`). Kept out of `motion_state`, which movement
    /// copies for every moving unit each tick.
    pub depth: crate::engine::sim::math::Fx,
    pub dive: Option<crate::engine::sim::layer::Layer>,
    /// Submarines: the smoothed world-space lean (x / z) of the up axis
    /// that pitches the hull bow first while diving and surfacing (moho's
    /// motion +0x68, `movement::dive_tilt`); eases back to zero after.
    pub dive_tilt: (crate::engine::sim::math::Fx, crate::engine::sim::math::Fx),
    /// A ground unit (land, amphibious, hover) stands on the ground as
    /// `movement::snap_to_ground` puts it. False when it's made, while it's
    /// carried, and when the ground under it changes (`FlattenMapRect`):
    /// the next movement pass after it's finished stands it there (the real
    /// game's do the tick after: a construction stays level at its centre's
    /// height until then, dev/probes/maps/probe_fatboy).
    pub on_ground: bool,
    /// How close a builder must get to a build site (`Economy.MaxBuildDistance`).
    pub build_range: Fx,
    /// Its build skirt (`Physics.SkirtSize/Offset` around the footprint,
    /// relative to the position): what a builder's range has to reach. FAF
    /// measures to the target's skirt, so the range need only touch the unit
    /// (FAF's engine comment: it adds the builder footprint and the target
    /// skirt when allowing building), not hold it fully within.
    pub build_skirt: (Fx, Fx, Fx, Fx),
    /// `Economy.BuildRate` (`GetBuildRate` / `SetBuildRate`).
    pub build_rate: Fx,
    /// 0..1 progress of the current job (`GetWorkProgress`).
    pub work_progress: Fx,
    /// Work (building, upgrading) paused (`SetPaused`).
    pub paused: bool,
    /// Command caps (bits of `unit_state::COMMAND_CAPS`), current and as
    /// the blueprint set them (`RestoreCommandCaps`).
    pub command_caps: u32,
    pub blueprint_command_caps: u32,
    /// Toggle caps as the blueprint set them (`RestoreToggleCaps`).
    pub blueprint_toggle_caps: u32,
    /// Toggle caps (bits of `unit_state::TOGGLE_CAPS`).
    pub toggle_caps: u32,
    /// Footprint rect (x0, z0, x1, z1) this structure blocks on the nav grid.
    pub nav_block: Option<(Fx, Fx, Fx, Fx)>,
    /// `Physics.OccupyRects` (quantum gateways): the cells the structure
    /// blocks for pathing instead of its footprint (`nav_block` stays the
    /// footprint for everything else). Empty: the footprint.
    pub nav_occupy: Vec<(Fx, Fx, Fx, Fx)>,
    /// Footprint class it paths as (`nav::NavGrid::class_for`); `None` =
    /// the 1x1 class of its motion kind.
    pub nav_class: Option<crate::engine::sim::nav::NavClass>,
    /// Blueprint `Transport.TransportClass` (1 small, 2 medium, 3 large, 4
    /// super; 1 when unset; FAF's 5 and 10 fit no transport): the slot
    /// size it needs on a transport.
    pub transport_class: u8,
    /// `Physics.FuelRechargeRate`: seconds of flight regained per second
    /// docked at air staging.
    pub fuel_recharge: Fx,
    /// Avoidance circle (`sim::avoidance`): half the larger footprint side.
    pub radius: Fx,
    /// A structure's `Physics.RaisedPlatforms`: quads of (x, z, height)
    /// corners (top left, top right, bottom left, bottom right; offsets
    /// from its centre), the raised build pad and the ramps down from it.
    /// Empty: none.
    pub raised_platforms: Vec<RaisedQuad>,
    /// The structure whose raised platform this unit may be standing on:
    /// set when it's detached from it, cleared once it has moved off
    /// (`sim::movement`'s `platform_height`).
    pub platform: Option<EntityId>,
    /// Push mass: `SizeX x SizeY x SizeZ x AverageDensity` (`sim::avoidance`).
    pub mass: Fx,
    /// Air combat tuning (`SetBreakOffTriggerMult` / `SetBreakOffDistanceMult`);
    /// stored for scripts, not yet used (no air dogfight model). `None` = 1.
    pub break_off_trigger: Option<Fx>,
    pub break_off_distance: Option<Fx>,
    /// Enemies never pick this unit as a target (`SetDoNotTarget`); stray
    /// hits still damage it.
    pub do_not_target: bool,
    /// The unit that made this one (`SetCreator`: ACU / kennel pods).
    pub creator: Option<EntityId>,
    /// Silo auto-build / auto-assist (`SetAutoMode`; starts as the
    /// blueprint's `AI.InitialAutoMode`).
    pub auto_mode: bool,
    /// An engineering station (`ENGINEERSTATION`: the Hive, the Kennel):
    /// in auto mode it, or the drones it made, assist and repair what's
    /// in [`Self::assist_radius`] of it unordered.
    pub engineering_station: bool,
    /// Its operational radius (`AI.GuardScanRadius`, else
    /// `AI.StagingPlatformScanRadius`); 0 = none.
    pub assist_radius: Fx,
    /// On patrol, aggressive move or guard, a target its weapons have
    /// within this (2D; `AI.GuardScanRadius`, moho's default 25) is chased
    /// into weapon range, until it's further than `guard_return_radius`
    /// (`AI.GuardReturnRadius`, default 50) from its leash point: where it
    /// was when the chase began ([`Self::leash`]), or the guarded unit.
    /// `Economy.NeedToFaceTargetToBuild` (the Mantis): turns to face what
    /// it repairs before it starts (`api::construction`).
    pub face_to_build: bool,
    /// Category `REPAIR` or `REBUILDER`: what moho's guard task asks of the
    /// guarding unit before it looks for repair / assist work
    /// (`CUnitGuardTask`'s repair scan, MohoEngine.dll 0x101fda10: the two
    /// `IsInCategory` tests at 0x101fda33..0x101fdaac, else no work). Not
    /// its build rate, a command cap or a builder object: the base game's
    /// Cybran build bot (`ura0001`, `BuildRate = 0`, `REPAIR`) helps the
    /// engineer it guards, at no speed (the work step divides `BuildTime`
    /// by the rate, 0x101e1ad6: zero progress); a tank doesn't (dev/probes
    /// probe_re2_orders ST).
    pub repairs: bool,
    pub guard_scan_radius: Fx,
    pub guard_return_radius: Fx,
    pub leash: Option<crate::engine::sim::math::FxVec3>,
    /// Submarine auto-surfacing (`SetAutoSurfaceMode`); stored, not acted on.
    pub auto_surface: bool,
    /// Factory repeat build: finished builds go back on the queue.
    pub repeat_queue: bool,
    /// Stunned (`SetStunned`) until this sim tick: holds still and fires
    /// nothing.
    pub stunned_until: u64,
    /// Held inside a carrier (`Transport.StorageSlots`): attached to it,
    /// not drawn, not hit, not targeted.
    pub stored_in: Option<EntityId>,
    /// A carrier's launch point index (moho's `mLaunchAttachIndex`): the
    /// last launch bone a stored unit left by (`api::transport`).
    pub launch_index: u32,
    /// Blueprint `Intel.JammerBlips` / `JamRadius` (`sim::vision` jammers).
    pub jammer: Option<crate::engine::sim::vision::JammerSpec>,
    /// Blueprint `Defense.ArmorType`, lowercase (`api::armor`).
    pub armor_type: Option<std::sync::Arc<str>>,
    /// Multipliers set by `Unit:AlterArmor`, by damage type: they come
    /// before the armour type's (`api::armor`).
    pub armor_altered: BTreeMap<String, f32>,
    /// Fuel left, 0..1, or -1 for units without fuel (`GetFuelRatio`).
    pub fuel_ratio: Fx,
    /// Seconds of flight a full tank lasts (`Physics.FuelUseTime`).
    pub fuel_use_time: Fx,
    /// An air staging platform's service (`AIRSTAGINGPLATFORM` units only).
    pub staging: Option<Box<StagingService>>,
    /// Where a transport sets down for the unload order it is on, and that
    /// order (`sim::landing`: the free spot nearest the order's point).
    pub drop_spot: Option<Box<(crate::engine::sim::command::CommandId, FxVec3)>>,
    /// Docked and being refuelled or repaired (moho's refuelling flag:
    /// `OnStartRefueling` runs when it's set).
    pub refueling: bool,
    /// The economy event paying for the next repair step while docked.
    pub staging_repair: Option<u32>,
    /// Where the current patrol leg started (the loop's way back).
    pub patrol_origin: Option<FxVec3>,
    /// Health regenerated per second (`SetRegenRate`).
    pub regen: Fx,
    /// The blueprint's `Defense.RegenRate` (`RevertRegenRate`).
    pub blueprint_regen: Fx,
    /// Quarter of max health last reported through `OnHealthChanged`
    /// (0-4, floored; `None` until the first check).
    pub health_band: Option<u8>,
    /// Terrain type code under the unit last reported through
    /// `OnTerrainTypeChange` (`None` until it first moves).
    pub terrain_type: Option<u8>,
    /// Longest weapon reach (max `MaxRadius`), where attack orders stop.
    pub attack_range: Fx,
    /// Current ground path (`sim::nav`), if following one.
    pub path: Option<Box<crate::engine::sim::movement::UnitPath>>,
    /// Last formation line checks (`movement::FormationView`).
    pub formation_view: Option<crate::engine::sim::movement::FormationView>,
    /// Where script sent it with `navigator:SetGoal` (followed while it has
    /// no order; dropped on arrival, `AbortMove` or a new order).
    pub navigator_goal: Option<FxVec3>,
    /// `AI.TargetBones`, resolved: the points other units aim at (`None`: a
    /// name the mesh lacks, moho's -1, which is the unit's position).
    /// Empty: the unit's position (`Unit::GetTargetPoint`, MohoEngine.dll
    /// 0x1028a9b0).
    pub target_bones: Vec<Option<u32>>,
    /// The unit script pointed the navigator at (`navigator:SetDestUnit`).
    pub navigator_dest: Option<EntityId>,
    /// Don't stop at the goal (`navigator:SetSpeedThroughGoal`): an attack
    /// on the dest unit closes to contact instead of weapon range.
    pub speed_through_goal: bool,
}

impl UnitData {
    /// Whether the unit, guarding, works on what its guarded unit is
    /// building or repairs it ([`Self::repairs`]).
    pub fn helps_build(&self) -> bool {
        self.repairs
    }
}

/// `slot` value of an id whose entity has been removed.
const REMOVED: u32 = u32::MAX;

/// `grid_cell` of an entity the spatial grid doesn't index.
const NOT_INDEXED: u32 = u32::MAX;

/// Attached entities above which the follow pass computes their poses in
/// parallel ([`EntityWorld::follow_attachments_posed_with`]); ~0.5 µs each
/// serially, and waking rayon costs ~100 µs.
pub const FOLLOW_PARALLEL_MIN: usize = 1024;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct EntityWorld {
    /// Entities destroyed since the last [`EntityWorld::take_destroyed_log`]
    /// (effect expiry ends what hung on them), in order.
    destroyed_log: Vec<EntityId>,
    /// Entities sorted by id (new ids are always the largest).
    dense: Vec<Entity>,
    /// Dense index by id; `slot.len()` is the next id.
    slot: Vec<u32>,
    /// Dense indices of the units (ascending, so in id order): passes over
    /// units skip the props (most of a big map's entities).
    unit_slots: Vec<u32>,
    /// The same per army (`army_units[a]`, ascending): an AI brain's
    /// queries (`GetListOfUnits`, `GetCurrentUnits`, ...) read only its own
    /// army's units. A unit's army is set when it's spawned and never
    /// changes (capture makes a new unit).
    army_units: Vec<Vec<u32>>,
    /// Freed entities still in `dense` (lets `compact` skip quiet ticks).
    destroyed: usize,
    /// Entities `destroy`ed whose `OnDestroy` hasn't run yet, in the order
    /// they were destroyed (moho's `Sim::GetOnDestroyedQueue`, +0xa58).
    destroy_queue: std::collections::VecDeque<EntityId>,
    /// Live units by map cell.
    grid: SpatialGrid,
    /// Live props by map cell (kept apart so unit queries never scan trees).
    prop_grid: SpatialGrid,
    /// Live shield bubbles and script entities (flares, missile
    /// redirectors, depth charges) that have a collision shape, listed in
    /// every cell their shape can reach (position +- `collision::reach`,
    /// on XZ): bubbles are big and few, so a query looks only at the cells
    /// it covers instead of widening by the biggest bubble. Kept in sync by
    /// [`EntityWorld::index_volume`] wherever a position, a shape or the
    /// destroyed flag changes.
    volume_grid: SpatialGrid,
    /// The cells each entity in `volume_grid` is listed in, by id (so the
    /// listed volumes in id order, too).
    volume_cells: BTreeMap<EntityId, CellRect>,
    /// Props that may have changed (spawned, destroyed, moved, or reached
    /// mutably through [`EntityWorld::get_mut`]) since snapshots last took
    /// them, so a snapshot sends only those props' views. Recorded only once
    /// a renderer is attached (`track_props`). Render bookkeeping, never read
    /// by the sim.
    #[serde(skip)]
    prop_changes: Vec<EntityId>,
    track_props: bool,
    /// Largest collision reach of any unit so far: how far beyond a query
    /// box a unit's origin can be and still be hit (never shrinks).
    unit_reach: Fx,
    /// The same for props.
    prop_reach: Fx,
    /// (parent, child) for every `attach`, so a destroy detaches children
    /// without scanning every entity. May hold stale pairs (scripts detach
    /// by clearing `attachment`); destroy re-checks each child. Ids are
    /// never reused, so a stale pair can't match a new entity.
    children: std::collections::BTreeSet<(EntityId, EntityId)>,
    /// The follow pass's list of attached entities, reused.
    #[serde(skip)]
    follow_scratch: Vec<u32>,
    /// The follow pass's wave per child and computed poses, reused.
    #[serde(skip)]
    follow_waves: Vec<u32>,
    #[serde(skip)]
    follow_poses: Vec<Option<(FxQuat, FxVec3)>>,
    /// Bumped by anything that may change a unit (any mutable access to
    /// one, a unit spawned, the grids rebuilt): a unit query cached earlier
    /// in a tick is still right while this is unchanged
    /// ([`EntityWorld::unit_epoch`]). Bookkeeping only, never read by the
    /// sim's results.
    #[serde(skip)]
    unit_epoch: u64,
    /// The live units by fine cell with their positions and reaches, built
    /// at fixed points of the tick ([`EntityWorld::index_unit_reaches`]) for
    /// area damage and beam / projectile hit tests in a crowd. Bookkeeping
    /// only: a query finds the same with it or without.
    #[serde(skip)]
    reach_index: ReachIndex,
}

/// Units above which [`EntityWorld::index_unit_reaches`] reads them in
/// parallel (~waking rayon's ~100 µs against a few ns each).
const REACH_INDEX_PARALLEL_MIN: usize = 8192;

/// Which spatial index a query reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indexed {
    Units,
    Props,
}

impl Indexed {
    fn of(kind: EntityKind) -> Option<Self> {
        match kind {
            EntityKind::Unit => Some(Self::Units),
            EntityKind::Prop => Some(Self::Props),
            _ => None,
        }
    }
}

impl EntityWorld {
    pub fn spawn(
        &mut self,
        kind: EntityKind,
        blueprint_kind: BlueprintKind,
        blueprint_id: String,
        army: Option<u32>,
        position: FxVec3,
        orientation: FxQuat,
    ) -> EntityId {
        let id = self.slot.len() as EntityId;
        self.slot.push(self.dense.len() as u32);
        if kind == EntityKind::Unit {
            self.unit_slots.push(self.dense.len() as u32);
            if let Some(a) = army {
                let a = a as usize;
                if self.army_units.len() <= a {
                    self.army_units.resize_with(a + 1, Vec::new);
                }
                self.army_units[a].push(self.dense.len() as u32);
            }
            self.unit_epoch += 1;
        }
        self.dense.push(Entity {
            id,
            kind,
            army,
            destroyed: false,
            gone: false,
            category_index: None,
            fraction_complete: Fx::ONE,
            position,
            orientation,
            grid_cell: NOT_INDEXED,
            health: Fx::ZERO,
            max_health: Fx::ZERO,
            attachment: None,
            unit: (kind == EntityKind::Unit).then(Box::default),
            cold: Box::new(EntityCold {
                blueprint_kind,
                blueprint_id,
                reclaim: ReclaimValues::default(),
                skeleton: None,
                hidden_bones: BTreeSet::new(),
                bone_links: Vec::new(),
                copied_pose: Vec::new(),
                intel: IntelMap::new(),
                scale: Fx::ONE,
                viz: VizModes::default(),
                collision: None,
                base_collision: CollisionShape::None,
                draw_scale: FxVec3 { x: Fx::ONE, y: Fx::ONE, z: Fx::ONE },
                parent_offset: FxVec3::default(),
                bone_facing: false,
                mesh_override: None,
                render_mesh: None,
                strategic_icon: None,
                killed: false,
                tree: None,
                scroller: None,
            }),
        });
        if let Some(which) = Indexed::of(kind) {
            let e = self.dense.last_mut().expect("just pushed");
            let grid = match which {
                Indexed::Units => &mut self.grid,
                Indexed::Props => &mut self.prop_grid,
            };
            e.grid_cell = grid.cell_of(e.position);
            grid.insert_reaching(id, e.grid_cell, crate::engine::sim::collision::reach(&e.collision_shape()));
        }
        if kind == EntityKind::Unit {
            self.reach_index.changed(id);
        }
        if kind == EntityKind::Prop {
            self.note_prop(id);
        }
        self.index_volume(self.dense.len() - 1);
        id
    }

    /// Whether the volume index ([`EntityWorld::volumes_in`]) covers
    /// entities of this kind.
    fn volume_kind(kind: EntityKind) -> bool {
        matches!(kind, EntityKind::Shield | EntityKind::Script)
    }

    /// Re-lists entity `i` (dense index) in the volume index: in every cell
    /// its collision shape can reach if it is a live shield or script
    /// entity with a shape, else nowhere. Cheap when nothing changed.
    fn index_volume(&mut self, i: usize) {
        let e = &self.dense[i];
        if !Self::volume_kind(e.kind) {
            return;
        }
        let want = match e.collision_shape() {
            _ if e.destroyed => None,
            CollisionShape::None => None,
            shape => {
                let (p, r) = (e.position, crate::engine::sim::collision::reach(&shape));
                Some(self.volume_grid.rect_of(p.x - r, p.z - r, p.x + r, p.z + r))
            }
        };
        let id = e.id;
        let have = self.volume_cells.get(&id).copied();
        if want == have {
            return;
        }
        if let Some(r) = have {
            self.volume_grid.remove_rect(id, r);
            self.volume_cells.remove(&id);
        }
        if let Some(r) = want {
            self.volume_grid.insert_rect(id, r);
            self.volume_cells.insert(id, r);
        }
    }

    fn index_volume_id(&mut self, id: EntityId) {
        if let Some(i) = self.index(id) {
            self.index_volume(i);
        }
    }

    /// Changes whenever a unit may have changed (see the field): equal
    /// values mean every unit's state is as it was.
    pub fn unit_epoch(&self) -> u64 {
        self.unit_epoch
    }

    /// See `unit_reach`.
    pub fn unit_reach(&self) -> Fx {
        self.unit_reach
    }

    fn note_reach(&mut self, id: EntityId) {
        let Some(e) = self.get(id) else { return };
        let r = crate::engine::sim::collision::reach(&e.collision_shape());
        let (cell, kind) = (e.grid_cell, e.kind);
        match kind {
            EntityKind::Unit => {
                self.unit_reach = self.unit_reach.max(r);
                self.reach_index.changed(id);
            }
            EntityKind::Prop => self.prop_reach = self.prop_reach.max(r),
            _ => {}
        }
        // The grids list each entity with its reach (`touching_shell`).
        if cell != NOT_INDEXED {
            match Indexed::of(kind) {
                Some(Indexed::Units) => self.grid.set_reach(id, cell, r),
                Some(Indexed::Props) => self.prop_grid.set_reach(id, cell, r),
                None => {}
            }
        }
    }

    pub fn set_base_collision(&mut self, id: EntityId, shape: CollisionShape) {
        if let Some(e) = self.get_mut(id) {
            e.cold.base_collision = shape;
        }
        self.note_reach(id);
        self.index_volume_id(id);
    }

    pub fn set_collision_override(&mut self, id: EntityId, shape: Option<CollisionShape>) {
        if let Some(e) = self.get_mut(id) {
            e.cold.collision = shape;
        }
        self.note_reach(id);
        self.index_volume_id(id);
    }

    fn grid(&self, which: Indexed) -> &SpatialGrid {
        match which {
            Indexed::Units => &self.grid,
            Indexed::Props => &self.prop_grid,
        }
    }

    /// Sizes the spatial grids to the map and re-indexes every live unit
    /// and prop.
    pub fn set_bounds(&mut self, width: u32, height: u32) {
        self.unit_epoch += 1;
        self.grid = SpatialGrid::new(width, height);
        self.prop_grid = SpatialGrid::new(width, height);
        self.volume_grid = SpatialGrid::new(width, height);
        self.volume_cells.clear();
        self.reach_index.off();
        for i in 0..self.dense.len() {
            self.index_volume(i);
        }
        for e in self.dense.iter_mut() {
            e.grid_cell = NOT_INDEXED;
            let Some(which) = Indexed::of(e.kind).filter(|_| !e.destroyed) else { continue };
            let grid = match which {
                Indexed::Units => &mut self.grid,
                Indexed::Props => &mut self.prop_grid,
            };
            e.grid_cell = grid.cell_of(e.position);
            grid.insert_reaching(e.id, e.grid_cell, crate::engine::sim::collision::reach(&e.collision_shape()));
        }
    }

    /// Moves entity `i` (dense index), re-celling it if indexed.
    fn move_to(&mut self, i: usize, p: FxVec3) {
        match self.dense[i].kind {
            EntityKind::Prop => self.note_prop(self.dense[i].id),
            EntityKind::Unit => {
                self.unit_epoch += 1;
                self.reach_index.changed(self.dense[i].id);
            }
            _ => {}
        }
        let e = &mut self.dense[i];
        e.position = p;
        if e.grid_cell != NOT_INDEXED {
            let grid = match e.kind {
                EntityKind::Prop => &mut self.prop_grid,
                _ => &mut self.grid,
            };
            let cell = grid.cell_of(p);
            if cell != e.grid_cell {
                grid.remove(e.id, e.grid_cell);
                grid.insert_reaching(e.id, cell, crate::engine::sim::collision::reach(&e.collision_shape()));
                e.grid_cell = cell;
            }
        }
        self.index_volume(i);
    }

    pub fn set_position(&mut self, id: EntityId, p: FxVec3) {
        if let Some(i) = self.index(id) {
            self.move_to(i, p);
        }
    }

    pub fn set_transform(&mut self, id: EntityId, p: FxVec3, q: FxQuat) {
        if let Some(i) = self.index(id) {
            // (`move_to` bumps `unit_epoch` for a unit.)
            self.dense[i].orientation = q;
            self.move_to(i, p);
        }
    }

    /// Live units or props whose origin is within `r` of `center` (3D) and
    /// farther than `min_r` (exclusive; 0 = a full sphere), in id order.
    pub fn in_shell(&self, which: Indexed, center: FxVec3, min_r: Fx, r: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        self.grid(which).candidates(center.x - r, center.z - r, center.x + r, center.z + r, &mut ids);
        let (r2, min2) = (r.saturating_mul(r), min_r.saturating_mul(min_r));
        let inner = min_r > Fx::ZERO;
        ids.retain(|&id| {
            let d = self.get(id).map(|e| e.position).unwrap_or_default() - center;
            let d2 = d.x.saturating_mul(d.x).saturating_add(d.y.saturating_mul(d.y)).saturating_add(d.z.saturating_mul(d.z));
            d2 <= r2 && (!inner || d2 > min2)
        });
        ids.sort_unstable();
        ids
    }

    /// Live entities of `which` whose collision shape the sphere touches, in
    /// id order: moho's `DamageArea` gather (MohoEngine.dll 0x102f5780). An
    /// entity without a shape counts if its origin is in the sphere.
    pub fn touching_sphere(&self, which: Indexed, center: FxVec3, r: Fx) -> Vec<EntityId> {
        self.touching_shell(which, center, Fx::ZERO, r)
    }

    /// Live entities of `which` whose collision shape touches the sphere of
    /// radius `r` but not the one of radius `min_r` (none when `min_r` is 0),
    /// in id order: moho's `DamageRing` gather (MohoEngine.dll 0x102f5d30
    /// skips an entity whose shape meets the inner sphere, then keeps it if
    /// it meets the outer one). A box exactly a radius away isn't touched,
    /// so one on the inner edge is hit and one on the outer edge is not
    /// (FAF probe probe_q_api). An entity without a shape counts if its
    /// origin is in the shell.
    pub fn touching_shell(&self, which: Indexed, center: FxVec3, min_r: Fx, r: Fx) -> Vec<EntityId> {
        let reach = r + match which {
            Indexed::Units => self.unit_reach,
            Indexed::Props => self.prop_reach,
        };
        let mut ids = Vec::new();
        if which == Indexed::Units && self.reach_index.is_on() {
            // Only units whose own reach gets to the sphere's box (the test
            // below would drop the rest).
            self.units_reaching(center.x - r, center.z - r, center.x + r, center.z + r, &mut ids);
        } else {
            // Only cells something in which can reach the sphere's box (the
            // test below drops the rest anyway).
            self.grid(which).for_each_reaching(center.x - r, center.z - r, center.x + r, center.z + r, reach - r, |id| ids.push(id));
        }
        let (r2, min2) = (r.saturating_mul(r), min_r.saturating_mul(min_r));
        let inner = min_r > Fx::ZERO;
        ids.retain(|&id| {
            // (The reach index still lists units destroyed since it was
            // built; the grid doesn't.)
            let Some(e) = self.get(id).filter(|e| e.in_grid()) else { return false };
            // Cheap reject first: further than any shape reaches.
            let (dx, dz) = (e.position.x - center.x, e.position.z - center.z);
            if dx.abs() > reach || dz.abs() > reach {
                return false;
            }
            match e.collision_shape() {
                CollisionShape::None => {
                    let d = e.position - center;
                    let d2 = d.x.saturating_mul(d.x).saturating_add(d.y.saturating_mul(d.y)).saturating_add(d.z.saturating_mul(d.z));
                    d2 <= r2 && (!inner || d2 > min2)
                }
                shape => {
                    use crate::engine::sim::collision::{reach as shape_reach, sphere_touches};
                    // Then by its own shape's reach (the box above is the
                    // largest one's, so in a crowd most candidates get here):
                    // a shape that can't reach the sphere on some axis can't
                    // touch it, without the full shape test.
                    let own = r.saturating_add(shape_reach(&shape));
                    if dx.abs() > own || dz.abs() > own || (e.position.y - center.y).abs() > own {
                        return false;
                    }
                    !(inner && sphere_touches(center, min_r, e.position, e.orientation, &shape))
                        && sphere_touches(center, r, e.position, e.orientation, &shape)
                }
            }
        });
        ids.sort_unstable();
        ids
    }

    /// The live shield bubbles and script entities with a collision shape
    /// listed in a cell the XZ box overlaps: every one whose shape reaches
    /// into the box, and some near it (callers apply the exact test). Into
    /// `out` (cleared first), ascending id.
    pub fn volumes_in(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, out: &mut Vec<EntityId>) {
        out.clear();
        self.volume_grid.candidates(min_x, min_z, max_x, max_z, out);
        out.sort_unstable();
        out.dedup();
    }

    /// Every live shield bubble and script entity with a collision shape,
    /// ascending id (what the volume index lists).
    pub fn volumes(&self) -> impl Iterator<Item = &Entity> {
        self.volume_cells.keys().filter_map(|&id| self.get(id))
    }

    /// The live units whose collision shape may reach into the XZ box:
    /// those in a grid cell within [`EntityWorld::unit_reach`] of it,
    /// less the cells none of whose units' own reach gets to the box
    /// ([`SpatialGrid::for_each_reaching`]). Unsorted, no exact test: every
    /// unit left out is further from the box, on X or Z, than its reach.
    ///
    /// From the reach index while it's on ([`EntityWorld::index_unit_reaches`]):
    /// then only units within their own reach of the box on X and Z, though
    /// some destroyed since the index was built (callers test
    /// `destroyed`).
    pub fn units_reaching(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, out: &mut Vec<EntityId>) {
        if self.reach_index.is_on() {
            self.reach_index.for_each_reaching(min_x, min_z, max_x, max_z, |id| out.push(id));
            // Units moved, reshaped or spawned since: as they are now.
            out.extend(self.reach_index.changed_ids().iter().copied().filter(|&id| self.get(id).is_some_and(|e| e.in_grid())));
        } else {
            self.grid.for_each_reaching(min_x, min_z, max_x, max_z, self.unit_reach, |id| out.push(id));
        }
    }

    /// The live units whose collision shape may touch the segment `from`..
    /// `to`: [`EntityWorld::units_reaching`] its box, or, from the reach
    /// index, only those within their own reach of it on every axis
    /// somewhere along it (`ReachIndex::for_each_on_segment`). Unsorted, no
    /// exact test; may hold units destroyed since the index was built.
    /// From the index, units of an army `skip_army` answers true for are
    /// left out (callers still test them: the grid doesn't leave them out).
    pub fn units_on_segment(&self, from: FxVec3, to: FxVec3, skip_army: impl Fn(u32) -> bool, out: &mut Vec<EntityId>) {
        if self.reach_index.is_on() {
            self.reach_index.for_each_on_segment(from, to, &skip_army, |id| out.push(id));
            out.extend(self.reach_index.changed_ids().iter().copied().filter(|&id| self.get(id).is_some_and(|e| e.in_grid() && !e.army.is_some_and(&skip_army))));
        } else {
            self.units_reaching(from.x.min(to.x), from.z.min(to.z), from.x.max(to.x), from.z.max(to.z), out);
        }
    }

    /// Rebuilds the reach index ([`EntityWorld::units_reaching`]) from every
    /// live unit as it is now, and turns it on until too many units change
    /// (the motion stage). Call it where queries follow and few units move.
    pub fn index_unit_reaches(&mut self) {
        let entry = |e: &Entity| (e.id, e.position, crate::engine::sim::collision::reach(&e.collision_shape()), e.army.unwrap_or(ReachIndex::NO_ARMY));
        let units: Vec<(EntityId, FxVec3, Fx, u32)> = if self.unit_slots.len() >= REACH_INDEX_PARALLEL_MIN {
            use rayon::prelude::*;
            self.par_units().filter(|e| e.in_grid()).map(entry).collect()
        } else {
            self.units().filter(|e| e.in_grid()).map(entry).collect()
        };
        let (width, height) = self.grid.extent();
        self.reach_index.build(width, height, &units);
    }

    /// Turns the reach index off (queries read the unit grid) until the
    /// next [`EntityWorld::index_unit_reaches`].
    pub fn unindex_unit_reaches(&mut self) {
        self.reach_index.off();
    }

    /// Every live unit in a grid cell overlapping the XZ box (unsorted, no
    /// exact test): for callers doing their own test, e.g. collision.
    pub fn unit_candidates(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, out: &mut Vec<EntityId>) {
        self.grid.candidates(min_x, min_z, max_x, max_z, out);
    }

    /// Unit grid cells overlapping the XZ box, appended (see
    /// [`EntityWorld::unit_cell`]).
    pub fn unit_cells_in(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, out: &mut Vec<u32>) {
        self.grid.cells_in(min_x, min_z, max_x, max_z, out);
    }

    /// The units in one unit grid cell (unordered).
    pub fn unit_cell(&self, i: u32) -> &[EntityId] {
        self.grid.cell(i)
    }

    /// Live props inside the XZ rectangle (inclusive), in id order.
    pub fn props_in_rect(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        self.prop_grid.candidates(min_x, min_z, max_x, max_z, &mut ids);
        ids.retain(|&id| {
            let p = self.get(id).map(|e| e.position).unwrap_or_default();
            (min_x..=max_x).contains(&p.x) && (min_z..=max_z).contains(&p.z)
        });
        ids.sort_unstable();
        ids
    }

    /// Live units within the XZ circle, in id order.
    pub fn units_in_circle(&self, cx: Fx, cz: Fx, r: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        self.units_in_circle_into(cx, cz, r, &mut ids);
        ids
    }

    /// [`EntityWorld::units_in_circle`] into a caller-owned buffer (cleared
    /// first), so per-tick callers don't allocate.
    pub fn units_in_circle_into(&self, cx: Fx, cz: Fx, r: Fx, ids: &mut Vec<EntityId>) {
        ids.clear();
        self.grid.candidates(cx - r, cz - r, cx + r, cz + r, ids);
        let r2 = r.saturating_mul(r);
        ids.retain(|&id| {
            let p = self.get(id).map(|e| e.position).unwrap_or_default();
            let (dx, dz) = (p.x - cx, p.z - cz);
            dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)) <= r2
        });
        ids.sort_unstable();
    }

    /// The live unit nearest (cx, cz) on XZ (distance squared, saturating)
    /// that both `filter` and `accept` take, ties to the lowest id: one pass
    /// over every unit. `filter` (cheap) is asked of every unit before its
    /// distance, `accept` (costly) only of one that would beat the best so far.
    pub fn nearest_unit_scan(&self, cx: Fx, cz: Fx, filter: impl Fn(&Entity) -> bool, mut accept: impl FnMut(&Entity) -> bool) -> Option<EntityId> {
        let mut best: Option<(Fx, EntityId)> = None;
        for e in self.units() {
            if e.destroyed || !filter(e) {
                continue;
            }
            let key = (xz_dist2(e.position, cx, cz), e.id);
            if best.is_none_or(|b| key < b) && accept(e) {
                best = Some(key);
            }
        }
        best.map(|(_, id)| id)
    }

    /// Whether the XZ box [min, max] overlaps every unit grid cell: a grid
    /// query for it visits exactly the units [`Entity::in_grid`] (any
    /// order), so a pass over [`EntityWorld::units`] can stand in for it.
    pub fn unit_grid_covered(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> bool {
        self.grid.covers_all(min_x, min_z, max_x, max_z)
    }

    /// Each unit in the grid cells under the XZ box [min, max] (unfiltered,
    /// in no particular order: callers apply the exact test and mustn't
    /// depend on the order), without a buffer.
    pub fn for_each_unit_candidate(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx, f: impl FnMut(EntityId)) {
        self.grid.for_each_candidate(min_x, min_z, max_x, max_z, f);
    }

    /// Live props within the XZ circle into a caller-owned buffer (cleared
    /// first), in id order.
    pub fn props_in_circle_into(&self, cx: Fx, cz: Fx, r: Fx, ids: &mut Vec<EntityId>) {
        ids.clear();
        self.prop_grid.candidates(cx - r, cz - r, cx + r, cz + r, ids);
        let r2 = r.saturating_mul(r);
        ids.retain(|&id| {
            let Some(e) = self.get(id).filter(|e| !e.destroyed) else { return false };
            let (dx, dz) = (e.position.x - cx, e.position.z - cz);
            dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)) <= r2
        });
        ids.sort_unstable();
    }

    /// Live units listed by moho's rect query for the XZ rectangle: those
    /// whose box touches a 4x4 cell (aligned to multiples of 4) the
    /// rectangle overlaps, box edges inclusive ([`touches_cells`]), in id
    /// order.
    pub fn units_in_cells(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        let (x0, z0, x1, z1) = cell_bounds(min_x, min_z, max_x, max_z);
        self.grid.candidates(x0 - CELL_QUERY_MARGIN, z0 - CELL_QUERY_MARGIN, x1 + CELL_QUERY_MARGIN, z1 + CELL_QUERY_MARGIN, &mut ids);
        ids.retain(|&id| self.get(id).is_some_and(|e| touches_cells(e, min_x, min_z, max_x, max_z)));
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Live props listed by moho's rect query ([`EntityWorld::units_in_cells`],
    /// a prop's top edges open: [`prop_touches_cells`]).
    pub fn props_in_cells(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        let (x0, z0, x1, z1) = cell_bounds(min_x, min_z, max_x, max_z);
        self.prop_grid.candidates(x0 - CELL_QUERY_MARGIN, z0 - CELL_QUERY_MARGIN, x1 + CELL_QUERY_MARGIN, z1 + CELL_QUERY_MARGIN, &mut ids);
        ids.retain(|&id| self.get(id).is_some_and(|e| !e.destroyed && prop_touches_cells(e, min_x, min_z, max_x, max_z)));
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// What moho's rect query lists with all its kinds (`GetEntitiesInRect`,
    /// mask 0xf00; [`EntityWorld::units_in_cells`] is 0x100): the units, then
    /// the props, each newest first; projectiles never (the real game,
    /// dev/probes probe_entsinrect: `t3 t2 t1 r3 r2 r1`, no shells or
    /// debris).
    pub fn entities_in_cells(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        let mut units = self.units_in_cells(min_x, min_z, max_x, max_z);
        units.reverse();
        let mut props = self.props_in_cells(min_x, min_z, max_x, max_z);
        props.reverse();
        units.extend(props);
        units
    }

    /// Live units inside the XZ rectangle (inclusive), in id order.
    pub fn units_in_rect(&self, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        let mut ids = Vec::new();
        self.grid.candidates(min_x, min_z, max_x, max_z, &mut ids);
        ids.retain(|&id| {
            let p = self.get(id).map(|e| e.position).unwrap_or_default();
            (min_x..=max_x).contains(&p.x) && (min_z..=max_z).contains(&p.z)
        });
        ids.sort_unstable();
        ids
    }

    fn index(&self, id: EntityId) -> Option<usize> {
        match self.slot.get(id as usize) {
            Some(&i) if i != REMOVED => Some(i as usize),
            _ => None,
        }
    }

    pub fn get(&self, id: EntityId) -> Option<&Entity> {
        self.index(id).map(|i| &self.dense[i])
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        let i = self.index(id)?;
        match self.dense[i].kind {
            EntityKind::Prop => self.note_prop(id),
            EntityKind::Unit => self.unit_epoch += 1,
            _ => {}
        }
        Some(&mut self.dense[i])
    }

    fn note_prop(&mut self, id: EntityId) {
        if self.track_props {
            self.prop_changes.push(id);
        }
    }

    /// Start recording prop changes (a renderer is attached).
    pub fn track_props(&mut self) {
        self.track_props = true;
    }

    /// Whether prop changes are recorded ([`Self::track_props`]).
    pub fn tracks_props(&self) -> bool {
        self.track_props
    }

    /// Records prop changes or not (a keyframe load keeps this engine's).
    pub fn set_track_props(&mut self, on: bool) {
        self.track_props = on;
    }

    /// The props that may have changed since the last call, ascending.
    pub fn take_prop_changes(&mut self) -> Vec<EntityId> {
        let mut ids = std::mem::take(&mut self.prop_changes);
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Entities in id order.
    pub fn iter(&self) -> impl Iterator<Item = &Entity> {
        self.dense.iter()
    }

    /// Every entity (destroyed ones too until compaction), in id order, as
    /// a slice (for parallel passes).
    pub fn as_slice(&self) -> &[Entity] {
        &self.dense
    }

    /// The units (destroyed ones too until compaction), in id order: what
    /// `iter().filter(kind == Unit)` gives without reading every prop.
    pub fn units(&self) -> impl Iterator<Item = &Entity> {
        self.unit_slots.iter().map(|&i| &self.dense[i as usize])
    }

    /// [`units`](Self::units) as a parallel iterator (collected, still in
    /// id order).
    pub fn par_units(&self) -> impl rayon::iter::IndexedParallelIterator<Item = &Entity> {
        use rayon::prelude::*;
        self.unit_slots.par_iter().map(|&i| &self.dense[i as usize])
    }

    /// How many units (destroyed ones too until compaction).
    pub fn unit_count(&self) -> usize {
        self.unit_slots.len()
    }

    /// Army `army`'s units (destroyed ones too until compaction), in id
    /// order: what `units().filter(army == Some(army))` gives without
    /// reading other armies' units.
    pub fn units_of(&self, army: u32) -> impl Iterator<Item = &Entity> {
        self.army_units.get(army as usize).map_or(&[][..], |v| v.as_slice()).iter().map(|&i| &self.dense[i as usize]).filter(move |e| e.army == Some(army))
    }

    /// The units' indices into [`EntityWorld::as_slice`], in id order (for
    /// parallel passes over the units).
    pub fn unit_indices(&self) -> &[u32] {
        &self.unit_slots
    }

    /// [`EntityWorld::units`], mutably.
    pub fn for_each_unit_mut(&mut self, mut f: impl FnMut(&mut Entity)) {
        self.unit_epoch += 1;
        for &i in &self.unit_slots {
            f(&mut self.dense[i as usize]);
        }
    }

    /// Entities in id order, mutably. Callers must not change what a prop
    /// draws with (transform, mesh, scale, collision, health, army): that
    /// goes through [`EntityWorld::get_mut`] / `set_*`, which tell snapshots
    /// (`prop_changes`). The per-tick users touch unit state only.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Entity> {
        self.unit_epoch += 1;
        self.dense.iter_mut()
    }

    /// One past the highest id handed out: ids are never reused, so the
    /// entities spawned since an earlier `id_end` are the ids from it up.
    pub fn id_end(&self) -> EntityId {
        self.slot.len() as EntityId
    }

    pub fn len(&self) -> usize {
        self.dense.len()
    }

    /// Drops freed entities, keeping id order, and returns their ids
    /// (ascending) so callers can release what they hold for them.
    /// Amortised: runs only once freed entities reach 1/8 of the array
    /// (until then they stay flagged and systems skip them), so a steady
    /// trickle of deaths costs a fraction of a pass per tick.
    pub fn compact(&mut self) -> Vec<EntityId> {
        if self.destroyed == 0 || self.destroyed * 8 < self.dense.len() {
            return Vec::new();
        }
        self.compact_now()
    }

    /// [`EntityWorld::compact`] regardless of the threshold.
    pub fn compact_now(&mut self) -> Vec<EntityId> {
        if self.destroyed == 0 {
            return Vec::new();
        }
        self.unit_epoch += 1;
        let mut removed = Vec::with_capacity(self.destroyed);
        self.dense.retain(|e| {
            if e.gone {
                removed.push(e.id);
            }
            !e.gone
        });
        for &id in &removed {
            self.slot[id as usize] = REMOVED;
        }
        self.unit_slots.clear();
        self.army_units.iter_mut().for_each(Vec::clear);
        for (i, e) in self.dense.iter().enumerate() {
            self.slot[e.id as usize] = i as u32;
            if e.kind == EntityKind::Unit {
                self.unit_slots.push(i as u32);
                if let Some(a) = e.army.map(|a| a as usize) {
                    if self.army_units.len() <= a {
                        self.army_units.resize_with(a + 1, Vec::new);
                    }
                    self.army_units[a].push(i as u32);
                }
            }
        }
        self.destroyed = 0;
        removed
    }
}

impl EntityWorld {
    /// The entities destroyed since the last call, in order.
    pub fn take_destroyed_log(&mut self) -> Vec<EntityId> {
        std::mem::take(&mut self.destroyed_log)
    }

    /// `Destroy`: marks `id` destroyed (`BeenDestroyed`), takes it out of the
    /// spatial index and queues it for its `OnDestroy`
    /// ([`EntityWorld::next_destroyed`]). It stays attached until then. The
    /// record stays (scripts still query it); returns false if it was already
    /// destroyed or never existed.
    pub fn destroy(&mut self, id: EntityId) -> bool {
        match self.get_mut(id) {
            Some(e) if !e.destroyed => e.destroyed = true,
            _ => return false,
        }
        let e = self.get_mut(id).expect("checked above");
        let cell = std::mem::replace(&mut e.grid_cell, NOT_INDEXED);
        if cell != NOT_INDEXED {
            match e.kind {
                EntityKind::Prop => self.prop_grid.remove(id, cell),
                _ => self.grid.remove(id, cell),
            }
        }
        self.index_volume_id(id);
        self.destroyed_log.push(id);
        self.destroy_queue.push_back(id);
        true
    }

    /// Destroyed entities whose `OnDestroy` is still due, first destroyed
    /// first.
    pub fn queued_destroys(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.destroy_queue.iter().copied()
    }

    /// The next destroyed entity whose `OnDestroy` is due (first destroyed
    /// first), taken off the queue.
    pub fn next_destroyed(&mut self) -> Option<EntityId> {
        self.destroy_queue.pop_front()
    }

    /// After its `OnDestroy`: detaches `id` from its parent and its children
    /// from it.
    pub fn detach_destroyed(&mut self, id: EntityId) {
        if let Some(e) = self.get_mut(id) {
            e.attachment = None;
        }
        while let Some(&(parent, child)) = self.children.range((id, EntityId::MIN)..=(id, EntityId::MAX)).next() {
            self.children.remove(&(parent, child));
            if let Some(e) = self.get_mut(child).filter(|e| e.attachment.is_some_and(|a| a.parent == id)) {
                e.attachment = None;
            }
        }
    }

    /// The beat that ran `id`'s `OnDestroy` is over: the object is freed
    /// (`IsDestroyed`), and compaction may drop it.
    pub fn free(&mut self, id: EntityId) {
        if let Some(e) = self.get_mut(id).filter(|e| e.destroyed && !e.gone) {
            e.gone = true;
            self.destroyed += 1;
        }
    }

    /// Runs the destroy queue with no scripts: detaches and frees every
    /// destroyed entity (tests and engine code with no Lua around).
    pub fn finish_destroys(&mut self) {
        let mut done = Vec::new();
        while let Some(id) = self.next_destroyed() {
            self.detach_destroyed(id);
            done.push(id);
        }
        for id in done {
            self.free(id);
        }
    }

    /// Attaches `child` to `parent` and snaps it into place: `self_bone` onto
    /// `parent_bone`, taking the parent's orientation. Keeping it there as the
    /// parent moves is the tick loop's job.
    pub fn attach(&mut self, child: EntityId, attachment: Attachment) {
        self.attach_posed(child, attachment, |_, _| None);
    }

    /// Entities attached to `parent` now, ascending id (from the attach
    /// index, each re-checked: the index may hold stale pairs).
    pub fn attached_to(&self, parent: EntityId) -> Vec<EntityId> {
        self.children
            .range((parent, EntityId::MIN)..=(parent, EntityId::MAX))
            .map(|&(_, c)| c)
            .filter(|&c| self.get(c).is_some_and(|e| e.attachment.is_some_and(|a| a.parent == parent)))
            .collect()
    }

    /// Every entity attached to something now, ascending id (from the attach
    /// index, each re-checked), into `out` (cleared first).
    pub fn attached_into(&self, out: &mut Vec<EntityId>) {
        out.clear();
        out.extend(self.children.iter().filter(|&&(p, c)| self.get(c).is_some_and(|e| e.attachment.is_some_and(|a| a.parent == p))).map(|&(_, c)| c));
        out.sort_unstable();
        out.dedup();
    }

    /// Whether a unit is attached to `parent` now (cargo), without
    /// collecting them.
    pub fn carries_units(&self, parent: EntityId) -> bool {
        self.children
            .range((parent, EntityId::MIN)..=(parent, EntityId::MAX))
            .any(|&(_, c)| self.get(c).is_some_and(|e| e.unit.is_some() && e.attachment.is_some_and(|a| a.parent == parent)))
    }

    /// Attached units whose layer isn't their parent unit's, with the
    /// parent's layer, ascending id, into `out` (cleared first). An attached
    /// unit takes its parent's layer every motion tick (moho's
    /// `CUnitMotion::MotionTick`, MohoEngine.dll 0x102989c2..0x10298adc, in
    /// the `Attached` motion state `NotifyAttached` sets), except while
    /// it's being built (the tick returns early, 0x102986e5) or while the
    /// parent's focus entity is the unit (a factory's buildee, 0x10298aba).
    /// So a finished aircraft on a factory's pad or a landed air staging
    /// platform is on `Land`, and cargo changes layer with its transport.
    /// Units without motion (`RULEUMT_None`) have no motion tick; a parent
    /// that isn't a unit is left out (ours keeps no layer for those).
    pub fn parent_layers_into(&self, out: &mut Vec<(EntityId, crate::engine::sim::layer::Layer)>) {
        out.clear();
        for &(p, c) in &self.children {
            let Some(child) = self.get(c).filter(|e| !e.destroyed && e.fraction_complete >= Fx::ONE && e.attachment.is_some_and(|a| a.parent == p)) else { continue };
            let Some(u) = child.unit.as_deref().filter(|u| u.motion_params.kind != crate::engine::sim::movement::MotionKind::None) else { continue };
            let Some(parent) = self.get(p).and_then(|e| e.unit.as_deref()) else { continue };
            if parent.focus != Some(c) && parent.layer != u.layer {
                out.push((c, parent.layer));
            }
        }
        out.sort_unstable_by_key(|&(c, _)| c);
        out.dedup_by_key(|&mut (c, _)| c);
    }

    /// [`EntityWorld::attach`] onto the parent bone as `posed` places it
    /// (manipulators applied: sliders, aims, clips), else its rest pose.
    pub fn attach_posed(&mut self, child: EntityId, attachment: Attachment, posed: impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)>) {
        let Some(i) = self.index(child) else { return };
        if self.dense[i].kind == EntityKind::Unit {
            self.unit_epoch += 1;
        }
        self.dense[i].attachment = Some(attachment);
        self.dense[i].cold.bone_facing = false;
        if let Some(u) = self.dense[i].unit.as_deref_mut() {
            u.on_ground = false;
        }
        self.children.insert((attachment.parent, child));
        self.snap(i, attachment, &posed);
    }

    /// Puts attached entity `i` where `a` says, if its parent still exists:
    /// on the parent bone as `posed` places it (else its rest pose).
    fn snap(&mut self, i: usize, a: Attachment, posed: &impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)>) {
        let Some(bone_at) = self.parent_bone_at(a, posed) else { return };
        let pose = self.snapped(i, a, bone_at, posed);
        self.place_snapped(i, pose);
    }

    /// Where attachment `a`'s parent bone is (as `posed` places it, else
    /// its rest pose), and the parent's facing; `None` if the parent is gone.
    fn parent_bone_at(&self, a: Attachment, posed: &impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)>) -> Option<(FxVec3, FxQuat, FxQuat)> {
        let p = self.get(a.parent)?;
        let (bone_at, bone_facing) = match a.parent_bone {
            Some(CENTRE_BONE) => (p.collision_centre(), p.orientation),
            bone => bone.and_then(|b| posed(p, b)).unwrap_or_else(|| (p.bone_world_position(bone), p.bone_world_rotation(bone))),
        };
        Some((bone_at, p.orientation, bone_facing))
    }

    /// The facing and position attached entity `i` takes with its parent
    /// bone at `bone_at` ([`EntityWorld::parent_bone_at`]). Reads only `i`.
    fn snapped(&self, i: usize, a: Attachment, (bone_at, orientation, bone_facing): (FxVec3, FxQuat, FxQuat), posed: &impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)>) -> (FxQuat, FxVec3) {
        let c = &self.dense[i];
        // Cargo hangs by its bone as posed, bone frame to bone frame: the
        // unit turns so its bone faces as the parent's does. A T3 bot's fold
        // clip (`TransportAnimation`) lifts its root 0.2 and pitches it 12.6
        // degrees, so the real game's bot hangs that much nose-down
        // (dev/probes probe_transportslots).
        let frame = if c.cold.bone_facing { bone_facing } else { orientation };
        let target = bone_at + frame.rotate(c.cold.parent_offset);
        let self_frame = a.self_bone.filter(|_| c.cold.bone_facing).map(|b| posed(c, b).unwrap_or_else(|| (c.bone_world_position(Some(b)), c.bone_world_rotation(Some(b)))));
        let (orientation, bone) = match self_frame {
            Some((wp, wq)) => {
                let unturn = c.orientation.conjugate();
                // (A clip-posed rotation needn't be unit length.)
                let facing = frame.mul(unturn.mul(wq).normalized().conjugate()).normalized();
                (facing, c.position + facing.rotate(unturn.rotate(wp - c.position)))
            }
            None => (frame, c.bone_world_position_facing(a.self_bone, frame)),
        };
        let p = FxVec3 {
            x: target.x - (bone.x - c.position.x),
            y: target.y - (bone.y - c.position.y),
            z: target.z - (bone.z - c.position.z),
        };
        (orientation, p)
    }

    /// Puts attached entity `i` at a pose from [`EntityWorld::snapped`].
    fn place_snapped(&mut self, i: usize, (orientation, p): (FxQuat, FxVec3)) {
        if self.dense[i].kind == EntityKind::Unit {
            self.unit_epoch += 1;
        }
        self.dense[i].orientation = orientation;
        if p != self.dense[i].position {
            self.move_to(i, p);
        }
    }

    /// Makes an attached entity face as its parent bone does (`on`) or as
    /// its parent does, and moves it there.
    pub fn set_bone_facing(&mut self, child: EntityId, on: bool) {
        self.set_bone_facing_posed(child, on, |_, _| None);
    }

    /// [`EntityWorld::set_bone_facing`] with the bones as `posed` places
    /// them (else their rest poses).
    pub fn set_bone_facing_posed(&mut self, child: EntityId, on: bool, posed: impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)>) {
        let Some(i) = self.index(child) else { return };
        let Some(a) = self.dense[i].attachment else { return };
        self.dense[i].cold.bone_facing = on;
        self.snap(i, a, &posed);
    }

    /// Sets an attached entity's offset from its parent (`SetParentOffset`)
    /// and moves it there.
    pub fn set_parent_offset(&mut self, child: EntityId, offset: FxVec3) {
        let Some(i) = self.index(child) else { return };
        let Some(a) = self.dense[i].attachment else { return };
        self.dense[i].cold.parent_offset = offset;
        self.snap(i, a, &|_, _| None);
    }

    /// Per tick, after movement: every attached entity follows its parent
    /// (position and facing), in id order. A child attached to a later-id
    /// parent that is itself attached lags that parent by a tick (inferred;
    /// chains are rare: shield on a unit on a transport).
    pub fn follow_attachments(&mut self) {
        self.follow_attachments_posed(|_, _| None);
    }

    /// [`EntityWorld::follow_attachments_posed`] with its parallel threshold.
    pub fn follow_attachments_posed(&mut self, posed: impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)> + Sync) {
        self.follow_attachments_posed_with(posed, FOLLOW_PARALLEL_MIN);
    }

    /// [`EntityWorld::follow_attachments`] onto parent bones as `posed`
    /// places them (FA's tractor claw reels its victim in on a slid bone).
    ///
    /// Walks the attach index, not every entity, and drops its stale pairs
    /// (a child detached by script, or since removed), so it stays the size
    /// of the live attachments.
    ///
    /// The result is that of snapping each in id order (a child of an
    /// earlier-id attached parent sees the parent's new pose; of a later-id
    /// one, its pose before the pass). Computed in waves: wave 0 is every
    /// child whose parent isn't moved earlier in the pass, so it reads only
    /// the pass's starting state; wave d+1 the children of wave d. Each
    /// wave's poses are computed (in parallel from `parallel_min` children)
    /// and then applied serially in id order, so the result is the same for
    /// any thread count. Nearly always a single wave.
    pub fn follow_attachments_posed_with(&mut self, posed: impl Fn(&Entity, u32) -> Option<(FxVec3, FxQuat)> + Sync, parallel_min: usize) {
        use rayon::prelude::*;
        if self.children.is_empty() {
            return;
        }
        // The attached entities' dense indices (a child has one parent, so
        // no repeats), sorted: id order.
        let mut kids = std::mem::take(&mut self.follow_scratch);
        kids.clear();
        let mut stale = false;
        for &(p, c) in &self.children {
            match self.index(c) {
                Some(i) if self.dense[i].attachment.is_some_and(|a| a.parent == p) => kids.push(i as u32),
                _ => stale = true,
            }
        }
        if stale {
            let (slot, dense) = (&self.slot, &self.dense);
            self.children.retain(|&(p, c)| matches!(slot.get(c as usize), Some(&i) if i != REMOVED && dense[i as usize].attachment.is_some_and(|a| a.parent == p)));
        }
        kids.sort_unstable();
        // Destroyed children don't move.
        kids.retain(|&i| !self.dense[i as usize].destroyed);
        // Each child's wave: one past its parent's if the parent is a child
        // earlier in id order (moved before it), else 0.
        let mut waves = std::mem::take(&mut self.follow_waves);
        waves.clear();
        let mut deepest = 0;
        for k in 0..kids.len() {
            let i = kids[k] as usize;
            let a = self.dense[i].attachment.expect("kids are attached");
            let wave = match self.index(a.parent) {
                Some(pi) if pi < i => kids[..k].binary_search(&(pi as u32)).map_or(0, |pk| waves[pk] + 1),
                _ => 0,
            };
            deepest = deepest.max(wave);
            waves.push(wave);
        }
        let mut poses = std::mem::take(&mut self.follow_poses);
        for wave in 0..=deepest {
            // (A single wave, nearly always: the list itself, no copy.)
            let ids: Vec<u32> = if deepest == 0 { std::mem::take(&mut kids) } else { kids.iter().zip(&waves).filter(|&(_, &w)| w == wave).map(|(&i, _)| i).collect() };
            // Children of one parent bone are usually neighbours in id
            // order: each worker keeps the last parent bone it posed.
            let world = &*self;
            let pose = |last: &mut Option<(Attachment, Option<(FxVec3, FxQuat, FxQuat)>)>, i: u32| {
                let i = i as usize;
                let a = world.dense[i].attachment.expect("kids are attached");
                let at = match *last {
                    Some((la, at)) if la.parent == a.parent && la.parent_bone == a.parent_bone => at,
                    _ => {
                        let at = world.parent_bone_at(a, &posed);
                        *last = Some((a, at));
                        at
                    }
                };
                at.map(|at| world.snapped(i, a, at, &posed))
            };
            poses.clear();
            if ids.len() >= parallel_min {
                ids.par_iter().with_min_len(256).map_init(|| None, |last, &i| pose(last, i)).collect_into_vec(&mut poses);
            } else {
                let mut last = None;
                poses.extend(ids.iter().map(|&i| pose(&mut last, i)));
            }
            for (&i, pose) in ids.iter().zip(&poses) {
                if let Some(pose) = *pose {
                    self.place_snapped(i as usize, pose);
                }
            }
            if deepest == 0 {
                kids = ids;
            }
        }
        self.follow_poses = poses;
        self.follow_waves = waves;
        self.follow_scratch = kids;
    }
}

impl Entity {
    /// Whether an aircraft on patrol, aggressive move or guard looks for an
    /// air staging pad by itself: fuel under 0.2, or health under 0.75 of
    /// full; either will do. Only one that uses fuel (`Physics.FuelUseTime`)
    /// and has the Dock command. Moho's test (MohoEngine.dll 0x10218c80, FA
    /// exe 0x62f030); the limits are its console variables
    /// `NeedRefuelThresholdRatio` and `NeedRepairThresholdRatio`, not
    /// blueprint fields.
    pub fn needs_air_staging(&self) -> bool {
        /// `RULEUCC_Dock`.
        const DOCK: u32 = 0x400000;
        let Some(u) = self.unit.as_deref() else { return false };
        u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air
            && self.attachment.is_none()
            && u.fuel_ratio >= Fx::ZERO
            && u.command_caps & DOCK != 0
            && (u.fuel_ratio.saturating_mul(Fx::from_num(5)) < Fx::ONE || self.health.saturating_mul(Fx::from_num(4)) < self.max_health.saturating_mul(Fx::from_num(3)))
    }

    pub fn position(&self) -> FxVec3 {
        self.position
    }

    /// Whether the spatial grid lists this entity (a live unit or prop):
    /// what a query over every cell would visit.
    pub fn in_grid(&self) -> bool {
        self.grid_cell != NOT_INDEXED
    }

    /// The point of this unit's build skirt nearest `from`, world space (its
    /// position for anything without unit data: props). Work orders aim here
    /// and build / assist ranges measure to it, so a builder's range need
    /// only touch the unit.
    pub fn skirt_point(&self, from: FxVec3) -> FxVec3 {
        let Some(u) = self.unit.as_deref() else { return self.position };
        let (x0, z0, x1, z1) = u.build_skirt;
        let d = from - self.position;
        let local = self.orientation.conjugate().rotate(FxVec3 { x: d.x, y: Fx::ZERO, z: d.z });
        let corner = FxVec3 { x: local.x.max(x0).min(x1), y: Fx::ZERO, z: local.z.max(z0).min(z1) };
        self.position + self.orientation.rotate(corner)
    }

    /// Whether `from` lies within `range` of this unit's build skirt (its
    /// build range to a work target): FAF's range is to the skirt, so the
    /// unit it reaches need only be touched, not held fully within it. Props
    /// (without unit data) measure to their centre.
    pub fn in_build_range(&self, from: FxVec3, range: Fx) -> bool {
        let p = self.skirt_point(from);
        let (dx, dz) = (p.x - from.x, p.z - from.z);
        dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)) <= range.saturating_mul(range)
    }

    /// The volume projectiles hit: the script override, else the blueprint's.
    pub fn collision_shape(&self) -> CollisionShape {
        self.cold.collision.unwrap_or(self.cold.base_collision)
    }

    /// Bone -1 ([`CENTRE_BONE`]): half the blueprint `SizeY` (the
    /// collision box's half height) above the origin, in the entity's frame;
    /// the origin without a box.
    pub fn collision_centre(&self) -> FxVec3 {
        match self.cold.base_collision {
            CollisionShape::Box { half, .. } => self.position + self.orientation.rotate(FxVec3 { x: Fx::ZERO, y: half.y, z: Fx::ZERO }),
            CollisionShape::Sphere { .. } | CollisionShape::None => self.position,
        }
    }

    /// World position of `bone` in its rest pose (manipulators not yet
    /// applied): the bone's precomputed mesh-space position, scaled, then
    /// rotated and translated by the entity transform. `None` -> origin.
    pub fn bone_world_position(&self, bone: Option<u32>) -> FxVec3 {
        self.bone_world_position_facing(bone, self.orientation)
    }

    /// [`Entity::bone_world_position`] were the entity facing `orientation`.
    pub fn bone_world_position_facing(&self, bone: Option<u32>, orientation: FxQuat) -> FxVec3 {
        let (Some(bone), Some(sk)) = (bone, &self.cold.skeleton) else { return self.position };
        let Some(&(pos, _)) = self.copied_bone(bone).or_else(|| sk.model.get(bone as usize)) else { return self.position };
        self.position + orientation.rotate(pos * self.cold.scale)
    }

    /// `bone`'s mesh-space frame in a copied pose (`TryCopyPose`), if held.
    fn copied_bone(&self, bone: u32) -> Option<&(FxVec3, FxQuat)> {
        let copied = &self.cold.copied_pose;
        if copied.is_empty() {
            return None;
        }
        copied.binary_search_by_key(&bone, |&(b, _)| b).ok().map(|i| &copied[i].1)
    }

    /// World orientation of `bone`'s rest frame (`None` -> the entity's).
    /// Turret bones are often modelled turned (the Fatboy's side turrets
    /// face sideways at rest); weapons aim in this frame, as FA's arcs are.
    pub fn bone_world_rotation(&self, bone: Option<u32>) -> FxQuat {
        let (Some(bone), Some(sk)) = (bone, &self.cold.skeleton) else { return self.orientation };
        match self.copied_bone(bone).or_else(|| sk.model.get(bone as usize)) {
            Some(&(_, r)) => self.orientation.mul(r),
            None => self.orientation,
        }
    }

    /// `bone` plus, if `children`, all its descendants (skeleton order).
    pub fn bone_set(&self, bone: u32, children: bool) -> Vec<u32> {
        let Some(sk) = &self.cold.skeleton else { return vec![bone] };
        let mut out = vec![bone];
        if children {
            // Parents precede children in .scm bone order, so one pass suffices.
            for (i, b) in sk.bones.iter().enumerate() {
                if b.parent.is_some_and(|p| out.contains(&p)) && !out.contains(&(i as u32)) {
                    out.push(i as u32);
                }
            }
        }
        out
    }
}

/// What an air staging platform gives the aircraft docked on it (blueprint
/// `AI`; defaults from moho's `RUnitBlueprintAI` constructor, MohoEngine.dll
/// 0x1010e210).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StagingService {
    /// `RefuelingMultiplier` (1): the docked aircraft's refuel rate x this.
    pub refuel_multiplier: Fx,
    /// `RefuelingRepairAmount` (20): health per second while damaged.
    pub repair_amount: Fx,
    /// `StagingPlatformScanRadius` (300): aircraft on patrol this close (2D)
    /// come to it by themselves.
    pub scan_radius: Fx,
    /// `RepairConsumeEnergy` (2) / `RepairConsumeMass` (0.5): asked of the
    /// economy each tick of repair.
    pub repair_energy: Fx,
    pub repair_mass: Fx,
    /// Also a `CARRIER`: unload orders launch its stored aircraft from where
    /// it is (moho's `CUnitCarrierLaunch`) instead of flying to the point.
    pub carrier: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(w: &mut EntityWorld) -> EntityId {
        w.spawn(EntityKind::Script, BlueprintKind::Unit, String::new(), None, FxVec3::default(), FxQuat::IDENTITY)
    }

    /// A unit at (x, z) with its build skirt (x0, z0, x1, z1) set around it.
    fn unit_with_skirt(w: &mut EntityWorld, x: f64, z: f64, skirt: (f64, f64, f64, f64)) -> EntityId {
        let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(x, 0.0, z), FxQuat::IDENTITY);
        let f = crate::engine::sim::math::from_lua;
        w.get_mut(id).unwrap().unit.as_mut().unwrap().build_skirt = (f(skirt.0), f(skirt.1), f(skirt.2), f(skirt.3));
        id
    }

    /// `FindClosestUnit`'s former finder, the reference for the nearest
    /// queries: every match, sorted by (distance squared, id), the first.
    fn nearest_sorted(w: &EntityWorld, cx: Fx, cz: Fx, accept: impl Fn(&Entity) -> bool) -> Option<EntityId> {
        let mut found: Vec<(Fx, EntityId)> = w.units().filter(|e| !e.destroyed && accept(e)).map(|e| (xz_dist2(e.position, cx, cz), e.id)).collect();
        found.sort_unstable();
        found.first().map(|&(_, id)| id)
    }

    /// Random layouts: mixed armies, categories, layers, a "known" bit,
    /// destroyed units, units off the map, on cell edges and stacked on one
    /// point (ties). The nearest queries match the sorted reference.
    #[test]
    fn nearest_unit_matches_sorted_reference() {
        use crate::engine::sim::layer::{Layer, LayerMask};
        use crate::engine::sim::rng::SimRng;
        let mut rng = SimRng::new(7);
        for layout in 0..60 {
            let mut w = EntityWorld::default();
            let size = [256, 512, 1024][layout % 3];
            w.set_bounds(size, size);
            let n = [0, 1, 5, 50, 400, 2000][layout % 6];
            // In [lo, hi).
            let r = |rng: &mut SimRng, lo: i64, hi: i64| rng.range_i64(lo, hi - 1);
            for _ in 0..n {
                let pos = match r(&mut rng, 0, 9) {
                    // Off the map, clamped into a border cell.
                    0 => FxVec3::from_f64(r(&mut rng, -300, size as i64 + 300) as f64, 0.0, r(&mut rng, -300, 0) as f64),
                    // On a cell edge.
                    1 => FxVec3::from_f64((r(&mut rng, 0, size as i64 / 32) * 32) as f64, 0.0, (r(&mut rng, 0, size as i64 / 32) * 32) as f64),
                    // Stacked: ties at equal distance.
                    2 => FxVec3::from_f64(100.0, 0.0, 100.0),
                    _ => FxVec3 { x: Fx::from_bits(r(&mut rng, 0, (size as i64) << 32)), y: Fx::ZERO, z: Fx::from_bits(r(&mut rng, 0, (size as i64) << 32)) },
                };
                let army = r(&mut rng, 0, 4) as u32;
                let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(army), pos, FxQuat::IDENTITY);
                let e = w.get_mut(id).unwrap();
                e.category_index = (r(&mut rng, 0, 4) > 0).then(|| r(&mut rng, 0, 5) as u32);
                e.unit.as_mut().unwrap().layer = [Layer::Land, Layer::Air, Layer::Water][r(&mut rng, 0, 3) as usize];
                if r(&mut rng, 0, 10) == 0 {
                    w.destroy(id);
                }
            }
            // Some move after spawning (re-celled).
            for id in 0..(n as EntityId / 10) {
                let p = FxVec3::from_f64(r(&mut rng, 0, size as i64) as f64, 0.0, r(&mut rng, 0, size as i64) as f64);
                w.set_position(id, p);
            }
            for _ in 0..40 {
                let (cx, cz) = match r(&mut rng, 0, 5) {
                    0 => (Fx::from_num(r(&mut rng, -500, size as i64 + 500)), Fx::from_num(r(&mut rng, -500, size as i64 + 500))),
                    1 => (Fx::from_num(100), Fx::from_num(100)),
                    _ => (Fx::from_bits(r(&mut rng, 0, (size as i64) << 32)), Fx::from_bits(r(&mut rng, 0, (size as i64) << 32))),
                };
                let (armies, cats) = (r(&mut rng, 1, 16) as u32, r(&mut rng, 1, 32) as u32);
                let layers = [None, Some(LayerMask::LAND), Some(LayerMask::AIR), Some(LayerMask::empty())][r(&mut rng, 0, 4) as usize];
                let salt = rng.next_u64();
                let filter = |e: &Entity| e.army.is_some_and(|a| armies & (1 << a) != 0) && e.category_index.is_some_and(|c| cats & (1 << c) != 0);
                let accept = |e: &Entity| layers.is_none_or(|l| e.unit.as_deref().is_some_and(|u| l.intersects(u.layer.mask()))) && (e.id as u64 ^ salt) % 3 != 0;
                let want = nearest_sorted(&w, cx, cz, |e| filter(e) && accept(e));
                assert_eq!(w.nearest_unit_scan(cx, cz, filter, accept), want, "scan, layout {layout} at ({cx}, {cz})");
            }
        }
    }

    /// No units, or none that matches: nothing.
    #[test]
    fn nearest_unit_without_a_match() {
        let mut w = EntityWorld::default();
        w.set_bounds(512, 512);
        assert_eq!(w.nearest_unit_scan(Fx::ZERO, Fx::ZERO, |_| true, |_| true), None);
        for i in 0..20 {
            w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(1), FxVec3::from_f64(i as f64 * 20.0, 0.0, 30.0), FxQuat::IDENTITY);
        }
        assert_eq!(w.nearest_unit_scan(Fx::from_num(9), Fx::ZERO, |e| e.army == Some(2), |_| true), None);
        assert_eq!(w.nearest_unit_scan(Fx::from_num(9), Fx::ZERO, |_| true, |e| e.army == Some(2)), None);
        assert_eq!(w.nearest_unit_scan(Fx::from_num(10), Fx::ZERO, |_| true, |_| true), Some(0), "a tie goes to the lower id");
    }

    /// probe_re2_build RECT: a tank 0.55 long each way at z 336.5 shows in
    /// thin rects anywhere over z 332..340, nowhere else.
    #[test]
    fn rect_queries_match_whole_four_unit_cells() {
        let mut w = EntityWorld::default();
        let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(800.5, 0.0, 336.5), FxQuat::IDENTITY);
        w.get_mut(id).unwrap().cold.base_collision = CollisionShape::Box { center: FxVec3::default(), half: FxVec3::from_f64(0.4, 0.3, 0.55) };
        let hits = |z: f64| !w.units_in_cells(Fx::from_num(799), Fx::from_num(z), Fx::from_num(802), Fx::from_num(z + 0.1)).is_empty();
        assert!(!hits(331.5) && hits(332.0) && hits(339.5) && !hits(340.0));
        let hx = |x: f64| !w.units_in_cells(Fx::from_num(x), Fx::from_num(336), Fx::from_num(x + 0.1), Fx::from_num(337)).is_empty();
        assert!(!hx(799.5) && hx(800.0) && hx(803.5) && !hx(804.0));
    }

    /// `GetEntitiesInRect` (dev/probes probe_entsinrect): units then props,
    /// each newest first; no projectiles; not the far, not the destroyed.
    #[test]
    fn entity_rect_query_lists_units_then_props_newest_first() {
        let mut w = EntityWorld::default();
        let at = |w: &mut EntityWorld, kind, x: f64| w.spawn(kind, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(x, 0.0, 10.5), FxQuat::IDENTITY);
        let t1 = at(&mut w, EntityKind::Unit, 10.5);
        let r1 = at(&mut w, EntityKind::Prop, 11.0);
        let _shot = at(&mut w, EntityKind::Projectile, 9.5);
        let t2 = at(&mut w, EntityKind::Unit, 10.0);
        let r2 = at(&mut w, EntityKind::Prop, 9.2);
        let _far = at(&mut w, EntityKind::Unit, 40.5);
        let gone = at(&mut w, EntityKind::Unit, 10.2);
        w.destroy(gone);
        w.finish_destroys();
        let q = w.entities_in_cells(Fx::from_num(9), Fx::from_num(10), Fx::from_num(11), Fx::from_num(11));
        assert_eq!(q, vec![t2, t1, r2, r1]);
    }

    /// A prop's top edges are open; its bottom edges and a unit's aren't
    /// (dev/probes probe_entsinrect `edge`).
    #[test]
    fn a_prop_edge_on_a_cell_line_stays_out_of_the_next_cell() {
        let mut w = EntityWorld::default();
        let rock = |w: &mut EntityWorld, x: f64| {
            let id = w.spawn(EntityKind::Prop, BlueprintKind::Prop, String::new(), None, FxVec3::from_f64(x, 0.0, 10.0), FxQuat::IDENTITY);
            w.get_mut(id).unwrap().cold.base_collision = CollisionShape::Box { center: FxVec3::default(), half: FxVec3::from_f64(1.5, 0.25, 0.5) };
            id
        };
        let (short, on, past) = (rock(&mut w, 18.4), rock(&mut w, 18.5), rock(&mut w, 18.6));
        let next = w.props_in_cells(Fx::from_num(20.2), Fx::from_num(9.9), Fx::from_num(20.3), Fx::from_num(10.1));
        assert!(!next.contains(&short) && !next.contains(&on) && next.contains(&past), "{next:?}");
    }

    /// dev/probes probe_reclaimrect (`GetReclaimablesInRect(Rect(360, 590,
    /// 420, 620))` on Seton's Clutch): a long box counts where it reaches once
    /// turned, and a rect whose end truncates onto a cell's first unit leaves
    /// that cell out.
    #[test]
    fn rect_queries_use_turned_boxes_and_truncated_rect_ends() {
        let mut w = EntityWorld::default();
        let fx = Fx::from_num;
        let prop = |w: &mut EntityWorld, x: f64, yaw: Fx, half: FxVec3| {
            let id = w.spawn(EntityKind::Prop, BlueprintKind::Prop, String::new(), None, FxVec3::from_f64(x, 0.0, 600.0), FxQuat::from_hpr(yaw, Fx::ZERO, Fx::ZERO));
            w.get_mut(id).unwrap().cold.base_collision = CollisionShape::Box { center: FxVec3::default(), half };
            id
        };
        // A tree group 10 long, 1 wide, 4.5 left of the rect: in only when turned across.
        let long = FxVec3::from_f64(0.5, 1.0, 5.0);
        let along = prop(&mut w, 355.5, Fx::ZERO, long);
        let across = prop(&mut w, 355.5, Fx::PI / fx(2), long);
        let q = w.props_in_cells(fx(360), fx(590), fx(370), fx(620));
        assert!(!q.contains(&along) && q.contains(&across), "{q:?}");
        // A thin prop in the cell 420..424: out until the rect's end reaches 421.
        let edge = prop(&mut w, 420.5, Fx::ZERO, FxVec3::from_f64(0.1, 0.1, 0.1));
        let has = |max_x: f64| w.props_in_cells(fx(410), fx(590), Fx::from_num(max_x), fx(620)).contains(&edge);
        assert!(!has(420.0) && !has(420.9) && has(421.0));
    }

    #[test]
    fn build_range_needs_only_touch_the_target_skirt() {
        let mut w = EntityWorld::default();
        // A 36 x 6 structure at (30, 0): its skirt reaches 18 and 3 out.
        let b = unit_with_skirt(&mut w, 30.0, 0.0, (-18.0, -3.0, 18.0, 3.0));
        let e = w.get(b).unwrap();
        let fx = Fx::from_num;
        // Along the long side the skirt edge is at x = 12: in range (touch)
        // while its centre is 23 out, out of range 7 steps further.
        assert!(e.in_build_range(FxVec3::from_f64(7.0, 0.0, 0.0), fx(5)), "the edge touches the range");
        assert!(!e.in_build_range(FxVec3::from_f64(5.0, 0.0, 0.0), fx(5)), "past the skirt");
        // Within the skirt itself.
        assert!(e.in_build_range(FxVec3::from_f64(30.0, 0.0, 0.0), fx(5)));
        // The skirt point towards it is the skirt's edge, not the middle.
        let p = e.skirt_point(FxVec3::from_f64(2.0, 0.0, 10.0));
        assert_eq!(p.x, fx(12), "nearest skirt point x");
        assert_eq!(p.z, fx(3), "nearest skirt point z");
    }

    #[test]
    fn props_measure_their_centre_as_before() {
        let mut w = EntityWorld::default();
        let prop = w.spawn(EntityKind::Prop, BlueprintKind::Prop, String::new(), None, FxVec3::from_f64(10.0, 0.0, 0.0), FxQuat::IDENTITY);
        let e = w.get(prop).unwrap();
        assert!(e.in_build_range(FxVec3::from_f64(14.0, 0.0, 0.0), Fx::from_num(4)));
        assert!(!e.in_build_range(FxVec3::from_f64(15.0, 0.0, 0.0), Fx::from_num(4)));
    }

    /// The follow pass in parallel waves gives what snapping each child in
    /// id order gives: chains through earlier- and later-id parents (a
    /// later-id parent's child lags it a tick), shared parents, a destroyed
    /// child and a gone parent, over several ticks of moving parents.
    #[test]
    fn follow_pass_waves_match_snapping_in_id_order() {
        use crate::engine::sim::rng::SimRng;
        let build = || {
            let mut rng = SimRng::new(5);
            let mut w = EntityWorld::default();
            let mut ids = Vec::new();
            for k in 0..3000 {
                let pos = FxVec3::from_f64((rng.next_u64() % 500) as f64, 0.0, (rng.next_u64() % 500) as f64);
                let yaw = Fx::from_num((rng.next_u64() % 628) as i64) / Fx::from_num(100);
                let kind = if k % 3 == 0 { EntityKind::Script } else { EntityKind::Unit };
                let id = w.spawn(kind, BlueprintKind::Unit, String::new(), None, pos, FxQuat::from_hpr(yaw, Fx::ZERO, Fx::ZERO));
                ids.push(id);
            }
            // Children: any parent, earlier or later in id order (chains form).
            for (k, &c) in ids.iter().enumerate() {
                if k % 4 == 0 {
                    continue;
                }
                let p = ids[(rng.next_u64() % ids.len() as u64) as usize];
                if p == c || w.get(p).unwrap().attachment.is_some_and(|a| a.parent == c) {
                    continue;
                }
                w.get_mut(c).unwrap().cold.parent_offset = FxVec3::from_f64((rng.next_u64() % 7) as f64 - 3.0, 1.0, (rng.next_u64() % 5) as f64);
                let parent_bone = (rng.next_u64() % 3 == 0).then_some(CENTRE_BONE);
                w.attach(c, Attachment { parent: p, parent_bone, self_bone: None });
            }
            w.destroy(ids[7]);
            let gone = ids[11];
            w.destroy(gone);
            w.finish_destroys();
            (w, ids)
        };
        let (mut serial, ids) = build();
        let (mut waves, _) = build();
        let (mut parallel, _) = build();
        for tick in 0..4 {
            // Every parent-less entity moves.
            for w in [&mut serial, &mut waves, &mut parallel] {
                for &id in &ids {
                    if w.get(id).is_some_and(|e| e.attachment.is_none() && !e.destroyed) {
                        let p = w.get(id).unwrap().position + FxVec3::from_f64(0.5 + tick as f64, 0.0, -0.25);
                        w.set_position(id, p);
                    }
                }
            }
            // The reference: each child snapped in turn, in id order.
            let mut kids: Vec<usize> = serial.children.iter().filter_map(|&(p, c)| serial.index(c).filter(|&i| serial.dense[i].attachment.is_some_and(|a| a.parent == p))).collect();
            kids.sort_unstable();
            for i in kids {
                if let Some(a) = serial.dense[i].attachment.filter(|_| !serial.dense[i].destroyed) {
                    serial.snap(i, a, &|_, _| None);
                }
            }
            waves.follow_attachments_posed_with(|_, _| None, usize::MAX);
            parallel.follow_attachments_posed_with(|_, _| None, 0);
            for &id in &ids {
                let pose = |w: &EntityWorld| w.get(id).map(|e| (e.position, e.orientation));
                assert_eq!(pose(&serial), pose(&waves), "tick {tick} entity {id}");
                assert_eq!(pose(&serial), pose(&parallel), "tick {tick} entity {id}");
            }
        }
        assert!(waves.follow_waves.iter().any(|&w| w >= 2), "no chains formed");
    }

    /// A ring hits a shape that reaches into it, even with its origin
    /// outside, and skips one its inner sphere touches (moho 0x102f5d30).
    #[test]
    fn ring_gathers_by_shape() {
        let mut w = EntityWorld::default();
        let at = |w: &mut EntityWorld, x: f64| {
            w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(x, 0.0, 0.0), FxQuat::IDENTITY)
        };
        let half = FxVec3::from_f64(1.0, 1.0, 1.0);
        let boxed = |w: &mut EntityWorld, x: f64| {
            let id = at(w, x);
            w.set_base_collision(id, CollisionShape::Box { center: FxVec3::default(), half });
            id
        };
        // Origins at 4.5 and 10.5, boxes reaching 3.5..5.5 and 9.5..11.5.
        let (straddles_inner, straddles_outer) = (boxed(&mut w, 4.5), boxed(&mut w, 10.5));
        let (inside, bare_inside, bare_outside) = (boxed(&mut w, 7.0), at(&mut w, 7.0), at(&mut w, 10.5));
        let ring = w.touching_shell(Indexed::Units, FxVec3::default(), Fx::from_num(5), Fx::from_num(10));
        assert_eq!(ring, vec![straddles_outer, inside, bare_inside]);
        assert!(!ring.contains(&straddles_inner) && !ring.contains(&bare_outside));
        // No inner radius: the area gather.
        let area = w.touching_sphere(Indexed::Units, FxVec3::default(), Fx::from_num(10));
        assert_eq!(area, vec![straddles_inner, straddles_outer, inside, bare_inside]);
    }

    /// With one big unit about, the gather box is wide; each candidate's
    /// own reach then passes over the small shapes out of reach. The result
    /// is every shape the sphere touches, as the full test over all.
    #[test]
    fn crowd_gather_matches_the_full_shape_test() {
        use crate::engine::sim::collision::sphere_touches;
        let mut w = EntityWorld::default();
        let big = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(60.0, 0.0, 60.0), FxQuat::IDENTITY);
        w.set_base_collision(big, CollisionShape::Box { center: FxVec3::from_f64(0.0, 8.0, 0.0), half: FxVec3::from_f64(10.0, 8.0, 10.0) });
        let mut ids = vec![big];
        for i in 0..400 {
            let (x, z) = ((i % 20) as f64 * 1.3 - 12.0, (i / 20) as f64 * 1.3 - 12.0);
            let turn = FxQuat::from_hpr(Fx::from_num(i as f64 * 0.37), Fx::from_num((i % 5) as f64 * 0.2), Fx::from_num((i % 7) as f64 * 0.15));
            let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), None, FxVec3::from_f64(x, (i % 3) as f64 * 0.5, z), turn);
            let shape = if i % 2 == 0 {
                CollisionShape::Box { center: FxVec3::from_f64(0.2, 0.4, -0.3), half: FxVec3::from_f64(0.5, 0.4, 0.9) }
            } else {
                CollisionShape::Sphere { center: FxVec3::from_f64(0.0, 0.5, 0.4), radius: Fx::from_num(0.6) }
            };
            w.set_base_collision(id, shape);
            ids.push(id);
        }
        for (c, r) in [((0.0, 0.0, 0.0), 0.5), ((2.1, 0.3, -1.7), 1.0), ((-5.0, 1.0, 4.0), 4.0), ((50.0, 0.0, 50.0), 1.0)] {
            let center = FxVec3::from_f64(c.0, c.1, c.2);
            let r = Fx::from_num(r);
            let mut want: Vec<EntityId> = ids
                .iter()
                .copied()
                .filter(|&id| {
                    let e = w.get(id).unwrap();
                    sphere_touches(center, r, e.position, e.orientation, &e.collision_shape())
                })
                .collect();
            want.sort_unstable();
            assert_eq!(w.touching_sphere(Indexed::Units, center, r), want);
        }
    }

    /// The reach index gives the same area-damage gathers and the same
    /// unit candidates (after the per-unit reach test callers apply) as
    /// the unit grid, on random crowds: units big and small, on and off the
    /// map, then some moved, reshaped, destroyed or spawned after the build,
    /// and past `ReachIndex::MAX_CHANGED` changes (index off).
    #[test]
    fn reach_index_matches_the_grid() {
        use crate::engine::sim::rng::SimRng;
        let mut rng = SimRng::new(23);
        let fx = |rng: &mut SimRng, lo: i64, span: u64| Fx::from_bits(((lo << 32) as i128 + (rng.next_u64() % (span << 32)) as i128) as i64);
        let shape = |rng: &mut SimRng| {
            let big = rng.next_u64() % 15 == 0;
            let h = |rng: &mut SimRng| if big { fx(rng, 2, 25) } else { fx(rng, 0, 2) + Fx::from_num(0.1) };
            match rng.next_u64() % 3 {
                0 => CollisionShape::None,
                1 => CollisionShape::Sphere { center: FxVec3 { x: fx(rng, -1, 2), y: fx(rng, 0, 1), z: fx(rng, -1, 2) }, radius: h(rng) },
                _ => CollisionShape::Box { center: FxVec3 { x: fx(rng, -1, 2), y: fx(rng, 0, 1), z: fx(rng, -1, 2) }, half: FxVec3 { x: h(rng), y: h(rng), z: h(rng) } },
            }
        };
        let turn = |rng: &mut SimRng| FxQuat::from_hpr(fx(rng, -3, 6), fx(rng, -1, 2), fx(rng, -1, 2));
        let place = |rng: &mut SimRng| FxVec3 { x: fx(rng, -30, 320), y: fx(rng, 0, 4), z: fx(rng, -30, 320) };
        let reach_of = |w: &EntityWorld, id: EntityId| crate::engine::sim::collision::reach(&w.get(id).unwrap().collision_shape());
        let mut segment_hits = 0;
        for layout in 0..40 {
            let mut w = EntityWorld::default();
            w.set_bounds(256, 256);
            let mut ids = Vec::new();
            let n = 100 + rng.next_u64() % 600;
            // Packed into a corner in some layouts (a crowd), spread in others.
            for _ in 0..n {
                let mut p = place(&mut rng);
                if layout % 2 == 0 {
                    p.x /= Fx::from_num(8);
                    p.z /= Fx::from_num(8);
                }
                let q = turn(&mut rng);
                let army = [None, Some(0), Some(1), Some(2)][(rng.next_u64() % 4) as usize];
                let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), army, p, q);
                let s = shape(&mut rng);
                w.set_base_collision(id, s);
                ids.push(id);
            }
            w.index_unit_reaches();
            assert!(w.reach_index.is_on());
            // Changes after the build: a few, or (some layouts) too many.
            if layout % 5 == 4 {
                for &id in &ids[..=ReachIndex::MAX_CHANGED] {
                    let p = place(&mut rng);
                    w.set_position(id, p);
                }
            }
            for _ in 0..rng.next_u64() % 20 {
                let id = ids[(rng.next_u64() % ids.len() as u64) as usize];
                match rng.next_u64() % 4 {
                    0 => {
                        let p = place(&mut rng);
                        w.set_position(id, p);
                    }
                    1 => {
                        let s = shape(&mut rng);
                        w.set_base_collision(id, s);
                    }
                    2 => {
                        w.destroy(id);
                    }
                    _ => {
                        let p = place(&mut rng);
                        let q = turn(&mut rng);
                        let army = [None, Some(0), Some(1), Some(2)][(rng.next_u64() % 4) as usize];
                        let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), army, p, q);
                        let s = shape(&mut rng);
                        w.set_base_collision(id, s);
                        ids.push(id);
                    }
                }
            }
            assert_eq!(w.reach_index.is_on(), layout % 5 != 4, "layout {layout}");
            for _ in 0..60 {
                let c = place(&mut rng);
                let (r, min_r) = (fx(&mut rng, 0, 12), if rng.next_u64() % 3 == 0 { fx(&mut rng, 0, 3) } else { Fx::ZERO });
                let indexed = w.touching_shell(Indexed::Units, c, min_r, r);
                // A box query, through the index and through the grid, after
                // the per-unit test the callers make.
                let (x0, z0) = (c.x, c.z);
                let (x1, z1) = (x0 + fx(&mut rng, 0, 40), z0 + fx(&mut rng, 0, 40));
                let near = |w: &EntityWorld, out: &mut Vec<EntityId>| {
                    out.retain(|&id| {
                        let e = w.get(id).unwrap();
                        let r = reach_of(w, id);
                        !e.destroyed && e.position.x >= x0 - r && e.position.x <= x1 + r && e.position.z >= z0 - r && e.position.z <= z1 + r
                    });
                    out.sort_unstable();
                    let len = out.len();
                    out.dedup();
                    assert_eq!(out.len(), len, "a unit listed twice");
                };
                let mut from_index = Vec::new();
                w.units_reaching(x0, z0, x1, z1, &mut from_index);
                near(&w, &mut from_index);
                let mut from_grid = Vec::new();
                w.grid.for_each_reaching(x0, z0, x1, z1, w.unit_reach, |id| from_grid.push(id));
                near(&w, &mut from_grid);
                assert_eq!(from_index, from_grid, "layout {layout}");
                // Every live unit's full shape test.
                let want: Vec<EntityId> = ids
                    .iter()
                    .copied()
                    .filter(|&id| {
                        let e = w.get(id).unwrap();
                        if !e.in_grid() {
                            return false;
                        }
                        match e.collision_shape() {
                            CollisionShape::None => {
                                let d = e.position - c;
                                let d2 = d.x.saturating_mul(d.x).saturating_add(d.y.saturating_mul(d.y)).saturating_add(d.z.saturating_mul(d.z));
                                d2 <= r.saturating_mul(r) && (min_r == Fx::ZERO || d2 > min_r.saturating_mul(min_r))
                            }
                            shape => {
                                use crate::engine::sim::collision::sphere_touches;
                                !(min_r > Fx::ZERO && sphere_touches(c, min_r, e.position, e.orientation, &shape)) && sphere_touches(c, r, e.position, e.orientation, &shape)
                            }
                        }
                    })
                    .collect();
                assert_eq!(indexed, want, "layout {layout}");
                // A segment (a beam, a projectile's step): the units it
                // hits, from the candidates and from every live unit.
                // Short (beams, projectile steps), degenerate, or long
                // enough that `segment_hit` saturates.
                let to = match rng.next_u64() % 4 {
                    0 => c,
                    1 => place(&mut rng),
                    _ => c + FxVec3 { x: fx(&mut rng, -40, 80), y: fx(&mut rng, -3, 6), z: fx(&mut rng, -40, 80) },
                };
                // As the beam and projectile tests do: the segment's box,
                // padded by the unit's reach, holds it, then the shape test
                // (which on a long segment can report a hit off the line).
                let (lo, hi) = (FxVec3 { x: c.x.min(to.x), y: c.y.min(to.y), z: c.z.min(to.z) }, FxVec3 { x: c.x.max(to.x), y: c.y.max(to.y), z: c.z.max(to.z) });
                let hit = |w: &EntityWorld, id: EntityId| {
                    let e = w.get(id).unwrap();
                    let (p, r) = (e.position, reach_of(w, id));
                    e.in_grid()
                        && p.x >= lo.x - r && p.x <= hi.x + r && p.y >= lo.y - r && p.y <= hi.y + r && p.z >= lo.z - r && p.z <= hi.z + r
                        && crate::engine::sim::collision::segment_hit(c, to, p, e.orientation, &e.collision_shape()).is_some()
                };
                let mut got = Vec::new();
                // Leaving out one army's units, as a beam leaves out its
                // allies.
                let skip = (rng.next_u64() % 3) as u32;
                w.units_on_segment(c, to, |a| a == skip, &mut got);
                got.retain(|&id| w.get(id).unwrap().army != Some(skip));
                got.retain(|&id| hit(&w, id));
                got.sort_unstable();
                let want: Vec<EntityId> = ids.iter().copied().filter(|&id| hit(&w, id) && w.get(id).unwrap().army != Some(skip)).collect();
                assert_eq!(got, want, "layout {layout}");
                segment_hits += want.len();
            }
        }
        assert!(segment_hits > 100, "{segment_hits} segment hits");
    }

    /// Destroying a parent detaches its current children only: one detached
    /// by a script (stale index pair) and re-attached elsewhere keeps its
    /// new parent.
    #[test]
    fn destroy_detaches_only_current_children() {
        let mut w = EntityWorld::default();
        let (p, q) = (spawn(&mut w), spawn(&mut w));
        let (a, b, c) = (spawn(&mut w), spawn(&mut w), spawn(&mut w));
        let to = |parent| Attachment { parent, parent_bone: None, self_bone: None };
        w.attach(a, to(p));
        w.attach(b, to(p));
        w.attach(c, to(q));
        // A script detach clears the field directly, then b moves to q.
        w.get_mut(b).unwrap().attachment = None;
        w.attach(b, to(q));
        w.destroy(p);
        w.finish_destroys();
        assert!(w.get(a).unwrap().attachment.is_none());
        assert_eq!(w.get(b).unwrap().attachment.map(|x| x.parent), Some(q));
        assert_eq!(w.get(c).unwrap().attachment.map(|x| x.parent), Some(q));
        w.destroy(q);
        w.finish_destroys();
        assert!(w.get(b).unwrap().attachment.is_none() && w.get(c).unwrap().attachment.is_none());
    }

    #[test]
    fn attached_entities_follow_their_parent_with_offset() {
        let mut w = EntityWorld::default();
        let (parent, child) = (spawn(&mut w), spawn(&mut w));
        w.attach(child, Attachment { parent, parent_bone: None, self_bone: None });
        w.set_parent_offset(child, FxVec3::from_f64(0.0, 2.0, 1.0));
        // Parent moves and turns a quarter (heading +x): the offset turns too.
        let (q, _, _) = FxQuat::from_heading(Fx::FRAC_PI_2);
        w.set_transform(parent, FxVec3::from_f64(10.0, 0.0, 5.0), q);
        w.follow_attachments();
        let c = w.get(child).unwrap();
        let p = c.position();
        assert!((p.x.to_num::<f64>() - 11.0).abs() < 1e-6 && (p.y.to_num::<f64>() - 2.0).abs() < 1e-6 && (p.z.to_num::<f64>() - 5.0).abs() < 1e-6, "{p:?}");
        assert_eq!(c.orientation, q, "takes the parent's facing");
    }

    #[test]
    fn destroy_queues_then_detaches_and_is_idempotent() {
        let mut w = EntityWorld::default();
        let (parent, child) = (spawn(&mut w), spawn(&mut w));
        w.attach(child, Attachment { parent, parent_bone: None, self_bone: None });
        assert!(w.destroy(parent));
        assert!(w.get(parent).unwrap().destroyed);
        assert!(!w.get(parent).unwrap().gone);
        // Still attached until its OnDestroy (moho's drain at the end of the beat).
        assert_eq!(w.get(child).unwrap().attachment.map(|a| a.parent), Some(parent));
        assert!(!w.destroy(parent));
        assert!(!w.destroy(999));
        w.finish_destroys();
        assert_eq!(w.get(child).unwrap().attachment, None);
        assert!(w.get(parent).unwrap().gone);
        assert_eq!(w.next_destroyed(), None);
    }

    /// The queue drains first destroyed first, including destroys made
    /// during the drain (they go to the back, not run nested).
    #[test]
    fn destroy_queue_is_fifo() {
        let mut w = EntityWorld::default();
        let ids: Vec<EntityId> = (0..4).map(|_| spawn(&mut w)).collect();
        w.destroy(ids[2]);
        w.destroy(ids[0]);
        assert_eq!(w.next_destroyed(), Some(ids[2]));
        w.destroy(ids[3]);
        assert_eq!(w.next_destroyed(), Some(ids[0]));
        assert_eq!(w.next_destroyed(), Some(ids[3]));
        assert_eq!(w.next_destroyed(), None);
    }

    #[test]
    fn compact_keeps_id_order_and_never_reuses_ids() {
        let mut w = EntityWorld::default();
        let ids: Vec<EntityId> = (0..5).map(|_| spawn(&mut w)).collect();
        assert!(w.compact().is_empty(), "nothing destroyed: no-op");
        w.destroy(ids[1]);
        w.destroy(ids[3]);
        assert!(w.compact().is_empty(), "not freed until OnDestroy has run");
        w.finish_destroys();
        assert!(w.get(ids[3]).is_some(), "record survives until compaction");
        assert_eq!(w.compact(), vec![ids[1], ids[3]]);
        assert!(w.get(ids[1]).is_none() && w.get(ids[3]).is_none());
        assert_eq!(w.get(ids[4]).unwrap().id, ids[4]);
        let fresh = spawn(&mut w);
        assert_eq!(fresh, 5, "ids are never reused");
        let order: Vec<EntityId> = w.iter().map(|e| e.id).collect();
        assert_eq!(order, vec![0, 2, 4, 5]);
        assert!(!w.destroy(ids[1]), "a removed id stays gone");
    }

    #[test]
    fn compaction_waits_for_an_eighth_destroyed() {
        let mut w = EntityWorld::default();
        let ids: Vec<EntityId> = (0..16).map(|_| spawn(&mut w)).collect();
        w.destroy(ids[3]);
        w.finish_destroys();
        assert!(w.compact().is_empty(), "1/16 destroyed: deferred");
        assert!(w.get(ids[3]).is_some_and(|e| e.destroyed), "still flagged meanwhile");
        w.destroy(ids[7]);
        w.finish_destroys();
        assert_eq!(w.compact(), vec![ids[3], ids[7]], "2/16 = 1/8: compacts");
        assert_eq!(w.len(), 14);
    }

    #[test]
    fn grid_queries_match_brute_force() {
        use crate::engine::sim::rng::SimRng;
        let mut rng = SimRng::new(7);
        let coord = |rng: &mut SimRng| Fx::from_num((rng.next_u64() % 1200) as i32 - 100); // incl. off-map
        let mut w = EntityWorld::default();
        w.set_bounds(1024, 1024);
        let unit = |w: &mut EntityWorld, x: Fx, z: Fx| {
            w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(1), FxVec3 { x, y: Fx::ZERO, z }, FxQuat::IDENTITY)
        };
        let mut ids = Vec::new();
        for _ in 0..400 {
            let (x, z) = (coord(&mut rng), coord(&mut rng));
            ids.push(unit(&mut w, x, z));
        }
        spawn(&mut w); // non-units are never returned
        let mut props = Vec::new();
        for _ in 0..200 {
            let (x, z) = (coord(&mut rng), coord(&mut rng));
            props.push(w.spawn(EntityKind::Prop, BlueprintKind::Prop, String::new(), None, FxVec3 { x, y: Fx::from_num(3), z }, FxQuat::IDENTITY));
        }
        for (i, &id) in props.iter().enumerate() {
            match i % 5 {
                0 => w.set_position(id, FxVec3 { x: coord(&mut rng), y: Fx::ZERO, z: coord(&mut rng) }),
                1 => {
                    w.destroy(id);
                }
                _ => {}
            }
        }
        for (i, &id) in ids.iter().enumerate() {
            if i % 3 == 0 {
                let (x, z) = (coord(&mut rng), coord(&mut rng));
                w.set_position(id, FxVec3 { x, y: Fx::ZERO, z });
            }
            if i % 7 == 0 {
                w.destroy(id);
            }
        }
        for _ in 0..50 {
            let (cx, cz, r) = (coord(&mut rng), coord(&mut rng), Fx::from_num((rng.next_u64() % 200) as i32));
            let brute: Vec<EntityId> = w
                .iter()
                .filter(|e| e.kind == EntityKind::Unit && !e.destroyed)
                .filter(|e| {
                    let (dx, dz) = (e.position.x - cx, e.position.z - cz);
                    dx * dx + dz * dz <= r * r
                })
                .map(|e| e.id)
                .collect();
            assert_eq!(w.units_in_circle(cx, cz, r), brute);
            let (x1, z1) = (cx + r, cz + r);
            let brute: Vec<EntityId> = w
                .iter()
                .filter(|e| e.kind == EntityKind::Unit && !e.destroyed)
                .filter(|e| (cx..=x1).contains(&e.position.x) && (cz..=z1).contains(&e.position.z))
                .map(|e| e.id)
                .collect();
            assert_eq!(w.units_in_rect(cx, cz, x1, z1), brute);
            let brute: Vec<EntityId> = w
                .iter()
                .filter(|e| e.kind == EntityKind::Prop && !e.destroyed)
                .filter(|e| (cx..=x1).contains(&e.position.x) && (cz..=z1).contains(&e.position.z))
                .map(|e| e.id)
                .collect();
            assert_eq!(w.props_in_rect(cx, cz, x1, z1), brute);
            let center = FxVec3 { x: cx, y: Fx::ONE, z: cz };
            let min_r = r / 2;
            for (which, kind) in [(Indexed::Units, EntityKind::Unit), (Indexed::Props, EntityKind::Prop)] {
                let brute: Vec<EntityId> = w
                    .iter()
                    .filter(|e| e.kind == kind && !e.destroyed)
                    .filter(|e| {
                        let d = e.position - center;
                        let d2 = d.x * d.x + d.y * d.y + d.z * d.z;
                        d2 <= r * r && d2 > min_r * min_r
                    })
                    .map(|e| e.id)
                    .collect();
                assert_eq!(w.in_shell(which, center, min_r, r), brute);
            }
        }
    }

    /// The volume index against a brute-force pass over every entity: the
    /// live shields and script entities with a shape whose reach box
    /// overlaps the query box are all found, in id order.
    fn volumes_brute(w: &EntityWorld, min_x: Fx, min_z: Fx, max_x: Fx, max_z: Fx) -> Vec<EntityId> {
        w.iter()
            .filter(|e| matches!(e.kind, EntityKind::Shield | EntityKind::Script) && !e.destroyed)
            .filter(|e| {
                let shape = e.collision_shape();
                let r = crate::engine::sim::collision::reach(&shape);
                let p = e.position();
                shape != CollisionShape::None && p.x + r >= min_x && p.x - r <= max_x && p.z + r >= min_z && p.z - r <= max_z
            })
            .map(|e| e.id)
            .collect()
    }

    /// Every brute-force hit is in the index's answer, which is in id order
    /// with no repeats, and nothing in it lacks a shape or is destroyed.
    fn check_volumes(w: &EntityWorld, rng: &mut crate::engine::sim::rng::SimRng) {
        let coord = |rng: &mut crate::engine::sim::rng::SimRng| Fx::from_num((rng.next_u64() % 1200) as i32 - 100);
        let mut got = Vec::new();
        for _ in 0..60 {
            let (x, z, r) = (coord(rng), coord(rng), Fx::from_num((rng.next_u64() % 120) as i32));
            w.volumes_in(x - r, z - r, x + r, z + r, &mut got);
            let want = volumes_brute(w, x - r, z - r, x + r, z + r);
            assert!(want.iter().all(|id| got.binary_search(id).is_ok()), "missed: want {want:?} got {got:?}");
            assert!(got.windows(2).all(|p| p[0] < p[1]), "id order, no repeats");
            assert!(got.iter().all(|&id| w.get(id).is_some_and(|e| !e.destroyed && e.collision_shape() != CollisionShape::None)));
        }
        let listed: Vec<EntityId> = w.volumes().map(|e| e.id).collect();
        let all = volumes_brute(w, Fx::MIN / 2, Fx::MIN / 2, Fx::MAX / 2, Fx::MAX / 2);
        assert_eq!(listed, all, "volumes() is every indexed entity, ascending");
    }

    /// Shields (bubbles spanning many cells) and script spheres stay
    /// indexed through spawn, moves, shape changes (a bubble going down and
    /// up), destroys, compaction and a save / load.
    #[test]
    fn volume_index_stays_in_sync() {
        use crate::engine::sim::rng::SimRng;
        let mut rng = SimRng::new(11);
        let coord = |rng: &mut SimRng| Fx::from_num((rng.next_u64() % 1200) as i32 - 100);
        let mut w = EntityWorld::default();
        w.set_bounds(1024, 1024);
        let mut ids = Vec::new();
        for i in 0..120 {
            let kind = [EntityKind::Shield, EntityKind::Script, EntityKind::Unit, EntityKind::Projectile][i % 4];
            let p = FxVec3 { x: coord(&mut rng), y: Fx::ZERO, z: coord(&mut rng) };
            let id = w.spawn(kind, BlueprintKind::Unit, String::new(), Some(1), p, FxQuat::IDENTITY);
            let radius = Fx::from_num((rng.next_u64() % 90) as i32 + 1);
            let shape = if i % 5 == 0 {
                CollisionShape::Box { center: FxVec3::from_f64(0.0, 1.0, 2.0), half: FxVec3 { x: radius, y: radius, z: radius } }
            } else {
                CollisionShape::Sphere { center: FxVec3::from_f64(0.0, -1.75, 0.0), radius }
            };
            w.set_collision_override(id, Some(shape));
            ids.push(id);
        }
        // Spawned without a shape: not listed.
        w.spawn(EntityKind::Shield, BlueprintKind::Unit, String::new(), None, FxVec3::default(), FxQuat::IDENTITY);
        check_volumes(&w, &mut rng);
        for round in 0..6 {
            for (i, &id) in ids.iter().enumerate() {
                match (i + round) % 7 {
                    0 | 1 => w.set_position(id, FxVec3 { x: coord(&mut rng), y: Fx::ZERO, z: coord(&mut rng) }),
                    // Small steps (a bubble on a moving unit).
                    2 => {
                        let p = w.get(id).unwrap().position();
                        w.set_transform(id, p + FxVec3::from_f64(7.0, 0.0, -5.0), FxQuat::from_heading(Fx::from_num(round)).0);
                    }
                    // Down and back up.
                    3 => w.set_collision_override(id, Some(CollisionShape::None)),
                    4 => w.set_collision_override(id, None),
                    5 => w.set_base_collision(id, CollisionShape::Sphere { center: FxVec3::default(), radius: Fx::from_num(40) }),
                    _ => {}
                }
            }
            check_volumes(&w, &mut rng);
        }
        for &id in ids.iter().step_by(3) {
            w.destroy(id);
        }
        check_volumes(&w, &mut rng);
        w.finish_destroys();
        assert!(!w.compact_now().is_empty());
        check_volumes(&w, &mut rng);
        // Attached bubbles follow their parent and stay listed where they are.
        let parent = ids[1];
        let shield = ids[4];
        w.attach(shield, Attachment { parent, parent_bone: None, self_bone: None });
        w.set_position(parent, FxVec3::from_f64(900.0, 0.0, 30.0));
        w.follow_attachments();
        check_volumes(&w, &mut rng);
        // A save and load keeps the index.
        let bytes = postcard::to_allocvec(&w).unwrap();
        let mut loaded: EntityWorld = postcard::from_bytes(&bytes).unwrap();
        check_volumes(&loaded, &mut rng);
        let id = ids[2];
        loaded.set_position(id, FxVec3::from_f64(10.0, 0.0, 10.0));
        check_volumes(&loaded, &mut rng);
        // Re-sizing the grids re-lists everything.
        loaded.set_bounds(2048, 2048);
        check_volumes(&loaded, &mut rng);
    }

    /// Each army's unit list matches filtering every entity, through
    /// spawns (props and armyless entities mixed in), destroys, compaction
    /// and a save / load.
    #[test]
    fn army_unit_lists_stay_in_sync() {
        let mut w = EntityWorld::default();
        let mut ids = Vec::new();
        for i in 0..200u32 {
            let (kind, army) = match i % 5 {
                0 => (EntityKind::Prop, None),
                1 => (EntityKind::Projectile, Some(i % 3)),
                _ => (EntityKind::Unit, Some(i % 7)),
            };
            ids.push(w.spawn(kind, BlueprintKind::Unit, String::new(), army, FxVec3::default(), FxQuat::IDENTITY));
        }
        let check = |w: &EntityWorld| {
            for army in 0..9 {
                let got: Vec<EntityId> = w.units_of(army).map(|e| e.id).collect();
                let want: Vec<EntityId> = w.iter().filter(|e| e.kind == EntityKind::Unit && e.army == Some(army)).map(|e| e.id).collect();
                assert_eq!(got, want, "army {army}");
            }
        };
        check(&w);
        for &id in ids.iter().step_by(4) {
            w.destroy(id);
        }
        check(&w);
        w.finish_destroys();
        assert!(!w.compact_now().is_empty());
        check(&w);
        w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(12), FxVec3::default(), FxQuat::IDENTITY);
        check(&w);
        let loaded: EntityWorld = postcard::from_bytes(&postcard::to_allocvec(&w).unwrap()).unwrap();
        check(&loaded);
        assert_eq!(loaded.units_of(12).count(), 1);
    }

    /// An attached unit takes its parent unit's layer (moho's
    /// `MotionTick` 0x10298ac3; `probe_padtarget` air-att: a finished
    /// `uea0101` attached to an air factory reads `Land`), except a
    /// buildee: unfinished, or the parent's focus entity.
    #[test]
    fn attached_units_take_their_parents_layer() {
        use crate::engine::sim::layer::Layer;
        use crate::engine::sim::movement::MotionKind;
        let mut w = EntityWorld::default();
        let unit = |w: &mut EntityWorld, layer, kind| {
            let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
            let u = w.get_mut(id).unwrap().unit.as_deref_mut().unwrap();
            u.layer = layer;
            u.motion_params.kind = kind;
            id
        };
        let factory = unit(&mut w, Layer::Land, MotionKind::None);
        let (plane, built, focused) = (unit(&mut w, Layer::Air, MotionKind::Air), unit(&mut w, Layer::Air, MotionKind::Air), unit(&mut w, Layer::Air, MotionKind::Air));
        let fixed = unit(&mut w, Layer::Air, MotionKind::None);
        let on = |parent| Attachment { parent, parent_bone: None, self_bone: None };
        let other = unit(&mut w, Layer::Land, MotionKind::None);
        for c in [plane, built, fixed] {
            w.attach(c, on(factory));
        }
        w.attach(focused, on(other));
        w.get_mut(built).unwrap().fraction_complete = Fx::from_num(0.5);
        w.get_mut(other).unwrap().unit.as_deref_mut().unwrap().focus = Some(focused);
        let mut out = Vec::new();
        w.parent_layers_into(&mut out);
        assert_eq!(out, vec![(plane, Layer::Land)]);
        // The focus moves on (the build is done): the parent's layer.
        w.get_mut(other).unwrap().unit.as_deref_mut().unwrap().focus = None;
        w.parent_layers_into(&mut out);
        assert_eq!(out, vec![(plane, Layer::Land), (focused, Layer::Land)]);
    }

    /// The attach index lists what's attached now, in id order, and the
    /// follow pass drops pairs a script detach or a removal left behind.
    #[test]
    fn attach_index_lists_live_attachments() {
        let mut w = EntityWorld::default();
        let (p, q) = (spawn(&mut w), spawn(&mut w));
        let kids: Vec<EntityId> = (0..6).map(|_| spawn(&mut w)).collect();
        let to = |parent| Attachment { parent, parent_bone: None, self_bone: None };
        for (i, &k) in kids.iter().enumerate() {
            w.attach(k, to(if i % 2 == 0 { p } else { q }));
        }
        let mut out = Vec::new();
        w.attached_into(&mut out);
        assert_eq!(out, kids);
        // A script detach, a re-attach elsewhere, a destroyed child removed.
        w.get_mut(kids[0]).unwrap().attachment = None;
        w.attach(kids[2], to(q));
        w.destroy(kids[5]);
        w.finish_destroys();
        w.compact_now();
        w.attached_into(&mut out);
        assert_eq!(out, vec![kids[1], kids[2], kids[3], kids[4]]);
        assert_eq!(w.attached_to(p), vec![kids[4]]);
        assert_eq!(w.attached_to(q), vec![kids[1], kids[2], kids[3]]);
        // Following moves the live children and prunes the stale pairs.
        w.set_position(p, FxVec3::from_f64(5.0, 0.0, 5.0));
        w.follow_attachments();
        assert_eq!(w.children.len(), 4, "stale pairs dropped");
        assert_eq!(w.get(kids[4]).unwrap().position(), FxVec3::from_f64(5.0, 0.0, 5.0));
        assert_eq!(w.get(kids[0]).unwrap().position(), FxVec3::default(), "detached: stays");
        let loaded: EntityWorld = postcard::from_bytes(&postcard::to_allocvec(&w).unwrap()).unwrap();
        loaded.attached_into(&mut out);
        assert_eq!(out, vec![kids[1], kids[2], kids[3], kids[4]]);
    }

    #[test]
    fn hot_entity_stays_small() {
        // Every system pass streams this struct; grow it deliberately.
        assert!(std::mem::size_of::<Entity>() <= 160, "Entity is {} bytes", std::mem::size_of::<Entity>());
    }
}
