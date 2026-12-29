//! The main thread's side of the renderer: the world as the sim's snapshots
//! describe it (armies, economy, blueprints, the map's heights), the world
//! cameras and views the player moves, and the renderer's latest frame
//! (interpolated entities, strategic icons) for picking and the interface.
//!
//! The GPU side ([`super::scene::Scene`]) gets what each snapshot brings it
//! in order ([`SceneDelta`]), what the main thread decides each frame
//! ([`FrameInput`]: cameras, views, the selection, ghosts, settings), and
//! hands back what it worked out ([`FrameResults`]).

use std::sync::Arc;
use std::time::Instant;

use glam::{Mat4, Vec3};

use crate::engine::snapshot::{EntityView, Snapshot, TerrainView, ViewKind};

use super::camera::{Camera, Cameras, View};
use super::scene::Ghost;

/// Seconds per sim tick at normal speed.
const TICK_SECONDS: f32 = 0.1;

/// How many screen pixels a click may miss a unit's click box by and still
/// pick it ([`World::pick_boxes`]). Ours: moho's pick volume is a few pixels
/// across, size not documented.
const PICK_SLACK_PX: f32 = 4.0;

/// What one snapshot brings the GPU side, in order: the snapshot (shared
/// with the [`World`]) and what was taken out of it for the GPU.
#[derive(Clone)]
pub struct SceneDelta {
    pub snapshot: Arc<Snapshot>,
    /// When the main thread took it (the frames blend over the measured
    /// interval between snapshots).
    pub arrived: Instant,
    pub vfs: Option<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>,
    pub clips: Vec<(u32, String)>,
    pub meshes: Vec<(u32, crate::engine::api::mesh::RenderAsset)>,
    pub effect_assets: Vec<(u32, String)>,
    pub effect_sources: Vec<(u32, String)>,
    pub terrain: Option<Arc<TerrainView>>,
    pub fog: Option<crate::engine::snapshot::FogUpdate>,
    pub splats: Vec<super::terrain::Splat>,
    pub decals: Option<Arc<Vec<crate::engine::assets::scmap::Decal>>>,
    /// The first of a new session's engine (`Snapshot::new_session`): the
    /// head's scene starts afresh before taking it.
    pub new_session: bool,
}

/// The render settings the console and the options set (moho's console
/// variables); the GPU side applies what changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    /// SMAA on the finished frame (FAF's Anti-Aliasing option).
    pub smaa: bool,
    /// Sun shadows on (the debug switch).
    pub shadows: bool,
    /// `ren_ShadowLOD`: the LOD metric past which nothing is shadowed.
    pub shadow_lod: f32,
    /// `shadow_Fidelity` (0-3): Off draws none; Low fewer cascades.
    pub shadow_fidelity: u8,
    /// `ren_ShadowSize`: texels per cascade side.
    pub shadow_size: u32,
    /// `graphics_Fidelity` (0-2): which of FAF's shader tiers meshes use.
    pub fidelity: u8,
    /// `eng_GraphicsLook`: whose unit shading is drawn; `None` follows the
    /// mounted data (`Look::detect`).
    pub look: Option<super::look::Look>,
    /// `eng_ForceLOD`: every mesh at this level of detail, not the one for
    /// its distance (the model viewer's LOD); off again when a session ends.
    pub force_lod: Option<u8>,
    /// `eng_CameraFollowsProjectiles`: a camera following a launcher goes
    /// with what it fires (moho's `CameraFollowsProjectile`); the model
    /// viewer turns it off. On again when a session ends.
    pub follow_projectiles: bool,
    /// `ren_Skydome`.
    pub sky: bool,
    /// `ren_MipSkipLevels` (FAF's Texture Detail).
    pub mip_skip: u32,
    /// `ui_AlwaysRenderStrategicIcons`.
    pub always_icons: bool,
    /// `range_RenderSelected` / `range_RenderHighlighted`.
    pub range_selected: bool,
    pub range_highlighted: bool,
    /// `ren_MinimapRanges` (FAF's binary patch): range rings on the minimap.
    pub minimap_ranges: bool,
    /// `eng_MaxParticles` (the Particle Limit option): the records the
    /// particle pool may hold (`particles::Particles::set_max`).
    pub max_particles: u32,
    /// `ren_Bloom` and its blur scale.
    pub bloom: bool,
    pub bloom_blur: f32,
    /// Interface options the main thread draws by: `ui_RenderUnitBars`,
    /// `UI_ForceLifbarsOnEnemy`, `ui_StrategicIconScale`.
    pub render_bars: bool,
    pub force_enemy_bars: bool,
    pub icon_scale: f32,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            smaa: true,
            shadows: true,
            shadow_lod: f32::INFINITY,
            shadow_fidelity: 2,
            shadow_size: super::shadows::SIZE,
            fidelity: 2,
            look: None,
            follow_projectiles: true,
            force_lod: None,
            sky: true,
            mip_skip: 0,
            always_icons: false,
            range_selected: true,
            range_highlighted: true,
            minimap_ranges: true,
            max_particles: super::particles::DEFAULT_MAX_PARTICLES,
            bloom: true,
            bloom_blur: super::bloom::BLUR_SCALE,
            render_bars: true,
            force_enemy_bars: false,
            icon_scale: 1.0,
        }
    }
}

/// What the main thread decides for a frame: the GPU side draws the latest.
#[derive(Clone)]
pub struct FrameInput {
    pub cameras: Cameras,
    pub views: Vec<View>,
    /// The cursor (window pixels) and the unit under it.
    pub cursor: Option<[f32; 2]>,
    pub hovered: Option<u32>,
    /// The unit whose strategic icon is under the cursor (it draws its
    /// `_over` state, over every layer): [`World::icon_over`].
    pub icon_hover: Option<u32>,
    /// The minimap, while one shows on this head: what the GPU side draws
    /// of it.
    pub minimap: Option<super::minimap::MinimapView>,
    /// Physical pixels per interface pixel.
    pub ui_scale: f32,
    /// The player's selection (sorted): their brackets.
    pub selection: Vec<u32>,
    /// The command graph shows (Shift held, or a waypoint dragged).
    pub show_orders: bool,
    /// Orders just given that the snapshots don't show yet (their lines
    /// and ghosts are drawn from here).
    pub pending_orders: crate::render::pending_orders::PendingOrders,
    /// The build placement ghost, and a template's other structures.
    pub ghost: Option<Ghost>,
    pub template_ghosts: Vec<Ghost>,
    /// The held right button's formation preview: the units' ghosts at
    /// their slots, and their strategic icons where a view is too far out
    /// for the meshes (`formation_preview`).
    pub formation_ghosts: Vec<crate::render::formation_preview::FormationGhost>,
    pub formation_icons: Vec<crate::render::ui::IconQuad>,
    /// A waypoint being dragged: its command, and where its node is now (a
    /// build's site shows as the placement ghost). Let go, it is
    /// [`Self::pending_orders`]'.
    pub command_drag: Option<(u32, [f32; 3])>,
    /// Order feedback and rally flags from the interface.
    pub interface_meshes: Vec<rts_core_engine::ui::world_mesh::InterfaceMesh>,
    /// The interface's ground decals (range rings under the cursor).
    pub user_decals: Option<Arc<Vec<crate::engine::assets::scmap::Decal>>>,
    /// The interface's economy overlay, while it is on (`RenderOverlayEconomy`):
    /// its look (`overlays::econ_items` draws it).
    pub econ_overlay: Option<Arc<rts_core_engine::ui::EconOverlay>>,
    /// The active range overlay filters, and each kind's own style.
    pub range_filters: Arc<Vec<rts_core_engine::ui::OverlayFilter>>,
    pub range_styles: Arc<Vec<Option<rts_core_engine::ui::RangeStyle>>>,
    /// The army colours as RGB (index = army - 1).
    pub army_rgb: Arc<Vec<[f32; 3]>>,
    /// Each army's Seraphim falloff ramp band (`ArmyDisplay::ramp_band`,
    /// index = army - 1; `u32::MAX`: none).
    pub army_ramp: Arc<Vec<u32>>,
    /// The sim's blueprint tables (`Snapshot::blueprints` and the rest).
    pub blueprints: Option<Arc<Vec<String>>>,
    pub blueprint_icons: Option<Arc<Vec<String>>>,
    pub blueprint_contacts: Option<Arc<Vec<String>>>,
    pub blueprint_icon_zoom: Option<Arc<Vec<f32>>>,
    pub blueprint_icon_layer: Option<Arc<Vec<u8>>>,
    pub blueprint_meshes: Option<Arc<Vec<crate::engine::snapshot::GhostMesh>>>,
    pub blueprint_selection: Option<Arc<Vec<[f32; 6]>>>,
    pub blueprint_skirts: Option<Arc<Vec<Option<[f32; 4]>>>>,
    pub blueprint_ranges: Option<Arc<Vec<Vec<(u8, f32, f32)>>>>,
    pub blueprint_assist_range: Option<Arc<Vec<f32>>>,
    pub deposits: Option<Arc<Vec<(u8, f64, f64, f64)>>>,
    pub settings: RenderSettings,
    /// What the world overlays and strategic icons draw by.
    pub overlays: super::overlays::OverlayState,
}

