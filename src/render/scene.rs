//! The 3D scene drawn from sim snapshots: terrain heightfield, water, and
//! every entity as its model (`models`), or as a box (its collision volume)
//! in army colour when its model failed to load.
//!
//! Entities are interpolated between the last two snapshots: snapshots
//! arrive every sim tick (100 ms) and the frame shows the state `alpha` of
//! the way from the previous one to the latest, so motion is smooth at any
//! frame rate (one tick of display latency).
//!
//! The GPU does that per entity: each tick's entities go up once as the
//! entity table (`table.rs`), and each frame its compute passes blend them,
//! pick each view's meshes and their levels of detail, list them per mesh
//! asset and pose their bones (`frame_compute.rs`). The CPU's part of a
//! frame's meshes is the draw list: which mesh assets a view might draw,
//! from the tick's cell grid ([`Scene::mesh_draws`]), each one texture bind
//! and one indirect draw. Where the CPU needs an entity as the frame draws
//! it (a selected unit's bracket, an effect's bone) it blends
//! that one on demand ([`Drawn`]).

use super::gpu_prof::Timed;
use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};
use wgpu::util::DeviceExt;

use crate::engine::snapshot::{EntityView, Props, Sighting, Snapshot, TerrainView, ViewKind};

use super::camera::{Camera, LodPlane};
use super::frame_compute::MAIN_LIST;

pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// The terrain's level of detail: the coarsest whose cells are at most this
/// many pixels across at the camera's target. Below about 3 pixels a GPU
/// spends more on the triangles than on what they show; at 8, ridge lines
/// (lit by the mesh's own normals) turn jagged.
const TERRAIN_LOD_PIXELS: f32 = 5.0;

/// The terrain mesh: one vertex buffer, an index buffer per level of
/// detail (every 1st, 2nd, 4th, 8th vertex; the same triangulation), each
/// laid out tile by tile so a frame draws the tiles in view.
struct TerrainMesh {
    vertices: wgpu::Buffer,
    lods: Vec<TerrainLod>,
    /// Each tile's bounding sphere (centre, radius), tiles row-major.
    tile_bounds: Vec<(Vec3, f32)>,
}

struct TerrainLod {
    indices: wgpu::Buffer,
    tiles: Vec<std::ops::Range<u32>>,
    /// Its sample step in height samples (world units).
    step: u32,
}
const TICK_SECONDS: f32 = 0.1;

use super::globals::Globals;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TerrainVertex {
    position: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BoxVertex {
    position: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    model: [[f32; 4]; 4],
    color: [f32; 4],
}

const SHADER: &str = include_str!(concat!(env!("OUT_DIR"), "/scene.wgsl"));

/// An army's colour (`table` from [`Scene::army_rgb`], index = army - 1);
/// our palette for an army the sim sent none for, neutral grey for none.
pub(crate) fn army_color(table: &[[f32; 3]], army: u32) -> [f32; 3] {
    let i = army.checked_sub(1).map(|i| i as usize);
    i.and_then(|i| table.get(i).copied()).unwrap_or_else(|| crate::engine::api::colors::rgb(crate::engine::api::colors::fallback_army_color(army)))
}

/// A unit or structure short of finished (drawn translucent when its mesh
/// has no build technique). Not a prop: a partly reclaimed wreck or tree has
/// a fraction under 1 too, and moho draws it as it was.
fn under_construction(e: &EntityView) -> bool {
    e.build < 1.0 && matches!(e.kind, ViewKind::Unit | ViewKind::Structure)
}

fn entity_color(e: &EntityView, army_rgb: &[[f32; 3]]) -> [f32; 4] {
    let [r, g, b] = match e.kind {
        ViewKind::Projectile => [1.0, 0.9, 0.4],
        ViewKind::Prop => [0.35, 0.42, 0.28],
        _ => army_color(army_rgb, e.army),
    };
    // Structures a little darker; constructions translucent.
    let k = if e.kind == ViewKind::Structure { 0.8 } else { 1.0 };
    let a = if under_construction(e) { 0.45 } else { 1.0 };
    [r * k, g * k, b * k, a]
}

/// What the prepare reads of a view's camera.
#[derive(Clone, Copy, Debug)]
pub struct CamView {
    pub eye: Vec3,
    pub target: Vec3,
    pub view_proj: Mat4,
    /// The zoom, which strategic icons show by.
    pub zoom: f32,
    /// [`Camera::lod_factor`].
    pub lod_factor: f32,
}

impl CamView {
    pub fn of(c: &Camera) -> Self {
        Self { eye: c.eye(), target: c.target, view_proj: c.view_proj(), zoom: c.zoom, lod_factor: c.lod_factor() }
    }

    pub fn view_proj(&self) -> Mat4 {
        self.view_proj
    }

    pub fn lod_plane(&self) -> LodPlane {
        LodPlane::new(self.eye, self.target, self.lod_factor)
    }
}

/// World views a frame lists strategic icons for (the entity table's cull
/// views, `frame_compute.rs`): past this many, a view shows meshes but no
/// icons (FAF makes at most three: split view's two, a second head's).
pub const MAX_VIEWS: usize = 4;

/// The latest snapshot's entities as the frame draws them, blended on
/// demand between the last two snapshots (position and rotation: as the
/// GPU's blend pass makes every one, `frame_compute.wesl`), and the props.
#[derive(Clone, Copy)]
pub(crate) struct Drawn<'a> {
    pub latest: &'a Snapshot,
    previous: Option<&'a Snapshot>,
    props: &'a Props,
    pub alpha: f32,
}

impl<'a> Drawn<'a> {
    pub fn before(&self, id: u32) -> Option<&'a EntityView> {
        let previous = &self.previous?.entities;
        previous.binary_search_by_key(&id, |e| e.id).ok().map(|i| &previous[i])
    }

    /// `e` (of the latest snapshot) as drawn, from its view last tick.
    pub fn blend(&self, e: &EntityView, before: Option<&EntityView>) -> EntityView {
        let launches = &self.latest.launches;
        let launched = || launches.binary_search_by_key(&e.id, |l| l.0).ok().map(|i| launches[i].1);
        e.blended(before, if before.is_none() { launched() } else { None }, self.alpha)
    }

    /// Entity (or prop) `id` as drawn.
    pub fn get(&self, id: u32) -> Option<EntityView> {
        let latest = &self.latest.entities;
        match latest.binary_search_by_key(&id, |e| e.id) {
            Ok(i) => Some(self.blend(&latest[i], self.before(id))),
            Err(_) => self.props.get(&id).copied(),
        }
    }

    /// Entity `index` of the latest snapshot, as drawn.
    pub fn at(&self, index: usize) -> EntityView {
        let e = &self.latest.entities[index];
        self.blend(e, self.before(e.id))
    }

    /// `e`'s pose ops this tick (`e` of the latest snapshot), and last
    /// tick's (`before`: its view then).
    pub fn ops(&self, e: &EntityView) -> &'a [crate::engine::snapshot::Pose] {
        self.latest.poses.get(e.pose_start as usize..(e.pose_start + e.pose_len) as usize).unwrap_or(&[])
    }

    pub fn ops_before(&self, before: Option<&EntityView>) -> &'a [crate::engine::snapshot::Pose] {
        before.zip(self.previous).and_then(|(b, p)| p.poses.get(b.pose_start as usize..(b.pose_start + b.pose_len) as usize)).unwrap_or(&[])
    }

    /// The latest snapshot's entities (id order, no props), each with its
    /// view last tick: for a walk that blends only those it keeps.
    pub fn pairs(&self) -> impl Iterator<Item = (&'a EntityView, Option<&'a EntityView>)> + 'a {
        rts_core_engine::engine::snapshot::paired(&self.latest.entities, self.previous.map_or(&[][..], |p| p.entities.as_slice()))
    }
}

/// A view as the mesh rules read it: its frustum's planes and its LOD
/// plane.
pub(super) type Sight = ([glam::Vec4; 6], LodPlane);

/// Whether some view of `views` draws `e`'s mesh (`e` as drawn; `at_tick`
/// its position this tick, which the level of detail is measured at): the
/// CPU's twin of the frame's mesh classify (`table.wesl` `mesh_level`,
/// `mesh_compute.wesl`), for what follows the drawn meshes on the CPU (an
/// effect on a bone, a lifebar).
/// - A radar or sonar contact, or a unit seen before and on radar now (a
///   structure shows as remembered): never the mesh.
/// - Past its last LOD cutoff along the view: not drawn (moho shows nothing
///   there but the icon).
/// - Not until its model loads (a level still loading: the first stands
///   in), nor outside the view.
/// `no_cull`: wherever it is (tests that read every entity's bones).
/// `grow`: that much nearer, in world units and LOD depth (0; a test asks
/// with slack either way where the GPU's arithmetic may round differently).
pub(super) fn mesh_shown(e: &EntityView, at_tick: [f32; 3], models: &impl super::models::Meshes, views: &[Sight], no_cull: bool, grow: f32) -> bool {
    if e.mesh == u32::MAX || e.sighting == Sighting::Blip || (e.sighting == Sighting::Identified && e.kind != ViewKind::Structure) {
        return false;
    }
    let centre = Vec3::from_array(e.position).extend(1.0);
    let scale = e.scale[0].abs().max(e.scale[1].abs()).max(e.scale[2].abs());
    views.iter().any(|(planes, lod)| {
        let level = if no_cull { Some(e.mesh) } else { models.level(e.mesh, lod.metric(Vec3::from_array(at_tick)) - grow) };
        let Some(mesh_radius) = level.and_then(|l| models.radius(l).or_else(|| models.radius(e.mesh))) else { return false };
        let radius = (mesh_radius * scale).max(Vec3::from_array(e.half).length()) + CULL_MARGIN + grow;
        no_cull || planes.iter().all(|p| p.dot(centre) >= -radius)
    })
}

/// Where `entity`'s bone `bone` is as `drawn` draws it (`u32::MAX`: the
/// entity itself): the entity blended, and the bone's chain of parents
/// evaluated from the snapshots' pose ops (`render_pose::bone_chain`; the
/// frame's own bone matrices are the GPU's). `None` for a bone of a mesh no
/// view of `sight` draws (the sim's anchor then), and for an entity that is
/// gone and no prop.
fn bone_place(drawn: &Drawn, models: &impl super::models::Meshes, sight: &[Sight], no_cull: bool, entity: u32, bone: u32) -> Option<(Vec3, Quat)> {
    let latest = &drawn.latest.entities;
    let Ok(i) = latest.binary_search_by_key(&entity, |e| e.id) else {
        // A prop stands still in its rest pose; anything else gone
        // has no model to pose (collision beams, script entities):
        // a bone is then the sim's anchor.
        let e = drawn.props.get(&entity).filter(|_| bone == u32::MAX)?;
        return Some((Vec3::from_array(e.position), Quat::from_array(e.rotation).normalize()));
    };
    let at_tick = &latest[i];
    // Past its mesh's last cutoff in every view (`mesh_shown`'s
    // first question, which needs no blend): no posed bone. Zoomed
    // out over a battle that is every unit's effects, and finding
    // each entity's view last tick to blend it was most of the
    // tick's placement.
    if bone != u32::MAX && !no_cull && !sight.iter().any(|(_, lod)| models.level(at_tick.mesh, lod.metric(Vec3::from_array(at_tick.position))).is_some()) {
        return None;
    }
    let before = drawn.before(entity);
    let e = drawn.blend(at_tick, before);
    let base = Mat4::from_scale_rotation_translation(Vec3::from_array(e.scale), Quat::from_array(e.rotation).normalize(), Vec3::from_array(e.position));
    let m = if bone == u32::MAX {
        base
    } else {
        // Only on a mesh some view draws; else the sim's anchor.
        if !mesh_shown(&e, at_tick.position, models, sight, no_cull, 0.0) {
            return None;
        }
        let sk = models.skeleton(e.mesh)?;
        let ops = drawn.ops(at_tick);
        let posed = if ops.is_empty() || sk.is_empty() {
            sk.bone(bone as usize, None)?
        } else {
            let ops_before = drawn.ops_before(before);
            rts_core_engine::render_pose::bone_chain(sk, ops.iter().map(|op| rts_core_engine::render_pose::interpolate(op, ops_before, drawn.alpha)), |c| models.clip_for(e.mesh, c), bone)?
        };
        base * posed
    };
    let (_, r, t) = m.to_scale_rotation_translation();
    Some((t, r))
}

/// A tick's particle emission, run beside its table job on the render
/// pool: the emitter goes with it and comes back with what it emitted.
struct EmitJob {
    emitter: Box<super::particles::Emitter>,
    snapshot: Arc<Snapshot>,
    /// The tick drawn when the job starts (the one before, once this one
    /// is committed).
    previous: Option<Arc<Snapshot>>,
    props: Arc<Props>,
    alpha: f32,
    sight: Vec<Sight>,
    meshes: Arc<super::models::MeshLookup>,
    no_cull: bool,
    terrain: Option<Arc<TerrainView>>,
    fidelity: super::particles::Fidelity,
    pressure: f32,
    record: bool,
}

impl EmitJob {
    /// (Everything lent to the job is let go before it returns: the scene
    /// changes its props in place between jobs.)
    fn run(self) -> (Box<super::particles::Emitter>, super::particles::Emitted) {
        let Self { mut emitter, snapshot, previous, props, alpha, sight, meshes, no_cull, terrain, fidelity, pressure, record } = self;
        let drawn = Drawn { latest: &snapshot, previous: previous.as_deref(), props: &props, alpha };
        let resolve = |entity: u32, bone: u32| bone_place(&drawn, meshes.as_ref(), &sight, no_cull, entity, bone);
        let ground = |x: f32, z: f32| ground_height(terrain.as_deref(), x, z);
        let emitted = emitter.tick(&super::particles::EmitInput {
            tick: snapshot.sim_tick,
            effects: &snapshot.effects,
            curves: &snapshot.effect_curves,
            prev: previous.as_deref().map_or(&[], |p| p.effects.as_slice()),
            prev_curves: previous.as_deref().map_or(&[], |p| p.effect_curves.as_slice()),
            alpha,
            sight: &sight,
            resolve: &resolve,
            launches: &snapshot.launches,
            water: terrain.as_ref().and_then(|t| t.water),
            ground: &ground,
            fidelity,
            pressure,
            record,
        });
        (emitter, emitted)
    }
}

/// The terrain's height at a sample (0 without a map).
fn ground_height(terrain: Option<&TerrainView>, x: f32, z: f32) -> f32 {
    let Some(t) = terrain else { return 0.0 };
    let xi = (x.max(0.0) as u32).min(t.width);
    let zi = (z.max(0.0) as u32).min(t.height);
    t.heights[(zi * (t.width + 1) + xi) as usize]
}

/// The model and particle stores, and the part of a frame's prepare that
/// is theirs (`Stage::run`): finished model loads uploaded, the particles
/// emitted and placed. Its inputs are filled by `Scene::prepare_begin`.
pub struct Stage {
    pub models: super::models::Models,
    pub particles: super::particles::Particles,
    latest: Option<Arc<Snapshot>>,
    previous: Option<Arc<Snapshot>>,
    /// The props (an effect can sit on one).
    props: Arc<Props>,
    alpha: f32,
    /// What each world view's camera sees, in view order (none before the
    /// world shows).
    views: Vec<CamView>,
    /// Every mesh counts as drawn wherever it is (tests that read bones).
    record_all_bones: bool,
    terrain_view: Option<Arc<TerrainView>>,
}

/// A mesh draw of a world view's list ([`Scene::mesh_draws`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum MeshDraw {
    /// A mesh's bucket of the frame's lists (`frame_compute.rs`): one
    /// indirect draw of whatever the GPU listed for it.
    Bucket(u32),
    /// Instances the CPU authored (the interface's meshes): the mesh and
    /// its run of them.
    Authored(u32, u32, u32),
}

impl MeshDraw {
    fn mesh(&self) -> u32 {
        match *self {
            MeshDraw::Bucket(m) | MeshDraw::Authored(m, ..) => m,
        }
    }
}

/// What a tick's job sends back: the table and its tick, the emitter and
/// what it emitted.
type TickDone = (Box<super::table::Table>, super::table::Tick, Box<super::particles::Emitter>, super::particles::Emitted);

pub struct Scene {
    /// The heads drawing this scene ([`Head`]): the one whose part is in
    /// the scene's own fields (the last to draw a frame: [`Scene::enter`]),
    /// the others' parts by head, and how many were ever made.
    current: u32,
    parked: Vec<(u32, Head)>,
    heads: u32,
    /// Group 0's layout; each view binds its own globals with the shared
    /// textures (`ViewGpu::bind_group`), remade when those change
    /// (`bind_generation`).
    layout: wgpu::BindGroupLayout,
    bind_generation: u64,
    sampler: wgpu::Sampler,
    env: EnvBindings,
    /// Grid overlay shown on the terrain: (version, mode, extent).
    overlay: Option<(u64, f32, [f32; 2])>,
    terrain_pipeline: wgpu::RenderPipeline,
    box_pipeline: wgpu::RenderPipeline,
    water_pipeline: wgpu::RenderPipeline,
    terrain: Option<TerrainMesh>,
    /// The terrain's heights, every sample ((width + 1) x (height + 1)
    /// f32, group 0 binding 10): decals and splats build their
    /// ground-hugging grids from it in the vertex shader.
    heights: wgpu::Buffer,
    pub stage: Stage,
    /// How far into the files changed on disk this scene has reloaded
    /// (`--enable-disk-watch`: `engine::disk_watch`).
    disk_watch_cursor: usize,
    vfs: Option<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>,
    /// The look of the files in `vfs` (FAF's until a snapshot brings them).
    data_look: super::look::Look,
    /// The map's own terrain, decals and water, once its textures load.
    pub map: super::terrain::TerrainRenderer,
    /// Particle effects, beams and trails.
    /// The selected units' order lines and waypoints.
    pub command_graph: super::command_graph::CommandGraph,
    /// Scripts' debug lines: the sim canvas and the views' world shapes.
    pub debug_lines: super::debug_lines::DebugLines,
    /// Resource deposits' icons on the zoomed-out view.
    pub resource_icons: super::resource_icons::ResourceIcons,
    /// Surface size (pixels) and the cursor on it (set by the frame).
    screen: [f32; 2],
    /// Sun shadows (the cascaded shadow map the views share, drawing in
    /// turn).
    shadows: super::shadows::Shadows,
    /// The overlay texture bound in group 0 (rebinding keeps it).
    overlay_view: wgpu::TextureView,
    /// The view army's fog of war texture (group 0 binding 9): a level a
    /// cell, updated by the rows that change (`Snapshot::fog`).
    fog_view: wgpu::TextureView,
    fog_texture: Option<wgpu::Texture>,
    /// The fog grid's world extent while fog is on.
    fog_extent: Option<[f32; 2]>,
    /// Fog changes received, applied in order at the next prepare.
    pending_fog: Vec<crate::engine::snapshot::FogUpdate>,
    /// The view army's side's vision circles this frame (group 0 bindings
    /// 12 to 14): the clear ground while fog is on.
    vision: super::vision::VisionCircles,
    /// A lit 1x1 stand-in for the terrain horizon until the map loads.
    lit: wgpu::TextureView,
    horizon_bound: bool,
    /// Lowest and highest terrain height (cascade fitting).
    height_range: (f32, f32),
    started: Instant,
    /// Seconds the shaders' clock reads instead of [`Scene::started`]
    /// (golden images: pulsing glows hold still).
    pub frozen_time: Option<f32>,
    /// What each world view draws with this frame, by view (`prepare_view`).
    views_gpu: Vec<Option<ViewGpu>>,
    /// This frame's sun shadow cascades, by view (none: no camera).
    cascades: Vec<Option<super::shadows::Cascades>>,
    /// The mesh instances the CPU authors this frame (the interface's
    /// meshes, the ghosts) with their mesh assets (`FrameCompute::
    /// set_authored`), and the interface's draws of them (mesh, first,
    /// end) with whether each casts a shadow.
    authored: Vec<super::frame_compute::Instance>,
    authored_assets: Vec<u32>,
    interface_draws: Vec<(u32, u32, u32)>,
    /// The mesh tables as last given to the frame's passes
    /// (`Models::tables`), what they were made from (the models' version,
    /// `eng_ForceLOD`, the tests' first-level-only), each family's largest
    /// radius among its loaded levels, and the tick and pose data the
    /// families' places were written for.
    families: Vec<super::frame_compute::FamilyRow>,
    assets: Vec<super::frame_compute::AssetRow>,
    family_radius: Vec<f32>,
    meshes_from: Option<(u64, Option<u8>, bool)>,
    ticks_from: Option<(u64, u64)>,
    pose_generation: u64,
    /// The committed tick's mesh order: its families, and each entry's
    /// entity (`Tick::order_entities`); its number.
    mesh_families: Vec<super::table::FamilyTick>,
    order_entities: Vec<u32>,
    tick_seq: u64,
    /// The rest of the committed tick that each head's passes take
    /// (`FrameCompute::commit`, at the commit or when the head next
    /// draws): the ring's buffers as last made (counted), the slots in
    /// use, the icon order's entries, the entities' (id, slot) in id
    /// order, and every blueprint seen on an entity that can show an icon
    /// (ascending).
    ring: Option<(super::table::Ring, u64)>,
    tick_slots: u32,
    tick_icons: u32,
    tick_badged: bool,
    tick_ids: Arc<Vec<(u32, u32)>>,
    seen_blueprints: Vec<u32>,
    /// Scratch for the draw lists: a bit per mesh asset and list.
    marks: Vec<u64>,
    /// Timed splats (tread marks, footprints) since the last frame, for
    /// the terrain renderer.
    pending_splats: Vec<super::terrain::Splat>,
    frame_game_seconds: f32,
    /// Its mesh and authored instance once prepared.
    ghost_draw: Option<(u32, u32)>,
    /// Queued builds' ghosts (mesh, authored instances): the army's build
    /// orders whose structure isn't started (`DebugData::queued_builds`).
    queued_ghost_draws: Vec<(u32, std::ops::Range<u32>)>,
    /// This frame's queued-build ghosts (mesh, model), kept for the
    /// allocation.
    queued_ghost_models: Vec<(u32, Mat4)>,
    template_ghost_draws: Vec<(u32, u32)>,
    /// The formation preview's ghosts: each mesh's run of authored
    /// instances, and (kept between frames) the list they are sorted in.
    formation_ghost_draws: Vec<(u32, std::ops::Range<u32>)>,
    formation_ghost_models: Vec<(u32, Mat4)>,
    /// Render-state tests: a fixed interpolation fraction (else from the
    /// wall clock), and every mesh drawn at its first level of detail
    /// wherever it is (so every drawn model's bones can be read).
    pub fixed_alpha: Option<f32>,
    /// When the frame about to be prepared was made (`present::Frame::at`):
    /// its entities are blended as of then. `None`: now (a frame drawn
    /// again, the tests).
    pub blend_at: Option<Instant>,
    pub record_all_bones: bool,
    water: Option<(wgpu::Buffer, f32)>,
    cube: (wgpu::Buffer, wgpu::Buffer, u32),
    instances: wgpu::Buffer,
    instance_capacity: usize,
    instance_count: u32,
    depth: wgpu::TextureView,
    depth_texture: wgpu::Texture,
    /// The scene's depth plus the shields' `ShieldFill` front faces, for
    /// the after-water meshes sorted at or after the first fill: a copy,
    /// so the fill hides nothing drawn after the shields (particles, range
    /// overlays, ghosts, selection brackets).
    shield_depth: (wgpu::Texture, wgpu::TextureView),
    /// What the water reflects (`water2.fx`'s `ReflectionSampler`): the
    /// meshes above the surface drawn mirrored in it, with its own glow
    /// (unused) and depth. Made with the frame's buffers ([`Self::remake_behind`]).
    reflection: Option<[wgpu::TextureView; 3]>,
    /// Whether the water's reflection pass runs (on; `frame_cost_water`
    /// times the frame without it).
    pub(super) water_reflections: bool,
    ranges: super::ranges::Ranges,
    /// The frame and glow targets, and the bloom that finishes the frame.
    pub bloom: super::bloom::Bloom,
    smaa: super::smaa::Smaa,
    /// The committed pair of snapshots the frames draw between (the
    /// latest's tick job is done: `commit_ticks`), and when the latest
    /// arrived.
    pub latest: Option<Arc<Snapshot>>,
    previous: Option<Arc<Snapshot>>,
    /// The frame's blend fraction between them.
    alpha: f32,
    /// The props by id, kept apart from the snapshots' entities and
    /// brought up to date as each snapshot is taken for a tick job
    /// (`snapshot::apply_props`), and which changed since the last job
    /// (their rows of the entity table are written then).
    props: Arc<Props>,
    prop_changes: super::table::PropChanges,
    arrived: Instant,
    /// Snapshots taken and not yet committed, oldest first, with their
    /// arrival times.
    pending: std::collections::VecDeque<(Arc<Snapshot>, Instant)>,
    /// The entity table (`table.rs`): home, or away with the tick job on
    /// the render pool, whose snapshot's arrival time is kept here.
    pub(super) table: Option<Box<super::table::Table>>,
    tick_job: Option<(std::sync::mpsc::Receiver<TickDone>, Instant)>,
    /// The particles' emit side (`particles.rs`): home, or away with the
    /// tick job like the table; what the snapshots brought for it
    /// meanwhile (asset names, files changed on disk); and whether a tick
    /// was committed since the last frame's prepare.
    emitter: Option<Box<super::particles::Emitter>>,
    effect_feed: super::particles::Feed,
    tick_committed: bool,
    /// Every frame waits for its snapshots' tick jobs (`commit_ticks`), so
    /// a tick is drawn in the frame that takes it: `--screenshot` runs,
    /// whose frame at the tick the sim holds at is then of exactly that
    /// tick whatever the jobs' timing.
    pub wait_for_ticks: bool,
    /// Whether the last [`Scene::draw`] gave its scene pass's and its
    /// terrain normals pass's timestamps to a pass (neither with no world
    /// view; no normals pass before the map or the view is ready): queries
    /// no pass wrote must not be resolved ([`super::gpu_prof`]).
    pub stamped: std::cell::Cell<(bool, bool)>,
    /// The frame's compute passes over the table, and what they draw.
    pub compute: super::frame_compute::FrameCompute,
    /// The committed tick's cell grid (picks), and what kinds of entity
    /// it has (`Tick::counts`).
    grid: Arc<super::table::CellGrid>,
    counts: [usize; 4],
    /// What the table's army colours were last written from.
    armies_from: Option<(Arc<Vec<[f32; 3]>>, Arc<Vec<u32>>)>,
    pub map_size: Option<(f32, f32)>,
    arrivals: std::collections::VecDeque<(Instant, u64)>,
    /// Terrain heights kept for camera height and overlays.
    pub terrain_view: Option<Arc<TerrainView>>,
    /// A terrain change being worked out off the render thread
    /// ([`terrain_patch`]), and the newest one waiting for it to finish.
    terrain_patch: Option<std::sync::mpsc::Receiver<TerrainPatch>>,
    terrain_next: Option<Arc<TerrainView>>,
    /// What the main thread decided for this frame (`set_input`): the
    /// cameras and views, the selection, ghosts, overlays, settings.
    input: super::world::FrameInput,
    /// The settings and interface decals last applied (`set_input`).
    applied: Option<super::world::RenderSettings>,
    user_decals: Option<Arc<Vec<crate::engine::assets::scmap::Decal>>>,
}


/// A head's own part of the scene (a head: a window, or a picture drawn
/// offscreen, with its present thread). Every head draws the one scene:
/// the entity table and its tick job, the models, the particles, the
/// terrain and the map are there once, and a tick is taken in once. What
/// a head has to itself is what is the size of its frame, what its passes
/// write each frame, and what it was last asked to draw:
///
/// - the frame's targets: depth, the shield fill's depth, the water's
///   reflection, the range rings' depth copy, the bloom's and SMAA's, the
///   terrain's normals and light and the frame behind the water
///   (`terrain::Targets`), the command graph's line layer;
/// - its views (`ViewGpu`: globals, draw lists) and their shadow cascades;
/// - the frame's compute passes and everything they write
///   (`FrameCompute`), with what its tables were last written from;
/// - its input (cameras, views, selection), and when its frame was made.
///
/// One head's part is in the scene's own fields at a time: the head whose
/// frame is being drawn ([`Scene::enter`], which changes the parts over
/// when another head drew last). A head's frame is drawn whole with the
/// scene held (`present.rs`: from its snapshots to its submit), so what a
/// frame writes into buffers the heads share (the particles', the
/// models', the map's) is drawn by that frame and no other.
pub struct Head {
    screen: [f32; 2],
    depth_texture: wgpu::Texture,
    depth: wgpu::TextureView,
    shield_depth: (wgpu::Texture, wgpu::TextureView),
    reflection: Option<[wgpu::TextureView; 3]>,
    ranges: super::ranges::Ranges,
    bloom: super::bloom::Bloom,
    smaa: super::smaa::Smaa,
    map: super::terrain::Targets,
    graph: super::command_graph::Screen,
    views_gpu: Vec<Option<ViewGpu>>,
    cascades: Vec<Option<super::shadows::Cascades>>,
    compute: super::frame_compute::FrameCompute,
    families: Vec<super::frame_compute::FamilyRow>,
    assets: Vec<super::frame_compute::AssetRow>,
    family_radius: Vec<f32>,
    meshes_from: Option<(u64, Option<u8>, bool)>,
    ticks_from: Option<(u64, u64)>,
    pose_generation: u64,
    armies_from: Option<(Arc<Vec<[f32; 3]>>, Arc<Vec<u32>>)>,
    input: super::world::FrameInput,
    blend_at: Option<Instant>,
    alpha: f32,
}

impl Head {
    /// Another session's scene (`scene`): the head keeps its frame-sized
    /// targets (they fit any scene) and nothing of the last session's
    /// (its views, its passes' tables, its input).
    fn start_over(&mut self, device: &wgpu::Device, scene: &Scene) {
        let [w, h] = self.screen.map(|v| v as u32);
        self.map = scene.map.make_targets(device, w, h);
        self.graph = super::command_graph::Screen::new(w, h);
        self.reflection = None;
        self.views_gpu.clear();
        self.cascades.clear();
        self.compute = scene.compute.for_head(device);
        (self.families, self.assets, self.family_radius) = Default::default();
        (self.meshes_from, self.ticks_from, self.pose_generation, self.armies_from) = (None, None, u64::MAX, None);
        self.input = Default::default();
        self.blend_at = None;
    }
}

/// What a world view draws with that its camera decides, written by
/// `Scene::prepare_view` and read by `Scene::draw_view`. Each view has its
/// own, so every view is prepared before any draws and all their command
/// buffers go to the GPU together. The screen-sized targets and the shadow
/// maps are shared: the GPU runs the views' passes in turn.
struct ViewGpu {
    globals: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// The same for the water's reflection pass: the view mirrored in the
    /// water's surface.
    mirror_globals: wgpu::Buffer,
    mirror_bind_group: wgpu::BindGroup,
    /// The `Scene::bind_generation` its bind group was made for.
    bound: u64,
    /// The terrain's level of detail (an index into `TerrainMesh::lods`),
    /// its sample step, and the visible tiles' index runs (adjacent ones
    /// merged).
    terrain_lod: usize,
    terrain_step: u32,
    terrain_draws: Vec<std::ops::Range<u32>>,
    decals: super::terrain::DecalDraws,
    graph: super::command_graph::GraphFrame,
    lines: super::debug_lines::LinesFrame,
    icons: super::resource_icons::IconsFrame,
    ranges: super::ranges::RangesFrame,
    cascades: Option<super::shadows::Cascades>,
    lights: super::shadows::Lights,
    /// What the view draws of meshes, in draw order (`Scene::mesh_draws`),
    /// and per cascade its shadow casters.
    meshes: Vec<MeshDraw>,
    casters: [Vec<MeshDraw>; super::globals::CASCADES],
}

/// Whose lifebars the frame shows, from the input (`overlays::BarRules`,
/// the alliances): what `table.wesl` `bar_shown` reads.
fn bar_params(input: &super::world::FrameInput) -> super::frame_compute::BarParams {
    use crate::engine::sim::army::Alliance;
    let rules = input.overlays.rules;
    let mut allies = [0u32; 8];
    if let Some(viewer) = rules.viewer {
        let mut own = |army: u32| {
            if army < 256 {
                allies[army as usize / 32] |= 1 << (army % 32);
            }
        };
        own(viewer);
        for &(from, to, alliance) in input.overlays.alliances.as_deref().map_or(&[][..], |a| a.as_slice()) {
            if from == viewer && alliance == Alliance::Ally {
                own(to);
            }
        }
    }
    super::frame_compute::BarParams { on: rules.render, show_attached: rules.show_attached, force_enemy: rules.force_enemy, observer: rules.viewer.is_none(), hovered: rules.hovered, allies }
}

/// A unit or structure that can carry a lifebar (whose bars show is
/// `overlays::bar_visible`, moho's rule): not a blip or a remembered
/// structure (only its icon shows), not an upgrade's unit (no collision
/// while it's built inside the old structure: the structure's own bar
/// shows its progress), not a killed one (no health left: an aircraft
/// falling, a death animation).
pub fn shows_bar(e: &EntityView) -> bool {
    if !matches!(e.kind, ViewKind::Unit | ViewKind::Structure) || e.sighting != crate::engine::snapshot::Sighting::Seen {
        return false;
    }
    if e.build < 1.0 {
        return e.half != [0.0; 3];
    }
    e.health > 0.0
}

/// World units an entity may lie outside the view and still be drawn:
/// interpolation and animation slack (`table.wesl` `CULL_MARGIN`).
const CULL_MARGIN: f32 = 12.0;

/// The six planes of a view-projection's frustum (wgpu depth 0..1), each
/// `(n, d)` with `n . p + d >= 0` inside, normalised.
pub(super) fn frustum_planes(m: Mat4) -> [glam::Vec4; 6] {
    let r = |i: usize| m.row(i);
    let planes = [r(3) + r(0), r(3) - r(0), r(3) + r(1), r(3) - r(1), r(2), r(3) - r(2)];
    planes.map(|p| p / p.truncate().length().max(1e-6))
}

/// Fog of war edges: a separable Gaussian (5 taps, sigma about one cell) over
/// the coverage cells, so vision fades out over a few cells instead of
/// ending in hard squares (the shader then interpolates between cells).
fn overlay_texture(device: &wgpu::Device, label: &str, w: u32, h: u32) -> (wgpu::TextureView, wgpu::Texture) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    (super::view(&tex, label), tex)
}

#[allow(clippy::too_many_arguments)]
fn make_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals: &wgpu::Buffer,
    overlay: &wgpu::TextureView,
    fog: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    shadows: &super::shadows::Shadows,
    horizon: &wgpu::TextureView,
    env: &EnvBindings,
    heights: &wgpu::Buffer,
    vision: &super::vision::VisionCircles,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene: globals"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(overlay) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&shadows.array_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&shadows.compare_sampler) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(horizon) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(env.cube.as_ref().unwrap_or(&env.default_cube)) },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(env.brdf.as_ref().unwrap_or(&env.default_brdf)) },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&env.sampler) },
            wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(fog) },
            wgpu::BindGroupEntry { binding: 10, resource: heights.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(env.insect.as_ref().unwrap_or(&env.default_brdf)) },
            wgpu::BindGroupEntry { binding: 12, resource: vision.rings.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 13, resource: vision.cells.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 14, resource: vision.lists.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 15, resource: wgpu::BindingResource::TextureView(env.faction_cubes[0].as_ref().or(env.cube.as_ref()).unwrap_or(&env.default_cube)) },
            wgpu::BindGroupEntry { binding: 16, resource: wgpu::BindingResource::TextureView(env.faction_cubes[1].as_ref().or(env.cube.as_ref()).unwrap_or(&env.default_cube)) },
            wgpu::BindGroupEntry { binding: 17, resource: wgpu::BindingResource::TextureView(env.water_ramp.as_ref().unwrap_or(&env.default_brdf)) },
        ],
    })
}

/// Group 0's lighting extras: the map's environment cube and FAF's BRDF
/// lookup (neutral stand-ins until the map loads), and their sampler.
pub struct EnvBindings {
    pub cube: Option<wgpu::TextureView>,
    /// The map's `<aeon>` and `<seraphim>` cubes (the default one where it
    /// has none).
    pub faction_cubes: [Option<wgpu::TextureView>; 2],
    pub brdf: Option<wgpu::TextureView>,
    /// `/textures/engine/insectlookup.dds` (mesh.fx's `insectTexture`).
    pub insect: Option<wgpu::TextureView>,
    /// The map's water ramp (mesh.fx's `waterRamp`).
    pub water_ramp: Option<wgpu::TextureView>,
    pub default_cube: wgpu::TextureView,
    pub default_brdf: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

impl EnvBindings {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        // A mid-grey sky; a lookup giving half Fresnel scale, no bias.
        let cube = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("scene: default environment cube"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 6 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &[96u8; 24],
        );
        Self {
            cube: None,
            faction_cubes: [None, None],
            brdf: None,
            insect: None,
            water_ramp: None,
            default_cube: cube.create_view(&wgpu::TextureViewDescriptor { label: Some("scene: default environment cube"), dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }),
            default_brdf: super::models::solid(device, queue, "scene: default BRDF lookup", [128, 0, 0, 255], wgpu::TextureFormat::Rgba8Unorm),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("scene: environment sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }),
        }
    }
}

/// The build placement ghost: a structure's mesh where it would go.
/// (`Scene::ghost_drawn`: it was prepared this frame.)
#[derive(Clone, Copy, Debug)]
pub struct Ghost {
    /// Blueprint index (`Snapshot::blueprints`).
    pub blueprint: u32,
    pub position: Vec3,
    /// The ghost's colour (FAF's `UnitPlace` lights the instance colour).
    pub color: [f32; 3],
    /// Its build skirt (world XZ), outlined on the ground like a queued
    /// build's site.
    pub site: Option<[f32; 4]>,
}

/// Queued builds' ghost colour: moho's `SetColor(0xD800D800)` (ARGB: green
/// 216), the same as the placement ghost's (MohoEngine.dll 0x103efa29).
const QUEUED_GHOST: [f32; 3] = [0.0, 216.0 / 255.0, 0.0];

/// The scene's depth buffer (copied for the range overlays: the ground's
/// depth before units draw).
fn depth_target(device: &wgpu::Device, w: u32, h: u32) -> (wgpu::Texture, wgpu::TextureView) {
    depth_texture(device, "scene: depth", w, h, wgpu::TextureUsages::COPY_SRC)
}

/// A depth texture the size of the frame.
fn depth_texture(device: &wgpu::Device, label: &str, w: u32, h: u32, usage: wgpu::TextureUsages) -> (wgpu::Texture, wgpu::TextureView) {
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
        view_formats: &[],
    });
    let v = super::view(&t, label);
    (t, v)
}

fn cube(device: &wgpu::Device) -> (wgpu::Buffer, wgpu::Buffer, u32) {
    // Unit cube centred on the origin, 4 vertices per face (flat normals).
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        ([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
        ([0.0, -1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]),
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
    ];
    let mut verts = Vec::new();
    let mut idx: Vec<u16> = Vec::new();
    for (n, u, v) in faces {
        let base = verts.len() as u16;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p = [
                0.5 * (n[0] + su * u[0] + sv * v[0]),
                0.5 * (n[1] + su * u[1] + sv * v[1]),
                0.5 * (n[2] + su * u[2] + sv * v[2]),
            ];
            verts.push(BoxVertex { position: p, normal: n });
        }
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("scene: box vertices"), contents: bytemuck::cast_slice(&verts), usage: wgpu::BufferUsages::VERTEX });
    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("scene: box indices"), contents: bytemuck::cast_slice(&idx), usage: wgpu::BufferUsages::INDEX });
    (vb, ib, idx.len() as u32)
}

impl Stage {
    fn new(models: super::models::Models, particles: super::particles::Particles) -> Self {
        Self { models, particles, latest: None, previous: None, props: Arc::default(), alpha: 0.0, views: Vec::new(), record_all_bones: false, terrain_view: None }
    }

    /// Finished model loads uploaded and clips bound; the particles'
    /// frame: the tick's beams on the bones their entities are drawn with,
    /// new records uploaded (a tick's emission is its job's:
    /// `Scene::commit_ticks`).
    pub fn run(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let _s = rts_core_engine::prof_span!("prepare scene: models + particles");
        let Some(latest) = self.latest.clone() else { return };
        let previous = self.previous.clone();
        let alpha = self.alpha;
        // Finished loads in before anything reads the store.
        self.models.upload(device, queue);
        self.models.bind_pending(device, queue);
        let Some(c) = self.views.first().copied() else { return };
        let prev: &[crate::engine::snapshot::EffectView] = previous.as_deref().map_or(&[], |p| p.effects.as_slice());
        let now = latest.sim_tick as f32 - 1.0 + alpha;
        // The first view's camera faces the billboards until each view
        // sets its own (`Scene::prepare_view`).
        let sight: Vec<Sight> = self.views.iter().map(|v| (frustum_planes(v.view_proj()), v.lod_plane())).collect();
        // An attached beam sits on the posed, interpolated bone the model
        // is drawn with (the sim only knows rest poses).
        let models = self.models.view();
        let drawn = Drawn { latest: &latest, previous: previous.as_deref(), props: &self.props, alpha };
        let no_cull = self.record_all_bones;
        let resolve = |entity: u32, bone: u32| bone_place(&drawn, &models, &sight, no_cull, entity, bone);
        self.particles.frame(device, queue, now, &latest.effects, prev, alpha, &sight, &resolve, c.zoom);
    }
}

impl Scene {
    /// The VFS the scene loads from, once a snapshot brought it.
    pub fn vfs(&self) -> Option<&Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>> {
        self.vfs.as_ref()
    }