impl Default for FrameInput {
    fn default() -> Self {
        Self {
            cameras: Cameras::default(),
            views: Vec::new(),
            cursor: None,
            hovered: None,
            icon_hover: None,
            minimap: None,
            ui_scale: 1.0,
            selection: Vec::new(),
            show_orders: false,
            pending_orders: Default::default(),
            ghost: None,
            template_ghosts: Vec::new(),
            formation_ghosts: Vec::new(),
            formation_icons: Vec::new(),
            command_drag: None,
            interface_meshes: Vec::new(),
            user_decals: None,
            econ_overlay: None,
            range_filters: Arc::new(Vec::new()),
            range_styles: Arc::new(Vec::new()),
            army_rgb: Arc::new(Vec::new()),
            army_ramp: Arc::new(Vec::new()),
            blueprints: None,
            blueprint_icons: None,
            blueprint_contacts: None,
            blueprint_icon_zoom: None,
            blueprint_icon_layer: None,
            blueprint_meshes: None,
            blueprint_selection: None,
            blueprint_skirts: None,
            blueprint_ranges: None,
            blueprint_assist_range: None,
            deposits: None,
            settings: RenderSettings::default(),
            overlays: Default::default(),
        }
    }
}

/// What a frame worked out that the main thread reads: the cell grid of
/// the tick it drew (picks), and counts for the status bar. The entities
/// themselves the main thread reads from the snapshots ([`World::entity`]).
#[derive(Clone, Default)]
pub struct FrameResults {
    /// What is near a point without a walk over every entity: the cell
    /// grid of the tick drawn, its indices into `grid_of`'s entities.
    pub grid: Arc<super::table::CellGrid>,
    pub grid_of: Option<Arc<Snapshot>>,
    pub model_draws: usize,
    pub particle_draws: usize,
    pub particles: usize,
    /// How hard the particles' emitters are thinning (`particles::Thin`).
    pub particle_pressure: f32,
    /// Units, structures, projectiles and props in the tick drawn
    /// (`Tick::counts`).
    pub entity_counts: [usize; 4],
}

/// One head's (window's) world views.
struct Head {
    /// Its size (pixels).
    screen: [f32; 2],
    /// This frame's world views, drawn in order ([`World::set_head_views`]).
    views: Vec<View>,
}

/// What the main thread needs beside the world's own tables to know which
/// strategic icons a view shows ([`World::icons_at`]), set once a frame.
#[derive(Clone, Debug, Default)]
pub struct IconRules {
    /// The selection, sorted.
    pub selection: Vec<u32>,
    /// `ui_StrategicIconScale`, and physical pixels per interface pixel.
    pub icon_scale: f32,
    pub ui_scale: f32,
    /// Always Show Strategic Icons; `eng_ForceLOD` (no mesh is ever past
    /// its last cutoff).
    pub always: bool,
    pub force_lod: bool,
}

/// The last `icons_at`: (pixel, tick, blend bits, frame, result).
type IconsCache = ([f32; 2], u64, u32, u64, Vec<u32>);

/// Each blueprint's strategic icon's sizes for picks, read once from the
/// textures' headers: its resting and selected states', and its contact
/// shape's.
#[derive(Default)]
struct IconSizes {
    info: std::collections::HashMap<String, super::overlays::IconInfo>,
    by_blueprint: Vec<Option<[(u32, u32); 3]>>,
    /// The icon names' and layers' tables these were read for.
    tables: (usize, usize),
}

impl Head {
    fn new(w: u32, h: u32) -> Self {
        Self { screen: [w as f32, h as f32], views: vec![View::full(w as f32, h as f32)] }
    }
}

/// The main thread's world: see the module docs.
pub struct World {
    /// The heads (head 0: the main window; head 1: FAF's second head).
    heads: Vec<Head>,
    /// The head the cursor is on: picks, the view under a point and the
    /// camera a wheel or drag moves are its.
    active: usize,
    /// The world cameras by name (`WorldCamera` from the first tick; the
    /// interface's other world views add theirs).
    pub cameras: Cameras,
    /// `cam_DefaultLOD`: the LOD scale a new camera takes.
    pub default_lod: f32,
    /// Latest and previous snapshot.
    pub latest: Option<Arc<Snapshot>>,
    pub previous: Option<Arc<Snapshot>>,
    /// Fog of war is on for the view (the last `Snapshot::fog` was a grid):
    /// the minimap darkens what the vision circles don't reach.
    pub fog_on: bool,
    /// The minimap drawn last frame (head 0), for picks and orders over it.
    pub minimap: Option<super::minimap::MinimapPointer>,
    pub map_size: Option<(f32, f32)>,
    /// The map's heights, for picking and the interface.
    pub terrain_view: Option<Arc<TerrainView>>,
    /// The terrain's (or the water's) highest point, where the cameras'
    /// look-at search starts (`Camera::rest_on`).
    pub terrain_top: f32,
    vfs: Option<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>,
    pub blueprints: Option<Arc<Vec<String>>>,
    /// The same names shared out one by one, for the interface's unit
    /// data (`UiWorld::names`).
    pub blueprint_names: Option<Arc<Vec<Arc<str>>>>,
    /// Command caps per blueprint (`snapshot::caps`), same index.
    pub blueprint_caps: Option<Arc<Vec<u16>>>,
    /// Each blueprint's `snapshot::order_categories` bits.
    pub blueprint_order_categories: Option<Arc<Vec<u16>>>,
    /// Cargo-slot classes (bits 1 / 2 / 4) and cargo class (1..3) per
    /// blueprint (same index): the load cursors only where boarding works.
    pub blueprint_transport: Option<Arc<Vec<(u8, u8, u8)>>>,
    pub blueprint_selection_priority: Option<Arc<Vec<u8>>>,
    /// Per blueprint (same index): `UNSELECTABLE`, never picked.
    pub blueprint_unselectable: Option<Arc<Vec<bool>>>,
    /// The strategic icon each blueprint shows: the sim's, or an icon mod's
    /// (`mod_icons`).
    pub blueprint_icons: Option<Arc<Vec<String>>>,
    /// The sim's names alone.
    sim_icons: Option<Arc<Vec<String>>>,
    /// What a contact's shape follows (`Snapshot::blueprint_contacts`),
    /// whatever an icon mod shows.
    pub blueprint_contacts: Option<Arc<Vec<String>>>,
    /// The player's icon mods' choices by blueprint id (`UserVm::mod_icons`).
    mod_icons: std::collections::BTreeMap<String, String>,
    pub blueprint_icon_zoom: Option<Arc<Vec<f32>>>,
    pub blueprint_icon_layer: Option<Arc<Vec<u8>>>,
    pub blueprint_meshes: Option<Arc<Vec<crate::engine::snapshot::GhostMesh>>>,
    pub blueprint_selection: Option<Arc<Vec<[f32; 6]>>>,
    /// Each blueprint's pick and drag-selection box fields ([`Snapshot::blueprint_pick`]).
    pub blueprint_pick: Option<Arc<Vec<[f32; 5]>>>,
    /// The sim's meshes' bounds by render index (mesh space, rest pose: min
    /// xyz, max xyz), as the renderer loads them; `None` until then.
    pub mesh_bounds: Vec<Option<[f32; 6]>>,
    /// How far each loaded mesh reaches from its origin (mesh space): a
    /// cheap reject before a unit's box is worked out.
    mesh_reach: Vec<f32>,
    pub blueprint_lifebars: Option<Arc<Vec<[f32; 3]>>>,
    pub blueprint_skirts: Option<Arc<Vec<Option<[f32; 4]>>>>,
    pub blueprint_ranges: Option<Arc<Vec<Vec<(u8, f32, f32)>>>>,
    pub blueprint_assist_range: Option<Arc<Vec<f32>>>,
    pub blueprint_elevation: Option<Arc<Vec<f32>>>,
    /// The map's resource deposits (type, x, z, size).
    pub deposits: Option<Arc<Vec<(u8, f64, f64, f64)>>>,
    /// The sim's latest answer to the placement query (blueprint, spot,
    /// skirt, allowed).
    pub placement: Vec<(String, [f32; 3], Option<[f32; 4]>, bool)>,
    /// The sim's per-army views of other armies' units
    /// (`Snapshot::sightings`), received and not yet taken.
    pub sightings: Vec<(u32, Arc<Vec<rts_core_engine::engine::snapshot::SeatSighting>>)>,
    /// The sim's compiled-script cache, for the interface's VM.
    pub script_cache: Option<Arc<crate::engine::lua::script_cache::ScriptCache>>,
    /// The props by id, kept apart from the snapshots' entities: every one
    /// in a session's first snapshot, then the changes
    /// (`snapshot::apply_props`).
    pub props: rts_core_engine::engine::snapshot::Props,
    /// The sim thread has gone (its snapshot channel closed).
    pub sim_ended: bool,
    pub tick: u64,
    pub sim_tick: u64,
    pub economy: Vec<crate::engine::snapshot::ArmyEconomy>,
    /// `Sync` tables received and not yet given to the user layer.
    pub pending_sync: Vec<crate::engine::sync::SyncValue>,
    pub game_over: bool,
    /// The sim has set `Sync.CampaignMode` (`Snapshot::campaign_mode`).
    pub campaign_mode: bool,
    /// World sounds go here (the process's audio, if any), and the
    /// listener last sent.
    audio: Option<crate::audio::Audio>,
    listener: Option<crate::audio::Listener>,
    /// Snapshots taken this session: a paused sim offers its tick again when
    /// the renderer asks more of it, with nothing else to tell it by.
    pub snapshots: u64,
    /// Sim time per tick (ms, smoothed) and recent snapshot arrivals.
    pub tick_ms: f32,
    arrivals: std::collections::VecDeque<(Instant, u64)>,
    /// How far between the last two snapshots this frame's lookups blend
    /// ([`Self::alpha`]), taken once a frame when the snapshots are
    /// received; and a fixed one in its place (the headless interface's
    /// 1: the latest snapshot as it is).
    alpha: f32,
    pub fixed_blend: Option<f32>,
    pub armies: Option<Arc<Vec<crate::engine::snapshot::ArmyInfo>>>,
    pub local_army: Option<u32>,
    /// The session's `CheatsEnabled` (`Snapshot::cheats`).
    pub cheats: bool,
    pub focus_army_changed: Option<i32>,
    pub upgraded: Vec<(u32, u32)>,
    /// Launches for cameras following their launcher (`frame::camera_follows`).
    pub camera_follows: Vec<rts_core_engine::engine::sim::presentation::CameraFollow>,
    /// Units' custom names (`Snapshot::custom_names`).
    pub custom_names: Option<Arc<Vec<(u32, String)>>>,
    pub army_display: Option<Arc<Vec<crate::engine::snapshot::ArmyDisplay>>>,
    pub team_colors: Option<Vec<u32>>,
    pub army_rgb: Arc<Vec<[f32; 3]>>,
    pub army_ramp: Arc<Vec<u32>>,
    pub projectile_icons: Arc<Vec<Option<crate::engine::sim::projectile::ProjectileIcon>>>,
    pub alliances: Option<Arc<Vec<(u32, u32, crate::engine::sim::army::Alliance)>>>,
    pub scenario: Option<Arc<crate::engine::sync::SyncValue>>,
    /// The renderer's latest frame ([`Self::set_frame`]), and how many it
    /// has handed over.
    frame: FrameResults,
    frames: u64,
    /// The last `pick`: (pixel, tick, view-projection, result).
    pick_cache: std::cell::Cell<Option<([f32; 2], u64, Mat4, Option<u32>)>>,
    /// What decides the strategic icons shown (`icons_at`), each mesh's last
    /// LOD cutoff (by mesh index), the icons' sizes, and the last
    /// `icons_at`.
    pub icon_rules: IconRules,
    mesh_cutoffs: Vec<f32>,
    icon_sizes: std::cell::RefCell<IconSizes>,
    icons_cache: std::cell::RefCell<Option<IconsCache>>,
    /// Sessions started (`Snapshot::new_session` seen): which session the
    /// world shows.
    pub session: u64,
    /// The scene started over on a device made again (`recovery.rs`) and
    /// the sim was asked for everything again: until that snapshot comes
    /// (`Snapshot::resync`, or a new session's first), nothing is handed
    /// on to the scene, which couldn't place a snapshot's changes.
    scene_waits: bool,
    /// [`Self::silence`], until the next session's first snapshot.
    muted: bool,
}