    /// The look drawn: the setting's, else the mounted data's.
    pub fn look(&self) -> super::look::Look {
        self.input.settings.look.unwrap_or(self.data_look)
    }

    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, w: u32, h: u32) -> Self {
        // The scene renders into the gamma-space frame; the bloom writes
        // the surface (`format`).
        let surface_format = format;
        let format = super::globals::FRAME_FORMAT;
        let shader = crate::render::shader_module(device, "scene: shader", SHADER);
        let layout = super::globals::layout(device);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("scene: overlay sampler"), ..Default::default() });
        let (overlay_view, _) = overlay_texture(device, "scene: grid overlay (none)", 1, 1);
        let (fog_view, _) = overlay_texture(device, "scene: fog of war (none)", 1, 1);
        let lit = super::models::solid(device, queue, "scene: lit (no shadows)", [255; 4], wgpu::TextureFormat::R8Unorm);
        let pipeline_layout = crate::render::pipeline_layout(device, &wgpu::PipelineLayoutDescriptor { label: Some("scene: pipeline layout"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let depth_stencil = |write: bool| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(write),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        };
        let pipeline = |label: &str, vs: &str, fs: &str, buffers: &[wgpu::VertexBufferLayout], blend: Option<wgpu::BlendState>, depth_write: bool, cull: Option<wgpu::Face>| {
            crate::render::render_pipeline(device, &wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), buffers, compilation_options: Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    targets: &super::globals::scene_targets(format, blend, super::globals::GlowWrite::Keep),
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState { cull_mode: cull, ..Default::default() },
                depth_stencil: Some(depth_stencil(depth_write)),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let pos_normal = wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
        };
        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Instance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4],
        };
        let terrain_pipeline = pipeline("scene: terrain (untextured)", "vs_terrain", "fs_terrain", std::slice::from_ref(&pos_normal), None, true, None);
        let box_pipeline = pipeline("scene: boxes", "vs_box", "fs_box", &[pos_normal, instance_layout], Some(wgpu::BlendState::ALPHA_BLENDING), true, Some(wgpu::Face::Back));
        let water_layout = wgpu::VertexBufferLayout { array_stride: 12, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x3] };
        let water_pipeline = pipeline("scene: water (flat)", "vs_water", "fs_water", &[water_layout], Some(wgpu::BlendState::ALPHA_BLENDING), false, None);
        let instance_capacity = 1024;
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene: box instances"),
            size: (instance_capacity * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let compute = super::frame_compute::FrameCompute::new(device);
        let models = super::models::Models::new(device, queue, &layout, compute.mesh_layout(), format, DEPTH_FORMAT);
        let shadows = super::shadows::Shadows::new(device, &models.layout, compute.mesh_layout(), &super::models::VERTEX_LAYOUTS);
        let env = EnvBindings::new(device, queue);
        let heights = device.create_buffer(&wgpu::BufferDescriptor { label: Some("terrain: heights"), size: 4, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let map = super::terrain::TerrainRenderer::new(device, queue, &layout, format, DEPTH_FORMAT, w, h);
        let mut particles = super::particles::Particles::new(device, queue, &layout, format, DEPTH_FORMAT);
        let mut command_graph = super::command_graph::CommandGraph::new(device, queue, &layout, format, DEPTH_FORMAT);
        command_graph.resize(w, h);
        let debug_lines = super::debug_lines::DebugLines::new(device, &layout, format, DEPTH_FORMAT);
        let resource_icons = super::resource_icons::ResourceIcons::new(device, &layout, format, DEPTH_FORMAT);
        let bloom = super::bloom::Bloom::new(device, surface_format, w, h);
        let smaa = super::smaa::Smaa::new(device, queue, surface_format, w, h);
        particles.set_background(device, &bloom.background);
        let emitter = Box::new(particles.emitter());
        let depth = depth_target(device, w, h);
        Self {
            current: 0,
            parked: Vec::new(),
            heads: 1,
            ring: None,
            tick_slots: 0,
            tick_icons: 0,
            tick_badged: false,
            tick_ids: Arc::default(),
            seen_blueprints: Vec::new(),
            views_gpu: Vec::new(),
            shadows,
            overlay_view,
            fog_view,
            fog_texture: None,
            fog_extent: None,
            pending_fog: Vec::new(),
            vision: super::vision::VisionCircles::new(device),
            lit,
            horizon_bound: false,
            height_range: (0.0, 0.0),
            map,
            command_graph,
            debug_lines,
            resource_icons,
            screen: [w as f32, h as f32],
            started: Instant::now(),
            frozen_time: None,
            stage: Stage::new(models, particles),
            disk_watch_cursor: rts_core_engine::engine::disk_watch::change_count(),
            vfs: None,
            data_look: super::look::Look::Faf,
            cascades: Vec::new(),
            authored: Vec::new(),
            authored_assets: Vec::new(),
            interface_draws: Vec::new(),
            families: Vec::new(),
            assets: Vec::new(),
            family_radius: Vec::new(),
            meshes_from: None,
            ticks_from: None,
            pose_generation: u64::MAX,
            mesh_families: Vec::new(),
            order_entities: Vec::new(),
            tick_seq: 0,
            marks: Vec::new(),
            pending_splats: Vec::new(),
            frame_game_seconds: 0.0,
            ghost_draw: None,
            queued_ghost_draws: Vec::new(),
            queued_ghost_models: Vec::new(),
            template_ghost_draws: Vec::new(),
            formation_ghost_draws: Vec::new(),
            formation_ghost_models: Vec::new(),
            fixed_alpha: None,
            record_all_bones: super::gfx_debug("no-cull"),
            bind_generation: 0,
            layout,
            sampler,
            env,
            overlay: None,
            terrain_pipeline,
            box_pipeline,
            water_pipeline,
            terrain: None,
            heights,
            water: None,
            cube: cube(device),
            instances,
            instance_capacity,
            instance_count: 0,
            depth: depth.1,
            depth_texture: depth.0,
            shield_depth: depth_texture(device, "scene: depth + shield fill", w, h, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING),
            reflection: None,
            water_reflections: true,
            ranges: super::ranges::Ranges::new(device, DEPTH_FORMAT, w, h),
            bloom,
            smaa,
            latest: None,
            previous: None,
            alpha: 0.0,
            props: Arc::default(),
            prop_changes: Default::default(),
            arrived: Instant::now(),
            blend_at: None,
            pending: Default::default(),
            table: Some(Box::new(super::table::Table::new(device))),
            tick_job: None,
            emitter: Some(emitter),
            effect_feed: Default::default(),
            tick_committed: false,
            wait_for_ticks: false,
            stamped: Default::default(),
            compute,
            grid: Default::default(),
            counts: [0; 4],
            armies_from: None,
            map_size: None,
            arrivals: Default::default(),
            terrain_view: None,
            terrain_patch: None,
            terrain_next: None,
            input: Default::default(),
            applied: None,
            user_decals: None,
        }
    }

    /// Another head for this scene, its frame `w` x `h` in `surface_format`:
    /// its number, to [`Self::enter`] with before it draws.
    pub fn add_head(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, surface_format: wgpu::TextureFormat, w: u32, h: u32) -> u32 {
        let depth = depth_target(device, w, h);
        let head = Head {
            screen: [w as f32, h as f32],
            depth_texture: depth.0,
            depth: depth.1,
            shield_depth: depth_texture(device, "scene: depth + shield fill", w, h, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING),
            reflection: None,
            ranges: super::ranges::Ranges::new(device, DEPTH_FORMAT, w, h),
            bloom: super::bloom::Bloom::new(device, surface_format, w, h),
            smaa: super::smaa::Smaa::new(device, queue, surface_format, w, h),
            map: self.map.make_targets(device, w, h),
            graph: super::command_graph::Screen::new(w, h),
            views_gpu: Vec::new(),
            cascades: Vec::new(),
            compute: self.compute.for_head(device),
            families: Vec::new(),
            assets: Vec::new(),
            family_radius: Vec::new(),
            meshes_from: None,
            ticks_from: None,
            pose_generation: u64::MAX,
            armies_from: None,
            input: Default::default(),
            blend_at: None,
            alpha: 0.0,
        };
        let id = self.heads;
        self.heads += 1;
        self.parked.push((id, head));
        id
    }

    /// Head `id` is about to draw: its part into the scene's own fields
    /// (the part there until now waits in its place), the committed tick
    /// taken by its passes if it came while the head waited, and the
    /// shared drawers that read a head's targets pointed at this one's.
    /// Nothing when it drew the last frame too (one head: always).
    pub fn enter(&mut self, device: &wgpu::Device, id: u32) {
        if self.current == id {
            return;
        }
        let Some(i) = self.parked.iter().position(|(h, _)| *h == id) else { return };
        let (_, mut head) = self.parked.swap_remove(i);
        self.swap_head(&mut head);
        self.parked.push((std::mem::replace(&mut self.current, id), head));
        drop(self.commit_compute(device));
        self.stage.particles.set_background(device, &self.bloom.background);
    }

    /// Head `id` is gone (its window closed): its part is dropped.
    pub fn remove_head(&mut self, device: &wgpu::Device, id: u32) {
        if self.current == id {
            // (Its part leaves the scene's own fields for another's.)
            let Some(&(other, _)) = self.parked.first() else { return };
            self.enter(device, other);
        }
        self.parked.retain(|(h, _)| *h != id);
    }

    /// A new session's scene takes over the heads of the last one's
    /// (`old`): the head drawing keeps its number, with this scene's fresh
    /// part (made at its size); the others keep their frame-sized targets
    /// and start over with the rest ([`Head::start_over`]).
    pub fn adopt_heads(&mut self, device: &wgpu::Device, old: &mut Scene) {
        (self.current, self.heads) = (old.current, old.heads);
        let mut parked = std::mem::take(&mut old.parked);
        for (_, head) in &mut parked {
            head.start_over(device, self);
        }
        self.parked = parked;
    }

    /// The scene's own fields that are a head's, and `head`'s, changed
    /// over.
    fn swap_head(&mut self, head: &mut Head) {
        use std::mem::swap;
        swap(&mut self.screen, &mut head.screen);
        swap(&mut self.depth_texture, &mut head.depth_texture);
        swap(&mut self.depth, &mut head.depth);
        swap(&mut self.shield_depth, &mut head.shield_depth);
        swap(&mut self.reflection, &mut head.reflection);
        swap(&mut self.ranges, &mut head.ranges);
        swap(&mut self.bloom, &mut head.bloom);
        swap(&mut self.smaa, &mut head.smaa);
        self.map.swap_targets(&mut head.map);
        self.command_graph.swap_screen(&mut head.graph);
        swap(&mut self.views_gpu, &mut head.views_gpu);
        swap(&mut self.cascades, &mut head.cascades);
        swap(&mut self.compute, &mut head.compute);
        swap(&mut self.families, &mut head.families);
        swap(&mut self.assets, &mut head.assets);
        swap(&mut self.family_radius, &mut head.family_radius);
        swap(&mut self.meshes_from, &mut head.meshes_from);
        swap(&mut self.ticks_from, &mut head.ticks_from);
        swap(&mut self.pose_generation, &mut head.pose_generation);
        swap(&mut self.armies_from, &mut head.armies_from);
        swap(&mut self.input, &mut head.input);
        swap(&mut self.blend_at, &mut head.blend_at);
        swap(&mut self.alpha, &mut head.alpha);
    }

    /// The committed tick, taken by the passes of the head drawing if they
    /// are behind it. Returns the ids' list they held before.
    fn commit_compute(&mut self, device: &wgpu::Device) -> Option<Arc<Vec<(u32, u32)>>> {
        let (ring, ring_generation) = self.ring.as_ref().map(|(r, n)| (r, *n))?;
        let tick = super::frame_compute::Committed { ring, ring_generation, seq: self.tick_seq, slots: self.tick_slots, icons: self.tick_icons, badged: self.tick_badged, meshes: self.order_entities.len() as u32, ids: &self.tick_ids, seen: &self.seen_blueprints };
        self.compute.commit(device, &tick)
    }

    /// The water's inputs, the size of the frame: the reflection pass's
    /// targets, and the water's bind group of them with the copies of the
    /// frame and its depth.
    fn remake_behind(&mut self, device: &wgpu::Device) {
        let size = self.bloom.scene_texture.size();
        let target = |label: &str, format| {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            super::view(&t, label)
        };
        let views = [target("water: reflection", super::globals::FRAME_FORMAT), target("water: reflection glow (unused)", super::globals::GLOW_FORMAT), target("water: reflection depth", DEPTH_FORMAT)];
        self.map.set_behind(device, &self.bloom.background, &self.shield_depth.1, &views[0]);
        self.reflection = Some(views);
    }

    pub fn resize(&mut self, device: &wgpu::Device, w: u32, h: u32) {
        (self.depth_texture, self.depth) = depth_target(device, w, h);
        self.shield_depth = depth_texture(device, "scene: depth + shield fill", w, h, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING);
        self.ranges.resize(device, DEPTH_FORMAT, w, h);
        self.command_graph.resize(w, h);
        self.screen = [w as f32, h as f32];
        self.bloom.resize(device, w, h);
        self.smaa.resize(device, w, h);
        self.stage.particles.set_background(device, &self.bloom.background);
        self.remake_behind(device);
        self.map.resize(device, w, h);
    }

    /// The main thread's decisions for the next frame (cameras, views, the
    /// selection, ghosts, overlays, settings); what changed among the
    /// settings that need the device (shadow map size, texture detail) and
    /// the interface's decals is applied now.
    pub fn set_input(&mut self, device: &wgpu::Device, input: super::world::FrameInput) {
        let s = input.settings;
        if self.applied.is_none_or(|a| a.shadow_size != s.shadow_size) {
            self.set_shadow_size(device, s.shadow_size);
        }
        if s.mip_skip != self.applied.map_or(0, |a| a.mip_skip) {
            self.set_mip_skip(s.mip_skip);
        }
        (self.bloom.enabled, self.bloom.blur_scale) = (s.bloom, s.bloom_blur);
        self.applied = Some(s);
        if let Some(d) = input.user_decals.as_ref().filter(|d| !self.user_decals.as_ref().is_some_and(|u| Arc::ptr_eq(u, d))) {
            self.map.set_user_decals(d.clone());
            self.user_decals = Some(d.clone());
        }
        self.input = input;
    }

    /// What one snapshot brings (`World::receive`), in order: new meshes,
    /// clips and effect assets, a terrain change, fog, splats, the sim's
    /// decals, and the snapshot itself, which becomes the latest.
    pub fn apply(&mut self, device: &wgpu::Device, delta: super::world::SceneDelta) {
        {
            let _s = rts_core_engine::prof_span!("snapshot: new meshes");
            self.stage.models.receive(delta.vfs, delta.clips, delta.meshes);
            let vfs = self.stage.models.vfs().cloned();
            // New files (a session's first snapshot): their look.
            if let Some(new) = vfs.as_ref().filter(|new| !self.vfs.as_ref().is_some_and(|old| Arc::ptr_eq(old, new)))
                && let Ok(files) = new.read()
            {
                self.data_look = super::look::Look::detect(&files);
                tracing::info!(look = self.data_look.name(), "the mounted data's look");
                // And the mesh techniques its mods bring.
                self.stage.models.set_mod_shaders(device, super::mod_shaders::load(&files));
                // And whether its particles take army colours (Nomads).
                self.stage.particles.set_army_tint(super::look::army_tinted_particles(&files));
            }
            self.vfs = vfs;
        }
        {
            let _s = rts_core_engine::prof_span!("snapshot: new effect assets");
            self.stage.particles.set_vfs(self.vfs.as_ref());
            if self.effect_feed.vfs.is_none() {
                self.effect_feed.vfs = self.vfs.clone();
            }
            self.effect_feed.assets.extend(delta.effect_assets);
            self.effect_feed.sources.extend(delta.effect_sources);
        }
        let changed = rts_core_engine::engine::disk_watch::changes_since(&mut self.disk_watch_cursor);
        if !changed.is_empty() {
            self.stage.models.reload(&changed);
            self.stage.particles.reload(&changed);
            self.effect_feed.changed.extend(changed);
        }
        self.command_graph.set_vfs(self.stage.models.vfs());
        self.resource_icons.set_vfs(self.stage.models.vfs());
        if let Some(t) = delta.terrain {
            let _s = rts_core_engine::prof_span!("snapshot: terrain");
            if self.patchable(&t) {
                // Applied when worked out (`poll_terrain`).
                self.terrain_next = Some(t);
            } else {
                (self.terrain_patch, self.terrain_next) = (None, None);
                self.upload_terrain(device, &t);
                self.map.receive(&t, self.stage.models.vfs());
                self.map_size = Some((t.width as f32, t.height as f32));
                self.terrain_view = Some(t);
            }
        }
        if let Some(f) = delta.fog {
            self.pending_fog.push(f);
        }
        self.pending_splats.extend(delta.splats);
        if let Some(d) = delta.decals {
            self.map.set_script_decals(d);
        }
        // The snapshot itself waits for its tick job (`commit_ticks`).
        self.pending.push_back((delta.snapshot, delta.arrived));
    }

    /// The effects only `old` had, for the particle system to emit
    /// backdated: `old` is never drawn (the tick after it was taken before
    /// its job could start), and an effect born and gone within it (a
    /// one-tick impact flash) would otherwise never show.
    fn carry_effects(&mut self, old: &Snapshot, next: &Snapshot) {
        let mut i = 0;
        let mut only = Vec::new();
        for e in &old.effects {
            while i < next.effects.len() && next.effects[i].id < e.id {
                i += 1;
            }
            if i >= next.effects.len() || next.effects[i].id != e.id {
                only.push(*e);
            }
        }
        if !only.is_empty() {
            tracing::debug!(tick = old.tick, effects = only.len(), "snapshot never drawn: its effects carried");
            // (Between jobs: the emitter is home.)
            if let Some(emitter) = self.emitter.as_mut() {
                emitter.carry_missed(&only, &old.effect_curves);
            }
        }
    }

    /// Commits the tick whose job is done, and starts the next pending
    /// snapshot's job on the render pool. A tick is drawn from the frame
    /// after its job finishes: until then the frames keep the pair before
    /// (blended to its end), so no frame waits for a tick's work. One job
    /// runs at a time, each into the ring buffer no frame reads; when
    /// snapshots come faster than jobs finish, the newest pending one is
    /// next and the ones before it are never drawn. `wait` (tests, the
    /// one-call `prepare`, `wait_for_ticks`): every pending snapshot in
    /// order, each waited for.
    fn commit_ticks(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, wait: bool) {
        loop {
            if let Some((rx, arrived)) = self.tick_job.take() {
                let done = if wait {
                    match rx.recv() {
                        Ok(done) => Some(done),
                        Err(_) if super::device_lost() => return,
                        Err(_) => panic!("tick job panicked"),
                    }
                } else {
                    match rx.try_recv() {
                        Ok(done) => Some(done),
                        Err(std::sync::mpsc::TryRecvError::Empty) => None,
                        // (A lost device's job gave up: so does its tick.)
                        Err(std::sync::mpsc::TryRecvError::Disconnected) if super::device_lost() => return,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("tick job panicked"),
                    }
                };
                let Some((mut table, mut tick, emitter, emitted)) = done else {
                    self.tick_job = Some((rx, arrived));
                    return;
                };
                let _s = rts_core_engine::prof_span!("commit tick");
                // The tick's records wait for this frame's upload.
                self.emitter = Some(emitter);
                self.stage.particles.take(emitted);
                self.tick_committed = true;
                if self.vision.commit(device, queue, tick.ring.as_ref(), tick.seq, tick.vision) {
                    self.rebind();
                }
                if let Some(ring) = tick.ring.take() {
                    self.ring = Some((ring, self.ring.as_ref().map_or(1, |(_, n)| n + 1)));
                }
                if !tick.new_blueprints.is_empty() {
                    self.seen_blueprints.append(&mut tick.new_blueprints);
                    self.seen_blueprints.sort_unstable();
                    self.seen_blueprints.dedup();
                }
                let before = std::mem::replace(&mut self.tick_ids, Arc::new(std::mem::take(&mut tick.ids)));
                (self.tick_slots, self.tick_icons, self.tick_badged) = (tick.slots, tick.icons, tick.badged);
                self.grid = tick.grid;
                self.counts = tick.counts;
                (self.mesh_families, self.order_entities, self.tick_seq) = (tick.families, tick.order_entities, tick.seq);
                // The head drawing takes the tick now; another when it
                // next draws (`enter`). The ids' list goes back to the
                // table once no head's passes hold it.
                drop(self.commit_compute(device));
                if let Ok(ids) = Arc::try_unwrap(before) {
                    table.recycle(ids);
                }
                self.table = Some(table);
                self.stage.models.want_clips(&tick.new_clips);
                let snap = tick.snapshot;
                // (A tick offered again, while paused, is no new arrival.)
                let again = self.latest.as_ref().is_some_and(|l| l.tick == snap.tick) && !snap.new_session;
                if !again {
                    self.arrivals.push_back((arrived, snap.tick));
                    self.arrived = arrived;
                }
                while self.arrivals.len() > 2 && arrived.duration_since(self.arrivals[0].0).as_secs_f32() > 1.0 {
                    self.arrivals.pop_front();
                }
                // Replacing drops the snapshot before the previous one: its
                // entity, effect and projectile vectors.
                let _d = rts_core_engine::prof_span!("snapshot: replace (drop old)");
                self.previous = self.latest.replace(snap);
            }
            if self.pending.is_empty() || self.table.is_none() || self.emitter.is_none() {
                return;
            }
            // (Skipped snapshots' one-tick effects are carried.)
            while !wait && self.pending.len() > 1 {
                let (old, _) = self.pending.pop_front().expect("checked");
                rts_core_engine::engine::snapshot::apply_props(Arc::make_mut(&mut self.props), &old);
                self.prop_changes.add(&old);
                let next = self.pending[0].0.clone();
                self.carry_effects(&old, &next);
            }
            let (snapshot, arrived) = self.pending.pop_front().expect("checked");
            // (No job holds the props now: changed in place.)
            rts_core_engine::engine::snapshot::apply_props(Arc::make_mut(&mut self.props), &snapshot);
            self.prop_changes.add(&snapshot);
            let input = super::table::TickInput {
                snapshot,
                props: self.props.clone(),
                prop_changes: std::mem::take(&mut self.prop_changes),
                icon_names: self.input.blueprint_icons.clone(),
                projectile_icons: self.input.overlays.projectile_icons.clone(),
                map: self.map_size,
                fog: self.fog_extent.is_some(),
            };
            let emit = self.emit_job(input.snapshot.clone(), self.latest.clone(), input.props.clone());
            let job = super::table::TickJob { table: self.table.take().expect("checked"), input };
            let (device_, queue_) = (device.clone(), queue.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            let number = super::device_number();
            super::pool().spawn(move || {
                // A lost device: nothing to write the tick to (and its
                // staging buffers gone: wgpu panics on their mapped
                // bytes). The job gives up; no frame asks for it again
                // (`Presenter::lost`).
                if super::lost_since(number) {
                    return;
                }
                // The table and the particles side by side (each splits
                // its own work over the pool).
                // (Lost while the job ran: nothing is sent.)
                if let Some(((table, tick), (emitter, emitted))) = rts_core_engine::diagnostics::catch_expected("the graphics device is lost", move || super::lost_since(number), || rayon::join(|| job.run(&device_, &queue_), || emit.run())) {
                    let _ = tx.send((table, tick, emitter, emitted));
                }
            });
            self.tick_job = Some((rx, arrived));
            if !wait {
                return;
            }
        }
    }

    /// The emission of `snapshot`'s tick, for its job: the emitter with
    /// what the snapshots brought for it, the pair of ticks it places
    /// effects between (`previous`, the drawn one, and `snapshot`), the views as they
    /// are now and the models as they are loaded now. Effects are placed
    /// where their entities are drawn when the tick is first shown (the
    /// start of the pair; render tests: at their fraction).
    fn emit_job(&mut self, snapshot: Arc<Snapshot>, previous: Option<Arc<Snapshot>>, props: Arc<Props>) -> EmitJob {
        let mut emitter = self.emitter.take().expect("the emitter is home between jobs");
        emitter.feed(std::mem::take(&mut self.effect_feed));
        // (Every head's views: an effect sits on its bone if any shows it.)
        let inputs = std::iter::once(&self.input).chain(self.parked.iter().map(|(_, h)| &h.input));
        let sight = inputs.flat_map(|i| i.views.iter().filter_map(|v| i.cameras.get(&v.camera))).map(CamView::of).map(|v| (frustum_planes(v.view_proj()), v.lod_plane())).collect();
        self.stage.models.force_lod = self.input.settings.force_lod;
        EmitJob {
            emitter,
            snapshot,
            previous,
            props,
            alpha: self.fixed_alpha.unwrap_or(0.0),
            sight,
            meshes: self.stage.models.lookup(),
            no_cull: self.record_all_bones,
            terrain: self.terrain_view.clone(),
            fidelity: super::particles::Fidelity::of(self.input.settings.fidelity),
            pressure: self.stage.particles.pressure(),
            record: self.stage.particles.record_anchors,
        }
    }

    /// Between ticks, with the emitter home: the blueprint loads finished
    /// since are taken in, so their textures start loading without waiting
    /// for a tick. Render tests (`record_anchors`) emit again for the
    /// drawn tick on a frame that brought none: at the frame's fraction,
    /// with what loaded since.
    fn emitter_between_ticks(&mut self) {
        let committed = std::mem::take(&mut self.tick_committed);
        if self.emitter.is_none() {
            return;
        }
        let again = self.stage.particles.record_anchors && !committed;
        let emitted = match self.latest.clone().filter(|_| again) {
            Some(latest) => {
                // (The drawn pair again.)
                let job = self.emit_job(latest, self.previous.clone(), self.props.clone());
                let (emitter, emitted) = job.run();
                self.emitter = Some(emitter);
                emitted
            }
            None => {
                let emitter = self.emitter.as_mut().expect("checked");
                emitter.feed(std::mem::take(&mut self.effect_feed));
                emitter.loads()
            }
        };
        self.stage.particles.take(emitted);
    }

    /// The input the frame is being drawn with.
    pub fn input(&self) -> &super::world::FrameInput {
        &self.input
    }

    /// The sim's meshes' bounds loaded since the last call.
    pub fn take_new_mesh_bounds(&mut self) -> Vec<(u32, [f32; 6])> {
        self.stage.models.take_new_bounds()
    }

    /// What this frame worked out that the main thread reads.
    pub fn results(&self) -> super::world::FrameResults {
        super::world::FrameResults {
            grid: self.grid.clone(),
            grid_of: self.latest.clone(),
            model_draws: self.stage.models.draws.get() as usize,
            particle_draws: self.stage.particles.draws.get() as usize,
            particles: self.stage.particles.live(),
            particle_pressure: self.stage.particles.pressure(),
            entity_counts: self.counts,
        }
    }

    /// View `index`'s order lines, waypoints and brackets this frame.
    pub fn graph(&self, index: usize) -> Option<&super::command_graph::GraphFrame> {
        Some(&self.views_gpu.get(index)?.as_ref()?.graph)
    }

    /// View `index`'s deposit icons this frame (tests).
    #[allow(dead_code)]
    pub fn deposit_icons(&self, index: usize) -> usize {
        self.views_gpu.get(index).and_then(Option::as_ref).map_or(0, |v| v.icons.count())
    }

    /// Starts a frame's prepare: the fog and overlay updates, a finished
    /// tick committed, the blend fraction, splats, then the stage
    /// (`Stage::run`) loaded with everything it reads: the two snapshots,
    /// the cameras' views, the map. False before the first snapshot.
    fn prepare_begin(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        self.poll_terrain(device, queue);
        self.update_overlay(device, queue);
        self.update_fog(device, queue);
        self.commit_ticks(device, queue, self.wait_for_ticks);
        self.emitter_between_ticks();
        let Some(latest) = &self.latest else { return false };
        // Blend over the measured snapshot interval (shorter at higher game
        // speeds; 100 ms at 1x).
        let interval = match (self.arrivals.front(), self.arrivals.back()) {
            (Some(a), Some(b)) if b.1 > a.1 => b.0.duration_since(a.0).as_secs_f32() / (b.1 - a.1) as f32,
            _ => TICK_SECONDS,
        };
        // As of when the main thread made the frame: its camera follows a
        // unit by the blend it took then (`World::blend`).
        let at = self.blend_at.take().unwrap_or_else(Instant::now);
        let alpha = self.fixed_alpha.unwrap_or_else(|| (at.saturating_duration_since(self.arrived).as_secs_f32() / interval.max(1e-3)).clamp(0.0, 1.0));
        self.alpha = alpha;
        // Game seconds the frame shows: splats are born and fade by it.
        self.frame_game_seconds = (latest.sim_tick as f32 - 1.0 + alpha) * TICK_SECONDS;
        if !self.pending_splats.is_empty() || self.map.splats_waiting() {
            let splats = std::mem::take(&mut self.pending_splats);
            self.map.lay_splats(device, queue, &splats, self.frame_game_seconds);
        }
        self.map.expire_splats(self.frame_game_seconds);
        {
            let stage = &mut self.stage;
            stage.latest = self.latest.clone();
            stage.previous = self.previous.clone();
            stage.props = self.props.clone();
            stage.alpha = alpha;

            stage.views.clear();
            for v in &self.input.views {
                if let Some(c) = self.input.cameras.get(&v.camera) {
                    stage.views.push(CamView::of(c));
                }
            }
            stage.record_all_bones = self.record_all_bones;
            stage.models.force_lod = self.input.settings.force_lod;
            stage.terrain_view = self.terrain_view.clone();
        }
        self.sync_tables(device, queue);
        true
    }

    /// A frame's prepare, with the input it is drawn with set
    /// (`set_input`): everything `draw` needs. False before the first
    /// snapshot (nothing prepared).
    pub fn prepare_frame(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        if !self.prepare_begin(device, queue) {
            return false;
        }
        self.stage.run(device, queue);
        self.prepare_finish(device, queue);
        true
    }

    /// [`Self::prepare_frame`] with every pending snapshot's tick committed
    /// first, each waited for (tests).
    #[allow(dead_code)]
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.commit_ticks(device, queue, true);
        self.prepare_frame(device, queue);
    }

    /// The armies' colours beside the entity table, written when the input's
    /// change: each army's colour and its band of the Seraphim falloff ramp
    /// (the base game's `colorLookup`).
    fn sync_tables(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let (rgb, ramp) = (&self.input.army_rgb, &self.input.army_ramp);
        if !self.armies_from.as_ref().is_some_and(|(a, b)| Arc::ptr_eq(a, rgb) && Arc::ptr_eq(b, ramp)) {
            self.armies_from = Some((rgb.clone(), ramp.clone()));
            let colors: Vec<[f32; 4]> = (0..256u32)
                .map(|army| {
                    let [r, g, b] = army_color(rgb, army);
                    let band = army.checked_sub(1).and_then(|i| ramp.get(i as usize)).copied().filter(|&b| b != u32::MAX);
                    [r, g, b, band.map_or(-1.0, |b| b as f32)]
                })
                .collect();
            self.compute.set_armies(device, queue, &colors);
        }
    }

    /// The mesh tables the frame's passes read, brought up to date with the
    /// model store (with the stage home, after its run uploaded what
    /// loaded): the families and assets when the store changed
    /// (`Models::tables`), each family's place in the tick's mesh order and
    /// in the bone palette when the tick or a skeleton did, the pose data's
    /// buffers when they were remade. Asks for the models of the families
    /// on the map (units' ahead of props': the loader takes requests in
    /// order, and at game start a map's hundreds of trees and rocks would
    /// otherwise hold back the commanders).
    fn sync_meshes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        for units in [true, false] {
            for f in self.mesh_families.iter().filter(|f| f.units == units) {
                let _ = self.stage.models.get(f.family);
            }
        }
        let models = &self.stage.models;
        let (data, index, generation) = models.pose.buffers();
        if generation != self.pose_generation {
            self.pose_generation = generation;
            self.compute.set_pose_buffers(data, index);
        }
        let from = (models.version(), models.force_lod, self.record_all_bones);
        if self.meshes_from != Some(from) {
            self.meshes_from = Some(from);
            (self.families, self.assets) = models.tables(self.record_all_bones);
            self.compute.set_meshes(device, queue, &self.families, &self.assets);
            self.family_radius.clear();
            self.family_radius.extend(self.families.iter().map(|f| (0..f.meta[0] as usize).map(|l| self.assets[f.assets[l] as usize].radius).fold(0.0, f32::max)));
            self.ticks_from = None;
        }
        if self.ticks_from != Some((self.tick_seq, from.0)) {
            self.ticks_from = Some((self.tick_seq, from.0));
            // Each family's run of the bone palette: a place per posed
            // entity it has had at once, each as long as its skeleton.
            let mut ticks = vec![[0, 0, super::frame_compute::NONE, 0]; self.families.len()];
            let mut bones = 0u64;
            for f in &self.mesh_families {
                let Some(row) = self.families.get(f.family as usize) else { continue };
                let palette = if f.posed > 0 && row.meta[2] > 0 { bones as u32 } else { super::frame_compute::NONE };
                bones += u64::from(f.posed) * u64::from(row.meta[2]);
                ticks[f.family as usize] = [f.start, f.count, palette, 0];
            }
            self.compute.set_family_ticks(device, queue, &ticks, bones);
        }
    }

    /// The entity table's blueprint icons, when they are behind
    /// (`FrameCompute::sync_icons`): their textures are the interface
    /// atlas's.
    pub fn sync_icons(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, ui: &mut super::ui::UiRenderer) {
        self.compute.sync_icons(device, queue, &self.input, ui);
    }

    /// What the minimap's layers draw from (`minimap_gpu.rs`): its range
    /// rings this frame (what a main view draws: filters' rings, the
    /// selection's and the hovered unit's, the placement ghost's; the line
    /// widths follow the minimap's zoom as a view's follow its camera's;
    /// none without `ren_MinimapRanges`), and the frame's vision circles.
    pub fn minimap_layers(&self) -> (Vec<super::ranges::Group>, &super::vision::VisionCircles) {
        let groups = match (self.input.minimap.as_ref().filter(|m| m.ranges), self.map_size) {
            (Some(m), Some(map)) => {
                let size = [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]];
                let zoom = (m.camera.zoom / m.camera.max_zoom(size, map).max(1e-3)).clamp(0.0, 1.0);
                self.drawn().map_or_else(Vec::new, |drawn| range_groups(&self.input, &drawn, Some(map), zoom, (f32::MIN, f32::MAX)))
            }
            _ => Vec::new(),
        };
        (groups, &self.vision)
    }

    /// The latest snapshot's entities as this frame draws them, on demand.
    pub(crate) fn drawn(&self) -> Option<Drawn<'_>> {
        Some(Drawn { latest: self.latest.as_deref()?, previous: self.previous.as_deref(), props: &self.props, alpha: self.alpha })
    }

    /// This frame's interpolated entities with the props, in id order
    /// (tests; the frame itself never makes the list).
    #[cfg(test)]
    pub fn frame_entities(&self) -> Vec<EntityView> {
        let Some(drawn) = self.drawn() else { return Vec::new() };
        let mut all: Vec<EntityView> = drawn.pairs().map(|(e, before)| drawn.blend(e, before)).collect();
        all.extend(self.props.values().filter(|p| drawn.latest.entities.binary_search_by_key(&p.id, |e| e.id).is_err()).copied());
        all.sort_by_key(|e| e.id);
        all
    }

    /// World view `c`'s sun shadow cascades this frame.
    fn fit_cascades(&self, c: &Camera) -> super::shadows::Cascades {
        // Units are lit from the map's sun once it is known.
        let light = self.sun();
        let ground = super::shadows::ground_under_view(c, self.height_range, |x, z| self.height_at(x, z));
        super::shadows::fit(c, -light, ground, self.shadows.size, self.input.settings.shadow_lod / c.lod_factor().max(1e-3), self.shadow_cascades())
    }

    /// The direction the sun shines in.
    fn sun(&self) -> Vec3 {
        self.map.sun_direction().map_or(Vec3::new(-0.4, -1.0, -0.3), |s| -Vec3::from_array(s)).normalize()
    }

    /// The world views the frame's passes list meshes for: the first
    /// [`MAX_VIEWS`] (FAF makes at most three).
    fn world_views(&self) -> usize {
        self.input.views.len().min(MAX_VIEWS)
    }

    /// The frame's cull views (the world views with a camera and their sun
    /// shadow cascades, then the minimap) and the rest of what the compute
    /// passes take from the input, which is final here (the interface has
    /// run).
    fn prepare_compute(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        use super::frame_compute::{CullView, FrameParams, MINIMAP_VIEW, VIEWS};
        self.cascades.clear();
        for v in &self.input.views {
            let cascades = self.input.cameras.get(&v.camera).map(|c| self.fit_cascades(c));
            self.cascades.push(cascades);
        }
        let input = &self.input;
        let margin = 32.0 * input.ui_scale * input.settings.icon_scale;
        let shadows = self.shadows_on();
        let mut views = [CullView::off(); VIEWS];
        for (i, (out, v)) in views.iter_mut().zip(input.views.iter().take(MAX_VIEWS)).enumerate() {
            if let Some(c) = input.cameras.get(&v.camera) {
                *out = CullView::world(c.view_proj(), v.rect, &CamView::of(c).lod_plane(), c.lod_scale, c.zoom, margin, self.cascades[i].as_ref().filter(|_| shadows));
            }
        }
        if let Some(m) = &input.minimap {
            let size = [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]];
            views[MINIMAP_VIEW] = CullView::minimap(m.camera.view_proj(size), m.rect, m.camera.zoom, margin);
        }
        // A mesh's age counts from the tick it was taken on (render tests:
        // from the frame it was first drawn at, as they hold the fraction).
        let time = self.latest.as_ref().map_or(0.0, |l| l.sim_tick as f32) + if self.fixed_alpha.is_some() { 0.0 } else { self.alpha };
        let params = FrameParams {
            alpha: self.alpha,
            views,
            world_views: self.world_views(),
            selection: &input.selection,
            hovered: input.icon_hover,
            icon_scale: input.settings.icon_scale,
            ui_scale: input.ui_scale,
            always_icons: input.settings.always_icons,
            no_cull: self.record_all_bones,
            time,
            bars: bar_params(input),
        };
        self.compute.set_bars(device, queue, input.overlays.lifebars.as_ref());
        self.compute.prepare(device, queue, &params);
    }

    /// The worker's stage back, then what needs the interface's output (its
    /// meshes, the placement ghosts) and the cheap passes: the frame's
    /// uniforms and tables for the compute passes, each view's draw lists,
    /// map, command graph, overlays, shadows, globals.
    fn prepare_finish(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        // The Fidelity option picks which emitters show (their blueprints'
        // `LowFidelity` / `MedFidelity` / `HighFidelity`).
        self.stage.particles.fidelity = super::particles::Fidelity::of(self.input.settings.fidelity);
        self.stage.particles.set_max(self.input.settings.max_particles);
        self.sync_meshes(device, queue);
        self.prepare_compute(device, queue);
        self.author_instances(device, queue);
        self.list_boxes(device, queue);
        {
            let _s = rts_core_engine::prof_span!("map prepare");
            self.map.prepare(device, queue);
            // Shoreline waves lay particles (handed over once).
            if let Some(waves) = self.map.wave_generators() {
                self.stage.particles.set_waves(waves.clone(), self.terrain_view.as_ref().and_then(|t| t.water));
            }
        }
        if self.map.horizon().is_some() && !self.horizon_bound {
            // The map's lighting textures come with it.
            self.env.cube = self.map.environment().map(|(v, _)| v.clone());
            self.env.faction_cubes = [0, 1].map(|i| self.map.faction_environment(i).cloned());
            self.env.brdf = self.map.brdf().cloned();
            self.env.insect = self.map.insect().cloned();
            self.env.water_ramp = self.map.water_ramp().cloned();
            self.rebind();
            self.horizon_bound = true;
        }
        self.bloom.set_map_bloom(self.map.lighting().map_or(0.0, |l| l.bloom));
        // A HiDPI window's scale (2 on Retina) remakes the frame's
        // buffers: the refracting particles then read the new background,
        // not the old one, which nothing draws into any more (black).
        if self.bloom.set_scale(device, self.input.ui_scale) || !self.map.has_behind() {
            self.stage.particles.set_background(device, &self.bloom.background);
            self.remake_behind(device);
        }
        self.bloom.prepare(queue);
        self.smaa.prepare(queue);
        self.vision.prepare(queue, self.alpha);
        for i in 0..self.input.views.len() {
            self.prepare_view(device, queue, i);
        }
        self.views_gpu.truncate(self.input.views.len());
    }

    /// The mesh instances the CPU authors this frame, in the form the
    /// frame's lists give the vertex shaders theirs (`frame_compute::
    /// Instance`): the interface's meshes (order feedback, rally flags), by
    /// path, and the ghosts.
    fn author_instances(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        use super::frame_compute::Instance;
        self.authored.clear();
        self.authored_assets.clear();
        self.interface_draws.clear();
        for m in &self.input.interface_meshes {
            use crate::engine::api::mesh::{technique_name, Shading};
            let shading = Shading::from_shader(technique_name(&m.shader));
            let mesh = self.stage.models.interface_mesh(&m.mesh, &m.texture, shading);
            if self.stage.models.get(mesh).is_none() {
                continue;
            }
            let model = Mat4::from_scale_rotation_translation(Vec3::from_array(m.scale), Quat::from_array(m.orientation).normalize(), Vec3::from_array(m.position));
            let at = self.authored.len() as u32;
            match self.interface_draws.last_mut() {
                Some((last, _, end)) if *last == mesh => *end = at + 1,
                _ => self.interface_draws.push((mesh, at, at + 1)),
            }
            self.authored.push(Instance::authored(model, None, m.age, m.lifetime));
            self.authored_assets.push(mesh);
        }
        // Queued builds' ghosts: every build order of the army's (selected
        // or not) whose structure isn't started, as the base game draws them;
        // one draw per mesh. (No ghost casts a shadow: `UnitPlace` has no
        // depth technique.)
        self.queued_ghost_draws.clear();
        self.queued_ghost_models.clear();
        if let (Some(latest), Some(meshes)) = (&self.latest, self.input.blueprint_meshes.as_deref()) {
            // (A site being dragged shows as the placement ghost; let go,
            // it's where it went, whether or not the sim has moved it yet.)
            let dragged = self.input.command_drag;
            // And builds just ordered, ahead of the sim (`pending_orders`).
            for q in self.input.pending_orders.plans(&latest.debug.queued_builds) {
                if dragged.is_some_and(|(c, _)| c == q.command) {
                    continue;
                }
                let at = Vec3::from_array(q.position);
                let Some(ghost) = meshes.get(q.blueprint as usize).filter(|g| g.mesh != u32::MAX) else { continue };
                let model = self.build_ghost_model(ghost, at);
                self.queued_ghost_models.push((ghost.mesh, model));
            }
        }
        self.queued_ghost_models.sort_by_key(|&(mesh, _)| mesh);
        for &(mesh, model) in &self.queued_ghost_models {
            if self.stage.models.get(mesh).is_none() {
                continue;
            }
            let slot = self.authored.len() as u32;
            match self.queued_ghost_draws.last_mut() {
                Some((m, r)) if *m == mesh && r.end == slot => r.end += 1,
                _ => self.queued_ghost_draws.push((mesh, slot..slot + 1)),
            }
            self.authored.push(Instance::authored(model, Some(QUEUED_GHOST), 0.0, 0.0));
            self.authored_assets.push(mesh);
        }
        // The placement ghost last, in its own pass (with a template's
        // other structures).
        self.template_ghost_draws.clear();
        self.ghost_draw = None;
        let ghosts = self.input.template_ghosts.iter().map(|g| (g, false)).chain(self.input.ghost.iter().map(|g| (g, true)));
        for (g, placing) in ghosts {
            let Some(ghost) = self.input.blueprint_meshes.as_ref().and_then(|m| m.get(g.blueprint as usize).copied()).filter(|g| g.mesh != u32::MAX) else { continue };
            let mesh = ghost.mesh;
            if self.stage.models.get(mesh).is_none() {
                continue;
            }
            let model = self.build_ghost_model(&ghost, g.position);
            let slot = self.authored.len() as u32;
            if placing {
                self.ghost_draw = Some((mesh, slot));
            } else {
                self.template_ghost_draws.push((mesh, slot));
            }
            self.authored.push(Instance::authored(model, Some(g.color), 0.0, 0.0));
            self.authored_assets.push(mesh);
        }
        // The formation preview's ghosts (moho's `UnitFormationPreview`: the
        // placement ghost's technique, yellow), one draw per mesh.
        self.formation_ghost_draws.clear();
        self.formation_ghost_models.clear();
        if let Some(meshes) = self.input.blueprint_meshes.as_deref() {
            for g in &self.input.formation_ghosts {
                let Some(ghost) = meshes.get(g.blueprint as usize).filter(|g| g.mesh != u32::MAX) else { continue };
                self.formation_ghost_models.push((ghost.mesh, g.model(ghost.scale)));
            }
        }
        self.formation_ghost_models.sort_by_key(|&(mesh, _)| mesh);
        for &(mesh, model) in &self.formation_ghost_models {
            if self.stage.models.get(mesh).is_none() {
                continue;
            }
            let slot = self.authored.len() as u32;
            match self.formation_ghost_draws.last_mut() {
                Some((m, r)) if *m == mesh && r.end == slot => r.end += 1,
                _ => self.formation_ghost_draws.push((mesh, slot..slot + 1)),
            }
            self.authored.push(Instance::authored(model, Some(super::formation_preview::GHOST_COLOR), 0.0, 0.0));
            self.authored_assets.push(mesh);
        }
        // (Each with its place in the asset table, which a mesh first
        // asked for this frame has from the next.)
        let models = &self.stage.models;
        let rows = self.assets.len() as u32;
        for a in &mut self.authored_assets {
            *a = models.asset_index(*a).min(rows.saturating_sub(1));
        }
        self.compute.set_authored(device, queue, &self.authored, &self.authored_assets);
        self.compute.ensure_binds(device);
    }

    /// Each view as the mesh rules read it (`mesh_shown`).
    pub(super) fn sights(&self) -> Vec<Sight> {
        self.input.views.iter().take(MAX_VIEWS).filter_map(|v| self.input.cameras.get(&v.camera)).map(|c| (frustum_planes(c.view_proj()), CamView::of(c).lod_plane())).collect()
    }

    /// The box pass's instances: a unit whose model failed to load shows as
    /// its collision box in its army's colour, so missing assets stay
    /// noticeable (a model still loading shows nothing, as in moho; a
    /// mesh-less entity, FAF's script helpers, is invisible). Rare: only
    /// the entities of failed families are looked at, through the tick's
    /// mesh order.
    fn list_boxes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut boxes: Vec<Instance> = Vec::new();
        let models = self.stage.models.view();
        if let Some(drawn) = self.drawn().filter(|_| self.mesh_families.iter().any(|f| models.failed(f.family))) {
            let sights = self.sights();
            for f in self.mesh_families.iter().filter(|f| models.failed(f.family)) {
                for &i in &self.order_entities[f.start as usize..(f.start + f.count) as usize] {
                    let Some(at_tick) = drawn.latest.entities.get(i as usize).filter(|e| matches!(e.kind, ViewKind::Unit | ViewKind::Structure)) else { continue };
                    let e = drawn.at(i as usize);
                    // (Where its mesh would draw: in a view, within its
                    // levels of detail, not a contact.)
                    let seen = e.sighting != Sighting::Blip && (e.sighting != Sighting::Identified || e.kind == ViewKind::Structure);
                    let radius = Vec3::from_array(e.half).length() + CULL_MARGIN;
                    let centre = Vec3::from_array(e.position).extend(1.0);
                    let near = sights.iter().any(|(planes, lod)| (self.record_all_bones || models.level(e.mesh, lod.metric(Vec3::from_array(at_tick.position))).is_some()) && (self.record_all_bones || planes.iter().all(|p| p.dot(centre) >= -radius)));
                    if !seen || !near {
                        continue;
                    }
                    let half = Vec3::from_array(e.half);
                    let model = Mat4::from_translation(Vec3::from_array(e.position)) * Mat4::from_quat(Quat::from_array(e.rotation).normalize()) * Mat4::from_translation(Vec3::from_array(e.center)) * Mat4::from_scale((half * 2.0).max(Vec3::splat(0.15)));
                    boxes.push(Instance { model: model.to_cols_array_2d(), color: entity_color(&e, &self.input.army_rgb) });
                }
            }
        }
        if boxes.len() > self.instance_capacity {
            self.instance_capacity = boxes.len().next_power_of_two();
            self.instances = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene: box instances"),
                size: (self.instance_capacity * std::mem::size_of::<Instance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !boxes.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&boxes));
        }
        self.instance_count = boxes.len() as u32;
    }

    /// World view `index`'s mesh draws this frame: the mesh assets the
    /// frame's lists might hold something of for it, in draw order, then
    /// the interface's meshes; and per sun shadow cascade its casters'. The
    /// GPU decides what each bucket holds (`mesh_compute.wesl`); this
    /// decides which buckets are worth a draw, without looking at an
    /// entity: the tick's cell grid has each cell's mesh families and
    /// bounds, so a cell in the view (or in a cascade's column) marks each
    /// family's levels of detail that the cell's range of LOD depth can
    /// reach. Zoomed out past every cutoff that is no draw at all. A level
    /// not loaded yet is asked for here, its first level marked to stand
    /// in.
    fn mesh_draws(&mut self, index: usize, c: &Camera, cascades: Option<&super::shadows::Cascades>, v: &mut ViewGpu) {
        use super::frame_compute::{asset, MESH_LISTS};
        v.meshes.clear();
        v.casters.iter_mut().for_each(Vec::clear);
        if index >= MAX_VIEWS {
            return;
        }
        let words = self.assets.len().div_ceil(64).max(1);
        let mut marks = std::mem::take(&mut self.marks);
        marks.clear();
        marks.resize(words * MESH_LISTS, 0);
        let mut wanted: Vec<u32> = Vec::new();
        let no_cull = self.record_all_bones;
        let planes = frustum_planes(c.view_proj());
        let lod = c.lod_plane();
        let cascades = cascades.filter(|_| self.shadows_on());
        let ready = |a: u32| self.assets.get(a as usize).is_some_and(|r| r.flags & asset::READY != 0);
        let grid = &self.grid;
        for (corner, bounds, cell) in grid.mesh_cells() {
            let (lo, hi) = (Vec3::new(corner[0], bounds.y[0], corner[1]), Vec3::new(corner[0] + grid.cell[0], bounds.y[1], corner[1] + grid.cell[1]));
            let radius = grid.families(cell).map(|f| self.family_radius.get(f as usize).copied().unwrap_or(0.0)).fold(0.0, f32::max) * bounds.scale;
            let corners = box_corners(lo, hi);
            // The lists the cell can be in: the view's, each cascade's.
            let mut lists = [false; MESH_LISTS];
            lists[0] = no_cull || box_in_planes(&planes, lo, hi, radius.max(bounds.half) + CULL_MARGIN);
            if let Some(cascades) = cascades {
                let reach = radius + 2.0;
                for k in 0..cascades.count {
                    let ([mut x0, mut y0], [mut x1, mut y1]) = ([f32::MAX; 2], [f32::MIN; 2]);
                    for p in corners {
                        let l = cascades.view[k].transform_point3(p);
                        (x0, y0, x1, y1) = (x0.min(l.x), y0.min(l.y), x1.max(l.x), y1.max(l.y));
                    }
                    let [cx, cy, half] = cascades.area[k];
                    lists[1 + k] = x1 >= cx - half - reach && x0 <= cx + half + reach && y1 >= cy - half - reach && y0 <= cy + half + reach;
                }
            }
            if !lists.contains(&true) {
                continue;
            }
            // The LOD metric over the cell (it is linear: its range is the
            // corners'), with slack for the GPU's own arithmetic.
            let (mut near, mut far) = (f32::MAX, f32::MIN);
            for p in corners {
                let m = lod.metric(p);
                (near, far) = (near.min(m), far.max(m));
            }
            let slack = 1e-3 * (1.0 + near.abs().max(far.abs()));
            for f in grid.families(cell) {
                let Some(family) = self.families.get(f as usize) else { continue };
                let levels = family.meta[0] as usize;
                for l in 0..levels {
                    let from = if l == 0 { f32::MIN } else { family.cutoffs[l - 1] };
                    if !no_cull && (far + slack <= from || near - slack > family.cutoffs[l]) {
                        continue;
                    }
                    let mut drawn = family.assets[l];
                    if !ready(drawn) {
                        wanted.push(drawn);
                        drawn = family.assets[0];
                        if !ready(drawn) {
                            continue;
                        }
                    }
                    for (k, _) in lists.iter().enumerate().filter(|(_, on)| **on) {
                        marks[k * words + (drawn / 64) as usize] |= 1 << (drawn % 64);
                    }
                }
            }
        }
        for a in wanted {
            let _ = self.stage.models.get(a);
        }
        // Opaque models, then units under construction (blended), then
        // effects, then order feedback (drawn over everything); by the
        // mesh blueprint's `SortOrder` within each (moho's order for the
        // after-water meshes: shield fills 999 before shields 1000), then
        // by mesh. Within a mesh the GPU keeps entity order.
        let models = &self.stage.models;
        let marked = |list: usize| {
            marks[list * words..(list + 1) * words].iter().enumerate().flat_map(|(w, &bits)| {
                let mut bits = bits;
                std::iter::from_fn(move || {
                    (bits != 0).then(|| {
                        let b = bits.trailing_zeros();
                        bits &= bits - 1;
                        w as u32 * 64 + b
                    })
                })
            })
        };
        let order = |draws: &mut Vec<MeshDraw>| draws.sort_by_key(|d| models.ready(d.mesh()).map_or((0, 0, d.mesh()), |g| (draw_order(g), g.sort_order, d.mesh())));
        v.meshes.extend(marked(0).map(MeshDraw::Bucket));
        order(&mut v.meshes);
        v.meshes.extend(self.interface_draws.iter().map(|&(mesh, from, to)| MeshDraw::Authored(mesh, from, to)));
        for (k, casters) in v.casters.iter_mut().enumerate().take(cascades.map_or(0, |c| c.count)) {
            casters.extend(marked(1 + k).filter(|&m| models.ready(m).is_some_and(|g| !g.shadowless())).map(MeshDraw::Bucket));
            order(casters);
            // The interface's meshes cast where they stand in the cascade.
            let cascades = cascades.expect("counted");
            for &(mesh, from, to) in &self.interface_draws {
                let Some(m) = models.ready(mesh).filter(|m| !m.shadowless()) else { continue };
                for i in from..to {
                    let rows = self.authored[i as usize].rows;
                    let position = Vec3::new(rows[0][3], rows[1][3], rows[2][3]);
                    let reach = Vec3::new(rows[0][0], rows[1][0], rows[2][0]).length() * m.radius + 2.0;
                    if cascades.casts_into(k, position, reach) {
                        casters.push(MeshDraw::Authored(mesh, i, i + 1));
                    }
                }
            }
        }
        self.marks = marks;
    }

    /// Prepares world view `index` for drawing: all its camera decides (the
    /// terrain's detail and tiles, the decals in view, order lines, deposit
    /// icons, range overlays, sun shadow cascades and their casters, the
    /// shaders' globals), into its own [`ViewGpu`].
    fn prepare_view(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, index: usize) {
        let _s = rts_core_engine::prof_span!("prepare view");
        let Some(shown) = self.input.views.get(index).cloned() else { return };
        let Some(c) = self.input.cameras.get(&shown.camera).copied() else { return };
        let size = shown.size();
        let c = &c;
        if self.views_gpu.len() <= index {
            self.views_gpu.resize_with(index + 1, || None);
        }
        let mut v = self.views_gpu[index].take().unwrap_or_else(|| self.view_gpu(device));
        if v.bound != self.bind_generation {
            v.bind_group = self.view_bind_group(device, &v.globals);
            v.mirror_bind_group = self.view_bind_group(device, &v.mirror_globals);
            v.bound = self.bind_generation;
        }
        if let Some(mesh) = &self.terrain {
            // The level of detail: the coarsest step whose cells are at most
            // `TERRAIN_LOD_PIXELS` across at the camera's target (moho's
            // terrain picks tiles' detail by screen error, `ren_ViewError`).
            let pixels_per_unit = size[1] / (2.0 * c.eye_distance().max(1.0) * c.half_tangents().1);
            v.terrain_lod = mesh.lods.iter().rposition(|l| l.step as f32 * pixels_per_unit <= TERRAIN_LOD_PIXELS).unwrap_or(0);
            v.terrain_step = mesh.lods[v.terrain_lod].step;
            // The tiles in view, adjacent runs merged into one draw.
            let planes = frustum_planes(c.view_proj());
            let lod = &mesh.lods[v.terrain_lod];
            v.terrain_draws.clear();
            for (r, &(centre, radius)) in lod.tiles.iter().zip(&mesh.tile_bounds) {
                if r.is_empty() || !planes.iter().all(|p| p.dot(centre.extend(1.0)) >= -radius) {
                    continue;
                }
                match v.terrain_draws.last_mut() {
                    Some(last) if last.end == r.start => last.end = r.end,
                    _ => v.terrain_draws.push(r.clone()),
                }
            }
        }
        self.map.cull_decals(&frustum_planes(c.view_proj()), c.lod_plane(), v.terrain_step, &mut v.decals);
        {
            let _s = rts_core_engine::prof_span!("command graph");
            // In the view's own pixels.
            let screen = size;
            let terrain = self.terrain_view.as_ref();
            // Bilinear between height samples, so splats follow the ground;
            // on the water's surface over water (orders to ships go there).
            let water = terrain.and_then(|t| t.water);
            let ground = |x: f32, z: f32| {
                let Some(t) = terrain else { return 0.0 };
                let (x, z) = (x.clamp(0.0, t.width as f32), z.clamp(0.0, t.height as f32));
                let (x0, z0) = ((x as u32).min(t.width.saturating_sub(1)), (z as u32).min(t.height.saturating_sub(1)));
                let (fx, fz) = (x - x0 as f32, z - z0 as f32);
                let h = |xi: u32, zi: u32| t.heights[(zi.min(t.height) * (t.width + 1) + xi.min(t.width)) as usize];
                let top = h(x0, z0) + (h(x0 + 1, z0) - h(x0, z0)) * fx;
                let bottom = h(x0, z0 + 1) + (h(x0 + 1, z0 + 1) - h(x0, z0 + 1)) * fx;
                let h = top + (bottom - top) * fz;
                water.map_or(h, |w| h.max(w))
            };
            let project = |p: Vec3| c.project(p, screen);
            let view = super::command_graph::View {
                eye: c.eye(),
                px_per_distance: 2.0 * c.half_tangents().1 / screen[1].max(1.0),
                screen,
                ground: &ground,
                project: &project,
                cursor: self.input.cursor.filter(|&[x, y]| shown.contains(x, y)).map(|[x, y]| shown.local(x, y)),
                time: self.time(),
            };
            // Only while Shift is held (`FrameInput::show_orders`).
            let orders = self.latest.as_ref().filter(|_| self.input.show_orders).map(|l| l.debug.orders.as_slice()).unwrap_or(&[]);
            // Orders just given, on their units ahead of the sim.
            let pending = (self.input.show_orders && !self.input.pending_orders.is_empty()).then(|| self.input.pending_orders.apply(orders));
            let orders = pending.as_deref().unwrap_or(orders);
            // A waypoint being dragged draws where it's going.
            let dragged: Option<Vec<(u32, Vec<rts_core_engine::engine::snapshot::OrderMarker>)>> = self.input.command_drag.map(|(command, node)| {
                orders.iter().map(|(u, marks)| (*u, marks.iter().map(|m| if m.command == command { super::player::moved_marker(m, node) } else { m.clone() }).collect())).collect()
            });
            let orders = dragged.as_deref().unwrap_or(orders);
            // Selection brackets: each selected unit's selection box, round
            // its mesh's box (moho, 0x103c7726: the mesh box's centre across,
            // the unit's height; the collision box until the mesh loads).
            let boxes = self.input.blueprint_selection.as_deref();
            let models = &self.stage.models;
            let drawn = self.latest.as_deref().map(|latest| Drawn { latest, previous: self.previous.as_deref(), props: &self.props, alpha: self.alpha });
            let brackets: Vec<super::command_graph::Bracket> = self
                .input
                .selection
                .iter()
                .filter_map(|id| {
                    let e = &drawn.as_ref()?.get(*id)?;
                    let [sx, sz, thickness, ox, oy, oz] = boxes.and_then(|b| b.get(e.blueprint as usize).copied()).unwrap_or([0.0; 6]);
                    let mesh = super::selection_box::unit_box(e.position, e.rotation, e.scale, e.center, e.half, models.bounds(e.mesh));
                    Some(super::command_graph::Bracket {
                        position: Vec3::new(mesh.centre.x, e.position[1], mesh.centre.z),
                        rotation: Quat::from_array(e.rotation).normalize(),
                        half: super::command_graph::bracket_half([sx, sz], [mesh.half.x, mesh.half.z]),
                        thickness,
                        offset: [ox, oy, oz],
                    })
                })
                .collect();
            // Every placement ghost's skirt (a drag's or a template's too).
            let ghost_sites: Vec<([f32; 4], [f32; 3])> = self.input.ghost.iter().chain(&self.input.template_ghosts).filter_map(|g| Some((g.site?, g.color))).collect();
            let nearby = self.nearby_skirts();
            let position = |id: u32| Some(Vec3::from_array(drawn.as_ref()?.get(id)?.position));
            self.command_graph.update(device, queue, orders, &brackets, &ghost_sites, &nearby, &position, &view, &mut v.graph);
            // Deposits stand on the ground (moho's `GetElevation`), under
            // water too.
            let height = |x: f32, z: f32| {
                let Some(t) = terrain else { return 0.0 };
                let (x, z) = (x.clamp(0.0, t.width as f32), z.clamp(0.0, t.height as f32));
                t.heights[((z as u32).min(t.height) * (t.width + 1) + (x as u32).min(t.width)) as usize]
            };
            let deposits = self.input.deposits.as_deref().map_or(&[][..], |d| d.as_slice());
            self.resource_icons.update(device, queue, deposits, c.lod_plane(), &height, &project, screen, self.input.ui_scale, &mut v.icons);
        }
        {
            let _s = rts_core_engine::prof_span!("range overlays");
            let groups = self.range_groups(c);
            self.ranges.prepare(device, queue, c.view_proj(), c.eye().to_array(), self.water.as_ref().map(|w| w.1), shown.rect, &groups, &mut v.ranges);
        }
        {
            let water = self.water.as_ref().map_or(-1e9, |w| w.1);
            let light = self.sun();
            // Sun shadow cascades around what the camera sees (fitted with
            // the frame's cull views: `prepare_compute`), and the draws.
            let cascades = self.cascades.get(index).copied().flatten().unwrap_or_else(|| self.fit_cascades(c));
            v.lights.write(queue, &cascades, self.frame_game_seconds / TICK_SECONDS);
            v.cascades = Some(cascades);
            {
                let _s = rts_core_engine::prof_span!("mesh draw lists");
                self.mesh_draws(index, c, Some(&cascades), &mut v);
            }
            let (mw, mh) = self.map_size.unwrap_or((1.0, 1.0));
            let lighting = self.map.lighting();
            let globals = Globals {
                view_proj: c.view_proj().to_cols_array_2d(),
                light_dir: light.extend(0.0).to_array(),
                params: [water, self.time(), self.frame_game_seconds, 0.0],
                camera: c.eye().extend(1.0).to_array(),
                overlay: match self.overlay {
                    Some((_, mode, ext)) => [1.0, mode, ext[0], ext[1]],
                    None => [0.0, 0.0, 1.0, 1.0],
                },
                // w: the LOD factor (depth to LOD metric), for the
                // shaders' cutoffs.
                forward: (c.target - c.eye()).normalize().extend(c.lod_factor()).to_array(),
                light_vp: cascades.view_proj.map(|m| m.to_cols_array_2d()),
                shadow: [cascades.ends[0], cascades.ends[1], if self.shadows_on() { cascades.count as f32 } else { 0.0 }, 1.0 / self.shadows.size as f32],
                horizon: [1.0 / mw, 1.0 / mh, self.horizon_bound as u32 as f32, 0.0],
                terrain: [v.terrain_step as f32, self.terrain_view.as_ref().map_or(0.0, |t| t.width as f32), self.terrain_view.as_ref().map_or(0.0, |t| t.height as f32), 0.0],
                sun_color: lighting.map_or([1.0, 1.0, 1.0, 1.0], |l| [l.sun_color[0], l.sun_color[1], l.sun_color[2], l.multiplier]),
                ambience: {
                    let a = lighting.map_or([0.3; 3], |l| l.ambience);
                    let mip_bias = self.map.environment().filter(|_| self.horizon_bound).map_or(0.0, |(_, size)| (size.max(1) as f32 / 256.0).log2());
                    [a[0], a[1], a[2], mip_bias]
                },
                shadow_fill: lighting.map_or([0.0; 4], |l| [l.shadow_fill[0], l.shadow_fill[1], l.shadow_fill[2], 0.0]),
                fog: match self.fog_extent {
                    Some([w, h]) => [1.0, w, h, 0.0],
                    None => [0.0, 1.0, 1.0, 0.0],
                },
                shadow_reach: [cascades.ends[cascades.count - 1], 0.0, 0.0, 0.0],
                graphics: [self.input.settings.fidelity as f32, self.look() as u8 as f32, super::techniques::tier(self.look(), self.input.settings.fidelity) as f32, 0.0],
                mesh_ps: super::techniques::table(self.look(), self.input.settings.fidelity),
                vision: self.vision.globals().0,
                vision_dims: self.vision.globals().1,
                water: {
                    let [surface, abyss] = self.map.water_levels().unwrap_or([0.0, 0.0]);
                    [surface, abyss, 0.0, lighting.is_some_and(|l| l.multiplier > 2.1) as u32 as f32]
                },
            };
            queue.write_buffer(&v.globals, 0, bytemuck::bytes_of(&globals));
            // The reflection pass's: everything turned over in the water's
            // surface (y -> 2 * surface - y), the eye with it, and the flag
            // that clips what's under the surface (`water.z`).
            if globals.water[0] > 0.0 {
                let surface = globals.water[0];
                let flip = Mat4::from_translation(Vec3::new(0.0, 2.0 * surface, 0.0)) * Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0));
                let mut mirrored = globals;
                mirrored.view_proj = (c.view_proj() * flip).to_cols_array_2d();
                mirrored.water[2] = 1.0;
                queue.write_buffer(&v.mirror_globals, 0, bytemuck::bytes_of(&mirrored));
            }
        }
        // Scripts' debug lines: the sim canvas (listed once per snapshot)
        // and this view's world shapes.
        self.debug_lines.set_canvas(self.latest.as_ref().map(|s| &s.debug.draw), self.latest.as_ref().map_or(0, |s| s.tick));
        self.debug_lines.prepare(device, queue, &mut v.lines, shown.shapes.as_deref(), size, 2.0 * c.half_tangents().1 / size[1].max(1.0));
        self.views_gpu[index] = Some(v);
    }

    /// A view's own GPU state, empty (`prepare_view` fills it).
    fn view_gpu(&self, device: &wgpu::Device) -> ViewGpu {
        let globals = device.create_buffer(&wgpu::BufferDescriptor { label: Some("scene: globals"), size: std::mem::size_of::<Globals>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mirror_globals = device.create_buffer(&wgpu::BufferDescriptor { label: Some("scene: globals (mirrored in the water)"), size: std::mem::size_of::<Globals>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        ViewGpu {
            bind_group: self.view_bind_group(device, &globals),
            globals,
            mirror_bind_group: self.view_bind_group(device, &mirror_globals),
            mirror_globals,
            bound: self.bind_generation,
            terrain_lod: 0,
            terrain_step: 1,
            terrain_draws: Vec::new(),
            decals: Default::default(),
            graph: Default::default(),
            lines: Default::default(),
            icons: Default::default(),
            ranges: Default::default(),
            cascades: None,
            lights: self.shadows.lights(device),
            meshes: Vec::new(),
            casters: Default::default(),
        }
    }

    /// Group 0 for a view: its `globals` with the shared textures.
    fn view_bind_group(&self, device: &wgpu::Device, globals: &wgpu::Buffer) -> wgpu::BindGroup {
        let horizon = self.map.horizon().unwrap_or(&self.lit);
        make_bind_group(device, &self.layout, globals, &self.overlay_view, &self.fog_view, &self.sampler, &self.shadows, horizon, &self.env, &self.heights, &self.vision)
    }

    /// Shadow casters drawn into each cascade of the first view this frame
    /// (tests: the frame's lists read back, and the interface's casters).
    #[cfg(test)]
    pub fn shadow_caster_counts(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u32> {
        let Some(v) = self.views_gpu.first().and_then(Option::as_ref) else { return Vec::new() };
        let lists = self.compute.read_meshes(device, queue);
        v.casters
            .iter()
            .enumerate()
            .map(|(k, draws)| {
                draws
                    .iter()
                    .map(|d| match *d {
                        MeshDraw::Bucket(mesh) => lists.first().map_or(0, |l| l[1 + k].iter().filter(|&&(_, a)| a == mesh).count() as u32),
                        MeshDraw::Authored(_, from, to) => to - from,
                    })
                    .sum()
            })
            .collect()
    }

    /// What the first view draws of meshes this frame (tests: the frame's
    /// main list read back, kept to the buckets the view draws): (entity
    /// id, the mesh drawn), props as `u32::MAX`.
    #[cfg(test)]
    pub fn drawn_meshes(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<(u32, u32)> {
        let Some(v) = self.views_gpu.first().and_then(Option::as_ref) else { return Vec::new() };
        let lists = self.compute.read_meshes(device, queue);
        let Some(main) = lists.first().map(|l| &l[0]) else { return Vec::new() };
        let mut id_of = std::collections::HashMap::new();
        if let Some(latest) = &self.latest {
            id_of.extend(latest.entities.iter().filter_map(|e| Some((self.compute.slot_of(e.id)?, e.id))));
        }
        main.iter().filter(|(_, a)| v.meshes.contains(&MeshDraw::Bucket(*a))).map(|&(slot, a)| (id_of.get(&slot).copied().unwrap_or(u32::MAX), a)).collect()
    }

    /// The lifebars each cull view shows, as the frame's passes list them
    /// (tests): the entities' ids, in draw order.
    #[cfg(test)]
    pub fn shown_bars(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<Vec<u32>> {
        self.compute.read_bars(device, queue).into_iter().collect()
    }

    /// Each mesh family's last LOD cutoff, by mesh index, as the frame's
    /// passes have it (tests).
    #[cfg(test)]
    pub fn last_cutoffs(&self) -> Vec<f32> {
        self.families.iter().map(|f| f.past[0]).collect()
    }

    /// Families on the map whose model isn't loaded (loading or failed):
    /// their entities draw nothing yet (tests).
    #[cfg(test)]
    pub fn unloaded_meshes(&self) -> Vec<u32> {
        self.mesh_families.iter().map(|f| f.family).filter(|&f| self.stage.models.ready(f).is_none()).collect()
    }

    /// Any model, map texture or effect asset still loading.
    #[allow(dead_code)]
    pub fn loading(&self) -> bool {
        self.stage.models.loading() || self.stage.particles.loading() || self.map.loading() || self.command_graph.loading() || self.resource_icons.loading()
    }

    /// Starts loading every mesh's lower levels of detail (tests).
    #[allow(dead_code)]
    pub fn request_all_lods(&mut self) {
        self.stage.models.request_all_lods();
    }

    #[allow(dead_code)]
    pub fn asset_failures(&self) -> Vec<String> {
        let mut v: Vec<String> = self.stage.models.failures().iter().chain(self.map.failures()).chain(self.stage.particles.failures()).chain(self.command_graph.failures()).chain(self.resource_icons.failures()).cloned().collect();
        v.sort();
        v.dedup();
        v
    }

    /// World transform of `bone` of `entity` as drawn this frame (posed and
    /// interpolated), where its mesh is loaded: the bone's chain evaluated
    /// on the CPU, as effects' anchors are (tests).
    #[allow(dead_code)]
    pub fn bone_world(&self, entity: u32, bone: u32) -> Option<Mat4> {
        let drawn = self.drawn()?;
        let e = drawn.get(entity)?;
        let models = self.stage.models.view();
        let sk = &models.family_model(e.mesh)?.skeleton;
        let model = Mat4::from_translation(Vec3::from_array(e.position)) * Mat4::from_quat(Quat::from_array(e.rotation).normalize()) * Mat4::from_scale(Vec3::from_array(e.scale));
        let ops = drawn.ops(&e);
        if ops.is_empty() || sk.is_empty() {
            return Some(model * sk.bone(bone as usize, None)?);
        }
        let ops_before = drawn.ops_before(drawn.before(entity));
        Some(model * rts_core_engine::render_pose::bone_chain(sk, ops.iter().map(|op| rts_core_engine::render_pose::interpolate(op, ops_before, self.alpha)), |c| models.clip_for(e.mesh, c), bone)?)
    }

    /// `ren_MipSkipLevels` (FAF's Texture Detail: 0 high, 1 medium, 2 low):
    /// models' and the map's textures load without that many of their
    /// largest mip levels.
    pub fn set_mip_skip(&mut self, skip: u32) {
        tracing::info!(skip, "texture mip skip");
        self.stage.models.set_mip_skip(skip);
        self.map.set_mip_skip(skip);
    }

    /// Sun shadows drawn: on (the debug switch) and Shadow Fidelity not Off.
    pub fn shadows_on(&self) -> bool {
        self.input.settings.shadows && self.input.settings.shadow_fidelity > 0
    }

    /// Cascades for the Shadow Fidelity: Low 2, else all.
    fn shadow_cascades(&self) -> usize {
        if self.input.settings.shadow_fidelity == 1 { 2 } else { super::globals::CASCADES }
    }

    /// `ren_ShadowSize` (FAF's Shadow Resolution option): texels per sun
    /// shadow cascade side.
    pub fn set_shadow_size(&mut self, device: &wgpu::Device, size: u32) {
        if self.shadows.set_size(device, size) {
            tracing::info!(size = self.shadows.size, "shadow map size");
            self.rebind();
        }
    }

    /// Group 0 changed (overlay, horizon or shadow maps): each view rebinds
    /// its own as it prepares.
    fn rebind(&mut self) {
        self.bind_generation += 1;
    }

    /// Applies the fog of war changes received since the last frame: a new
    /// grid reallocates the texture, changed rows are written in place.
    fn update_fog(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        use crate::engine::snapshot::FogUpdate;
        for update in std::mem::take(&mut self.pending_fog) {
            match update {
                FogUpdate::Off => self.fog_extent = None,
                FogUpdate::Grid { cols, rows, cell, full, bands } => {
                    let fits = self.fog_texture.as_ref().is_some_and(|t| t.width() == cols && t.height() == rows);
                    if full && !fits {
                        let (view, tex) = overlay_texture(device, "scene: fog of war", cols, rows);
                        self.fog_view = view;
                        self.fog_texture = Some(tex);
                        self.rebind();
                    } else if !fits {
                        // Rows of a grid we never had in full.
                        continue;
                    }
                    let Some(tex) = &self.fog_texture else { continue };
                    for (first, levels) in bands {
                        let bytes: Vec<u8> = levels.iter().map(|&l| l.saturating_mul(85)).collect();
                        let n = (bytes.len() as u32 / cols.max(1)).min(rows.saturating_sub(first));
                        if n == 0 {
                            continue;
                        }
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: first, z: 0 }, aspect: wgpu::TextureAspect::All },
                            &bytes[..(n * cols) as usize],
                            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(cols), rows_per_image: Some(n) },
                            wgpu::Extent3d { width: cols, height: n, depth_or_array_layers: 1 },
                        );
                    }
                    self.fog_extent = Some([cols as f32 * cell, rows as f32 * cell]);
                }
            }
        }
    }

    /// Uploads the latest grid overlay if it changed (`mode` 0 nav, 1 threat).
    fn update_overlay(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let grid = self.latest.as_ref().and_then(|s| s.debug.grid.clone());
        let Some(grid) = grid else {
            self.overlay = None;
            return;
        };
        if self.overlay.is_some_and(|(v, ..)| v == grid.version) {
            return;
        }
        // Mode from the version's top bits: 0 nav, 1 threat.
        let mode = (grid.version >> 40) as u8;
        let max = grid.values.iter().cloned().fold(0.0f32, f32::max).max(1e-6);
        let bytes: Vec<u8> = grid
            .values
            .iter()
            .map(|v| match mode {
                1 => ((v / max).clamp(0.0, 1.0) * 255.0) as u8,
                _ => (*v * 255.0) as u8,
            })
            .collect();
        let (view, tex) = overlay_texture(device, "scene: grid overlay", grid.cols, grid.rows);
        queue.write_texture(
            tex.as_image_copy(),
            &bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(grid.cols), rows_per_image: Some(grid.rows) },
            wgpu::Extent3d { width: grid.cols, height: grid.rows, depth_or_array_layers: 1 },
        );
        self.overlay_view = view;
        self.rebind();
        self.overlay = Some((grid.version, mode as f32, [grid.cols as f32 * grid.cell, grid.rows as f32 * grid.cell]));
    }

    /// The terrain's height at (x, z), or the water's surface where that's
    /// higher.
    pub fn surface_at(&self, x: f32, z: f32) -> f32 {
        let ground = self.height_at(x, z);
        match self.terrain_view.as_ref().and_then(|t| t.water) {
            Some(water) => ground.max(water),
            None => ground,
        }
    }

    /// Where a build ghost at `at` stands: at the height the sim makes the
    /// structure at, on the water's surface (a naval factory) or the seabed
    /// (storage), whichever way the site was picked.
    fn build_ghost_model(&self, ghost: &crate::engine::snapshot::GhostMesh, at: Vec3) -> Mat4 {
        let y = if ghost.under_water { self.height_at(at.x, at.z) } else { self.surface_at(at.x, at.z) };
        Mat4::from_translation(Vec3::new(at.x, y, at.z)) * Mat4::from_scale(Vec3::splat(ghost.scale))
    }

    /// Terrain height at (x, z) (nearest sample).
    pub fn height_at(&self, x: f32, z: f32) -> f32 {
        let Some(t) = &self.terrain_view else { return 0.0 };
        let xi = (x.max(0.0) as u32).min(t.width);
        let zi = (z.max(0.0) as u32).min(t.height);
        t.heights[(zi * (t.width + 1) + xi) as usize]
    }

    fn upload_terrain(&mut self, device: &wgpu::Device, t: &TerrainView) {
        self.height_range = height_range(&t.heights);
        // Every sample up to 20 km maps; bigger ones every n-th (the mesh
        // at most ~1024^2). Coarser levels index the same vertices.
        let step = super::terrain::mesh_step(t);
        let (cols, rows) = (t.width / step + 1, t.height / step + 1);
        let verts = terrain_vertices(t, 0..rows, 0..cols);
        let lods = super::terrain::lod_indices(cols, rows, step)
            .into_iter()
            .map(|l| TerrainLod {
                indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(&format!("terrain: indices (every {} samples)", l.step)), contents: bytemuck::cast_slice(&l.indices), usage: wgpu::BufferUsages::INDEX }),
                tiles: l.tiles,
                step: l.step,
            })
            .collect();
        let tile = super::terrain::TERRAIN_TILE * step;
        let (tiles_x, tiles_z) = (t.width.div_ceil(tile), t.height.div_ceil(tile));
        let tile_bounds = (0..tiles_z).flat_map(|tz| (0..tiles_x).map(move |tx| (tx, tz))).map(|(tx, tz)| tile_bound(t, tx, tz)).collect();
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("terrain: vertices"), contents: bytemuck::cast_slice(&verts), usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | TEST_READBACK });
        self.terrain = Some(TerrainMesh { vertices, lods, tile_bounds });
        self.heights = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("terrain: heights"), contents: bytemuck::cast_slice(&t.heights), usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | TEST_READBACK });
        self.rebind();
        self.upload_water(device, t);
    }

    /// Can `t` be applied as a change to the terrain uploaded (same size and
    /// water)? Else it's uploaded whole.
    fn patchable(&self, t: &TerrainView) -> bool {
        let (Some(old), Some(_)) = (&self.terrain_view, &self.terrain) else { return false };
        (old.width, old.height, old.water) == (t.width, t.height, t.water) && old.heights.len() == t.heights.len()
    }

    /// Applies a worked-out terrain change, if one is ready, and starts on
    /// the newest waiting one. A change (flattened under a structure, ...)
    /// arrives as the whole heightfield; a pool worker diffs it against the
    /// one uploaded and builds what changed ([`terrain_patch`]), so the
    /// render thread only has the GPU copy them into the existing buffers.
    fn poll_terrain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if let Some(rx) = &self.terrain_patch {
            match rx.try_recv() {
                Ok(p) => {
                    self.terrain_patch = None;
                    self.apply_patch(queue, p);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.terrain_patch = None,
            }
        }
        let (Some(next), Some(old)) = (self.terrain_next.take(), self.terrain_view.clone()) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let device = device.clone();
        super::spawn_load(move || {
            let _ = tx.send(terrain_patch(&device, &old, next));
        });
        self.terrain_patch = Some(rx);
    }

    fn apply_patch(&mut self, queue: &wgpu::Queue, p: TerrainPatch) {
        let _s = rts_core_engine::prof_span!("terrain: apply change");
        let Some(mesh) = &mut self.terrain else { return };
        if let Some(staging) = &p.staging {
            let mut encoder = p.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("upload: terrain change") });
            for &(to_vertices, from, to, size) in &p.copies {
                encoder.copy_buffer_to_buffer(staging, from, if to_vertices { &mesh.vertices } else { &self.heights }, to, size);
            }
            queue.submit([encoder.finish()]);
        }
        for &(i, bound) in &p.tiles {
            mesh.tile_bounds[i] = bound;
        }
        self.height_range = p.range;
        self.map.receive(&p.view, self.stage.models.vfs());
        self.terrain_view = Some(p.view);
    }

    /// The terrain as uploaded: vertex and height buffers read back, tile
    /// bounds, height range. Applies `t` first, in place if it can (whether
    /// it did is returned too), else in full.
    #[cfg(test)]
    pub fn apply_terrain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, t: Arc<TerrainView>, in_place: bool) -> (bool, Vec<u8>, Vec<u8>, Vec<(Vec3, f32)>, (f32, f32)) {
        let updated = in_place && self.patchable(&t);
        if updated {
            self.terrain_next = Some(t);
            self.settle_terrain(device, queue);
        } else {
            self.upload_terrain(device, &t);
            self.terrain_view = Some(t);
        }
        let read = |b: &wgpu::Buffer| {
            let copy = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: b.size(), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(b, 0, &copy, 0, b.size());
            queue.submit([enc.finish()]);
            copy.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            copy.slice(..).get_mapped_range().to_vec()
        };
        let mesh = self.terrain.as_ref().expect("a terrain mesh");
        (updated, read(&mesh.vertices), read(&self.heights), mesh.tile_bounds.clone(), self.height_range)
    }

    /// Waits for every terrain change queued to be applied.
    #[cfg(test)]
    pub fn settle_terrain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        while self.terrain_patch.is_some() || self.terrain_next.is_some() {
            self.poll_terrain(device, queue);
            std::thread::yield_now();
        }
    }

    /// Queues a terrain change as a snapshot would.
    #[cfg(test)]
    pub fn queue_terrain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, t: Arc<TerrainView>) {
        assert!(self.patchable(&t));
        self.terrain_next = Some(t);
        self.poll_terrain(device, queue);
    }

    /// The water's quad, if any ground lies as low as its surface. A map can
    /// ask for water and hold it all under the ground: it can't be seen
    /// there, so it isn't drawn, nor is what it reflects and refracts. From
    /// the ground as it is now: digging down to the water shows it.
    pub(super) fn shown_water(&self) -> Option<&wgpu::Buffer> {
        self.water.as_ref().filter(|w| self.height_range.0 <= w.1).map(|w| &w.0)
    }

    fn upload_water(&mut self, device: &wgpu::Device, t: &TerrainView) {
        self.water = t.water.map(|y| {
            let (w, hh) = (t.width as f32, t.height as f32);
            let quad: [[f32; 3]; 6] = [[0.0, y, 0.0], [0.0, y, hh], [w, y, 0.0], [w, y, 0.0], [0.0, y, hh], [w, y, hh]];
            (device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("scene: water quad"), contents: bytemuck::cast_slice(&quad), usage: wgpu::BufferUsages::VERTEX }), y)
        });
    }

    /// The shaders' clock (seconds).
    fn time(&self) -> f32 {
        self.frozen_time.unwrap_or_else(|| self.started.elapsed().as_secs_f32())
    }

    /// The vertex motion of each model the first view draws (tests).
    #[cfg(test)]
    pub fn drawn_vertex_motions(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u32> {
        self.drawn_meshes(device, queue).iter().filter_map(|&(_, m)| Some(self.stage.models.ready(m)?.vertex_motion as u32)).collect()
    }

    /// The build-in technique and fraction complete of each model the
    /// first view draws with one (tests).
    #[cfg(test)]
    pub fn drawn_build_models(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<(crate::engine::api::mesh::BuildShader, f32)> {
        let Some(latest) = &self.latest else { return Vec::new() };
        self.drawn_meshes(device, queue)
            .iter()
            .filter_map(|&(id, m)| {
                let build = self.stage.models.ready(m)?.build?;
                let e = &latest.entities[latest.entities.binary_search_by_key(&id, |e| e.id).ok()?];
                Some((build, if e.kind == ViewKind::Projectile { 0.0 } else { e.build }))
            })
            .collect()
    }

    /// Whether entity `id`'s mesh draws in the first view this frame
    /// (render tests: its LOD).
    #[cfg(test)]
    pub fn mesh_drawn(&self, device: &wgpu::Device, queue: &wgpu::Queue, id: u32) -> bool {
        self.drawn_meshes(device, queue).iter().any(|&(e, _)| e == id)
    }

    /// This frame's vision circles (`[x, z, radius]`; fog of war).
    #[allow(dead_code)]
    pub fn vision_circles(&self) -> Vec<[f32; 3]> {
        let Some(latest) = self.latest.as_deref().filter(|_| self.vision.count() > 0) else { return Vec::new() };
        let mut pairs = Vec::new();
        super::table::pair_vision(&latest.vision, self.previous.as_deref().map_or(&[], |p| p.vision.as_slice()), &mut pairs);
        let lerp = |a: f32, b: f32| a + (b - a) * self.alpha;
        pairs.iter().map(|p| [lerp(p.from[0], p.to[0]), lerp(p.from[1], p.to[1]), lerp(p.from[2], p.to[2])]).collect()
    }

    /// How many instances the box pass draws this frame (render tests:
    /// failed-mesh boxes).
    #[allow(dead_code)]
    pub fn drawn_box_instances(&self) -> u32 {
        self.instance_count
    }

    /// Was the placement ghost prepared for drawing this frame (its mesh
    /// known and loaded)?
    #[allow(dead_code)]
    pub fn ghost_drawn(&self) -> bool {
        self.ghost_draw.is_some()
    }

    /// The formation preview's ghosts drawn this frame (render-state tests).
    #[allow(dead_code)]
    pub fn formation_ghosts(&self) -> usize {
        self.formation_ghost_draws.iter().map(|(_, r)| r.len()).sum()
    }

    /// Queued builds' ghosts drawn this frame (render-state tests).
    #[allow(dead_code)]
    pub fn queued_ghosts(&self) -> usize {
        self.queued_ghost_draws.iter().map(|(_, r)| r.len()).sum()
    }

    /// Where each queued build's ghost stands (tests).
    #[cfg(test)]
    pub fn queued_ghost_positions(&self) -> Vec<Vec3> {
        self.queued_ghost_models.iter().map(|(_, m)| m.w_axis.truncate()).collect()
    }

    /// The entity table's passes (what each view shows this frame), and fog
    /// of war's vision circles, blended (and binned, once a tick): before anything draws
    /// from either (the world views, the interface's icons and minimap).
    pub fn encode_tables(&self, encoder: &mut wgpu::CommandEncoder) {
        self.compute.encode(encoder);
        self.vision.bin(encoder);
    }

    /// Draws the world views (prepared: `prepare_finish`) into `target`,
    /// each inside its own rectangle (the first clears the frame), through
    /// the bloom. Returns the encoders unfinished, in order: finishing is
    /// where wgpu replays a recorded pass (most of a frame's command cost),
    /// so the frame finishes them in parallel (`frame::render_frame`).
    pub fn draw(&self, device: &wgpu::Device, target: &wgpu::TextureView, timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>, normal_timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>) -> Vec<wgpu::CommandEncoder> {
        let _span = rts_core_engine::prof_span!("encode scene");
        self.stage.models.draws.set(0);
        self.stage.particles.draws.set(0);
        let (mut timestamps, mut normal_timestamps) = (timestamps, normal_timestamps);
        self.stamped.set((false, false));
        let mut encoders = Vec::new();
        let mut tables = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: entity table + vision circles") });
        self.encode_tables(&mut tables);
        encoders.push(tables);
        for i in 0..self.input.views.len() {
            encoders.extend(self.draw_view(device, i, timestamps.take(), normal_timestamps.take()));
        }
        let mut post = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: post (bloom, SMAA)") });
        if self.input.settings.smaa {
            self.bloom.apply(&mut post, &self.smaa.input, true);
            self.smaa.apply(&mut post, target);
        } else {
            self.bloom.apply(&mut post, target, false);
        }
        encoders.push(post);
        encoders
    }

    /// World view `index`'s passes, prepared (`prepare_view`): the shadows
    /// and terrain normals, then the world. The first view clears the
    /// frame's targets; later ones keep what the views before drew.
    fn draw_view(&self, device: &wgpu::Device, index: usize, timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>, normal_timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>) -> Vec<wgpu::CommandEncoder> {
        let shown = &self.input.views[index];
        // (Unprepared: no camera yet. It still clears the frame.)
        let v = self.views_gpu.get(index).and_then(Option::as_ref).filter(|_| self.input.cameras.get(&shown.camera).is_some());
        let mut first = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: shadows + terrain normals") });
        let encoder = &mut first;
        // With the map's textures in: the normals pass first (it clears the
        // depth buffer the scene pass then loads).
        let map_terrain = match (&self.terrain, v.filter(|_| self.map.is_ready())) {
            (Some(m), Some(v)) => Some((&m.vertices, &m.lods[v.terrain_lod.min(m.lods.len() - 1)].indices, v.terrain_draws.as_slice())),
            _ => None,
        };
        // The frame's mesh lists (none before the first tick is committed).
        let meshes = self.compute.mesh_data();
        let models = &self.stage.models;
        // Sun shadows first: every model casts (effects and glows don't).
        if let (true, Some(v), Some(cascades), Some(data)) = (self.shadows_on(), v, v.and_then(|v| v.cascades), meshes) {
            let _s = rts_core_engine::prof_span!("shadow casters");
            for (c, draws) in v.casters.iter().enumerate().take(cascades.count) {
                let mut pass = self.shadows.begin(encoder, c, &v.lights);
                let mut bound = models.begin(data);
                let mut current = None;
                for d in draws {
                    let Some(m) = models.ready(d.mesh()) else { continue };
                    if current != Some(m.cutout) {
                        pass.set_pipeline(if m.cutout { &self.shadows.cutout } else { &self.shadows.opaque });
                        current = Some(m.cutout);
                    }
                    self.draw_mesh(&mut pass, &mut bound, d, index, 1 + c);
                }
            }
        }
        if let (Some(t), Some(v)) = (map_terrain, v) {
            let _s = rts_core_engine::prof_span!("terrain normals");
            if normal_timestamps.is_some() {
                self.stamped.set((self.stamped.get().0, true));
            }
            self.map.draw_normals(encoder, &self.depth, &v.bind_group, t, normal_timestamps, shown, &v.decals);
        }
        let ranges = v.map(|v| &v.ranges).filter(|r| r.active() && map_terrain.is_some());
        // The ground's depth for the range overlays (before any unit).
        if ranges.is_some() {
            self.ranges.copy_ground_depth(encoder, &self.depth_texture);
        }
        let mut second = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: world") });
        let encoder = &mut second;
        // The first view clears the frame; later ones draw over the cleared
        // frame inside their own rectangles.
        let clear = |color: wgpu::Color| if index == 0 { wgpu::LoadOp::Clear(color) } else { wgpu::LoadOp::Load };
        if timestamps.is_some() {
            self.stamped.set((true, self.stamped.get().1));
        }
        'scene: {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &self.bloom.scene,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations { load: clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    }),
                    // Glow starts at FA's terrain value (`TerrainPS`'s alpha,
                    // 0.01), which the terrain keeps.
                    Some(wgpu::RenderPassColorAttachment {
                        view: &self.bloom.glow,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations { load: clear(wgpu::Color { r: 0.01, g: 0.0, b: 0.0, a: 0.0 }), store: wgpu::StoreOp::Store },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(wgpu::Operations { load: if map_terrain.is_some() { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(1.0) }, store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: timestamps.or_else(|| super::gpu_prof::pass_writes("world")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let Some(v) = v else { break 'scene };
            shown.bind(&mut pass);
            pass.set_bind_group(0, &v.bind_group, &[]);
            // The sky first, behind everything (where the camera sees past
            // the terrain).
            if self.input.settings.sky && map_terrain.is_some() {
                pass.timed_push("sky");
                self.map.draw_sky(&mut pass);
                pass.timed_pop();
            }
            pass.timed_push("terrain");
            if let Some(t) = map_terrain {
                self.map.draw_albedo(&mut pass, t, &v.decals);
            } else if let Some(m) = &self.terrain {
                let l = &m.lods[v.terrain_lod.min(m.lods.len() - 1)];
                pass.set_pipeline(&self.terrain_pipeline);
                pass.set_vertex_buffer(0, m.vertices.slice(..));
                pass.set_index_buffer(l.indices.slice(..), wgpu::IndexFormat::Uint32);
                for r in &v.terrain_draws {
                    pass.draw_indexed(r.clone(), 0, 0..1);
                }
            }
            pass.timed_pop();
            if self.instance_count > 0 {
                pass.timed_push("boxes (models still loading)");
                pass.set_pipeline(&self.box_pipeline);
                pass.set_vertex_buffer(0, self.cube.0.slice(..));
                pass.set_vertex_buffer(1, self.instances.slice(..));
                pass.set_index_buffer(self.cube.1.slice(..), wgpu::IndexFormat::Uint16);
                pass.draw_indexed(0..self.cube.2, 0, 0..self.instance_count);
                pass.timed_pop();
            }
            if let Some(data) = meshes.filter(|_| !v.meshes.is_empty()) {
                let _s = rts_core_engine::prof_span!("draw models");
                pass.timed_push("models");
                let mut bound = models.begin(data);
                let mut current = None;
                for d in &v.meshes {
                    let Some(m) = models.ready(d.mesh()) else { continue };
                    if m.build.is_some() {
                        continue; // after the other models, below
                    }
                    if m.shading.is_shield() || m.shading == crate::engine::api::mesh::Shading::ShieldFill || m.shading.effect_only() {
                        continue; // after the water
                    }
                    let kind = if m.effect { 2 } else { m.cutout as u8 };
                    if current != Some(kind) {
                        pass.set_pipeline(match kind {
                            2 => &models.effect_pipeline,
                            1 => &models.cutout_pipeline,
                            _ => &models.pipeline,
                        });
                        current = Some(kind);
                    }
                    self.draw_mesh(&mut pass, &mut bound, d, index, MAIN_LIST);
                }
                // Moho's build techniques, after the other models: the UEF
                // build cubes first (no depth written; at Low written, as
                // its block leaves the depth state), then each unit's
                // pass 0 and its overlay (UEF, Cybran, Aeon). In the real
                // game the half-built structure draws over its cube (a
                // probe drawing the cube opaque showed the structure over
                // it); the other way round the cube's haze and its bloom lay
                // over the structure.
                use crate::engine::api::mesh::BuildShader;
                let cube_pipeline = if self.input.settings.fidelity == 0 { &models.build_cube_low_pipeline } else { &models.build_cube_pipeline };
                for cubes in [true, false] {
                    for d in &v.meshes {
                        let Some(style) = models.ready(d.mesh()).and_then(|m| m.build) else { continue };
                        if cubes != (style == BuildShader::UefBuildCube) {
                            continue;
                        }
                        pass.set_pipeline(if cubes { cube_pipeline } else { &models.build_pipeline });
                        self.draw_mesh(&mut pass, &mut bound, d, index, MAIN_LIST);
                        if !cubes && style != BuildShader::Seraphim {
                            let glows = matches!(style, BuildShader::Uef | BuildShader::Cybran);
                            pass.set_pipeline(if glows { &models.build_overlay_glow_pipeline } else { &models.build_overlay_pipeline });
                            self.draw_mesh(&mut pass, &mut bound, d, index, MAIN_LIST);
                        }
                    }
                }
                pass.timed_pop();
            }
            // Particles sorted under the water surface (torpedo wakes,
            // bubbles) go before it.
            pass.timed_push("particles: underwater");
            self.stage.particles.draw_underwater(&mut pass);
            pass.timed_pop();
            // The map's water refracts what's behind it (`water2.fx`'s
            // `RefractionSampler`): copy the frame so far and its depth,
            // then go on in another pass.
            let water = self.shown_water();
            if water.is_some() && self.map.draws_water() && self.input.settings.fidelity >= 2 {
                drop(pass);
                // What the water reflects: the opaque meshes, mirrored in
                // its surface and clipped at it (`mesh.fx`'s `mirrored`).
                if let Some([color, glow, depth]) = self.reflection.as_ref().filter(|_| self.water_reflections) {
                    let clear = |view, color| Some(wgpu::RenderPassColorAttachment { view, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(color), store: wgpu::StoreOp::Store } });
                    let mut mirror = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("world (mirrored in the water)"),
                        color_attachments: &[clear(color, wgpu::Color::TRANSPARENT), clear(glow, wgpu::Color::TRANSPARENT)],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }), stencil_ops: None }),
                        timestamp_writes: super::gpu_prof::pass_writes("world (mirrored in the water)"),
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    shown.bind(&mut mirror);
                    mirror.set_bind_group(0, &v.mirror_bind_group, &[]);
                    // (The view's own list, through the mirrored globals.)
                    if let Some(data) = meshes {
                        let mut bound = models.begin(data);
                        for d in &v.meshes {
                            let Some(m) = models.ready(d.mesh()) else { continue };
                            if m.build.is_some() || m.effect || m.shading.is_shield() || m.shading == crate::engine::api::mesh::Shading::ShieldFill || m.shading.effect_only() {
                                continue;
                            }
                            mirror.set_pipeline(if m.cutout { &models.mirror_cutout_pipeline } else { &models.mirror_pipeline });
                            self.draw_mesh(&mut mirror, &mut bound, d, index, MAIN_LIST);
                        }
                    }
                }
                self.bloom.copy_background(encoder);
                encoder.copy_texture_to_texture(self.depth_texture.as_image_copy(), self.shield_depth.0.as_image_copy(), self.depth_texture.size());
                pass = self.resume_pass(encoder, "world (water)");
                shown.bind(&mut pass);
                pass.set_bind_group(0, &v.bind_group, &[]);
            }
            if let Some(vb) = water {
                let _s = rts_core_engine::prof_span!("draw water");
                pass.timed_push("water");
                if !self.map.draw_water(&mut pass, vb) {
                    pass.set_pipeline(&self.water_pipeline);
                    pass.set_vertex_buffer(0, vb.slice(..));
                    pass.draw(0..6, 0..1);
                }
                self.map.draw_water_decals(&mut pass, &v.decals);
                pass.timed_pop();
            }
            // Shield bubbles and effect techniques, after the water (FA's
            // `STAGE_POSTWATER`), by `SortOrder`. From the first shield
            // fill on they draw against a copy of the depth that the fills
            // write into (moho's fill stays in its depth buffer; ours is
            // dropped after the shields so it hides none of the passes
            // below).
            if let Some(data) = meshes.filter(|_| !v.meshes.is_empty()) {
                use crate::engine::api::mesh::Shading;
                let fill = v.meshes.iter().position(|d| models.ready(d.mesh()).is_some_and(|m| m.shading == Shading::ShieldFill)).unwrap_or(v.meshes.len());
                // (The water pass binds its own group 0.)
                pass.timed_push("models: shields + effect techniques");
                pass.set_bind_group(0, &v.bind_group, &[]);
                let mut bound = models.begin(data);
                for d in &v.meshes[..fill] {
                    self.draw_after_water(&mut pass, &mut bound, d, index);
                }
                pass.timed_pop();
                if fill < v.meshes.len() {
                    drop(pass);
                    encoder.copy_texture_to_texture(self.depth_texture.as_image_copy(), self.shield_depth.0.as_image_copy(), self.depth_texture.size());
                    let mut shields = self.resume_pass_with(encoder, "world (shields: fill depth)", &self.shield_depth.1);
                    shown.bind(&mut shields);
                    shields.set_bind_group(0, &v.bind_group, &[]);
                    shields.timed_push("models: shield fills + shields");
                    let mut bound = models.begin(data);
                    for d in &v.meshes[fill..] {
                        self.draw_after_water(&mut shields, &mut bound, d, index);
                    }
                    shields.timed_pop();
                    drop(shields);
                    pass = self.resume_pass(encoder, "world (after shields)");
                    shown.bind(&mut pass);
                    pass.set_bind_group(0, &v.bind_group, &[]);
                }
            }
            // The range overlays, over the ground and water and under the
            // particles and order lines.
            if let Some(rings) = ranges {
                drop(pass);
                self.ranges.draw(encoder, &self.bloom.scene, &self.bloom.glow, &self.depth, shown, rings);
                pass = self.resume_pass(encoder, "world (after range overlays)");
                shown.bind(&mut pass);
                pass.set_bind_group(0, &v.bind_group, &[]);
            }
            // Refracting particles read the frame so far: copy it, then go
            // on in a second pass.
            if self.stage.particles.refracts() {
                drop(pass);
                self.bloom.copy_background(encoder);
                pass = self.resume_pass(encoder, "world (after the refraction copy)");
                shown.bind(&mut pass);
                pass.set_bind_group(0, &v.bind_group, &[]);
            }
            {
                let _s = rts_core_engine::prof_span!("draw particles");
                pass.timed_push("particles");
                self.stage.particles.draw(&mut pass);
                pass.timed_pop();
                pass.timed_push("particles: lights");
                self.stage.particles.draw_lights(&mut pass);
                pass.timed_pop();
            }
            // Queued builds' ghosts (FAF's `UnitPlace`), under their lines.
            if let Some(data) = meshes.filter(|_| !self.queued_ghost_draws.is_empty()) {
                pass.timed_push("ghosts: queued builds");
                pass.set_pipeline(&models.place_pipeline);
                let mut bound = models.begin(data);
                for (mesh, range) in &self.queued_ghost_draws {
                    models.draw(&mut pass, &mut bound, *mesh, range.clone());
                }
                pass.timed_pop();
            }
            // Deposits' icons zoomed out, under the order lines.
            pass.timed_push("resource icons");
            self.resource_icons.draw(&mut pass, &v.icons);
            pass.timed_pop();
            // Order lines and waypoints, on the ground and over the models
            // (as the base game draws them).
            // The lines go through a layer of their own (overlapping lines
            // don't pile up): a pass for them, then the frame's again.
            pass.timed_push("command graph: build sites");
            self.command_graph.draw_under(&mut pass, &v.graph);
            pass.timed_pop();
            if self.command_graph.has_lines(&v.graph) {
                drop(pass);
                self.command_graph.draw_lines(encoder, &self.bloom.glow, shown, &v.bind_group, &v.graph);
                pass = self.resume_pass(encoder, "world (after order lines)");
                shown.bind(&mut pass);
                pass.set_bind_group(0, &v.bind_group, &[]);
                pass.timed_push("command graph: line layer");
                self.command_graph.composite_lines(&mut pass);
                pass.timed_pop();
            }
            pass.timed_push("command graph: waypoints + brackets");
            self.command_graph.draw_over(&mut pass, &v.graph);
            pass.timed_pop();
            // Scripts' debug lines, over everything in the world.
            pass.timed_push("debug lines");
            self.debug_lines.draw(&mut pass, &v.lines);
            pass.timed_pop();
            // FAF's `UnitPlace` renders after water and effects.
            if let Some(data) = meshes.filter(|_| self.ghost_draw.is_some() || !self.template_ghost_draws.is_empty() || !self.formation_ghost_draws.is_empty()) {
                pass.timed_push("ghosts: placement");
                pass.set_pipeline(&models.place_pipeline);
                let mut bound = models.begin(data);
                for &(mesh, slot) in self.ghost_draw.iter().chain(&self.template_ghost_draws) {
                    models.draw(&mut pass, &mut bound, mesh, slot..slot + 1);
                }
                for (mesh, range) in &self.formation_ghost_draws {
                    models.draw(&mut pass, &mut bound, *mesh, range.clone());
                }
                pass.timed_pop();
            }
        }
        vec![first, second]
    }

    /// While a structure is being placed: the build skirts of the
    /// structures already standing (or going up) near the ghosts, so new
    /// ones can be packed against them.
    fn nearby_skirts(&self) -> Vec<[f32; 4]> {
        /// How far from a ghost (world units) other structures' skirts show.
        const NEAR: f32 = 64.0;
        let ghosts: Vec<Vec3> = self.input.ghost.iter().chain(&self.input.template_ghosts).map(|g| g.position).collect();
        let Some(skirts) = self.input.blueprint_skirts.as_deref().filter(|_| !ghosts.is_empty()) else { return Vec::new() };
        // (Structures stand still: where the tick has them.)
        self.latest
            .iter()
            .flat_map(|l| &l.entities)
            .filter(|e| e.kind == ViewKind::Structure)
            .filter(|e| ghosts.iter().any(|g| (g.x - e.position[0]).abs() < NEAR && (g.z - e.position[2]).abs() < NEAR))
            .filter_map(|e| {
                let [x0, z0, x1, z1] = (*skirts.get(e.blueprint as usize)?)?;
                Some([e.position[0] + x0, e.position[2] + z0, e.position[0] + x1, e.position[2] + z1])
            })
            .collect()
    }

    /// This frame's range overlay rings: per active filter, its units'
    /// ranges of the kinds it takes in, in its normal colour, with selected
    /// units' in its selected colour and the hovered unit's in its rollover
    /// colour (each drawn once, as FAF's patch has it); selected and hovered
    /// units' rings no active filter draws, each kind in its own overlay's
    /// selected / rollover colour (`range_RenderSelected` /
    /// `range_RenderHighlighted`; kinds in [`SELECTION_RANGE_KINDS`]); and
    /// the placement ghost's every range, each kind in its own overlay's
    /// colour, whatever is toggled (FAF's `range_RenderBuild`). Line widths
    /// go from the
    /// zoomed-in to zoomed-out values with the zoom of the view's camera
    /// `c`; the rings'
    /// volumes span the map's height band (lowest ground or water less 5 to
    /// the highest ground, FAF's clamp).
    /// The range overlays' cell lists at most, `None` for the usual limit
    /// (tests: 0 draws every pixel through the overflow path).
    #[cfg(test)]
    pub(super) fn set_range_list_limit(&mut self, n: Option<usize>) {
        self.ranges.max_list = n.unwrap_or(super::ranges::MAX_LIST);
    }

    pub(super) fn range_groups(&self, c: &Camera) -> Vec<super::ranges::Group> {
        let water = self.water.as_ref().map(|w| w.1);
        let low = water.map_or(self.height_range.0, |w| w.min(self.height_range.0)) - 5.0;
        let high = self.height_range.1.max(water.unwrap_or(f32::MIN)) + 1.0;
        let zoom = (c.zoom / c.max_zoom.max(1e-3)).clamp(0.0, 1.0);
        self.drawn().map_or_else(Vec::new, |drawn| range_groups(&self.input, &drawn, self.map_size, zoom, (low, high)))
    }

    /// The scene pass again, keeping what it drew (frame, glow, depth).
    fn resume_pass<'e>(&'e self, encoder: &'e mut wgpu::CommandEncoder, label: &str) -> wgpu::RenderPass<'e> {
        self.resume_pass_with(encoder, label, &self.depth)
    }

    /// [`Self::resume_pass`] against depth target `depth`.
    fn resume_pass_with<'e>(&'e self, encoder: &'e mut wgpu::CommandEncoder, label: &str, depth: &'e wgpu::TextureView) -> wgpu::RenderPass<'e> {
        let keep = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
        let target = |view| Some(wgpu::RenderPassColorAttachment { view, resolve_target: None, depth_slice: None, ops: keep });
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[target(&self.bloom.scene), target(&self.bloom.glow)],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }), stencil_ops: None }),
            timestamp_writes: super::gpu_prof::pass_writes(label),
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }
}

impl Scene {
    /// One mesh draw of world view `view`'s list `list` (pipeline set): a
    /// bucket of the frame's lists, or the CPU's own instances.
    fn draw_mesh<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, bound: &mut super::models::Bound<'a>, draw: &MeshDraw, view: usize, list: usize) {
        match *draw {
            MeshDraw::Bucket(mesh) => self.stage.models.draw_bucket(pass, bound, mesh, view, list),
            MeshDraw::Authored(mesh, from, to) => self.stage.models.draw(pass, bound, mesh, from..to),
        }
    }

    /// One after-water model draw: an effect technique (or a two-pass
    /// one's overlay), a shield fill (depth only) or a shield's colour.
    fn draw_after_water<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, bound: &mut super::models::Bound<'a>, draw: &MeshDraw, view: usize) {
        use crate::engine::api::mesh::Shading;
        let models = &self.stage.models;
        let Some(m) = models.ready(draw.mesh()) else { return };
        if let Some(effect) = m.shading.effect_pass() {
            pass.set_pipeline(models.effect_pipeline(effect));
            self.draw_mesh(pass, bound, draw, view, MAIN_LIST);
            return;
        }
        if m.shading == Shading::ShieldFill {
            pass.set_pipeline(&models.shield_fill_pipeline);
            self.draw_mesh(pass, bound, draw, view, MAIN_LIST);
            return;
        }
        if !m.shading.is_shield() {
            return;
        }
        pass.set_pipeline(if m.shading == Shading::ShieldSeraphim { &models.shield_add_pipeline } else { &models.shield_pipeline });
        self.draw_mesh(pass, bound, draw, view, MAIN_LIST);
        if m.shading == Shading::ShieldCybran {
            pass.set_pipeline(&models.shield_offset_pipeline);
            self.draw_mesh(pass, bound, draw, view, MAIN_LIST);
        }
    }
}