impl World {
    pub fn new(w: u32, h: u32) -> Self {
        Self {
            heads: vec![Head::new(w, h)],
            active: 0,
            cameras: Cameras::default(),
            default_lod: super::camera::DEFAULT_LOD,
            latest: None,
            previous: None,
            fog_on: false,
            minimap: None,
            map_size: None,
            terrain_view: None,
            terrain_top: 0.0,
            vfs: None,
            blueprints: None,
            blueprint_names: None,
            blueprint_caps: None,
            blueprint_order_categories: None,
            blueprint_transport: None,
            blueprint_selection_priority: None,
            blueprint_unselectable: None,
            mod_icons: Default::default(),
            blueprint_icons: None,
            sim_icons: None,
            blueprint_contacts: None,
            blueprint_icon_zoom: None,
            blueprint_icon_layer: None,
            blueprint_meshes: None,
            blueprint_selection: None,
            blueprint_pick: None,
            mesh_bounds: Vec::new(),
            mesh_reach: Vec::new(),
            blueprint_lifebars: None,
            blueprint_skirts: None,
            blueprint_ranges: None,
            blueprint_assist_range: None,
            blueprint_elevation: None,
            deposits: None,
            placement: Vec::new(),
            sightings: Vec::new(),
            script_cache: None,
            props: Default::default(),
            sim_ended: false,
            tick: 0,
            sim_tick: 0,
            economy: Vec::new(),
            pending_sync: Vec::new(),
            game_over: false,
            campaign_mode: false,
            audio: crate::audio::Audio::installed(),
            listener: None,
            snapshots: 0,
            tick_ms: 0.0,
            arrivals: Default::default(),
            alpha: 1.0,
            fixed_blend: None,
            armies: None,
            local_army: None,
            cheats: false,
            focus_army_changed: None,
            upgraded: Vec::new(),
            camera_follows: Vec::new(),
            custom_names: None,
            army_display: None,
            team_colors: None,
            army_rgb: Arc::new(Vec::new()),
            army_ramp: Arc::new(Vec::new()),
            projectile_icons: Arc::new(Vec::new()),
            alliances: None,
            scenario: None,
            frame: FrameResults::default(),
            frames: 0,
            pick_cache: std::cell::Cell::new(None),
            icon_rules: IconRules { icon_scale: 1.0, ui_scale: 1.0, ..Default::default() },
            mesh_cutoffs: Vec::new(),
            icon_sizes: Default::default(),
            icons_cache: Default::default(),
            session: 0,
            scene_waits: false,
            muted: false,
        }
    }

    /// A new session's engine started (`Snapshot::new_session`): everything
    /// the last session sent goes (entities, terrain, blueprints, armies,
    /// cameras, queued Sync values); the heads, their views and the
    /// player's settings stay.
    pub fn begin_session(&mut self) {
        let fresh = Self {
            heads: std::mem::take(&mut self.heads),
            active: self.active,
            default_lod: self.default_lod,
            team_colors: self.team_colors.take(),
            audio: self.audio.take(),
            session: self.session,
            scene_waits: self.scene_waits,
            fixed_blend: self.fixed_blend,
            ..Self::new(1, 1)
        };
        *self = fresh;
        self.rebuild_army_rgb();
    }

    /// The session closed: every sound stops, as in moho's session teardown
    /// (exe 0x88c860, `StopAllSounds` at 0x88c915; `ExitGame` runs it too),
    /// and what still arrives from the closed session's engine (a tick that
    /// was running) makes none.
    pub fn silence(&mut self) {
        if let Some(audio) = &self.audio {
            audio.send(crate::audio::Command::StopAll);
        }
        self.muted = true;
    }

    /// The scene started over with nothing: [`Self::receive`] hands it no
    /// snapshot until the one that brings everything again.
    pub fn scene_started_over(&mut self) {
        self.scene_waits = true;
    }

    /// The main window is `w` x `h` (see `resize_head`).
    pub fn resize(&mut self, w: u32, h: u32) {
        self.resize_head(0, w, h);
    }

    /// Head `head`'s window is `w` x `h` (a new head is added): its views
    /// are laid out again (until the interface does, the main one fills
    /// the main window) and every camera's zoom kept within its new limit.
    pub fn resize_head(&mut self, head: usize, w: u32, h: u32) {
        while self.heads.len() <= head {
            self.heads.push(Head::new(w, h));
        }
        self.heads[head].screen = [w as f32, h as f32];
        self.set_head_views(head, Vec::new());
        if let Some((mw, mh)) = self.map_size {
            for (_, c) in self.cameras.iter_mut() {
                c.fit_map(mw, mh);
                c.zoom = c.zoom.min(c.max_zoom);
            }
        }
    }

    /// The main world camera (`WorldCamera`), once the world shows.
    pub fn camera(&self) -> Option<&Camera> {
        self.cameras.main()
    }

    pub fn camera_mut(&mut self) -> Option<&mut Camera> {
        self.cameras.main_mut()
    }

    /// This frame's world views on the head the cursor is on.
    pub fn views(&self) -> &[View] {
        &self.heads[self.active].views
    }

    /// This frame's world views on head `head` (none for a head not there).
    pub fn head_views(&self, head: usize) -> &[View] {
        self.heads.get(head).map_or(&[], |h| h.views.as_slice())
    }

    /// The cursor is on head `head` (picks and the view under a point are
    /// its from now on).
    pub fn set_active_head(&mut self, head: usize) {
        self.active = head.min(self.heads.len() - 1);
    }

    /// The strategic icons head `head` drew last frame.
    /// Meshes' bounds as the renderer loads them (`PresentOut::mesh_bounds`).
    pub fn add_mesh_bounds(&mut self, bounds: &[(u32, [f32; 6])]) {
        for &(index, b) in bounds {
            let i = index as usize;
            if self.mesh_bounds.len() <= i {
                self.mesh_bounds.resize(i + 1, None);
                self.mesh_reach.resize(i + 1, 0.0);
            }
            self.mesh_bounds[i] = Some(b);
            self.mesh_reach[i] = Vec3::new(b[0].abs().max(b[3].abs()), b[1].abs().max(b[4].abs()), b[2].abs().max(b[5].abs())).length();
        }
    }

    /// The main window's views (see `set_head_views`).
    pub fn set_views(&mut self, views: Vec<View>) {
        self.set_head_views(0, views);
    }