/// The corners of the box `lo`..`hi`.
fn box_corners(lo: Vec3, hi: Vec3) -> [Vec3; 8] {
    std::array::from_fn(|i| Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z }))
}

/// Whether anything within `reach` of the box `lo`..`hi` can be inside the
/// frustum `planes` (facing in): no plane has the whole grown box behind
/// it.
fn box_in_planes(planes: &[glam::Vec4; 6], lo: Vec3, hi: Vec3, reach: f32) -> bool {
    planes.iter().all(|p| {
        let n = p.truncate();
        // The box's corner farthest along the plane's normal.
        let far = Vec3::select(n.cmpge(Vec3::ZERO), hi, lo);
        n.dot(far) + p.w >= -reach
    })
}

/// Range kinds (bits by `snapshot::RANGE_KINDS`) selected and hovered units
/// show with no overlay on: all of them (weapons with their minimum range,
/// shields, build range, radar / sonar / omni, stealth and cloak fields).
const SELECTION_RANGE_KINDS: u16 = (1 << crate::engine::snapshot::RANGE_KINDS.len()) - 1;

/// Draw order of a model: opaque 0, build-in techniques 1 (blended over the
/// opaque), effects 2.
fn draw_order(m: &super::models::GpuModel) -> u8 {
    if m.shading.effect_pass() == Some(crate::engine::api::mesh::EffectPass::Feedback) {
        3
    } else if m.build.is_some() {
        1
    } else if m.effect {
        2
    } else {
        0
    }
}