    /// The views head `head` draws this frame (the interface's world
    /// views, back to front), each kept inside the window in whole pixels;
    /// none (no interface, or it shows none): on the main window the main
    /// camera fills it, on another head nothing is drawn (it's cleared). A
    /// view's camera is made when it first shows (once the map is known),
    /// with the main camera's settings, looking at the whole map; each
    /// camera's aspect follows its view.
    pub fn set_head_views(&mut self, head: usize, views: Vec<View>) {
        let Some([sw, sh]) = self.heads.get(head).map(|h| h.screen) else { return };
        let mut views: Vec<View> = views
            .into_iter()
            .map(|mut v| {
                let [l, t, r, b] = v.rect;
                v.rect = [l.round().clamp(0.0, sw), t.round().clamp(0.0, sh), r.round().clamp(0.0, sw), b.round().clamp(0.0, sh)];
                v
            })
            .filter(|v| v.rect[2] - v.rect[0] >= 1.0 && v.rect[3] - v.rect[1] >= 1.0)
            .collect();
        if views.is_empty() {
            let mut full = View::full(sw.max(1.0), sh.max(1.0));
            if head > 0 {
                // No camera has this name: the head is cleared.
                full.camera = String::new();
            }
            views.push(full);
        }
        for v in &views {
            if self.cameras.get(&v.camera).is_none() && !v.camera.is_empty()
                && let Some(c) = self.new_camera(v.aspect()) {
                tracing::info!(camera = %v.camera, "world camera made");
                self.cameras.insert(&v.camera, c);
            }
            let map = self.map_size;
            if let Some(c) = self.cameras.get_mut(&v.camera)
                && c.aspect != v.aspect() {
                c.aspect = v.aspect();
                if let Some((mw, mh)) = map {
                    c.fit_map(mw, mh);
                    c.zoom = c.zoom.min(c.max_zoom);
                }
            }
        }
        self.heads[head].views = views;
    }

    /// A camera for a view first shown: the whole map at `aspect`, with
    /// the main camera's console settings (`cam_ZoomAmount`, pitches, nearest
    /// zoom) and the default LOD scale. `None` before the map is known; the
    /// main camera itself is made with the first tick (`receive`).
    fn new_camera(&self, aspect: f32) -> Option<Camera> {
        let (w, h) = self.map_size?;
        let main = self.camera()?;
        let mut c = Camera::new(w, h);
        (c.zoom_amount, c.near_pitch, c.far_pitch, c.min_zoom) = (main.zoom_amount, main.near_pitch, main.far_pitch, main.min_zoom);
        c.aspect = aspect;
        c.fit_map(w, h);
        c.zoom = c.max_zoom;
        c.lod_scale = self.default_lod;
        Some(c)
    }

    /// The view under window pixel (x, y) and its camera: the topmost
    /// view there, else the first (points outside every view: a drag that
    /// left its view, the gap between split views).
    pub fn view_at(&self, x: f32, y: f32) -> Option<(&View, &Camera)> {
        let shown = |v: &&View| self.cameras.get(&v.camera).is_some();
        let views = self.views();
        let v = views.iter().rev().filter(|v| v.contains(x, y)).find(shown).or_else(|| views.iter().find(shown))?;
        Some((v, self.cameras.get(&v.camera)?))
    }

    /// The minimap, when window pixel (x, y) of the cursor's head is on it.
    pub fn minimap_under(&self, x: f32, y: f32) -> Option<&super::minimap::MinimapPointer> {
        self.minimap.as_ref().filter(|m| self.active == 0 && m.contains(x, y))
    }

    /// Whether world point `p` shows in a world view (on any head), as a
    /// test that outlives this frame's borrow (the interface's
    /// `UISelectionByCategory`): a copy of the views and their cameras.
    pub fn in_view_test(&self) -> impl Fn(Vec3) -> bool + 'static {
        let views: Vec<(crate::render::camera::View, crate::render::camera::Camera)> = self
            .heads
            .iter()
            .flat_map(|h| &h.views)
            .filter_map(|v| Some((crate::render::camera::View { camera: String::new(), rect: v.rect, shapes: None }, *self.cameras.get(&v.camera)?)))
            .collect();
        move |p| views.iter().any(|(v, c)| v.project(c, p).is_some_and(|[x, y]| x >= v.rect[0] && y >= v.rect[1] && x <= v.rect[2] && y <= v.rect[3]))
    }

    /// What the renderer's latest frame worked out (picks read its grid).
    pub fn set_frame(&mut self, results: FrameResults) {
        self.frame = results;
        self.frames += 1;
    }

    /// What the renderer's latest frame worked out.
    pub fn frame(&self) -> &FrameResults {
        &self.frame
    }

    /// The latest snapshot's entities (id order) as the sim sent them, at
    /// the tick's positions; props are apart ([`Self::props`]).
    pub fn latest_entities(&self) -> &[EntityView] {
        self.latest.as_ref().map_or(&[], |s| s.entities.as_slice())
    }

    /// `e` (of the latest snapshot) where this frame draws it, from
    /// `before` (its view in the previous one).
    fn blend_view(&self, e: &EntityView, before: Option<&EntityView>) -> EntityView {
        let launched = || {
            let l = &self.latest.as_ref()?.launches;
            l.binary_search_by_key(&e.id, |l| l.0).ok().map(|i| l[i].1)
        };
        e.blended(before, if before.is_none() { launched() } else { None }, self.alpha)
    }

    /// Entity `id` as this frame draws it: between its views in the last
    /// two snapshots (by [`Self::alpha`]), or the prop's view. `None` when
    /// it is in neither the latest snapshot nor the props.
    pub fn entity(&self, id: u32) -> Option<EntityView> {
        let latest = self.latest_entities();
        let Ok(i) = latest.binary_search_by_key(&id, |e| e.id) else {
            return self.props.get(&id).copied();
        };
        let before = self.previous.as_ref().and_then(|p| p.entities.binary_search_by_key(&id, |e| e.id).ok().map(|j| &p.entities[j]));
        Some(self.blend_view(&latest[i], before))
    }

    /// A latest snapshot of just `entities` (id order), its props apart
    /// (tests).
    #[cfg(test)]
    pub fn set_entities(&mut self, entities: Vec<EntityView>) {
        let (props, entities): (Vec<EntityView>, _) = entities.into_iter().partition(|e| e.kind == ViewKind::Prop);
        self.props = props.into_iter().map(|p| (p.id, p)).collect();
        self.latest = Some(Arc::new(Snapshot { entities, ..Default::default() }));
        self.previous = None;
    }

    /// Every entity of the latest snapshot (id order, no props) as this
    /// frame draws it.
    pub fn drawn(&self) -> impl Iterator<Item = EntityView> + '_ {
        let previous = self.previous.as_ref().map_or(&[][..], |p| p.entities.as_slice());
        rts_core_engine::engine::snapshot::paired(self.latest_entities(), previous).map(|(e, before)| self.blend_view(e, before))
    }

    /// What the interface reads of the world this beat: the snapshots,
    /// blended by this frame's [`Self::alpha`], and the blueprint tables it
    /// makes unit data with when Lua asks.
    pub fn ui_world(&self) -> rts_core_engine::ui::UiWorld {
        rts_core_engine::ui::UiWorld {
            latest: self.latest.clone(),
            previous: self.previous.clone(),
            alpha: self.alpha,
            names: self.blueprint_names.clone(),
            unselectable: self.blueprint_unselectable.clone(),
        }
    }

    /// Tells the audio thread where the camera is (3D sounds), when it moved.
    pub fn update_listener(&mut self) {
        let (Some(audio), Some(cam)) = (&self.audio, self.cameras.main()) else { return };
        let eye = cam.eye();
        let forward = (cam.target - eye).normalize_or(Vec3::NEG_Y);
        let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
        let l = crate::audio::Listener { position: eye.to_array(), forward: forward.to_array(), right: right.to_array(), camera_distance: cam.eye_distance() };
        if self.listener != Some(l) {
            audio.send(crate::audio::Command::Listener(l));
            self.listener = Some(l);
        }
    }

    /// Takes every waiting snapshot, keeping the newest two; returns what
    /// each brings the GPU side, in order. `aspect`: the window's, for the
    /// main camera when the world first shows.
    pub fn receive(&mut self, rx: &std::sync::mpsc::Receiver<Snapshot>, aspect: f32) -> Vec<SceneDelta> {
        let mut out = Vec::new();
        loop {
            let mut snap = match rx.try_recv() {
                Ok(snap) => snap,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.sim_ended = true;
                    break;
                }
            };
            // Taken: its channel slot is free for the sim again.
            drop(snap.ticket.take());
            // Another session's engine: what the last one sent goes, and
            // its snapshots not yet handed to the heads with it.
            if snap.new_session {
                self.begin_session();
                self.session += 1;
                out.clear();
            }
            let _s = rts_core_engine::prof_span!("snapshot: take fields");
            if let Some(v) = &snap.vfs {
                self.vfs = Some(v.clone());
            }
            if let Some(t) = &snap.terrain {
                self.map_size = Some((t.width as f32, t.height as f32));
                self.terrain_view = Some(t.clone());
                self.terrain_top = super::terrain::top_height(t).max(t.water.unwrap_or(f32::MIN)) + 1.0;
            }
            // The world shows from the first tick (the terrain arrives
            // before it, while the session starts up: `send_terrain`).
            if self.camera().is_none()
                && snap.tick > 0
                && let Some(t) = &self.terrain_view
            {
                let mut c = Camera::new(t.width as f32, t.height as f32);
                c.aspect = self.heads[0].views.iter().find(|v| v.camera.eq_ignore_ascii_case(super::camera::MAIN)).map_or(aspect, View::aspect);
                c.fit_map(t.width as f32, t.height as f32);
                c.zoom = c.max_zoom;
                c.lod_scale = self.default_lod;
                self.cameras.insert(super::camera::MAIN, c);
            }
            let mut icons_changed = false;
            if let Some(c) = snap.blueprint_contacts.take() {
                self.blueprint_contacts = Some(c);
            }
            if let Some(i) = snap.blueprint_icons.take() {
                self.sim_icons = Some(i);
                icons_changed = true;
            }
            if let Some(z) = snap.blueprint_icon_zoom.take() {
                self.blueprint_icon_zoom = Some(z);
            }
            if let Some(l) = snap.blueprint_icon_layer.take() {
                self.blueprint_icon_layer = Some(l);
            }
            // Timed splats: FAF's tread marks (`TreadComponent`) and
            // footprints, laid and faded by the terrain renderer.
            let splats = snap
                .splats
                .drain(..)
                .map(|sp| super::terrain::Splat {
                    texture: sp.texture,
                    centre: [sp.centre[0], sp.centre[2]],
                    heading: sp.heading,
                    size: sp.size,
                    born: (sp.created as f32 - 1.0) * TICK_SECONDS,
                    lifetime: sp.duration,
                    lod: sp.lod,
                })
                .collect();
            if let Some(c) = snap.script_cache.take() {
                self.script_cache = Some(c);
            }
            if let Some(r) = snap.blueprint_ranges.take() {
                self.blueprint_ranges = Some(r);
            }
            if let Some(r) = snap.blueprint_assist_range.take() {
                self.blueprint_assist_range = Some(r);
            }
            if let Some(e) = snap.blueprint_elevation.take() {
                self.blueprint_elevation = Some(e);
            }
            if let Some(s) = snap.blueprint_selection.take() {
                self.blueprint_selection = Some(s);
            }
            if let Some(p) = snap.blueprint_pick.take() {
                self.blueprint_pick = Some(p);
            }
            if let Some(l) = snap.blueprint_lifebars.take() {
                self.blueprint_lifebars = Some(l);
            }
            if let Some(s) = snap.blueprint_skirts.take() {
                self.blueprint_skirts = Some(s);
            }
            if let Some(m) = snap.blueprint_meshes.take() {
                self.blueprint_meshes = Some(m);
            }
            if !snap.placement.is_empty() {
                self.placement = std::mem::take(&mut snap.placement);
            }
            self.sightings.append(&mut snap.sightings);
            if let Some(c) = snap.blueprint_order_categories.take() {
                self.blueprint_order_categories = Some(c);
            }
            if let Some(c) = snap.blueprint_caps.take() {
                self.blueprint_caps = Some(c);
            }
            if let Some(t) = snap.blueprint_transport.take() {
                self.blueprint_transport = Some(t);
            }
            if let Some(e) = snap.blueprint_selection_priority.take() {
                self.blueprint_selection_priority = Some(e);
            }
            if let Some(u) = snap.blueprint_unselectable.take() {
                self.blueprint_unselectable = Some(u);
            }
            if let Some(b) = snap.blueprints.take() {
                self.blueprint_names = Some(Arc::new(b.iter().map(|s| Arc::from(s.as_str())).collect()));
                self.blueprints = Some(b);
                icons_changed = true;
            }
            if icons_changed {
                self.apply_mod_icons();
            }
            if let Some(d) = snap.deposits.take() {
                self.deposits = Some(d);
            }
            for (i, icon) in snap.new_projectile_icons.drain(..) {
                let (i, icons) = (i as usize, Arc::make_mut(&mut self.projectile_icons));
                if icons.len() <= i {
                    icons.resize(i + 1, None);
                }
                icons[i] = Some(icon);
            }
            self.tick = snap.tick;
            self.sim_tick = snap.sim_tick;
            self.economy = std::mem::take(&mut snap.economy);
            self.pending_sync.append(&mut snap.sync);
            self.game_over |= snap.game_over;
            self.campaign_mode |= snap.campaign_mode;
            // World sounds (presentation: nothing goes back to the sim).
            if let Some(audio) = self.audio.as_ref().filter(|_| !self.muted) {
                if !snap.sounds.is_empty() {
                    audio.send(crate::audio::Command::World(std::mem::take(&mut snap.sounds)));
                }
                audio.send(crate::audio::Command::Ambients(std::mem::take(&mut snap.ambients)));
            }
            if let Some(s) = snap.scenario.take() {
                self.scenario = Some(s);
            }
            if let Some(a) = snap.armies.take() {
                self.armies = Some(a);
                self.local_army = snap.local_army;
                self.cheats = snap.cheats;
            }
            if let Some(a) = snap.alliances.take() {
                self.alliances = Some(a);
            }
            if let Some(n) = snap.custom_names.take() {
                self.custom_names = Some(n);
            }
            if let Some(c) = snap.army_display.take() {
                self.army_display = Some(c);
                self.rebuild_army_rgb();
            }
            if let Some(f) = snap.focus_army {
                self.focus_army_changed = Some(f);
            }
            self.upgraded.append(&mut snap.upgrades);
            self.camera_follows.append(&mut snap.camera_follows);
            // No user layer to take them (yet): keep the latest few hundred.
            if self.pending_sync.len() > 600 {
                let extra = self.pending_sync.len() - 600;
                self.pending_sync.drain(..extra);
            }
            let arrived = Instant::now();
            self.snapshots += 1;
            // (A tick offered again, while paused, is no new arrival: it
            // cost no tick, and motion goes on from when it first came.)
            if self.arrivals.back().is_none_or(|&(_, tick)| tick != snap.tick) {
                self.tick_ms = if self.tick_ms == 0.0 { snap.tick_ms } else { self.tick_ms * 0.9 + snap.tick_ms * 0.1 };
                self.arrivals.push_back((arrived, snap.tick));
            }
            // The props stay in the snapshot too: the heads' scenes keep
            // their own copies from it.
            rts_core_engine::engine::snapshot::apply_props(&mut self.props, &snap);
            drop(_s);
            match &snap.fog {
                Some(crate::engine::snapshot::FogUpdate::Off) => self.fog_on = false,
                Some(crate::engine::snapshot::FogUpdate::Grid { .. }) => self.fog_on = true,
                None => {}
            }
            // (Past a mesh's last LOD cutoff a view shows its icon alone.)
            for (i, mesh) in &snap.new_meshes {
                let i = *i as usize;
                if self.mesh_cutoffs.len() <= i {
                    self.mesh_cutoffs.resize(i + 1, f32::MAX);
                }
                self.mesh_cutoffs[i] = mesh.lods.last().map_or(f32::MAX, |l| l.0);
            }
            let delta = SceneDelta {
                arrived,
                vfs: snap.vfs.take(),
                clips: std::mem::take(&mut snap.new_clips),
                meshes: std::mem::take(&mut snap.new_meshes),
                effect_assets: std::mem::take(&mut snap.new_effect_assets),
                effect_sources: std::mem::take(&mut snap.new_effect_sources),
                terrain: snap.terrain.take(),
                fog: snap.fog.take(),
                splats,
                decals: snap.decals.take(),
                new_session: snap.new_session,
                snapshot: Arc::new(snap),
            };
            // Replacing drops the snapshot before the previous one (once the
            // GPU side has let go of it too).
            self.previous = self.latest.replace(delta.snapshot.clone());
            if delta.new_session || delta.snapshot.resync {
                self.scene_waits = false;
            }
            if !self.scene_waits {
                out.push(delta);
            }
        }
        self.alpha = self.fixed_blend.unwrap_or_else(|| self.blend());
        out
    }

    /// Head `head`'s frame input from the world's side (cameras, its
    /// views, the sim's tables, army colours); the caller adds the
    /// interface's (cursor, selection, ghosts, overlays, settings).
    pub fn fill_input(&self, head: usize, input: &mut FrameInput) {
        input.cameras.clone_from(&self.cameras);
        input.views.clear();
        input.views.extend_from_slice(self.head_views(head));
        input.army_rgb = self.army_rgb.clone();
        input.army_ramp = self.army_ramp.clone();
        input.blueprints = self.blueprints.clone();
        input.blueprint_icons = self.blueprint_icons.clone();
        input.blueprint_contacts = self.blueprint_contacts.clone();
        input.blueprint_icon_zoom = self.blueprint_icon_zoom.clone();
        input.blueprint_icon_layer = self.blueprint_icon_layer.clone();
        input.blueprint_meshes = self.blueprint_meshes.clone();
        input.blueprint_selection = self.blueprint_selection.clone();
        input.blueprint_skirts = self.blueprint_skirts.clone();
        input.blueprint_ranges = self.blueprint_ranges.clone();
        input.blueprint_assist_range = self.blueprint_assist_range.clone();
        input.deposits = self.deposits.clone();
        input.overlays.lifebars = self.blueprint_lifebars.clone();
        input.overlays.alliances = self.alliances.clone();
        input.overlays.projectile_icons = self.projectile_icons.clone();
    }

    /// How far the frame being drawn is between the last two snapshots
    /// (0..1), as the scene blends its entities (`Scene::prepare_begin`):
    /// the time since the latest arrived over the measured interval between
    /// snapshots.
    pub fn blend(&self) -> f32 {
        let Some(&(arrived, _)) = self.arrivals.back() else { return 1.0 };
        let interval = match (self.arrivals.front(), self.arrivals.back()) {
            (Some(a), Some(b)) if b.1 > a.1 => b.0.duration_since(a.0).as_secs_f32() / (b.1 - a.1) as f32,
            _ => 0.1,
        };
        (arrived.elapsed().as_secs_f32() / interval.max(1e-3)).clamp(0.0, 1.0)
    }

    /// Where entity `id` is drawn this frame: between its place in the
    /// last two snapshots ([`blend`](Self::blend)), not at the latest tick's
    /// (a camera following it from tick positions moves in steps while the
    /// entity glides: a jitter on anything fast).
    pub fn drawn_position(&self, id: u32) -> Option<[f32; 3]> {
        self.entity(id).map(|e| e.position)
    }

    /// Sim ticks per second over the last second (10 = real time).
    pub fn tick_rate(&mut self) -> f32 {
        let now = Instant::now();
        while self.arrivals.front().is_some_and(|(t, _)| now.duration_since(*t).as_secs_f32() > 1.0) {
            self.arrivals.pop_front();
        }
        match (self.arrivals.front(), self.arrivals.back()) {
            (Some(a), Some(b)) if b.1 > a.1 => (b.1 - a.1) as f32 / now.duration_since(a.0).as_secs_f32().max(1e-3),
            _ => 0.0,
        }
    }

    /// The game's file system, once the first snapshot brought it.
    pub fn models_vfs(&self) -> Option<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>> {
        self.vfs.clone()
    }

    /// Live effects in the latest snapshot.
    pub fn effect_count(&self) -> usize {
        self.latest.as_ref().map_or(0, |s| s.effects.len())
    }

    /// Debug extras of the latest snapshot.
    pub fn debug(&self) -> Option<&crate::engine::snapshot::DebugData> {
        self.latest.as_ref().map(|s| &s.debug)
    }

    /// The interface's data of the units `ids` (sorted) that are interface
    /// units now, with their details when the snapshot carries them
    /// (`UiWorld::interface_units`).
    pub fn interface_units(&self, ids: &[u32]) -> Vec<rts_core_engine::ui::UnitInfo> {
        self.ui_world().interface_units(ids)
    }

    /// The local commands the latest snapshot covers
    /// (`Snapshot::local_acked`).
    pub fn orders_acked(&self) -> u64 {
        self.latest.as_ref().map_or(0, |s| s.local_acked)
    }

    /// Sets the interface's team colours (`None`: the mode is off).
    pub fn set_team_colors(&mut self, colors: Option<Vec<u32>>) {
        self.team_colors = colors;
        self.rebuild_army_rgb();
    }

    /// The colour each army is drawn in: the team colour while the mode is
    /// on and has one for it, else the session's, else our palette's.
    fn rebuild_army_rgb(&mut self) {
        use crate::engine::api::colors::{fallback_army_color, rgb};
        let display = self.army_display.as_deref().map_or(&[][..], |d| d.as_slice());
        let n = display.iter().map(|d| d.army).max().unwrap_or(0);
        let mut out: Vec<[f32; 3]> = (1..=n).map(|a| rgb(fallback_army_color(a))).collect();
        for d in display {
            if let Some(slot) = d.army.checked_sub(1).and_then(|i| out.get_mut(i as usize)) {
                *slot = rgb(d.color);
            }
        }
        if let Some(team) = &self.team_colors {
            for (slot, &c) in out.iter_mut().zip(team) {
                *slot = rgb(c);
            }
        }
        self.army_rgb = Arc::new(out);
        let mut ramp = vec![u32::MAX; n as usize];
        for d in display {
            if let Some(slot) = d.army.checked_sub(1).and_then(|i| ramp.get_mut(i as usize)) {
                *slot = d.ramp_band.unwrap_or(u32::MAX);
            }
        }
        self.army_ramp = Arc::new(ramp);
    }

    /// The unit, structure or prop under window pixel (px, py): the nearest
    /// box the ray of the view's camera there hits (props last), in last
    /// frame's interpolated positions. Other entities (shield bubbles, the
    /// script entities FAF hangs on units for effects and beams) don't take
    /// clicks: they'd sit in front of the unit. Nor do `UNSELECTABLE`
    /// units (FAF's Cybran build bots, hovering over what they build): the
    /// interface's unit panel can't show them (no `StrategicIconName`).
    pub fn pick(&self, px: f32, py: f32) -> Option<u32> {
        // A strategic icon covers its unit: the topmost under the point.
        let selectable = |id: &u32| self.entity(*id).is_some_and(|e| !self.unselectable(&e));

        let icon = self.icons_at(px, py).into_iter().find(selectable);
        // Over the minimap: its icon under the point, never the world under it.
        if icon.is_some() || self.minimap_under(px, py).is_some() {
            return icon;
        }
        let (view, cam) = self.view_at(px, py)?;
        let view_proj = cam.view_proj();
        if let Some((at, tick, vp, hit)) = self.pick_cache.get()
            && at == [px, py] && tick == self.tick && vp == view_proj {
            return hit;
        }
        let [lx, ly] = view.local(px, py);
        let hit = self.pick_boxes(lx, ly, view.size(), view_proj);
        self.pick_cache.set(Some(([px, py], self.tick, view_proj, hit)));
        hit
    }

    /// The strategic icons the player's icon mods choose, for this and every
    /// later blueprint table.
    pub fn set_mod_icons(&mut self, icons: std::collections::BTreeMap<String, String>) {
        self.mod_icons = icons;
        self.apply_mod_icons();
    }

    fn apply_mod_icons(&mut self) {
        self.blueprint_icons = match (&self.sim_icons, &self.blueprints) {
            (Some(own), Some(ids)) if !self.mod_icons.is_empty() => {
                Some(Arc::new(own.iter().enumerate().map(|(i, name)| ids.get(i).and_then(|id| self.mod_icons.get(id)).unwrap_or(name).clone()).collect()))
            }
            (own, _) => own.clone(),
        };
    }

    /// Blueprint `bp`'s icon sizes (resting, selected, its contact
    /// shape's resting; a width of 0: no icon), read once.
    fn icon_sizes(&self, bp: u32) -> [(u32, u32); 3] {
        const NONE: [(u32, u32); 3] = [(0, 0); 3];
        let Some(names) = self.blueprint_icons.as_ref() else { return NONE };
        let layers = self.blueprint_icon_layer.as_ref();
        let mut sizes = self.icon_sizes.borrow_mut();
        let tables = (Arc::as_ptr(names) as usize, layers.map_or(0, |l| Arc::as_ptr(l) as usize));
        if sizes.tables != tables {
            sizes.tables = tables;
            sizes.by_blueprint.clear();
            sizes.by_blueprint.resize(names.len(), None);
        }
        match sizes.by_blueprint.get(bp as usize) {
            Some(Some(s)) => *s,
            Some(None) => {
                let s = match names.get(bp as usize).filter(|n| !n.is_empty()) {
                    Some(name) => {
                        let own = self.blueprint_contacts.as_ref().and_then(|n| n.get(bp as usize)).unwrap_or(name);
                        let air = layers.and_then(|l| l.get(bp as usize)).copied() == Some(super::overlays::AIR_LAYER);
                        let full = super::overlays::icon_info_of(&mut sizes.info, self.vfs.as_ref(), name).sizes;
                        let contact = super::overlays::icon_info_of(&mut sizes.info, self.vfs.as_ref(), super::overlays::unidentified_icon(own, air)).sizes;
                        [full[0], full[2], contact[0]]
                    }
                    None => NONE,
                };
                sizes.by_blueprint[bp as usize] = Some(s);
                s
            }
            None => NONE,
        }
    }

    /// The units whose strategic icon is under window pixel (px, py) of the
    /// cursor's head, topmost first: on the minimap when the point is over
    /// it, else in the world view there. Worked out on demand from the
    /// entities as this frame draws them ([`Self::entity`]), by the rule the
    /// GPU lists a view's icons with (`overlays::icon_shown`, `table.wesl`):
    /// the drawn tick's cell grid gives the entities near the point's ray,
    /// so a pick looks at a few cells' entities, not at every icon on the
    /// map. Kept per point and frame.
    pub fn icons_at(&self, px: f32, py: f32) -> Vec<u32> {
        use super::overlays::{clip_quad, icon_half_size, icon_shown, pixel_rect, IconView};
        let grid = &self.frame.grid;
        let key = ([px, py], self.tick, self.alpha.to_bits(), self.frames);
        if let Some((at, tick, alpha, of, hits)) = &*self.icons_cache.borrow()
            && (*at, *tick, *alpha, *of) == key {
            return hits.clone();
        }
        let gridded = self.frame.grid_of.as_ref().map_or(&[][..], |s| s.entities.as_slice());
        let rules = &self.icon_rules;
        // An icon's centre is at most this many pixels from a point in it.
        let reach = 40.0 * rules.ui_scale * rules.icon_scale;
        let mut hits: Vec<(u8, u32)> = Vec::new();
        let names = self.blueprint_icons.as_deref();
        let mut test = |index: u32, view: &IconView, clip: [f32; 4], project: &dyn Fn(Vec3) -> Option<[f32; 2]>| {
            let Some(e) = gridded.get(index as usize).and_then(|e| self.entity(e.id)) else { return };
            let e = &e;
            let named = names.and_then(|n| n.get(e.blueprint as usize)).is_some_and(|n| !n.is_empty());
            let layer = self.blueprint_icon_layer.as_ref().and_then(|l| l.get(e.blueprint as usize)).copied().unwrap_or(0);
            let fade = self.blueprint_icon_zoom.as_ref().and_then(|z| z.get(e.blueprint as usize)).copied();
            let cutoff = if rules.force_lod { f32::MAX } else { self.mesh_cutoffs.get(e.mesh as usize).copied().unwrap_or(f32::MAX) };
            let selected = rules.selection.binary_search(&e.id).is_ok();
            let Some(shown) = icon_shown(e, named, layer, fade, cutoff, view, selected) else { return };
            let sizes = self.icon_sizes(e.blueprint);
            let Some([x, y]) = project(Vec3::from_array(e.position)) else { return };
            let rect = match (shown.contact, view.lod.is_some()) {
                // A world view: the resting icon's rectangle.
                (contact, true) => {
                    let (hw, hh) = icon_half_size(sizes[if contact { 2 } else { 0 }], rules.icon_scale, rules.ui_scale);
                    [x - hw, y - hh, x + hw, y + hh]
                }
                // The minimap: as drawn (the selected state's is bigger).
                (contact, false) => {
                    let (hw, hh) = icon_half_size(sizes[if contact { 2 } else if selected { 1 } else { 0 }], rules.icon_scale, rules.ui_scale);
                    pixel_rect(x, y, hw, hh)
                }
            };
            if let Some((r, _)) = clip_quad(rect, clip).filter(|_| rect[2] > rect[0])
                && px >= r[0] && px < r[2] && py >= r[1] && py < r[3] {
                hits.push((shown.layer, e.id));
            }
        };
        if let Some(m) = self.minimap_under(px, py) {
            let view = IconView { zoom: m.camera.zoom, lod: None, always: false };
            let size = [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]];
            let [x, z] = m.camera.to_world(m.rect, [px, py]);
            let r = reach / m.camera.scale(size).max(1e-6);
            let (camera, rect) = (m.camera, m.rect);
            grid.visit([x - r, z - r], [x + r, z + r], |i| test(i, &view, rect, &|p| Some(camera.to_screen(rect, [p.x, p.z]))));
        } else if let Some((v, cam)) = self.view_at(px, py) {
            let view = IconView { zoom: cam.zoom, lod: Some(super::scene::CamView::of(cam).lod_plane()), always: rules.always };
            let projector = v.projector(cam);
            // Where the cursor's ray, and one `reach` pixels off it, pass
            // through the heights entities stand at: the icons under the
            // cursor belong to entities in the rectangle around that.
            let (lo, hi) = (grid.heights[0] - 1.0, grid.heights[1] + 1.0);
            let span = |x: f32, y: f32| {
                let (o, d) = Self::ray(v, cam, x, y);
                let at = |h: f32| if d.y.abs() > 1e-5 { o + d * ((h - o.y) / d.y).max(0.0) } else { o + d * 1e5 };
                [at(lo), at(hi)]
            };
            let (centre, off) = (span(px, py), span(px + reach, py + reach));
            let r = (0..2).map(|k| (off[k] - centre[k]).length()).fold(0.0, f32::max);
            let min = centre[0].min(centre[1]) - Vec3::splat(r);
            let max = centre[0].max(centre[1]) + Vec3::splat(r);
            let clip = v.rect;
            grid.visit([min.x, min.z], [max.x, max.z], |i| test(i, &view, clip, &|p| projector.project(p)));
        }
        hits.sort_unstable_by(|a, b| b.cmp(a));
        hits.dedup();
        let hits: Vec<u32> = hits.into_iter().map(|(_, id)| id).collect();
        *self.icons_cache.borrow_mut() = Some((key.0, key.1, key.2, key.3, hits.clone()));
        hits
    }

    /// The formation preview's ghosts and icons (`formation_preview`) for
    /// `slots` (unit, world x, z) facing `facing`: each live unit at its
    /// slot as its ghost where the main view (the first) draws its mesh,
    /// and in each of the main window's views as its `_over` strategic icon
    /// where its mesh there is past its last LOD cutoff.
    pub fn formation_marks(&self, slots: &[(u32, [f32; 2])], facing: i32) -> (Vec<super::formation_preview::FormationGhost>, Vec<super::ui::IconQuad>) {
        use super::formation_preview::{iconic, slot_icon, slot_position, FormationGhost};
        let rules = &self.icon_rules;
        let views: Vec<_> = self.head_views(0).iter().filter_map(|v| self.cameras.get(&v.camera).map(|cam| (v, v.projector(cam), super::scene::CamView::of(cam).lod_plane()))).collect();
        let (mut ghosts, mut icons) = (Vec::with_capacity(slots.len()), Vec::new());
        for &(id, [x, z]) in slots {
            let Some(e) = self.entity(id) else { continue };
            let elevation = self.blueprint_elevation.as_ref().and_then(|t| t.get(e.blueprint as usize)).copied().unwrap_or(0.0);
            let at = slot_position(x, z, self.surface_at(x, z), 2.0 * e.half[1], elevation);
            let cutoff = if rules.force_lod { f32::MAX } else { self.mesh_cutoffs.get(e.mesh as usize).copied().unwrap_or(f32::MAX) };
            if views.first().is_none_or(|(_, _, lod)| !iconic(lod, at, cutoff)) {
                ghosts.push(FormationGhost { blueprint: e.blueprint, position: at, facing });
            }
            let mut icon = None;
            for (v, projector, _) in views.iter().filter(|(_, _, lod)| iconic(lod, at, cutoff)) {
                // (Looked up once a unit, and only when a view wants it.)
                let Some((texture, size)) = icon.get_or_insert_with(|| self.over_icon(e.blueprint)).clone() else { break };
                let color = e.army.checked_sub(1).and_then(|a| self.army_rgb.get(a as usize)).copied().unwrap_or([1.0; 3]);
                if let Some(q) = projector.project(at).and_then(|c| slot_icon(c, size, rules.icon_scale, rules.ui_scale, v.rect, &texture, color)) {
                    icons.push(q);
                }
            }
        }
        (ghosts, icons)
    }

    /// Blueprint `bp`'s hovered strategic icon: its `_over` texture and
    /// that texture's size (none without an icon name or the file).
    fn over_icon(&self, bp: u32) -> Option<(Arc<str>, (u32, u32))> {
        let name = self.blueprint_icons.as_ref()?.get(bp as usize).filter(|n| !n.is_empty())?;
        let mut sizes = self.icon_sizes.borrow_mut();
        let info = super::overlays::icon_info_of(&mut sizes.info, self.vfs.as_ref(), name);
        (info.sizes[1] != (0, 0)).then(|| (info.paths[1].clone(), info.sizes[1]))
    }

    /// The unit whose strategic icon is under window pixel (px, py) in a
    /// world view (it draws its `_over` state); none over the minimap,
    /// whose icons have no such state.
    pub fn icon_over(&self, px: f32, py: f32) -> Option<u32> {
        if self.minimap_under(px, py).is_some() {
            return None;
        }
        self.icons_at(px, py).first().copied()
    }

    /// Is `e` a unit never picked or drag-selected: one of an
    /// `UNSELECTABLE` blueprint, or one riding a transport (in a carrier, on
    /// air staging), which moho won't pick either (#251; the interface's
    /// `UiWorld::unselectable` agrees).
    pub fn unselectable(&self, e: &EntityView) -> bool {
        e.kind != ViewKind::Prop && (e.attached || self.blueprint_unselectable.as_ref().and_then(|u| u.get(e.blueprint as usize)).copied().unwrap_or(false))
    }

    /// Moho's click pick (`render::selection_box`): of the units whose
    /// click box (their mesh's, trimmed and scaled by the blueprint) the
    /// camera ray through (px, py) enters, the one whose position projects
    /// nearest (px, py); props (their collision boxes) only when no unit is
    /// hit. Boxes are at least 0.6 each side across, so small units stay
    /// clickable. Moho tests a pick volume a few pixels across, not a ray;
    /// its size isn't documented (FA-Binary-Patches, FAF), so ours pads
    /// each unit's box by [`PICK_SLACK_PX`] screen pixels at its distance
    /// (a click just off a moving bomber still finds it, not the tree
    /// under it). Props get no slack.
    fn pick_boxes(&self, px: f32, py: f32, screen: [f32; 2], view_proj: Mat4) -> Option<u32> {
        use super::selection_box::{pick_box, ray_enters, unit_box};
        let inv = view_proj.inverse();
        let ndc = glam::Vec2::new(px / screen[0] * 2.0 - 1.0, 1.0 - py / screen[1] * 2.0);
        let near = inv.project_point3(ndc.extend(0.0));
        let far = inv.project_point3(ndc.extend(1.0));
        let dir = (far - near).normalize();
        let picks = self.blueprint_pick.as_deref();
        let mut best: Option<(bool, f32, u32)> = None;
        // The latest snapshot's entities with their last-tick views (blended
        // as drawn), then the props it doesn't carry (a posed prop is in
        // both: the snapshot's view).
        let latest = self.latest_entities();
        let previous = self.previous.as_ref().map_or(&[][..], |p| p.entities.as_slice());
        let mut j = 0;
        let props = self.props.values().filter(|p| {
            while j < latest.len() && latest[j].id < p.id {
                j += 1;
            }
            latest.get(j).is_none_or(|e| e.id != p.id)
        });
        let alpha = self.alpha;
        for (e, before) in rts_core_engine::engine::snapshot::paired(latest, previous).chain(props.map(|p| (p, None))) {
            // A unit being built in a factory isn't picked: the click goes
            // through to the factory around it.
            if !matches!(e.kind, ViewKind::Unit | ViewKind::Structure | ViewKind::Prop) || e.half == [0.0; 3] || e.in_builder || self.unselectable(e) {
                continue;
            }
            let prop = e.kind == ViewKind::Prop;
            // Where it is drawn (its rotation only for those near the ray).
            let position = before.map_or(e.position, |p| [0, 1, 2].map(|k| p.position[k] + (e.position[k] - p.position[k]) * alpha));
            let bounds = if prop { None } else { self.mesh_bounds.get(e.mesh as usize).copied().flatten() };
            // Off the ray by more than everything it can reach from its
            // position (padded): no hit (most entities, before the box is
            // worked out).
            // (Props: their whole collision box.)
            let pick = if prop { [0.0, 0.0, 1.0, 1.0, 1.0] } else { picks.and_then(|p| p.get(e.blueprint as usize).copied()).unwrap_or([0.0, 0.5, 1.0, 1.0, 1.0]) };
            let widen = pick[2].abs().max(pick[4].abs()).max(1.0);
            let reach = match bounds {
                Some(_) => self.mesh_reach[e.mesh as usize] * e.scale[0].abs().max(e.scale[1].abs()).max(e.scale[2].abs()),
                None => Vec3::from_array(e.center).length() + Vec3::from_array(e.half).length(),
            } * widen + 0.9;
            // A screen pixel's size at its distance, for the slack.
            let slack = if prop {
                0.0
            } else {
                let clip = view_proj * Vec3::from_array(position).extend(1.0);
                if clip.w <= 0.0 {
                    continue;
                }
                let ndc = clip.truncate() / clip.w;
                let a = inv.project_point3(ndc);
                let b = inv.project_point3(ndc + Vec3::new(2.0 / screen[0].max(1.0), 0.0, 0.0));
                (b - a).length() * PICK_SLACK_PX
            };
            let reach = reach + slack;
            let to_origin = Vec3::from_array(position) - near;
            let along = to_origin.dot(dir);
            if (to_origin - dir * along).length_squared() > reach * reach {
                continue;
            }
            let e = &e.blended(before, None, alpha);
            let b = unit_box(e.position, e.rotation, e.scale, e.center, e.half, bounds);

            let (mut min, mut max) = pick_box(&b, pick);
            for k in [0, 2] {
                let c = (min[k] + max[k]) * 0.5;
                let h = ((max[k] - min[k]) * 0.5).max(0.6);
                (min[k], max[k]) = (c - h, c + h);
            }
            for k in 0..3 {
                (min[k], max[k]) = (min[k] - slack, max[k] + slack);
            }
            if ray_enters(near, dir, min, max).is_none() {
                continue;
            }
            let clip = view_proj * Vec3::from_array(e.position).extend(1.0);
            if clip.w <= 0.0 {
                continue;
            }
            let (sx, sy) = ((clip.x / clip.w + 1.0) * 0.5 * screen[0], (1.0 - clip.y / clip.w) * 0.5 * screen[1]);
            let key = (prop, (sx - px).powi(2) + (sy - py).powi(2), e.id);
            if best.is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
                best = Some(key);
            }
        }
        best.map(|b| b.2)
    }

    /// The ray through window pixel (px, py) of `view`'s camera `cam`:
    /// origin and direction.
    fn ray(view: &View, cam: &Camera, px: f32, py: f32) -> (Vec3, Vec3) {
        let inv = cam.view_proj().inverse();
        let ([x, y], [w, h]) = (view.local(px, py), view.size());
        let ndc = glam::Vec2::new(x / w * 2.0 - 1.0, 1.0 - y / h * 2.0);
        let near = inv.project_point3(ndc.extend(0.0));
        let far = inv.project_point3(ndc.extend(1.0));
        (near, (far - near).normalize())
    }

    /// Where the ray through window pixel (px, py) of `view` meets the level
    /// plane at height `y` (none if it points away from it).
    pub fn plane_through(view: &View, cam: &Camera, px: f32, py: f32, y: f32) -> Option<Vec3> {
        let (o, d) = Self::ray(view, cam, px, py);
        let t = (y - o.y) / d.y;
        (d.y.abs() > 1e-6 && t > 0.0).then(|| o + d * t)
    }

    /// Where the ray through window pixel (px, py) of the camera of the
    /// view there meets the terrain (clamped to the map).
    pub fn ground_at(&self, px: f32, py: f32) -> Option<Vec3> {
        if let Some(m) = self.minimap_under(px, py) {
            let [x, z] = m.ground(px, py);
            return Some(Vec3::new(x, self.surface_at(x, z), z));
        }
        let (view, cam) = self.view_at(px, py)?;
        self.ground_through(view, cam, px, py)
    }

    /// Where the ray through window pixel (px, py) of `view`'s camera `cam`
    /// meets the terrain (clamped to the map): march to the first sample
    /// below ground, then bisect.
    pub fn ground_through(&self, view: &View, cam: &Camera, px: f32, py: f32) -> Option<Vec3> {
        let (o, d) = Self::ray(view, cam, px, py);
        let (w, h) = self.map_size?;
        let step = (cam.eye_distance() / 300.0).max(0.25);
        // The ground under the cursor, or the water's surface over it
        // (clicks on water mean the surface, as moho's mouse world position).
        let below = |t: f32| {
            let p = o + d * t;
            p.y <= self.surface_at(p.x, p.z)
        };
        let max_t = cam.eye_distance() * 6.0 + 1000.0;
        let mut t = 0.0;
        while t < max_t && !below(t) {
            t += step;
        }
        if t >= max_t {
            // Ray misses the ground (looking at the sky): use the height of
            // the camera's look-at point.
            if d.y.abs() < 1e-6 {
                return None;
            }
            t = (cam.target.y - o.y) / d.y;
            if t < 0.0 {
                return None;
            }
        } else {
            let (mut lo, mut hi) = ((t - step).max(0.0), t);
            for _ in 0..12 {
                let mid = 0.5 * (lo + hi);
                if below(mid) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            t = hi;
        }
        let p = o + d * t;
        let (x, z) = (p.x.clamp(0.0, w), p.z.clamp(0.0, h));
        Some(Vec3::new(x, self.surface_at(x, z), z))
    }

    /// The surface a camera's look-at point rests on at (x, z): the terrain
    /// (bilinear) or the water where that is higher. A camera sent to a
    /// ground point looks at it with this height, so resting it along the
    /// view line (`Camera::rest_on`) leaves it there.
    pub fn look_at_height(&self, x: f32, z: f32) -> f32 {
        self.terrain_view.as_ref().map_or(0.0, |t| super::terrain::surface_height(t, x, z))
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

    /// Terrain height at (x, z) from the snapshot heightfield (nearest sample).
    pub fn height_at(&self, x: f32, z: f32) -> f32 {
        let Some(t) = &self.terrain_view else { return 0.0 };
        let xi = (x.max(0.0) as u32).min(t.width);
        let zi = (z.max(0.0) as u32).min(t.height);
        t.heights[(zi * (t.width + 1) + xi) as usize]
    }
}


#[cfg(test)]
mod pick_timing {
    /// Times `pick_boxes` over 48k units (a zoomed-out 63-army battle):
    /// `cargo test --release --bin rts-core-engine pick_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn pick_over_48k_units() {
        use crate::engine::snapshot::{EntityView, Sighting, ViewKind};
        use glam::Vec3;
        let mut w = super::World::new(1920, 1080);
        let units: Vec<EntityView> = (0..48_000u32)
            .map(|i| EntityView { id: i + 1, kind: ViewKind::Unit, army: 1, position: [(i % 220) as f32 * 4.0, 20.0, (i / 220) as f32 * 4.0], rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0, 0.5, 0.0], half: [0.5, 0.5, 0.7], health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, work: 0.0, shield: -1.0, fuel: -1.0, blueprint: 0, mesh: i % 50, scale: [0.1; 3], pose_start: 0, pose_len: 0, sighting: Sighting::Seen, in_builder: false, attached: false, scroll: [0.0; 4], order_flags: 0 })
            .collect();
        w.set_entities(units);
        w.add_mesh_bounds(&(0..50).map(|m| (m, [-5.0, 0.0, -7.0, 5.0, 8.0, 7.0])).collect::<Vec<_>>());
        let view_proj = glam::camera::rh::proj::directx::perspective(0.8, 16.0 / 9.0, 1.0, 2000.0) * glam::camera::rh::view::look_at_mat4(Vec3::new(440.0, 600.0, 0.0), Vec3::new(440.0, 20.0, 400.0), Vec3::Y);
        let mut best = std::time::Duration::MAX;
        for k in 0..50 {
            let t = std::time::Instant::now();
            std::hint::black_box(w.pick_boxes(900.0 + k as f32, 500.0, [1920.0, 1080.0], view_proj));
            best = best.min(t.elapsed());
        }
        eprintln!("pick over 48k: {best:?}");
    }}