/// Tests read the terrain's buffers back.
const TEST_READBACK: wgpu::BufferUsages = if cfg!(test) { wgpu::BufferUsages::COPY_SRC } else { wgpu::BufferUsages::empty() };

/// Lowest and highest of the terrain's heights.
fn height_range(heights: &[f32]) -> (f32, f32) {
    heights.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)))
}

/// The terrain mesh's vertices in vertex rows `rows` and columns `cols`,
/// row by row, at its sample step: position and a normal from the samples
/// a step either side.
fn terrain_vertices(t: &TerrainView, rows: std::ops::Range<u32>, cols: std::ops::Range<u32>) -> Vec<TerrainVertex> {
    let step = super::terrain::mesh_step(t);
    let h = |x: u32, z: u32| t.heights[(z.min(t.height) * (t.width + 1) + x.min(t.width)) as usize];
    let mut verts = Vec::with_capacity(cols.len() * rows.len());
    for zi in rows {
        for xi in cols.clone() {
            let (x, z) = (xi * step, zi * step);
            let dx = h(x + step, z) - h(x.saturating_sub(step), z);
            let dz = h(x, z + step) - h(x, z.saturating_sub(step));
            let n = Vec3::new(-dx, 2.0 * step as f32, -dz).normalize();
            verts.push(TerrainVertex { position: super::terrain::mesh_vertex(t, x, z), normal: n.to_array() });
        }
    }
    verts
}

/// Tile (`tx`, `tz`)'s bounding sphere (centre, radius) over the heights it
/// covers.
fn tile_bound(t: &TerrainView, tx: u32, tz: u32) -> (Vec3, f32) {
    let step = super::terrain::mesh_step(t);
    let tile = super::terrain::TERRAIN_TILE * step;
    let h = |x: u32, z: u32| t.heights[(z.min(t.height) * (t.width + 1) + x.min(t.width)) as usize];
    let (x0, z0, x1, z1) = (tx * tile, tz * tile, ((tx + 1) * tile).min(t.width), ((tz + 1) * tile).min(t.height));
    let (mut y0, mut y1) = (f32::MAX, f32::MIN);
    for z in (z0..=z1).step_by(step as usize) {
        for x in (x0..=x1).step_by(step as usize) {
            let y = h(x, z);
            (y0, y1) = (y0.min(y), y1.max(y));
        }
    }
    let (lo, hi) = (Vec3::new(x0 as f32, y0, z0 as f32), Vec3::new(x1 as f32, y1, z1 as f32));
    ((lo + hi) * 0.5, (hi - lo).length() * 0.5)
}

/// What changed between the uploaded heightfield and a new one of the same
/// size, ready to write: [`terrain_patch`].
struct TerrainPatch {
    view: Arc<TerrainView>,
    device: wgpu::Device,
    range: (f32, f32),
    /// The changed height rows and rebuilt vertex rows, written by the
    /// worker; `None` if nothing changed.
    staging: Option<wgpu::Buffer>,
    /// Copies out of `staging`: (into the vertices, else the heights; from,
    /// to, bytes).
    copies: Vec<(bool, u64, u64, u64)>,
    /// Rebuilt tile bounds by tile index.
    tiles: Vec<(usize, (Vec3, f32))>,
}