#[cfg(test)]
mod icon_mod_tests {
    /// An icon mod changes the icon shown, whether it is known before or
    /// after the sim's names, and not the sim's own names.
    #[test]
    fn an_icon_mod_changes_the_icon_shown() {
        use std::sync::Arc;
        let mods = || std::collections::BTreeMap::from([("ueb2305".to_string(), "mod/icon_nuke".to_string())]);
        let sim = vec!["icon_land1_directfire".to_string(), "icon_structure2_missile".to_string()];
        let mut w = super::World::new(64, 64);
        w.set_mod_icons(mods());
        assert!(w.blueprint_icons.is_none());
        w.blueprints = Some(Arc::new(vec!["uel0201".into(), "ueb2305".into()]));
        w.sim_icons = Some(Arc::new(sim.clone()));
        w.apply_mod_icons();
        assert_eq!(**w.blueprint_icons.as_ref().unwrap(), ["icon_land1_directfire", "mod/icon_nuke"]);
        assert_eq!(**w.sim_icons.as_ref().unwrap(), sim);
        w.set_mod_icons(Default::default());
        assert_eq!(**w.blueprint_icons.as_ref().unwrap(), sim);
        w.set_mod_icons(mods());
        assert_eq!(w.blueprint_icons.as_ref().unwrap()[1], "mod/icon_nuke");
    }
}