/// Diffs `new` against `old` (a pool worker: on an 81 km map that's 16M
/// samples) and builds what changed: each changed row's changed spans (a
/// flattened footprint is a few samples a side), only those copied. The
/// changed heights and rebuilt vertices go into a mapped staging buffer
/// here, so the render thread copies nothing itself.
fn terrain_patch(device: &wgpu::Device, old: &TerrainView, new: Arc<TerrainView>) -> TerrainPatch {
    let _s = rts_core_engine::prof_span!("terrain: work out change");
    let t = &*new;
    let stride = (t.width + 1) as usize;
    let mut range = (f32::MAX, f32::MIN);
    // Changed spans: (row, first column, last column).
    let mut spans: Vec<(u32, u32, u32)> = Vec::new();
    for (z, (a, b)) in old.heights.chunks_exact(stride).zip(t.heights.chunks_exact(stride)).enumerate() {
        range = b.iter().fold(range, |(lo, hi), &v| (lo.min(v), hi.max(v)));
        // (Compared as bits: a byte compare, and NaN-safe.)
        let (a, b): (&[u32], &[u32]) = (bytemuck::cast_slice(a), bytemuck::cast_slice(b));
        if a == b {
            continue;
        }
        let first = spans.len();
        for x in (0..stride).filter(|&x| a[x] != b[x]) {
            let x = x as u32;
            match spans[first..].last_mut() {
                // Spans this close share one copy.
                Some(s) if x <= s.2 + SPAN_GAP => s.2 = x,
                _ => spans.push((z as u32, x, x)),
            }
        }
    }
    let step = super::terrain::mesh_step(t);
    let (cols, vrows) = (t.width / step + 1, t.height / step + 1);
    let tile = super::terrain::TERRAIN_TILE * step;
    let tiles_x = t.width.div_ceil(tile);
    let last = |v: u32, max: u32| (v / tile).min(max.div_ceil(tile).saturating_sub(1));
    // Vertex spans: the vertices whose position or normal (from the samples
    // a step either side) read a changed sample, per vertex row, overlapping
    // ones merged.
    let mut vertex_spans: std::collections::BTreeMap<u32, Vec<(u32, u32)>> = Default::default();
    let mut tiles = std::collections::BTreeSet::new();
    for &(z, x0, x1) in &spans {
        let (c0, c1) = (x0.saturating_sub(step) / step, ((x1 + step) / step).min(cols - 1));
        for r in z.saturating_sub(step) / step..=((z + step) / step).min(vrows - 1) {
            vertex_spans.entry(r).or_default().push((c0, c1));
        }
        for tz in z.saturating_sub(1) / tile..=last(z, t.height) {
            for tx in x0.saturating_sub(1) / tile..=last(x1, t.width) {
                tiles.insert((tz * tiles_x + tx) as usize);
            }
        }
    }
    let mut verts: Vec<(u32, u32, Vec<TerrainVertex>)> = Vec::new();
    for (r, mut row) in vertex_spans {
        row.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (c0, c1) in row {
            match merged.last_mut() {
                Some(m) if c0 <= m.1 + 1 => m.1 = m.1.max(c1),
                _ => merged.push((c0, c1)),
            }
        }
        verts.extend(merged.into_iter().map(|(c0, c1)| (r, c0, terrain_vertices(t, r..r + 1, c0..c1 + 1))));
    }
    // (Into the vertices, else the heights; the bytes; their offset there.)
    let vertex_size = std::mem::size_of::<TerrainVertex>() as u64;
    let pieces: Vec<(bool, &[u8], u64)> = spans
        .iter()
        .map(|&(z, x0, x1)| {
            let at = z as usize * stride;
            (false, bytemuck::cast_slice(&t.heights[at + x0 as usize..=at + x1 as usize]), (at as u64 + u64::from(x0)) * 4)
        })
        .chain(verts.iter().map(|(r, c0, v)| (true, bytemuck::cast_slice(v), u64::from(r * cols + c0) * vertex_size)))
        .collect();
    let size: u64 = pieces.iter().map(|p| p.1.len() as u64).sum();
    let mut copies = Vec::with_capacity(pieces.len());
    let staging = (size > 0).then(|| {
        let staging = device.create_buffer(&wgpu::BufferDescriptor { label: Some("staging: terrain change"), size, usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: true });
        {
            let mut mapped = staging.slice(..).get_mapped_range_mut();
            let mut at = 0u64;
            for &(to_vertices, bytes, to) in &pieces {
                mapped.slice(at as usize..at as usize + bytes.len()).copy_from_slice(bytes);
                copies.push((to_vertices, at, to, bytes.len() as u64));
                at += bytes.len() as u64;
            }
        }
        staging.unmap();
        staging
    });
    TerrainPatch {
        range,
        staging,
        copies,
        tiles: tiles.into_iter().map(|i| (i, tile_bound(t, i as u32 % tiles_x, i as u32 / tiles_x))).collect(),
        device: device.clone(),
        view: new,
    }
}

/// Changed samples in a row this close (in samples) are copied as one span:
/// a copy each costs more than the few bytes between.
const SPAN_GAP: u32 = 16;

/// The range rings a view draws (filters' rings by unit state, selected and
/// hovered units' own, the placement ghost's), in groups by colour: `zoom` is
/// the view camera's zoom over its largest (the ring lines' width follows
/// it), `band` the height band the rings' volumes span. The main views' and
/// the minimap's (`frame.rs`, `ren_MinimapRanges`) rings. `drawn`: the
/// entities as the frame draws them (a filter's units are blended as they
/// are taken; a filter is a walk over the latest snapshot's entities).
pub(crate) fn range_groups(input: &super::world::FrameInput, drawn: &Drawn, map_size: Option<(f32, f32)>, zoom: f32, band: (f32, f32)) -> Vec<super::ranges::Group> {
    use super::ranges::{Group, Ring};
    let Some(ranges) = &input.blueprint_ranges else { return Vec::new() };
    // The placement ghost's ranges, and its assist ring (moho's ghost
    // rings, MohoEngine.dll 0x103b7e50: `GuardScanRadius` when
    // `ShowAssistRangeOnSelect`), drawn in the misc overlay's colour (ours).
    let assist = input.ghost.as_ref().and_then(|g| input.blueprint_assist_range.as_ref()?.get(g.blueprint as usize).copied()).filter(|&r| r > 0.0);
    let ghost = input.ghost.as_ref().and_then(|g| Some((g.position, ranges.get(g.blueprint as usize).filter(|r| !r.is_empty() || assist.is_some())?)));
    let hovered = input.hovered;
    let own = (input.settings.range_selected && !input.selection.is_empty()) || (input.settings.range_highlighted && hovered.is_some());
    if input.range_filters.is_empty() && ghost.is_none() && !own {
        return Vec::new();
    }
    // A ring's line width (FA exe 0x7ef67e): from the filter's zoomed-in
    // width to its zoomed-out one scaled by the map's larger side x
    // `range_Inner/OuterThicknessCoeff` (1/1024), by zoom / max zoom
    // (camera vtable +0x4c / +0x50). So a ring is as wide on screen
    // zoomed out on any map size: 4 units on a 20 km map, 1 on a 5 km one.
    const THICKNESS_COEFF: f32 = 1.0 / 1024.0;
    let size = map_size.map_or(1024.0, |(w, h)| w.max(h));
    let lerp = |t: [f32; 2]| t[0] + (t[1] * THICKNESS_COEFF * size - t[0]) * zoom;
    let (low, high) = band;
    let mut normal = Vec::new();
    let mut selected = Vec::new();
    let mut rollover = Vec::new();
    for f in input.range_filters.iter() {
        let (outer, inner) = (lerp(f.outer), lerp(f.inner));
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        for (e, before) in drawn.pairs() {
            // A blip's ranges would identify it, a remembered one's
            // would describe a structure that may be gone; a unit still
            // being built (an upgrade inside its structure, a factory's
            // unit) has no weapons or intel working yet.
            if !matches!(e.kind, ViewKind::Unit | ViewKind::Structure) || e.sighting != crate::engine::snapshot::Sighting::Seen || e.build < 1.0 || !f.members.get(e.blueprint as usize).copied().unwrap_or(false) {
                continue;
            }
            let Some(list) = ranges.get(e.blueprint as usize) else { continue };
            let e = drawn.blend(e, before);
            let state = if hovered == Some(e.id) {
                2
            } else if input.selection.contains(&e.id) {
                1
            } else {
                0
            };
            for &(kind, min, max) in list {
                if f.kinds & (1 << kind) != 0 {
                    groups[state].push(Ring { center_band: [e.position[0], e.position[2], low, high], radii: [max, outer, min, inner] });
                }
            }
        }
        let [n, s, r] = groups;
        normal.push(Group { color: f.colors[0], rings: n });
        selected.push(Group { color: f.colors[1], rings: s });
        rollover.push(Group { color: f.colors[2], rings: r });
    }
    // Selected (then hovered) units' own rings: the kinds no active
    // filter takes them in for, in each kind's selected / rollover
    // colour. Kinds sharing an overlay (countermeasure and shields) share
    // a group.
    let mut own_groups: Vec<Group> = Vec::new();
    if own {
        let mut add = |ids: &mut dyn Iterator<Item = u32>, state: usize| {
            for id in ids {
                let Some(e) = drawn.get(id) else { continue };
                if !matches!(e.kind, ViewKind::Unit | ViewKind::Structure) || e.sighting != crate::engine::snapshot::Sighting::Seen || e.build < 1.0 {
                    continue;
                }
                let Some(list) = ranges.get(e.blueprint as usize) else { continue };
                let drawn = input.range_filters.iter().filter(|f| f.members.get(e.blueprint as usize).copied().unwrap_or(false)).fold(0u16, |k, f| k | f.kinds);
                for &(kind, min, max) in list {
                    if SELECTION_RANGE_KINDS & (1 << kind) == 0 || drawn & (1 << kind) != 0 {
                        continue;
                    }
                    let Some(style) = input.range_styles.get(kind as usize).copied().flatten() else { continue };
                    let ring = Ring { center_band: [e.position[0], e.position[2], low, high], radii: [max, lerp(style.outer), min, lerp(style.inner)] };
                    let color = style.colors[state];
                    match own_groups.iter_mut().find(|g| g.color == color) {
                        Some(g) => g.rings.push(ring),
                        None => own_groups.push(Group { color, rings: vec![ring] }),
                    }
                }
            }
        };
        let hover = hovered.filter(|_| input.settings.range_highlighted);
        if input.settings.range_selected {
            add(&mut input.selection.iter().copied().filter(|&id| Some(id) != hover), 1);
        }
        add(&mut hover.into_iter(), 2);
    }
    let mut ghost_groups = Vec::new();
    if let Some((at, list)) = ghost {
        let misc = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "MISC").unwrap_or(0) as u8;
        for &(kind, min, max) in list.iter().chain(assist.map(|r| (misc, 0.0, r)).as_ref()) {
            let Some(style) = input.range_styles.get(kind as usize).copied().flatten() else { continue };
            let ring = Ring { center_band: [at.x, at.z, low, high], radii: [max, lerp(style.outer), min, lerp(style.inner)] };
            ghost_groups.push(Group { color: style.colors[0], rings: vec![ring] });
        }
    }
    normal.into_iter().chain(selected).chain(rollover).chain(own_groups).chain(ghost_groups).collect()
}
