//! Render-state tests: a real engine feeds snapshots to a real `Scene` on a
//! windowless GPU device, and the tests assert on what the renderer works
//! out, not on pixels: turret barrels face their targets, effects sit on the
//! posed bones, every model and texture loads (no boxes left), map textures
//! load. GPU-independent results, so they hold on any platform; image
//! comparisons are a later layer.
//!
//! Skips without a GPU adapter; fails without FAF's Lua or the game
//! install unless `RTS_SKIP_DATA_TESTS=1`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glam::Vec3;

use crate::engine::snapshot::Snapshot;
use rts_core_engine::engine;

use super::scene::Scene;

/// Whether a test in this run has had a GPU device. Until one has, a test
/// that gets none skips (no GPU, as in CI, or one that can't run them).
/// After, the GPU demonstrably works, so getting none is a failure (out of
/// memory, with many tests at once), not a skip that reads as a pass.
static HAD_DEVICE: AtomicBool = AtomicBool::new(false);

/// A windowless device for a test, with [`GpuErrors`] watching it; `None`
/// (skip, saying why) without a GPU.
fn device() -> Option<(wgpu::Device, wgpu::Queue, GpuErrors)> {
    let got = pollster::block_on(async {
        let adapter = rts_core_engine::hardware::windowless_adapter()
            .await
            .map(|(_, adapter)| adapter)?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("render tests"),
                required_features: super::required_features(&adapter),
                required_limits: super::required_limits(&adapter),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("{} gave no device: {e}", adapter.get_info().name))
    });
    let (device, queue) = match got {
        Ok(got) => got,
        Err(why) if HAD_DEVICE.load(Ordering::Relaxed) => panic!("{why}\nanother test in this run had a device{}", memory_hint(true)),
        Err(why) => {
            eprintln!("skipping render tests: {why}");
            return None;
        }
    };
    HAD_DEVICE.store(true, Ordering::Relaxed);
    let errors = GpuErrors::watch(&device);
    Some((device, queue, errors))
}

/// The wgpu errors a test's device hit on rayon's workers. wgpu's own
/// handler panics where the error happens, and on a `rayon::spawn` task
/// (the model and texture loaders) a panic aborts the whole test binary,
/// naming no test: on a GPU without the memory for every test at once, the
/// loaders run out of it. So an error there is kept, and the test fails
/// with it at its next frame or at its end, with the worker's backtrace
/// when `RUST_BACKTRACE` asks for one. On any other thread it panics as
/// wgpu's handler does.
struct GpuErrors(Arc<Mutex<Vec<KeptError>>>);

struct KeptError {
    out_of_memory: bool,
    message: String,
    backtrace: std::backtrace::Backtrace,
}

/// What a failure adds when it ran out of GPU memory.
fn memory_hint(out_of_memory: bool) -> &'static str {
    if out_of_memory { "\nthe GPU ran out of memory: a smaller GPU test budget runs fewer at once (`RTS_TEST_GPU_SLOTS=2 cargo test --bin rts-core-engine`, docs/guides/testing.md \"GPU memory cap\")" } else { "" }
}

impl GpuErrors {
    fn watch(device: &wgpu::Device) -> Self {
        let errors = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&errors);
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            let out_of_memory = matches!(e, wgpu::Error::OutOfMemory { .. });
            if rayon::current_thread_index().is_none() {
                panic!("wgpu error: {e}{}", memory_hint(out_of_memory));
            }
            let error = KeptError { out_of_memory, message: e.to_string(), backtrace: std::backtrace::Backtrace::capture() };
            kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(error);
        }));
        Self(errors)
    }

    /// Fails the test with the errors kept since the last check.
    fn check(&self) {
        let errors = std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let Some(first) = errors.first() else { return };
        let count = if errors.len() > 1 { format!(" ({} in all)", errors.len()) } else { String::new() };
        let hint = memory_hint(errors.iter().any(|e| e.out_of_memory));
        let backtrace = match first.backtrace.status() {
            std::backtrace::BacktraceStatus::Captured => format!("\nworker backtrace:\n{}", first.backtrace),
            _ => String::new(),
        };
        panic!("wgpu error on a worker thread{count}: {}{hint}{backtrace}", first.message.trim_end());
    }
}

impl Drop for GpuErrors {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.check();
        }
    }
}

/// The render tests' Texture Detail (`ren_MipSkipLevels`): the lowest, 4
/// mips left out of every model and map texture, so a harness takes a
/// fraction of the GPU memory ([`Harness::full_detail`] for whole ones).
const TEST_MIP_SKIP: u32 = 4;

struct Harness {
    engine: engine::Engine,
    scene: Scene,
    /// The main thread's side (snapshots, cameras, picking) and what it
    /// hands the scene each frame.
    world: super::world::World,
    input: super::world::FrameInput,
    settings: super::world::RenderSettings,
    rx: std::sync::mpsc::Receiver<Snapshot>,
    /// The renderer's requests to the sim (inspector, placement queries).
    request: crate::engine::snapshot::SharedDebugRequest,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// After the rest, so it checks once they have dropped.
    gpu_errors: GpuErrors,
    /// This harness's share of the GPU test memory budget; last, so it's
    /// given back after everything on the device is gone.
    _gpu: super::gpu_budget::Permit<'static>,
}

impl Harness {
    /// An engine running `script` on `map` (default SCMP_009) and a scene fed
    /// by it; `None` (test skipped) without a GPU, or without the data with
    /// `RTS_SKIP_DATA_TESTS=1` (otherwise missing data fails).
    fn new(script: Option<&str>, ai: bool, map: Option<&str>) -> Option<Self> {
        Self::new_costed(script, ai, map, None, super::gpu_budget::HARNESS_MB)
    }

    /// [`Harness::new`] for a test whose GPU memory peaks at several
    /// harnesses' worth ([`super::gpu_budget::HEAVY_HARNESS_MB`]).
    fn heavy(script: Option<&str>, ai: bool, map: Option<&str>) -> Option<Self> {
        Self::new_costed(script, ai, map, None, super::gpu_budget::HEAVY_HARNESS_MB)
    }

    /// [`Harness::new`] mounting maps from `vault` (e.g. `dev/vault`, the
    /// stress maps).
    fn new_in(script: Option<&str>, ai: bool, map: Option<&str>, vault: &std::path::Path) -> Option<Self> {
        Self::new_costed(script, ai, map, Some(vault), super::gpu_budget::HARNESS_MB)
    }

    /// [`Harness::new_in`] charged `gpu_mb` of the GPU test budget, waited
    /// for before the device is made (`gpu_budget.rs`).
    fn new_costed(script: Option<&str>, ai: bool, map: Option<&str>, vault: Option<&std::path::Path>, gpu_mb: u64) -> Option<Self> {
        // Fails without the game data (`RTS_SKIP_DATA_TESTS=1` skips).
        let data = rts_core_engine::test_data::require_game("render tests")?;
        let gpu = super::gpu_budget::acquire(gpu_mb);
        let (device, queue, gpu_errors) = device()?;
        let mut engine = data.engine_with_vault(vault.filter(|v| v.exists()));
        let (sink, rx, request) = crate::engine::snapshot::channel();
        // Tests see everything unless they ask for an army's view (no
        // interface hands one over here).
        request.lock().unwrap().view = crate::engine::snapshot::View::Observer;
        engine.set_snapshot_sink(sink);
        let mut session = engine::session::SessionConfig { script: script.map(String::from), ticks: Some(0), create_initial_units: ai, ai, ai_armies: if map.is_some_and(|m| m.contains("stress")) { 0 } else { 2 }, ..Default::default() };
        if let Some(m) = map {
            session.scenario = m.to_owned();
        }
        engine.start(&session).expect("session");
        let mut scene = Scene::new(&device, &queue, wgpu::TextureFormat::Bgra8Unorm, 640, 480);
        scene.fixed_alpha = Some(1.0);
        scene.record_all_bones = true;
        scene.stage.particles.record_anchors = true;
        // Textures at the lowest detail: a test drawing pixels from them
        // asks for them whole (`full_detail`).
        scene.set_mip_skip(TEST_MIP_SKIP);
        let mut world = super::world::World::new(640, 480);
        // (The scene's blend: the world's lookups draw entities where it does.)
        world.fixed_blend = Some(1.0);
        let settings = super::world::RenderSettings { mip_skip: TEST_MIP_SKIP, ..Default::default() };
        Some(Self { engine, scene, world, input: Default::default(), settings, rx, request, device, queue, gpu_errors, _gpu: gpu })
    }

    /// Textures loaded whole (Texture Detail High), for a test whose
    /// pixels or texture levels need them; before the first frame.
    fn full_detail(mut self) -> Self {
        self.scene.set_mip_skip(0);
        self.settings.mip_skip = 0;
        self
    }

    fn frame(&mut self) {
        for delta in self.world.receive(&self.rx, 4.0 / 3.0) {
            self.scene.apply(&self.device, delta);
        }
        self.sync();
        self.scene.prepare(&self.device, &self.queue);
        self.world.set_frame(self.scene.results());
        let bounds = self.scene.take_new_mesh_bounds();
        self.world.add_mesh_bounds(&bounds);
        self.gpu_errors.check();
    }

    /// Hands the scene the world's cameras, views and tables with the
    /// test's input and settings (as the frame does).
    fn sync(&mut self) {
        self.world.fill_input(0, &mut self.input);
        self.input.settings = self.settings;
        self.scene.set_input(&self.device, self.input.clone());
    }

    /// This frame's range overlay rings for the main camera, with the
    /// test's input handed over first.
    fn range_groups(&mut self) -> Vec<super::ranges::Group> {
        self.sync();
        let camera = *self.world.camera().expect("camera");
        self.scene.range_groups(&camera)
    }

    /// The window is `w` x `h` (scene and world).
    fn resize(&mut self, w: u32, h: u32) {
        self.scene.resize(&self.device, w, h);
        self.world.resize(w, h);
    }

    /// `n` sim ticks, a frame after each.
    fn ticks(&mut self, n: u32) {
        for _ in 0..n {
            self.engine.tick().expect("tick");
            self.frame();
        }
    }

    /// Frames until nothing is loading (models, textures, effects, map).
    fn settle(&mut self) {
        let start = Instant::now();
        loop {
            self.frame();
            if !self.scene.loading() {
                // One more: the last uploads land on the next prepare.
                self.frame();
                if !self.scene.loading() {
                    return;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(60), "assets still loading after 60 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Harness {
    /// An interface renderer wired to the scene's entity table, as the
    /// presenter wires its own (the strategic icons draw in its pass).
    fn icon_renderer(&self) -> super::ui::UiRenderer {
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let mut ui = super::ui::UiRenderer::new(&self.device, format, &super::ui::target_view_formats(format));
        ui.set_vfs(self.world.models_vfs().expect("vfs"));
        ui.set_table_layout(&self.device, self.scene.compute.icon_layout());
        ui
    }

    /// The strategic icons each cull view shows this frame (entity ids in
    /// draw order), read back from the lists the GPU's passes made.
    fn shown_icons(&mut self) -> [Vec<u32>; super::frame_compute::VIEWS] {
        let mut ui = self.icon_renderer();
        self.scene.sync_icons(&self.device, &self.queue, &mut ui);
        self.scene.compute.read_back(&self.device, &self.queue).0
    }
}

impl Harness {
    /// The next session in the same process, as the engine thread runs them
    /// one after another (`main.rs`): a fresh engine on `map` takes over the
    /// renderer's snapshot channel. The scene isn't swapped (the presenter
    /// does that); tests of it read the world only (`world_frames`).
    fn next_session(&mut self, map: &str) {
        let data = rts_core_engine::test_data::require_game("render tests").expect("game data");
        let (sink, _) = self.engine.release_renderer();
        let mut engine = data.engine();
        engine.set_snapshot_sink(sink.expect("the renderer's sink"));
        let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ai_armies: 2, scenario: map.to_owned(), ..Default::default() };
        engine.start(&session).expect("session");
        self.engine = engine;
    }

    /// `n` sim ticks, the world (not the scene) taking each snapshot.
    fn world_frames(&mut self, n: u32) {
        for _ in 0..n {
            self.engine.tick().expect("tick");
            drop(self.world.receive(&self.rx, 4.0 / 3.0));
        }
    }
}

/// Games one after another in one process (lobby, score, front end, the
/// next lobby): the minimap shows each game's own map, not the first's.
#[test]
fn minimap_shows_each_sessions_map() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let mut minimap = super::frame::MinimapPreview::default();
    h.world_frames(2);
    let first = minimap.take_new(&h.world).expect("SCMP_009's preview");
    assert!(minimap.take_new(&h.world).is_none(), "looked for once a session");
    // `close_session`, then the next game on another map.
    minimap.end_session();
    h.next_session("/maps/scmp_019/scmp_019_scenario.lua");
    h.world_frames(2);
    assert_eq!(h.world.session, 2);
    let second = minimap.take_new(&h.world).expect("the second session's preview");
    assert!(second.levels[0] != first.levels[0], "the minimap still shows the first session's map");
}

fn fatboy_id(h: &Harness) -> u32 {
    let world = h.engine.sim_lua().app_data_ref::<crate::engine::sim::entity::EntityWorld>().expect("world");
    world.iter().find(|e| e.cold.blueprint_id == "uel0401" && !e.destroyed).map(|e| e.id).expect("the scenario's Fatboy")
}

/// Every Fatboy turret that is on target has its drawn muzzle (posed bone,
/// as the renderer draws it) pointing at its target, within a few degrees
/// horizontally. Targets sit on the diagonals, off the side turrets' rest
/// facing, so a turret that doesn't turn fails.
#[test]
fn fatboy_turrets_face_their_targets() {
    let Some(mut h) = Harness::new(Some("tests/scenarios/fatboy.lua"), false, None) else { return };
    h.ticks(60);
    h.settle();
    h.ticks(5);
    let fatboy = fatboy_id(&h);
    let lua = h.engine.sim_lua();
    let world = lua.app_data_ref::<crate::engine::sim::entity::EntityWorld>().expect("world");
    let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>().expect("weapons");
    let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>().expect("manipulators");
    let mut checked = 0;
    let mut failures = Vec::new();
    for m in manips.of(fatboy) {
        let crate::engine::sim::manipulator::ManipulatorKind::Aim(a) = &m.kind else { continue };
        let Some(w) = weapons.get(fatboy, a.weapon_index) else { continue };
        let (Some(crate::engine::sim::weapon::WeaponTarget::Entity(t)), true, Some(muzzle)) = (w.target, w.on_target, a.muzzle_bone) else { continue };
        let Some(target) = world.get(t) else { continue };
        let Some(m) = h.scene.bone_world(fatboy, muzzle) else {
            failures.push(format!("{}: muzzle bone {muzzle} not drawn", a.label));
            continue;
        };
        let pos = m.transform_point3(Vec3::ZERO);
        let fwd = m.transform_vector3(Vec3::Z);
        let tp = target.position();
        let to = Vec3::new(tp.x.to_num(), tp.y.to_num(), tp.z.to_num()) - pos;
        let angle = |v: Vec3| v.x.atan2(v.z);
        let mut diff = (angle(fwd) - angle(to)).to_degrees().rem_euclid(360.0);
        if diff > 180.0 {
            diff = 360.0 - diff;
        }
        checked += 1;
        if diff > 10.0 {
            failures.push(format!("{}: drawn muzzle {diff:.1} degrees off its target", a.label));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    assert!(checked >= 4, "only {checked} turrets were on target to check");
}

/// Effects attached to the Fatboy's bones are placed on those bones as drawn
/// (posed), not where the sim's rest pose puts them.
#[test]
fn attached_effects_sit_on_posed_bones() {
    let Some(mut h) = Harness::new(Some("tests/scenarios/fatboy.lua"), false, None) else { return };
    h.ticks(60);
    h.settle();
    h.ticks(3);
    let fatboy = fatboy_id(&h);
    let effects = h.world.latest.as_ref().map_or_else(Vec::new, |s| s.effects.clone());
    let mut checked = 0;
    for e in effects.iter().filter(|e| e.attached && e.entity == fatboy && e.bone != u32::MAX) {
        let Some(&(anchor, _)) = h.scene.stage.particles.anchors.get(&e.id) else { continue };
        let bone = h.scene.bone_world(fatboy, e.bone).expect("effect bone drawn");
        let (_, r, t) = bone.to_scale_rotation_translation();
        let expected = t + r * Vec3::from_array(e.offset);
        assert!(anchor.distance(expected) < 1e-3, "effect {} on bone {}: anchor {anchor} vs posed bone {expected}", e.id, e.bone);
        checked += 1;
    }
    assert!(checked > 0, "no attached Fatboy effects to check");
}

/// A turret's first muzzle flash is drawn on its muzzle as turned. The
/// Percival turns a quarter circle to its target; the six flash emitters
/// of its first shot arrive with the snapshot that shot is in, their
/// blueprints not yet loaded (first use), and are gone a tick later, so
/// they are emitted late: from where they were drawn (the posed muzzle),
/// not from the sim's place for them, which is the rest pose. (Reported:
/// the first shot's flash where the barrel pointed before the turn.)
#[test]
fn first_muzzle_flash_sits_on_the_turned_muzzle() {
    let Some(mut h) = Harness::new(Some("tests/scenarios/percival_first_shot.lua"), false, None) else { return };
    h.ticks(5);
    h.settle();
    // As a game draws: only effect carriers' bones recorded, the frame
    // early in the tick, the camera on the unit (one out of view isn't
    // posed).
    h.scene.record_all_bones = false;
    h.scene.fixed_alpha = Some(0.25);
    {
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(420.0, cam.target.y, 600.0);
        cam.zoom = 60.0;
    }
    let percival = {
        let world = h.engine.sim_lua().app_data_ref::<crate::engine::sim::entity::EntityWorld>().expect("world");
        world.iter().find(|e| e.cold.blueprint_id == "xel0305" && !e.destroyed).map(|e| e.id).expect("the scenario's Percival")
    };
    // (Where the scenario stands it.)
    let centre = Vec3::new(420.0, 0.0, 600.0);
    let mut direct = 0;
    let mut wrong = Vec::new();
    let mut muzzle = None;
    for tick in 0..120 {
        h.engine.tick().expect("tick");
        h.frame();
        std::thread::sleep(Duration::from_millis(5));
        let effects = h.world.latest.as_ref().map_or_else(Vec::new, |s| s.effects.clone());
        for e in effects.iter().filter(|e| e.attached && e.entity == percival && e.bone != u32::MAX) {
            let Some(&(anchor, _)) = h.scene.stage.particles.anchors.get(&e.id) else { continue };
            let Some(bone) = h.scene.bone_world(percival, e.bone) else {
                wrong.push(format!("tick {tick}: effect {} on bone {}: its bones weren't recorded", e.id, e.bone));
                continue;
            };
            let (_, r, t) = bone.to_scale_rotation_translation();
            let expected = t + r * Vec3::from_array(e.offset);
            muzzle = Some(expected);
            if anchor.distance(expected) > 1e-2 {
                wrong.push(format!("tick {tick}: effect {} on bone {}: drawn at {anchor}, its posed bone at {expected}", e.id, e.bone));
            }
            direct += 1;
        }
        if direct >= 6 && tick > 40 {
            break;
        }
    }
    let muzzle = muzzle.expect("the Percival fired");
    // The target is to the east: the turned muzzle is east of the unit, the
    // rest pose's to its south.
    assert!(muzzle.x - centre.x > 0.5, "the muzzle didn't turn east: {muzzle} from {centre}");
    let late: Vec<_> = h.scene.stage.particles.late_placed.iter().filter(|(_, entity, _)| *entity == percival).collect();
    for (id, _, at) in &late {
        if at.distance(muzzle) > 0.4 {
            wrong.push(format!("effect {id} emitted late at {at}: the turned muzzle is at {muzzle}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(direct >= 6, "only {direct} muzzle flash emitters seen");
    eprintln!("first shot: {direct} flash emitters placed, {} emitted late", late.len());
}

/// A normal AI game on SCMP_009: after loading, nothing with a mesh is
/// still a box and no model, map or effect asset failed to load.
#[test]
fn stock_game_assets_all_load() {
    let Some(mut h) = Harness::heavy(None, true, None) else { return };
    h.ticks(400);
    h.settle();
    h.ticks(1);
    let failures = h.scene.asset_failures();
    assert!(failures.is_empty(), "{} assets failed to load:\n{}", failures.len(), failures.join("\n"));
    let unloaded = h.scene.unloaded_meshes();
    assert!(unloaded.is_empty(), "{} meshes on the map never loaded: {:?}", unloaded.len(), &unloaded[..unloaded.len().min(10)]);
    assert!(h.scene.map.is_ready(), "map textures not uploaded");
    // And every level of detail those meshes have (LOD1+ meshes and their
    // textures, or LOD0's where a level has none).
    h.scene.request_all_lods();
    h.settle();
    let failures = h.scene.asset_failures();
    assert!(failures.is_empty(), "{} LOD assets failed to load:
{}", failures.len(), failures.join("
"));
}

/// FAF vault maps (TTerrainXP, Terrain200) load all their map textures.
/// Cached on demand into `<cache_dir>/test-vault/maps/` when absent locally
/// (`RTS_SKIP_DATA_TESTS=1` skips).
#[test]
fn vault_map_textures_load() {
    if rts_core_engine::test_data::require_game_dir("vault map textures").is_none() {
        return;
    }
    let Some(vault) = rts_core_engine::test_data::require_vault_maps("vault map textures") else {
        return;
    };
    for folder in rts_core_engine::test_data::VAULT_MAPS {
        let map = format!("/{}", rts_core_engine::test_data::vault_map_file(folder, "_scenario.lua"));
        let Some(mut h) = Harness::new_in(None, false, Some(&map), &vault) else { return };
        h.ticks(2);
        h.settle();
        assert!(h.scene.map.is_ready(), "{map}: map textures not uploaded");
        let failures: Vec<String> = h.scene.map.failures().to_vec();
        assert!(failures.is_empty(), "{map}:\n{}", failures.join("\n"));
    }
}

/// GPU cost of the sun shadows: the same frame drawn offscreen with
/// shadows on and off, each frame waited for. Measurement, not a check:
/// `cargo test --release --bin rts-core-engine shadow_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn shadow_cost() {
    let Some(mut h) = Harness::new(None, true, None) else { return };
    h.ticks(600);
    h.settle();
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 350.0);
        c.zoom = 60.0;
    }
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width: 1920, height: 1080, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    h.resize(1920, 1080);
    let time = |h: &mut Harness, on: bool| {
        h.settings.shadows = on;
        let mut best = f64::MAX;
        for _ in 0..40 {
            h.frame();
            let start = Instant::now();
            h.queue.submit(h.scene.draw(&h.device, &view, None, None).into_iter().map(|e| e.finish()));
            let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
            best = best.min(start.elapsed().as_secs_f64() * 1000.0);
        }
        best
    };
    let off = time(&mut h, false);
    let on = time(&mut h, true);
    let prep = |h: &mut Harness, on: bool| {
        h.settings.shadows = on;
        (0..40)
            .map(|_| {
                let start = Instant::now();
                h.frame();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .fold(f64::MAX, f64::min)
    };
    let (prep_off, prep_on) = (prep(&mut h, false), prep(&mut h, true));
    eprintln!("prepare (CPU): shadows off {prep_off:.2} ms, on {prep_on:.2} ms");
    eprintln!("frame (draw + GPU) at 1920x1080, {} entities: shadows off {off:.2} ms, on {on:.2} ms (+{:.2} ms); casters per cascade {:?}", h.scene.frame_entities().len(), on - off, h.scene.shadow_caster_counts(&h.device, &h.queue));
}

/// Box select keeps the highest `SelectionPriority` in the box: engineers
/// (and the ACU, 3), a transport (2) and structures (5) are left out of a
/// box with tanks (1); with shift it takes everything, and a box of only
/// engineers selects them.
#[test]
fn box_select_leaves_out_engineers() {
    use super::player::{Event, Mods, PlayerControl};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for i, bp in {'uel0201', 'uel0201', 'uel0105', 'uel0001'} do
                local x, z = 386 + i * 4, 590
                table.insert(ids, tonumber(CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0):GetEntityId()))
            end
            table.insert(ids, tonumber(CreateUnitHPR('ueb1101', 'ARMY_1', 396, GetTerrainHeight(396, 600), 600, 0, 0, 0):GetEntityId()))
            table.insert(ids, tonumber(CreateUnitHPR('uea0107', 'ARMY_1', 404, GetTerrainHeight(404, 600) + 8, 600, 0, 0, 0):GetEntityId()))
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (tanks, mut all) = (vec![ids[0].min(ids[1]), ids[0].max(ids[1])], ids.clone());
    all.sort_unstable();
    h.ticks(3);
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 50.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let mut p = PlayerControl::new(None, Vec::new(), None);
    let (none, shift) = (Mods::default(), Mods { shift: true, ..Mods::default() });
    let drag = |p: &mut PlayerControl, h: &mut Harness, a: (f64, f64), b: (f64, f64), mods: Mods| {
        p.handle(&mut h.world, Event::LeftDown(a.0, a.1), mods, None);
        p.handle(&mut h.world, Event::LeftUp(b.0, b.1), mods, None);
    };
    drag(&mut p, &mut h, (1.0, 1.0), (639.0, 479.0), none);
    assert_eq!(p.selection, tanks, "tanks, engineer, ACU, a transport and a structure in the box: just the tanks");
    p.selection.clear();
    drag(&mut p, &mut h, (1.0, 1.0), (639.0, 479.0), shift);
    assert_eq!(p.selection, all, "with shift: everything, the structure too");
    // A box around just the engineer and the ACU.
    let at = |h: &Harness, x: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, 590.0), 590.0), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    let (a, b) = (at(&h, 396.0), at(&h, 404.0));
    drag(&mut p, &mut h, (a.0, a.1 - 60.0), (b.0, b.1 + 60.0), none);
    let mut builders = vec![ids[2], ids[3]];
    builders.sort_unstable();
    assert_eq!(p.selection, builders, "only engineers in the box: them");
}

/// Drag selection meets the unit's mesh box, as moho's does (MohoEngine.dll
/// 0x104289d4): a box over only the edge of a land factory, its centre well
/// outside, takes it; the factory's mesh is wider than its collision box.
#[test]
fn box_select_takes_a_unit_the_box_only_partly_covers() {
    use super::player::{Event, Mods, PlayerControl};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("return tonumber(CreateUnitHPR('ueb0101', 'ARMY_1', 396, GetTerrainHeight(396, 590), 590, 0, 0, 0):GetEntityId())").eval().expect("spawn");
    h.ticks(3);
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 50.0;
    }
    h.settle();
    h.frame();
    let e = h.world.entity(id).expect("the factory");
    let bounds = h.world.mesh_bounds.get(e.mesh as usize).copied().flatten().expect("its mesh's bounds came back");
    let mesh_half = (bounds[3] - bounds[0]) * 0.5 * e.scale[0];
    assert!(mesh_half > 1.0, "a factory-sized mesh: {mesh_half}");
    let screen = [640.0, 480.0];
    let at = |h: &Harness, x: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, 590.0), 590.0), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    // From just inside its right edge (0.6 of the mesh's half width out) to
    // well right of it: the centre is outside.
    let (a, b) = (at(&h, 396.0 + mesh_half * 0.6), at(&h, 396.0 + mesh_half * 3.0));
    let mut p = PlayerControl::new(None, Vec::new(), None);
    p.handle(&mut h.world, Event::LeftDown(a.0, a.1 - 30.0), Mods::default(), None);
    p.handle(&mut h.world, Event::LeftUp(b.0, b.1 + 30.0), Mods::default(), None);
    assert_eq!(p.selection, vec![id], "the box over its edge takes it");
    // A box wholly right of it: nothing.
    let (c, d) = (at(&h, 396.0 + mesh_half * 1.6), at(&h, 396.0 + mesh_half * 3.0));
    p.selection.clear();
    p.handle(&mut h.world, Event::LeftDown(c.0, c.1 - 30.0), Mods::default(), None);
    p.handle(&mut h.world, Event::LeftUp(d.0, d.1 + 30.0), Mods::default(), None);
    assert!(p.selection.is_empty(), "a box beside it: {:?}", p.selection);
}

/// A click picks by moho's click box (MohoEngine.dll 0x104343d1): a UEF
/// naval factory's mesh reaches ~22 below the water, ~2.5 above and ~7 each
/// side; its blueprint keeps the top 15% (`SelectionMeshUseTopAmount`) and
/// narrows it to 0.3 across (`SelectionMeshScaleX`). So its top picks it a
/// little way out, not 0.8 of its mesh's half width out, and not its hull
/// deep under the water.
#[test]
fn click_picks_a_naval_factory_by_its_top_only() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("return tonumber(CreateUnitHPR('ueb0103', 'ARMY_1', 300, GetSurfaceHeight(300, 600), 600, 0, 0, 0):GetEntityId())").eval().expect("spawn");
    h.ticks(3);
    {
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(300.0, 17.5, 600.0);
        cam.zoom = 60.0;
    }
    h.settle();
    h.frame();
    let e = h.world.entity(id).expect("the factory");
    let b = h.world.mesh_bounds.get(e.mesh as usize).copied().flatten().expect("its mesh's bounds came back");
    let s = e.scale;
    let p = Vec3::from_array(e.position);
    let screen = [640.0, 480.0];
    let px = |h: &Harness, q: Vec3| -> (f32, f32) {
        let [x, y] = h.world.camera().unwrap().project(q, screen).expect("on screen");
        (x, y)
    };
    // The top of the mesh, over its middle.
    let (x, y) = px(&h, p + Vec3::new(0.0, b[4] * s[1], 0.0));
    assert_eq!(h.world.pick(x, y), Some(id), "its top picks it");
    // At the top, a quarter of its mesh's half width out: inside the 0.3
    // scale; 0.8 out: outside it.
    let (x, y) = px(&h, p + Vec3::new(b[3] * s[0] * 0.25, b[4] * s[1], 0.0));
    assert_eq!(h.world.pick(x, y), Some(id), "a little way out picks it");
    let (x, y) = px(&h, p + Vec3::new(b[3] * s[0] * 0.8, b[4] * s[1], 0.0));
    assert_ne!(h.world.pick(x, y), Some(id), "past SelectionMeshScaleX doesn't");
    // Its hull halfway down, at the end nearer the camera (low on the
    // screen): below its click box.
    let near_end = if px(&h, p + Vec3::new(0.0, 0.0, b[2] * s[2])).1 > px(&h, p + Vec3::new(0.0, 0.0, b[5] * s[2])).1 { b[2] } else { b[5] };
    let hull = p + Vec3::new(0.0, b[1] * s[1] * 0.5, near_end * s[2] * 0.8);
    let (x, y) = px(&h, hull);
    assert_ne!(h.world.pick(x, y), Some(id), "its hull under the water doesn't");
}

/// `UNSELECTABLE` units aren't picked, for a click, the rollover or a
/// drag: FAF's Cybran build bots (no `StrategicIconName`, which the unit
/// panel reads) hovering over a build. A tank beside one still is.
#[test]
fn unselectable_build_bots_are_not_picked() {
    use super::player::{Event, Mods, PlayerControl};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local bot = CreateUnitHPR('ura0001o', 'ARMY_1', 300, GetTerrainHeight(300, 600) + 3, 600, 0, 0, 0)
            local tank = CreateUnitHPR('uel0201', 'ARMY_1', 306, GetTerrainHeight(306, 600), 600, 0, 0, 0)
            return { tonumber(bot:GetEntityId()), tonumber(tank:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let (bot, tank): (u32, u32) = (ids.get(1).unwrap(), ids.get(2).unwrap());
    h.ticks(3);
    {
        let y = h.scene.height_at(303.0, 600.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(303.0, y, 600.0);
        cam.zoom = 40.0;
    }
    h.settle();
    h.frame();
    let screen = [640.0, 480.0];
    let at = |h: &Harness, id: u32| -> (f32, f32) {
        let e = h.world.entity(id).expect("on the map");
        let [x, y] = h.world.camera().unwrap().project(Vec3::from_array(e.position), screen).expect("on screen");
        (x, y)
    };
    let (bx, by) = at(&h, bot);
    assert_ne!(h.world.pick(bx, by), Some(bot), "the bot isn't picked");
    let (tx, ty) = at(&h, tank);
    assert_eq!(h.world.pick(tx, ty), Some(tank), "the tank is");
    let mut p = PlayerControl::new(None, Vec::new(), None);
    // With shift a box takes every selectable unit in it, whatever its priority.
    let shift = Mods { shift: true, ..Mods::default() };
    p.handle(&mut h.world, Event::LeftDown(1.0, 1.0), shift, None);
    p.handle(&mut h.world, Event::LeftUp(639.0, 479.0), shift, None);
    assert_eq!(p.selection, vec![tank], "a box over both takes the tank");
}

/// Units riding a transport aren't picked, for a click, the rollover or a
/// drag (#251): moho's interface picks the transport. A box over both
/// takes the transport alone.
#[test]
fn transport_cargo_is_not_picked() {
    use super::player::{Event, Mods, PlayerControl};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local tr = CreateUnitHPR('uea0107', 'ARMY_1', 300, GetTerrainHeight(300, 600) + 10, 600, 0, 0, 0)
            local tank = CreateUnitHPR('uel0201', 'ARMY_1', 304, GetTerrainHeight(304, 600), 600, 0, 0, 0)
            IssueTransportLoad({ tank }, tr)
            return { tonumber(tr:GetEntityId()), tonumber(tank:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let (transport, tank): (u32, u32) = (ids.get(1).unwrap(), ids.get(2).unwrap());
    for _ in 0..300 {
        h.ticks(1);
        if h.engine.sim_lua().app_data_ref::<crate::engine::sim::entity::EntityWorld>().unwrap().get(tank).is_some_and(|e| e.attachment.is_some()) {
            break;
        }
    }
    h.ticks(3);
    let at = h.world.entity(transport).expect("on the map").position;
    {
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::from_array(at);
        cam.zoom = 40.0;
    }
    h.settle();
    h.frame();
    assert!(h.world.entity(tank).expect("drawn").attached, "the tank is aboard");
    let screen = [640.0, 480.0];
    let e = h.world.entity(tank).expect("on the map");
    let [x, y] = h.world.camera().unwrap().project(Vec3::from_array(e.position), screen).expect("on screen");
    assert_ne!(h.world.pick(x, y), Some(tank), "the cargo isn't picked");
    let mut p = PlayerControl::new(None, Vec::new(), None);
    p.handle(&mut h.world, Event::LeftDown(1.0, 1.0), Mods::default(), None);
    p.handle(&mut h.world, Event::LeftUp(639.0, 479.0), Mods::default(), None);
    assert_eq!(p.selection, vec![transport], "a box over both takes the transport");
}

/// The snapshot's cargo -> carrier pairs (what `SelectUnits` swaps cargo
/// for) are only the viewer's side's, as its units' details are: an enemy
/// transport's cargo gives none; an observer sees every army's.
#[test]
fn carrier_pairs_are_the_viewer_s_own() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local out = {}
            for i, army in { 'ARMY_1', 'ARMY_2' } do
                local x = 300 + i * 40
                local tr = CreateUnitHPR('uea0107', army, x, GetTerrainHeight(x, 600) + 10, 600, 0, 0, 0)
                local tank = CreateUnitHPR('uel0201', army, x + 4, GetTerrainHeight(x + 4, 600), 600, 0, 0, 0)
                IssueTransportLoad({ tank }, tr)
                table.insert(out, tonumber(tr:GetEntityId()))
                table.insert(out, tonumber(tank:GetEntityId()))
            end
            return out
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (own, enemy) = ((ids[1], ids[0]), (ids[3], ids[2]));
    let aboard = |h: &Harness| {
        let w = h.engine.sim_lua().app_data_ref::<crate::engine::sim::entity::EntityWorld>().unwrap();
        [own.0, enemy.0].iter().all(|&t| w.get(t).is_some_and(|e| e.attachment.is_some()))
    };
    for _ in 0..300 {
        h.ticks(1);
        if aboard(&h) {
            break;
        }
    }
    assert!(aboard(&h), "both tanks boarded");
    let pairs = |h: &Harness| h.world.latest.as_ref().map_or_else(Vec::new, |s| s.carriers.clone());
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(2);
    assert_eq!(pairs(&h), vec![own], "the enemy's cargo gives no pair");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Observer;
    h.ticks(2);
    assert_eq!(pairs(&h), vec![own, enemy], "an observer sees both");
}

/// Selection and right-click orders on a real scene: a box selects the six
/// tanks (the observer gets the army with most units in the box), a
/// double-click selects every tank of that type on screen, a quick right drag
/// sends a plain move, the held right button places a formation (turned by
/// the mouse, switched by a left click, queued with Shift, attack-moving
/// with Alt), a right click on the enemy sends an attack.
#[test]
fn box_select_and_right_click_orders() {
    use super::player::{Event, Mods, PlayerControl};
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for i = 0, 5 do
                local x, z = 390 + math.mod(i, 3) * 4, 580 + math.floor(i / 3) * 4
                table.insert(ids, tonumber(CreateUnitHPR('uel0201', 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0):GetEntityId()))
            end
            table.insert(ids, tonumber(CreateUnitHPR('uel0201', 'ARMY_2', 400, GetTerrainHeight(400, 600), 600, 0, 0, 0):GetEntityId()))
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let mut ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let enemy = ids.pop().unwrap();
    ids.sort_unstable();
    h.ticks(3);
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = PlayerControl::new(None, Vec::new(), Some(tx.into()));
    let none = Mods::default();
    p.handle(&mut h.world, Event::LeftDown(1.0, 1.0), none, None);
    p.handle(&mut h.world, Event::LeftUp(639.0, 479.0), none, None);
    assert_eq!(p.selection, ids, "box over everything: army 1's six tanks");

    let at = |h: &Harness, x: f32, z: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, z), z), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    // Click one tank, then double-click it: all six again.
    let tank = h.scene.frame_entities().iter().find(|e| e.id == ids[0]).unwrap().position;
    let (tx_, ty_) = at(&h, tank[0], tank[2]);
    p.handle(&mut h.world, Event::LeftDown(tx_, ty_), none, None);
    p.handle(&mut h.world, Event::LeftUp(tx_, ty_), none, None);
    assert_eq!(p.selection.len(), 1);
    p.handle(&mut h.world, Event::LeftDown(tx_, ty_), none, None);
    p.handle(&mut h.world, Event::LeftUp(tx_, ty_), none, None);
    assert_eq!(p.selection, ids, "double-click: every uel0201 of army 1 on screen");

    // A quick right drag from open ground: a plain move to the press, no
    // formation (the preview never showed).
    let (ax, ay) = at(&h, 386.0, 596.0);
    let (bx, by) = at(&h, 392.0, 596.0);
    p.handle(&mut h.world, Event::RightDown(ax, ay), none, None);
    assert!(p.formation_preview().is_none(), "no preview before the button is held");
    p.handle(&mut h.world, Event::RightUp(bx, by), none, None);
    let c = rx.try_recv().expect("a move order");
    assert_eq!((c.army, c.kind, c.units.clone(), c.queue), (1, CommandKind::Move, ids.clone(), false));
    assert_eq!((c.formation.as_deref(), c.facing), (None, None));
    let CommandTarget::Ground(g) = c.target else { panic!("ground target") };
    let (gx, _, gz) = g.to_f64();
    assert!((gx - 386.0).abs() < 1.5 && (gz - 596.0).abs() < 1.5, "target where the drag started: ({gx:.1}, {gz:.1})");

    // Held: the formation preview shows round the press, facing away from
    // the tanks (centre 394, 582: about -30 degrees); dragging east turns
    // it east; letting go is a formation move in the shown formation.
    p.handle(&mut h.world, Event::RightDown(ax, ay), none, None);
    p.age_right_press(super::player::FORMATION_PREVIEW_DELAY);
    let shown = p.formation_preview().expect("the preview shows once held");
    assert_eq!((shown.formation, shown.units.iter().map(|u| u.0).collect::<Vec<_>>()), ("AttackFormation", ids.clone()));
    assert!((shown.facing + 30).abs() <= 3, "away from the tanks: {}", shown.facing);
    p.handle(&mut h.world, Event::Move(bx, by), none, None);
    let turned = p.formation_preview().unwrap().facing;
    assert!((turned - 90).abs() <= 3, "turned to the cursor: {turned}");
    p.handle(&mut h.world, Event::RightUp(bx, by), none, None);
    assert!(p.formation_preview().is_none(), "gone on release");
    let c = rx.try_recv().expect("a formation move");
    assert_eq!((c.kind, c.units.clone(), c.queue, c.formation.as_deref(), c.facing), (CommandKind::FormMove, ids.clone(), false, Some("AttackFormation"), Some(turned)));
    assert_eq!(c.target, CommandTarget::Ground(g), "at the press point");
    assert!(rx.try_recv().is_err(), "one order per release");

    // A left click while held switches formation and shows it at once (no
    // selection change); it's kept for the next drag. Shift queues it.
    let shift = Mods { shift: true, ..Mods::default() };
    p.handle(&mut h.world, Event::RightDown(ax, ay), shift, None);
    assert!(p.formation_preview().is_none());
    p.handle(&mut h.world, Event::LeftDown(bx, by), shift, None);
    p.handle(&mut h.world, Event::LeftUp(bx, by), shift, None);
    assert_eq!(p.selection, ids, "the left click selects nothing");
    assert_eq!(p.formation_preview().map(|r| r.formation), Some("GrowthFormation"));
    p.handle(&mut h.world, Event::RightUp(ax, ay), shift, None);
    let c = rx.try_recv().expect("a queued formation move");
    assert_eq!((c.kind, c.queue, c.formation.as_deref()), (CommandKind::FormMove, true, Some("GrowthFormation")));
    assert!((c.facing.unwrap() + 30).abs() <= 3, "not turned: {:?}", c.facing);
    assert_eq!(p.formation_name(), "GrowthFormation", "kept");
    p.handle(&mut h.world, Event::RightDown(ax, ay), none, None);
    p.handle(&mut h.world, Event::LeftDown(bx, by), none, None);
    p.handle(&mut h.world, Event::RightUp(ax, ay), none, None);
    assert_eq!(rx.try_recv().expect("formation move").formation.as_deref(), Some("AttackFormation"), "cycles back");

    // Alt + held: a formation attack-move.
    let alt = Mods { alt: true, ..Mods::default() };
    p.handle(&mut h.world, Event::RightDown(ax, ay), alt, None);
    p.age_right_press(super::player::FORMATION_PREVIEW_DELAY);
    p.handle(&mut h.world, Event::RightUp(ax, ay), alt, None);
    let c = rx.try_recv().expect("an attack-move");
    assert_eq!((c.kind, c.formation.as_deref()), (CommandKind::FormAggressiveMove, Some("AttackFormation")));

    // An armed order is cancelled by the right press: no drag, no order.
    p.handle(&mut h.world, Event::Key(winit::keyboard::KeyCode::KeyT), none, None);
    p.handle(&mut h.world, Event::RightDown(ax, ay), none, None);
    assert!(!p.right_held());
    p.handle(&mut h.world, Event::RightUp(ax, ay), none, None);
    assert!(rx.try_recv().is_err(), "the cancelling click orders nothing");

    // Held over the enemy tank: still an attack, never a formation.
    let e = h.scene.frame_entities().iter().find(|e| e.id == enemy).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    p.handle(&mut h.world, Event::RightDown(ex, ey), none, None);
    p.age_right_press(super::player::FORMATION_PREVIEW_DELAY);
    p.handle(&mut h.world, Event::RightUp(ex, ey), none, None);
    let c = rx.try_recv().expect("an attack order");
    assert_eq!((c.kind, c.target, c.formation), (CommandKind::Attack, CommandTarget::Entity(enemy), None));

    // Shift + right click on the enemy tank: a queued attack.
    p.handle(&mut h.world, Event::RightDown(ex, ey), shift, None);
    p.handle(&mut h.world, Event::RightUp(ex, ey), shift, None);
    let c = rx.try_recv().expect("an attack order");
    assert_eq!((c.kind, c.target, c.queue), (CommandKind::Attack, CommandTarget::Entity(enemy), true));
    assert!(rx.try_recv().is_err(), "one order per click");
}

/// Repro for issue #4: hovering a friendly commander must offer guard,
/// never attack. Spawns ACUs for ARMY_1 and allied ARMY_2 plus a tank, and
/// checks the context order over both commanders.
#[test]
fn unit_in_factory_is_not_selectable() {
    // A unit still being built in a factory can't be clicked, boxed or
    // otherwise selected; clicks on it go to the factory.
    use super::player::{Event, Mods, PlayerControl};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let fac: u32 = h
        .engine
        .sim_lua()
        .load(
            r#"
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 400, GetTerrainHeight(400, 600), 600, 0, 0, 0)
            IssueBuildFactory({fac}, 'uel0201', 1)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .expect("spawn");
    let mut built = None;
    for _ in 0..100 {
        h.ticks(1);
        built = h.scene.frame_entities().iter().find(|e| e.in_builder).map(|e| e.id);
        if built.is_some() {
            break;
        }
    }
    let built = built.expect("the factory starts a tank");
    {
        let y = h.scene.height_at(400.0, 600.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(400.0, y, 600.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let mut p = PlayerControl::new(None, Vec::new(), None);
    let none = Mods::default();
    p.handle(&mut h.world, Event::LeftDown(1.0, 1.0), none, None);
    p.handle(&mut h.world, Event::LeftUp(639.0, 479.0), none, None);
    assert_eq!(p.selection, vec![fac], "box over both: just the factory");

    let tank = h.scene.frame_entities().iter().find(|e| e.id == built).unwrap().position;
    let [x, y] = h.world.camera().unwrap().project(Vec3::from_array(tank), screen).expect("on screen");
    p.selection.clear();
    p.handle(&mut h.world, Event::LeftDown(x as f64, y as f64), none, None);
    p.handle(&mut h.world, Event::LeftUp(x as f64, y as f64), none, None);
    assert_eq!(p.selection, vec![fac], "a click on the tank picks the factory");

    // However it got into the selection (the interface's SelectUnits), it
    // drops out.
    p.selection = vec![built, fac];
    p.prune(&h.world);
    assert_eq!(p.selection, vec![fac]);
}

#[test]
fn friendly_commander_offers_guard_not_attack() {
    use super::player::PlayerControl;
    use crate::engine::sim::command::CommandKind;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            SetAlliance('ARMY_1', 'ARMY_2', 'Ally')
            local ids = {}
            local function spawn(bp, army, x, z)
                local u = CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
                -- (Scripts' aircraft start at their flying height: on the ground.)
                Warp(u, { x, GetTerrainHeight(x, z), z })
                table.insert(ids, tonumber(u:GetEntityId()))
            end
            spawn('uel0001', 'ARMY_1', 396, 590)
            spawn('uel0001', 'ARMY_2', 404, 590)
            spawn('uel0201', 'ARMY_1', 390, 580)
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [acu1, acu2, tank] = ids[..] else { panic!("three units") };
    h.ticks(3);
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let (tx, _rx) = std::sync::mpsc::channel();
    let p = PlayerControl::new(Some(1), vec![tank], Some(tx.into()));
    let screen = [640.0, 480.0];
    let at = |h: &Harness, x: f32, z: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, z), z), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    for (id, what) in [(acu1, "own commander"), (acu2, "allied commander")] {
        let e = h.scene.frame_entities().iter().find(|e| e.id == id).unwrap().position;
        let (ex, ey) = at(&h, e[0], e[2]);
        assert_eq!(h.world.pick(ex as f32, ey as f32), Some(id), "cursor is over the {what}");
        assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::Guard), "hovering {what} offers guard");
    }
}

/// Repro: right-clicking a transport with a loadable unit
/// selected walks it aboard, and right-clicking a unit with a transport
/// selected flies the transport out to pick it up (moho's
/// `GetRightMouseButtonOrder` answers `RULEUCC_CallTransport` for the first
/// and `RULEUCC_Transport` for the second, as probed in the real game).
#[test]
fn transport_hover_offers_load_both_ways() {
    use super::player::PlayerControl;
    use crate::engine::sim::command::CommandKind;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            local function spawn(bp, army, x, z)
                local u = CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
                -- (Scripts' aircraft start at their flying height: on the ground.)
                Warp(u, { x, GetTerrainHeight(x, z), z })
                table.insert(ids, tonumber(u:GetEntityId()))
            end
            spawn('uea0107', 'ARMY_1', 396, 590)
            spawn('uel0201', 'ARMY_1', 404, 590)
            spawn('uea0101', 'ARMY_1', 396, 598)
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [transport, tank, scout] = ids[..] else { panic!("three units") };
    h.ticks(3);
    {
        let y = h.scene.height_at(400.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(400.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let at = |h: &Harness, x: f32, z: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, z), z), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    let (tx, _rx) = std::sync::mpsc::channel();
    // A tank ordered onto a transport walks aboard.
    let p = PlayerControl::new(Some(1), vec![tank], Some(tx.into()));
    let e = h.scene.frame_entities().iter().find(|e| e.id == transport).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(transport), "cursor is over the transport");
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::TransportLoadUnits), "tank onto transport offers load");
    // A transport ordered onto a tank flies out to pick it up.
    let (tx, _rx) = std::sync::mpsc::channel();
    let p = PlayerControl::new(Some(1), vec![transport], Some(tx.into()));
    let e = h.scene.frame_entities().iter().find(|e| e.id == tank).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(tank), "cursor is over the tank");
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::TransportReverseLoadUnits), "transport onto tank offers reverse load");
    // Not an aircraft either way (the shared carry rule, `sim::carry`: a
    // transport that isn't air staging takes no air unit).
    let (tx, _rx) = std::sync::mpsc::channel();
    let p = PlayerControl::new(Some(1), vec![scout], Some(tx.into()));
    let e = h.scene.frame_entities().iter().find(|e| e.id == transport).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::Guard), "an aircraft onto a transport guards it");
    let (tx, _rx) = std::sync::mpsc::channel();
    let p = PlayerControl::new(Some(1), vec![transport], Some(tx.into()));
    let e = h.scene.frame_entities().iter().find(|e| e.id == scout).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(scout), "cursor is over the scout");
    assert_ne!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::TransportReverseLoadUnits), "no pick-up of an aircraft");
}

/// A right click on an own ferry beacon (moho's 0x103e7a40: CallTransport
/// when a selected non-air unit can wait there, 0x103e61d0, or the whole
/// selection is factories, 0x103e6970): a tank waits for the ferry, a
/// factory sends what it builds there; a transport doesn't board it.
#[test]
fn ferry_beacon_offers_load() {
    use super::player::PlayerControl;
    use crate::engine::sim::command::CommandKind;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            local function spawn(bp, x, z)
                local u = CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                table.insert(ids, tonumber(u:GetEntityId()))
                return u
            end
            local ferry = spawn('uea0107', 380, 590)
            spawn('uel0201', 392, 580)
            spawn('ueb0101', 410.5, 580.5)
            IssueFerry({ ferry }, { 400, GetTerrainHeight(400, 596), 596 })
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [ferry, tank, factory] = ids[..] else { panic!("three units") };
    h.ticks(3);
    let beacon: u32 = h.engine.sim_lua().load(format!("return tonumber(GetEntityById({ferry}):GetTransportFerryBeacon():GetEntityId())")).eval().expect("beacon");
    {
        let y = h.scene.height_at(398.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(398.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let e = h.scene.frame_entities().iter().find(|e| e.id == beacon).expect("the beacon is drawn").position;
    let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(e[0], h.scene.height_at(e[0], e[2]), e[2]), screen).expect("on screen");
    let at = (sx as f64, sy as f64);
    assert_eq!(h.world.pick(at.0 as f32, at.1 as f32), Some(beacon), "cursor is over the beacon");
    let order = |selection: Vec<u32>| {
        let (tx, _rx) = std::sync::mpsc::channel();
        PlayerControl::new(Some(1), selection, Some(tx.into())).right_click_order(&h.world, at)
    };
    assert_eq!(order(vec![tank]), Some(CommandKind::TransportLoadUnits), "a tank waits for the ferry");
    assert_eq!(order(vec![factory]), Some(CommandKind::TransportLoadUnits), "a factory sends its units there");
    assert_ne!(order(vec![ferry]), Some(CommandKind::TransportLoadUnits), "a transport doesn't board it");
    // Nothing selected (grabbing the route's waypoint to drag it): no load
    // cursor. (Every unit of an empty selection is a factory, vacuously.)
    assert_eq!(order(vec![]), None, "nothing selected offers nothing");
}

/// Repro: with an engineer selected, a Fatboy under
/// construction offers the repair (assist) cursor, not the transport cursor;
/// once built the guard cursor, never load: its dock pads (attachpoint
/// bones, class 1 = air staging) fit no engineer (T3 is class 3). A
/// transport whose bones fit the passenger's class still offers load both
/// ways (the test above).
#[test]
fn engineer_onto_half_built_fatboy_offers_repair() {
    use super::player::PlayerControl;
    use crate::engine::sim::command::CommandKind;
    use crate::engine::sim::math::Fx;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            table.insert(ids, tonumber(CreateUnitHPR('uel0401', 'ARMY_1', 420, GetTerrainHeight(420, 590), 590, 0, 0, 0):GetEntityId()))
            table.insert(ids, tonumber(CreateUnitHPR('uel0309', 'ARMY_1', 400, GetTerrainHeight(400, 590), 590, 0, 0, 0):GetEntityId()))
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [fatboy, engineer] = ids[..] else { panic!("two units") };
    // Half-build the Fatboy (no construction job of its own, so the
    // fraction stays put).
    if let Some(mut w) = h.engine.sim_lua().app_data_mut::<crate::engine::sim::entity::EntityWorld>() {
        let e = w.get_mut(fatboy).expect("fatboy");
        assert_eq!(e.cold.blueprint_id, "uel0401");
        e.fraction_complete = Fx::from_num(0.5);
    }
    h.ticks(3);
    {
        let y = h.scene.height_at(420.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(420.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let at = |h: &Harness, x: f32, z: f32| -> (f64, f64) {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, z), z), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    let (tx, _rx) = std::sync::mpsc::channel();
    let p = PlayerControl::new(Some(1), vec![engineer], Some(tx.into()));
    let e = h.scene.frame_entities().iter().find(|e| e.id == fatboy).unwrap().position;
    let (ex, ey) = at(&h, e[0], e[2]);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(fatboy), "cursor is over the half-built Fatboy");
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::Repair), "engineer onto a half-built Fatboy offers repair");
    // Once it is built, the load cursor is back.
    if let Some(mut w) = h.engine.sim_lua().app_data_mut::<crate::engine::sim::entity::EntityWorld>() {
        w.get_mut(fatboy).expect("fatboy").fraction_complete = Fx::ONE;
    }
    h.ticks(1);
    // Once it is built, the load cursor does not come back for the engineer:
    // the Fatboy's dock pads are class 1 (its air staging), the T3 engineer
    // is class 3, so boarding is impossible and moho shows the guard cursor.
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::Guard), "engineer onto a finished Fatboy offers guard");
}

/// Engineers right-clicked onto one of themselves (which is
/// building) assist it, and it keeps building. Moho's interface sends the
/// whole selection one guard order (MohoEngine.dll 0x103e89c0 ->
/// `ISSUE_Command`), and the sim refuses it for the guarded unit itself
/// before clearing that unit's queue (`UNIT_IssueCommand` 0x102cbd20 asks
/// 0x102ca420, which fails a guard whose target is the unit). Ours gave the
/// targeted engineer a move to the ground under the cursor, which cleared
/// its build.
#[test]
fn engineers_assisting_one_of_themselves_leave_its_build_alone() {
    use super::player::{Event, Mods, PlayerControl};
    use crate::engine::sim::command::{CommandKind, CommandTarget, Commands};
    use crate::engine::sim::input::Scheduled;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:GiveStorage('MASS', 50000) b:GiveStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local ids = {}
            for _, x in { 390, 396, 402 } do
                table.insert(ids, tonumber(CreateUnitHPR('uel0105', 'ARMY_1', x, GetTerrainHeight(x, 585), 585, 0, 0, 0):GetEntityId()))
            end
            IssueBuildMobile({ GetUnitById(tostring(ids[2])) }, { 396.5, GetTerrainHeight(396.5, 597.5), 597.5 }, 'ueb1101', {})
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [left, builder, right] = ids[..] else { panic!("three engineers") };
    let focus = |h: &Harness, id: u32| h.engine.sim_lua().app_data_ref::<crate::engine::sim::entity::EntityWorld>().unwrap().get(id).and_then(|e| e.unit.as_deref()?.focus);
    let current = |h: &Harness, id: u32| h.engine.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| c.kind);
    for _ in 0..100 {
        h.ticks(1);
        if focus(&h, builder).is_some() {
            break;
        }
    }
    let structure = focus(&h, builder).expect("the engineer started its power generator");
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let e = h.scene.frame_entities().iter().find(|e| e.id == builder).unwrap().position;
    let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(e[0], h.scene.height_at(e[0], e[2]), e[2]), screen).expect("on screen");
    let (ex, ey) = (sx as f64, sy as f64);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(builder), "cursor is over the building engineer");

    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = PlayerControl::new(Some(1), ids.clone(), Some(tx.into()));
    assert_eq!(p.right_click_order(&h.world, (ex, ey)), Some(CommandKind::Guard), "the selection over one of its own offers assist");
    p.handle(&mut h.world, Event::RightDown(ex, ey), Mods::default(), None);
    p.handle(&mut h.world, Event::RightUp(ex, ey), Mods::default(), None);
    let sent: Vec<_> = rx.try_iter().collect();
    assert_eq!(sent.len(), 1, "one order for the selection: {sent:?}");
    let c = &sent[0];
    assert_eq!((c.kind, c.target), (CommandKind::Guard, CommandTarget::Entity(builder)), "a guard of the clicked engineer");
    assert_eq!(c.units, ids, "the whole selection, the guarded engineer too (as moho sends it)");

    let now = crate::engine::api::sim_time::current_tick(h.engine.sim_lua());
    crate::engine::api::player_input::schedule(h.engine.sim_lua(), sent.into_iter().enumerate().map(|(seq, command)| Scheduled { tick: now + 1, client: 0, seq: seq as u32, command }));
    for _ in 0..200 {
        h.ticks(1);
        if [left, right].iter().all(|&e| focus(&h, e).is_some()) {
            break;
        }
    }
    assert_eq!(current(&h, builder), Some(CommandKind::BuildMobile), "the guarded engineer keeps its build");
    assert_eq!(focus(&h, builder), Some(structure), "and keeps building it");
    for e in [left, right] {
        assert_eq!(current(&h, e), Some(CommandKind::Guard), "engineer {e} assists");
        assert_eq!(focus(&h, e), Some(structure), "engineer {e} helps build the power generator");
    }
}

/// The unit under the cursor when no other selected unit could guard it.
/// moho's right-click order is the whole selection's (its command caps
/// together, MohoEngine.dll 0x103e7a40): with others selected the engineer's
/// own Guard makes it a guard of the engineer for all of them (the Mercy,
/// with no Guard of its own, too: the sim's check asks no command cap of a
/// guard), which the sim refuses for the engineer; selected alone, moho
/// offers no guard (0x103e6ce0: the selection is only the unit under the
/// cursor) and it's a move to the ground there.
#[test]
fn the_unit_under_the_cursor_with_no_order_on_it_from_the_rest() {
    use super::player::{Event, Mods, PlayerControl};
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local engineer = CreateUnitHPR('uel0105', 'ARMY_1', 396, GetTerrainHeight(396, 585), 585, 0, 0, 0)
            -- The Mercy (no RULEUCC_Guard) on the ground beside it.
            local mercy = CreateUnitHPR('daa0206', 'ARMY_1', 404, GetTerrainHeight(404, 585), 585, 0, 0, 0)
            Warp(mercy, { 404, GetTerrainHeight(404, 585), 585 })
            return { tonumber(engineer:GetEntityId()), tonumber(mercy:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let [engineer, mercy] = ids[..] else { panic!("two units") };
    h.ticks(3);
    {
        let y = h.scene.height_at(396.0, 590.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(396.0, y, 590.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let e = h.scene.frame_entities().iter().find(|e| e.id == engineer).unwrap().position;
    let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(e[0], h.scene.height_at(e[0], e[2]), e[2]), screen).expect("on screen");
    let (ex, ey) = (sx as f64, sy as f64);
    assert_eq!(h.world.pick(ex as f32, ey as f32), Some(engineer), "cursor is over the engineer");
    let click = |h: &mut Harness, selection: Vec<u32>| {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = PlayerControl::new(Some(1), selection, Some(tx.into()));
        p.handle(&mut h.world, Event::RightDown(ex, ey), Mods::default(), None);
        p.handle(&mut h.world, Event::RightUp(ex, ey), Mods::default(), None);
        rx.try_iter().map(|c| (c.kind, c.units, matches!(c.target, CommandTarget::Ground(_)))).collect::<Vec<_>>()
    };
    assert_eq!(click(&mut h, vec![engineer, mercy]), vec![(CommandKind::Guard, vec![engineer, mercy], false)], "one guard of the engineer for both");
    assert_eq!(click(&mut h, vec![engineer]), vec![(CommandKind::Move, vec![engineer], true)], "alone, the engineer moves there");
}

/// One right-click order for a mixed selection (engineers and tanks), as
/// moho picks it from the selection's command caps together (MohoEngine.dll
/// 0x103e7a40) and sends it to every selected unit (0x103e89c0); the sim
/// refuses it to those that can't take it (0x102ca420), which keep their
/// orders. On a damaged own tank: guard (before repair, with the profile's
/// default right-click behaviour), all of them; with
/// `switch_right_click_behavior`: repair, refused to the tanks; held into a
/// formation drag: no guard, so repair (the damaged ally). On an enemy:
/// attack, all of them (an engineer can move to attack). On a structure
/// being built: repair,
/// refused to the tanks. On a rock: reclaim, refused to the tanks. On the
/// ground: move.
#[test]
fn a_mixed_selection_gets_one_order() {
    use super::player::{Event, Mods, PlayerControl};
    use crate::engine::sim::command::{CommandKind, CommandTarget, Commands};
    use crate::engine::sim::input::{PlayerCommand, Scheduled};
    use crate::engine::sim::math::Fx;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            local function spawn(bp, army, x, z)
                local u = CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
                table.insert(ids, tonumber(u:GetEntityId()))
                return u
            end
            spawn('uel0105', 'ARMY_1', 386, 578)
            spawn('uel0105', 'ARMY_1', 390, 578)
            spawn('uel0201', 'ARMY_1', 394, 578)
            spawn('uel0201', 'ARMY_1', 398, 578)
            local damaged = spawn('uel0201', 'ARMY_1', 388, 592)
            damaged:SetHealth(damaged, damaged:GetMaxHealth() / 2)
            local enemy = spawn('uel0201', 'ARMY_2', 404, 592)
            enemy:SetWeaponEnabledByLabel('MainGun', false)
            enemy:SetCanTakeDamage(false)
            spawn('ueb1101', 'ARMY_1', 380.5, 600.5)
            local rock = CreatePropHPR('/env/evergreen/props/rocks/fieldstone01_prop.bp', 396, GetTerrainHeight(396, 600), 600, 0, 0, 0)
            table.insert(ids, tonumber(rock:GetEntityId()))
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [e1, e2, t1, t2, damaged, enemy, building, rock] = ids[..] else { panic!("eight entities") };
    let selection = vec![e1, e2, t1, t2];
    // The power generator half built (no construction job of its own, so
    // the fraction stays put).
    if let Some(mut w) = h.engine.sim_lua().app_data_mut::<crate::engine::sim::entity::EntityWorld>() {
        w.get_mut(building).expect("building").fraction_complete = Fx::from_num(0.5);
    }
    h.ticks(3);
    {
        let y = h.scene.height_at(394.0, 592.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(394.0, y, 592.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let at = |h: &Harness, id: u32| -> (f64, f64) {
        let e = h.scene.frame_entities().iter().find(|e| e.id == id).unwrap_or_else(|| panic!("{id} drawn")).position;
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(e[0], h.scene.height_at(e[0], e[2]), e[2]), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    let current = |h: &Harness, id: u32| h.engine.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    // A right click at `(x, y)` (held for `hold` first), the orders it sent
    // applied to the sim.
    let click = |h: &mut Harness, (x, y): (f64, f64), switch: bool, hold: bool| -> Vec<PlayerCommand> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = PlayerControl::new(Some(1), selection.clone(), Some(tx.into()));
        p.switch_right_click = switch;
        p.handle(&mut h.world, Event::RightDown(x, y), Mods::default(), None);
        if hold {
            std::thread::sleep(std::time::Duration::from_millis(550));
        }
        p.handle(&mut h.world, Event::RightUp(x, y), Mods::default(), None);
        let sent: Vec<PlayerCommand> = rx.try_iter().collect();
        let now = crate::engine::api::sim_time::current_tick(h.engine.sim_lua());
        crate::engine::api::player_input::schedule(h.engine.sim_lua(), sent.iter().cloned().enumerate().map(|(seq, command)| Scheduled { tick: now + 1, client: 0, seq: seq as u32, command }));
        h.ticks(2);
        sent
    };
    let one = |sent: &[PlayerCommand], kind: CommandKind, target: Option<u32>, what: &str| {
        assert_eq!(sent.len(), 1, "{what}: one order, {sent:?}");
        assert_eq!(sent[0].kind, kind, "{what}");
        assert_eq!(sent[0].units, selection, "{what}: to the whole selection");
        match target {
            Some(t) => assert_eq!(sent[0].target, CommandTarget::Entity(t), "{what}"),
            None => assert!(matches!(sent[0].target, CommandTarget::Ground(_)), "{what}: on the ground"),
        }
    };
    let ground = at(&h, damaged);
    let ground = (ground.0 + 60.0, ground.1 + 40.0);

    // The ground: a move for all.
    let sent = click(&mut h, ground, false, false);
    one(&sent, CommandKind::Move, None, "ground");
    let moving = current(&h, t1).expect("moving");
    assert_eq!(moving.0, CommandKind::Move);

    // A structure being built: repair, refused to the tanks.
    let p = at(&h, building);
    let sent = click(&mut h, p, false, false);
    one(&sent, CommandKind::Repair, Some(building), "being built");
    for e in [e1, e2] {
        assert_eq!(current(&h, e), Some((CommandKind::Repair, CommandTarget::Entity(building))), "engineer {e} repairs");
    }
    for t in [t1, t2] {
        assert_eq!(current(&h, t).map(|c| c.0), Some(CommandKind::Move), "tank {t} keeps its move");
    }

    // A rock: reclaim, refused to the tanks.
    let p = at(&h, rock);
    let sent = click(&mut h, p, false, false);
    one(&sent, CommandKind::Reclaim, Some(rock), "rock");
    assert_eq!(current(&h, e1), Some((CommandKind::Reclaim, CommandTarget::Entity(rock))), "the engineer reclaims");
    assert_eq!(current(&h, t1).map(|c| c.0), Some(CommandKind::Move), "the tank keeps its move");

    // A damaged own tank, the profile's switched right click: repair,
    // refused to the tanks.
    let p = at(&h, damaged);
    let sent = click(&mut h, p, true, false);
    one(&sent, CommandKind::Repair, Some(damaged), "damaged, switched");
    assert_eq!(current(&h, e1), Some((CommandKind::Repair, CommandTarget::Entity(damaged))), "the engineer repairs");
    assert_eq!(current(&h, t1).map(|c| c.0), Some(CommandKind::Move), "the tank keeps its move");

    // The same, held into a formation drag: no guard, so the damaged ally is repaired.
    let p = at(&h, damaged);
    let sent = click(&mut h, p, false, true);
    one(&sent, CommandKind::Repair, Some(damaged), "damaged, held");

    // The same, a plain click: guard, all of them.
    let p = at(&h, damaged);
    let sent = click(&mut h, p, false, false);
    one(&sent, CommandKind::Guard, Some(damaged), "damaged");
    for u in &selection {
        assert_eq!(current(&h, *u), Some((CommandKind::Guard, CommandTarget::Entity(damaged))), "{u} guards");
    }

    // An enemy: attack, all of them.
    let p = at(&h, enemy);
    let sent = click(&mut h, p, false, false);
    one(&sent, CommandKind::Attack, Some(enemy), "enemy");
    for u in &selection {
        assert_eq!(current(&h, *u), Some((CommandKind::Attack, CommandTarget::Entity(enemy))), "{u} attacks");
    }
}

/// Attack-move and patrol as moho's attack and patrol command modes
/// (MohoEngine.dll 0x103e8420 takes the mode's order; 0x103e89c0 cases 4
/// and 0x10): attack-move on the ground splits the selection (0x103e7960),
/// the mobile units not on ground fire attack-moving and the rest (a point
/// defense, a tank on ground fire) attacking the ground; on a unit the
/// whole selection attacks it (an own unit's attack refused by the sim);
/// patrol goes to the whole selection. The interface's attack mode
/// (`StartCommandMode order RULEUCC_Attack`) splits the same.
#[test]
fn attack_move_and_patrol_go_to_the_whole_selection() {
    use super::player::{Event, Mode, Mods, PlayerControl};
    use crate::engine::sim::command::{CommandKind, CommandTarget, Commands};
    use crate::engine::sim::input::{PlayerCommand, Scheduled};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: Vec<u32> = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            local function spawn(bp, army, x, z)
                local u = CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
                table.insert(ids, tonumber(u:GetEntityId()))
                return u
            end
            spawn('uel0201', 'ARMY_1', 388, 580)
            spawn('uel0201', 'ARMY_1', 394, 580):SetFireState(2)
            spawn('ueb2101', 'ARMY_1', 400.5, 580.5)
            spawn('uel0105', 'ARMY_1', 388, 594)
            local enemy = spawn('uel0201', 'ARMY_2', 404, 594)
            enemy:SetWeaponEnabledByLabel('MainGun', false)
            enemy:SetCanTakeDamage(false)
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let [mover, grounded, defense, own, enemy] = ids[..] else { panic!("five units") };
    let selection = vec![mover, grounded, defense];
    h.ticks(3);
    {
        let y = h.scene.height_at(394.0, 588.0);
        let cam = h.world.camera_mut().expect("camera");
        cam.target = Vec3::new(394.0, y, 588.0);
        cam.zoom = 70.0;
    }
    h.frame();
    let screen = [640.0, 480.0];
    let at = |h: &Harness, id: u32| -> (f64, f64) {
        let e = h.scene.frame_entities().iter().find(|e| e.id == id).unwrap_or_else(|| panic!("{id} drawn")).position;
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(e[0], h.scene.height_at(e[0], e[2]), e[2]), screen).expect("on screen");
        (sx as f64, sy as f64)
    };
    let current = |h: &Harness, id: u32| h.engine.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    let apply = |h: &mut Harness, sent: &[PlayerCommand]| {
        let now = crate::engine::api::sim_time::current_tick(h.engine.sim_lua());
        crate::engine::api::player_input::schedule(h.engine.sim_lua(), sent.iter().cloned().enumerate().map(|(seq, command)| Scheduled { tick: now + 1, client: 0, seq: seq as u32, command }));
        h.ticks(2);
    };
    let summary = |sent: &[PlayerCommand]| -> Vec<(CommandKind, Vec<u32>, bool)> { sent.iter().map(|c| (c.kind, c.units.clone(), matches!(c.target, CommandTarget::Ground(_)))).collect() };
    let alt = Mods { alt: true, ..Mods::default() };
    let right = |h: &mut Harness, (x, y): (f64, f64), mods: Mods| -> Vec<PlayerCommand> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = PlayerControl::new(Some(1), selection.clone(), Some(tx.into()));
        p.handle(&mut h.world, Event::RightDown(x, y), mods, None);
        p.handle(&mut h.world, Event::RightUp(x, y), mods, None);
        rx.try_iter().collect()
    };
    let o = at(&h, own);
    let ground = (o.0 + 30.0, o.1 + 60.0);

    // Attack-move on the ground: split.
    let sent = right(&mut h, ground, alt);
    let mut got = summary(&sent);
    got.sort_by_key(|c| c.0 as u8);
    assert_eq!(got, vec![(CommandKind::Attack, vec![grounded, defense], true), (CommandKind::AggressiveMove, vec![mover], true)], "{sent:?}");
    apply(&mut h, &sent);
    assert_eq!(current(&h, mover).map(|c| c.0), Some(CommandKind::AggressiveMove));
    assert_eq!(current(&h, defense).map(|c| c.0), Some(CommandKind::Attack), "the point defense attacks the ground");

    // The interface's attack mode on the ground: the same split.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = PlayerControl::new(Some(1), selection.clone(), Some(tx.into()));
    p.issue_mode(&h.world, ground, CommandKind::Attack, None, None, false);
    let mut got = summary(&rx.try_iter().collect::<Vec<_>>());
    got.sort_by_key(|c| c.0 as u8);
    assert_eq!(got, vec![(CommandKind::Attack, vec![grounded, defense], true), (CommandKind::AggressiveMove, vec![mover], true)]);

    // Attack-move on an own unit: one attack for all, refused by the sim.
    let p = at(&h, own);
    let sent = right(&mut h, p, alt);
    assert_eq!(summary(&sent), vec![(CommandKind::Attack, selection.clone(), false)]);
    apply(&mut h, &sent);
    assert_eq!(current(&h, mover).map(|c| c.0), Some(CommandKind::AggressiveMove), "no attack on an own unit: keeps its attack-move");

    // On an enemy: all attack it.
    let p = at(&h, enemy);
    let sent = right(&mut h, p, alt);
    assert_eq!(summary(&sent), vec![(CommandKind::Attack, selection.clone(), false)]);
    apply(&mut h, &sent);
    for u in [mover, grounded, defense] {
        assert_eq!(current(&h, u), Some((CommandKind::Attack, CommandTarget::Entity(enemy))), "{u} attacks the enemy");
    }

    // Patrol: the whole selection.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = PlayerControl::new(Some(1), selection.clone(), Some(tx.into()));
    p.mode = Mode::Patrol;
    p.handle(&mut h.world, Event::LeftDown(ground.0, ground.1), Mods::default(), None);
    assert_eq!(summary(&rx.try_iter().collect::<Vec<_>>()), vec![(CommandKind::Patrol, selection.clone(), true)]);
}

/// A shot's trail starts at the drawn muzzle. The sim flies a projectile
/// its first tick in the beat it is fired (the motion stage runs after the
/// Lua threads), so its first snapshot already has it a tick of flight out;
/// the trail's first segment must still be laid from where it was launched
/// (`Snapshot::launches`), not from there (it was, after 2026-11-07: the UEF
/// ACU's shots started some 3.5 units in front of the gun).
#[test]
fn shot_trails_start_at_the_muzzle() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local x, z = 384, 896
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
            local t = CreateUnitHPR('uel0201', 'ARMY_2', x, GetTerrainHeight(x, z + 18), z + 18, 0, 0, 0)
            t:SetCanTakeDamage(false)
            t:SetFireState(1)
            rawset(_G, 'TestAcu', acu)
            IssueAttack({acu}, t)
            "#,
        )
        .exec()
        .expect("setup");
    h.ticks(1);
    h.settle();
    // Each tick's first frame, as the game lays trails: the shot drawn at
    // its launch point, not a tick of flight out (`Scene` lerps it from
    // `Snapshot::launches`).
    h.scene.fixed_alpha = Some(0.0);
    let lua = h.engine.sim_lua();
    let acu: u32 = lua.load("return tonumber(TestAcu:GetEntityId())").eval().expect("acu id");
    let muzzle: u32 = lua.load("for i = 0, TestAcu:GetBoneCount() - 1 do if TestAcu:GetBoneName(i) == 'Right_Arm_Muzzle' then return i end end").eval().expect("muzzle bone");
    let mut seen = std::collections::BTreeSet::new();
    let mut checked = 0;
    for _ in 0..40 {
        h.ticks(1);
        let Some(snap) = h.scene.latest.clone() else { continue };
        let Some(at) = h.scene.bone_world(acu, muzzle).map(|m| m.transform_point3(Vec3::ZERO)) else { continue };
        for p in snap.entities.iter().filter(|e| e.kind == crate::engine::snapshot::ViewKind::Projectile && e.army == 1) {
            if !seen.insert(p.id) {
                continue;
            }
            let trails: Vec<u32> = snap.effects.iter().filter(|f| f.entity == p.id && f.kind == crate::engine::snapshot::EffectViewKind::Trail).map(|f| f.id).collect();
            for &(id, from, to) in h.scene.stage.particles.trails_laid.iter().filter(|l| trails.contains(&l.0)) {
                assert!(from.distance(at) < 0.25, "shot {}: trail {id} starts {:.2} from the muzzle ({from} -> {to}, muzzle {at})", p.id, from.distance(at));
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "no shot trails laid to check");
}

/// Largest distance between where the sim poses each bone of `id`
/// (`sim::pose`, used for muzzles and `GetPosition(bone)`) and where the
/// renderer draws it; how many bones were compared; the largest distance of a
/// drawn bone from its rest pose.
fn sim_vs_drawn_bones(h: &Harness, id: u32) -> (f32, usize, f32) {
    let lua = h.engine.sim_lua();
    let world = lua.app_data_ref::<crate::engine::sim::entity::EntityWorld>().expect("world");
    let e = world.get(id).expect("entity");
    let bones = e.cold.skeleton.as_ref().map_or(0, |s| s.bones.len());
    let mut worst = (0.0f32, 0, 0.0f32);
    for b in 0..bones as u32 {
        let Some(m) = h.scene.bone_world(id, b) else { continue };
        let drawn = m.transform_point3(Vec3::ZERO);
        let (x, y, z) = crate::engine::api::entity::posed_bone(lua, e, Some(b)).0.to_f64();
        let d = drawn.distance(Vec3::new(x as f32, y as f32, z as f32));
        worst = (worst.0.max(d), worst.1 + 1, worst.2);
        // How far the pose moved it from rest (proves something was posed).
        let (rx, ry, rz) = e.bone_world_position(Some(b)).to_f64();
        worst.2 = worst.2.max(Vec3::new(rx as f32, ry as f32, rz as f32).distance(drawn));
    }
    worst
}

/// The sim poses bones where they are drawn: the Fatboy with its turrets
/// aimed (aim manipulators), and a walking Hunter bot mid-stride (walk
/// clip), so projectiles leave from the drawn muzzles.
#[test]
fn sim_bone_poses_match_drawn_bones() {
    let Some(mut h) = Harness::new(Some("tests/scenarios/fatboy.lua"), false, None) else { return };
    h.engine
        .sim_lua()
        .load("local u = CreateUnitHPR('url0106', 'ARMY_1', 400, GetTerrainHeight(400, 600), 600, 0, 0, 0) rawset(_G, 'TestBot', u) IssueMove({u}, {440, 0, 600})")
        .exec()
        .expect("bot");
    h.ticks(80);
    h.settle();
    h.ticks(3);
    let fatboy = fatboy_id(&h);
    let bot: u32 = h.engine.sim_lua().load("return tonumber(TestBot:GetEntityId())").eval().expect("bot id");
    {
        let m = h.engine.sim_lua().app_data_ref::<crate::engine::sim::manipulator::Manipulators>().expect("manipulators");
        let walking = m.of(bot).any(|m| matches!(&m.kind, crate::engine::sim::manipulator::ManipulatorKind::Animator(a) if a.clip.is_some() && a.time > crate::engine::sim::math::Fx::ZERO));
        assert!(walking, "the bot should be mid walk clip");
    }
    for (name, id) in [("fatboy", fatboy), ("hunter bot", bot)] {
        let (worst, n, moved) = sim_vs_drawn_bones(&h, id);
        assert!(n > 5, "{name}: only {n} bones drawn");
        assert!(moved > 0.05, "{name}: no bone is posed away from rest ({moved:.3}); nothing tested");
        // Slerp (renderer) vs normalised lerp (sim) between clip keyframes,
        // and f32 vs fixed point: a few hundredths at most.
        assert!(worst < 0.05, "{name}: a bone is {worst:.3} from where it is drawn");
    }
}

/// Frame cost with the 16-army stress (16k land units, SCMP_030-sized map):
/// CPU prepare (interpolation, instances, poses) and draw + GPU wait at
/// 1920x1080, zoomed out over the whole map and in over one army. Measurement:
/// `cargo test --release --bin rts-core-engine frame_cost_16k -- --ignored --nocapture`.
#[test]
#[ignore]
fn frame_cost_16k() {
    let Some(mut h) = Harness::new_in(Some("dev/scenes/stress/stress.lua"), false, Some("/maps/stress_16/stress_16_scenario.lua"), std::path::Path::new("dev/vault")) else { return };
    // `FRAME_COST_VIEW=<army>`: seen as that army, fog of war on (its
    // side's vision circles drawn).
    h.request.lock().unwrap().view = crate::engine::snapshot::View::of_focus_army(std::env::var("FRAME_COST_VIEW").ok().and_then(|v| v.parse().ok()));
    h.ticks(60);
    h.settle();
    h.ticks(2);
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width: 1920, height: 1080, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    h.resize(1920, 1080);
    // As the game draws: only what's in view is posed and drawn.
    h.scene.record_all_bones = false;
    let units = h.scene.frame_entities().iter().filter(|e| e.kind == crate::engine::snapshot::ViewKind::Unit).count();
    let first = h.scene.frame_entities().iter().find(|e| e.kind == crate::engine::snapshot::ViewKind::Unit).map(|e| e.position).unwrap_or([0.0; 3]);
    let (w, d) = h.scene.map_size.unwrap_or((1024.0, 1024.0));
    for (name, at, dist) in [("whole map", Vec3::new(w / 2.0, 0.0, d / 2.0), w.max(d)), ("one army", Vec3::from_array(first), 120.0)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = at;
            c.zoom = dist.clamp(c.min_zoom, c.max_zoom);
        }
        let mut prep = f64::MAX;
        let mut draw = f64::MAX;
        let iters: u32 = std::env::var("FRAME_COST_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        for _ in 0..iters {
            let t = Instant::now();
            h.frame();
            prep = prep.min(t.elapsed().as_secs_f64() * 1000.0);
            let t = Instant::now();
            h.queue.submit(h.scene.draw(&h.device, &view, None, None).into_iter().map(|e| e.finish()));
            let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
            draw = draw.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        eprintln!("frame_cost_16k {name}: {units} units, {} entities ({} meshes drawn), {} vision circles; prepare {prep:.2} ms, draw + GPU {draw:.2} ms", h.scene.frame_entities().len(), h.scene.drawn_meshes(&h.device, &h.queue).len(), h.scene.vision_circles().len());
    }
}

/// The water's cost with a fleet on it (`dev/scenes/stress/naval.lua`: up to
/// 2,000 ships on Seton's Clutch) at High Fidelity, 1920x1080: CPU prepare
/// and draw + GPU wait, best of the runs, with the water's unit reflection
/// pass on and off, zoomed out over the water and in over the fleet.
/// Measurement:
/// `cargo test --release --bin rts-core-engine frame_cost_water -- --ignored --nocapture`.
#[test]
#[ignore]
fn frame_cost_water() {
    let Some(mut h) = Harness::new(Some("dev/scenes/stress/naval.lua"), false, None) else { return };
    h.ticks(30);
    h.settle();
    h.ticks(2);
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width: 1920, height: 1080, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    h.resize(1920, 1080);
    h.scene.record_all_bones = false;
    let ships = h.scene.frame_entities().iter().filter(|e| e.kind == crate::engine::snapshot::ViewKind::Unit).count();
    assert!(ships > 500, "only {ships} ships placed");
    let iters: u32 = std::env::var("FRAME_COST_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
    for (name, at, dist) in [("whole water", Vec3::new(600.0, 0.0, 710.0), 650.0f32), ("over the fleet", Vec3::new(560.0, 0.0, 700.0), 160.0f32)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = at;
            c.zoom = dist.clamp(c.min_zoom, c.max_zoom);
        }
        // Warm up, then on and off every other frame (the frame times drift
        // over a run), the best of each.
        for _ in 0..20 {
            h.frame();
            h.queue.submit(h.scene.draw(&h.device, &view, None, None).into_iter().map(|e| e.finish()));
            let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
        }
        let mut best = [[f64::MAX; 2]; 2];
        for i in 0..iters * 2 {
            let on = i % 2 == 0;
            h.scene.water_reflections = on;
            let t = Instant::now();
            h.frame();
            let prep = t.elapsed().as_secs_f64() * 1000.0;
            let t = Instant::now();
            h.queue.submit(h.scene.draw(&h.device, &view, None, None).into_iter().map(|e| e.finish()));
            let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
            let draw = t.elapsed().as_secs_f64() * 1000.0;
            let b = &mut best[on as usize];
            b[0] = b[0].min(prep);
            b[1] = b[1].min(draw);
        }
        h.scene.water_reflections = true;
        let drawn = h.scene.drawn_meshes(&h.device, &h.queue).len();
        eprintln!(
            "frame_cost_water {name}: {ships} ships, {drawn} entities in view; reflections on: prepare {:.2} ms, draw + GPU {:.2} ms; off: prepare {:.2} ms, draw + GPU {:.2} ms",
            best[1][0], best[1][1], best[0][0], best[0][1]
        );
    }
}

/// Draws the scene offscreen at `w` x `h` and reads it back as RGBA8.
fn render_rgba(h: &mut Harness, w: u32, ht: u32) -> Vec<u8> {
    render_views_rgba(h, w, ht, Vec::new())
}

/// [`render_rgba`] with these world views (none: the main camera fills
/// the frame).
fn render_views_rgba(h: &mut Harness, w: u32, ht: u32, views: Vec<super::camera::View>) -> Vec<u8> {
    // The scene's pipelines are built for the harness's BGRA target.
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("golden"),
        size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    h.resize(w, ht);
    if views.is_empty() {
        if let Some(c) = h.world.camera_mut() {
            c.aspect = w as f32 / ht as f32;
        }
    } else {
        h.world.set_views(views);
    }
    h.sync();
    h.scene.prepare(&h.device, &h.queue);
    let row = (w * 4).div_ceil(256) * 256;
    let buffer = h.device.create_buffer(&wgpu::BufferDescriptor { label: Some("readback"), size: (row * ht) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let drawn = h.scene.draw(&h.device, &view, None, None);
    let mut enc = h.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(ht) } },
        wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
    );
    h.queue.submit(drawn.into_iter().map(|e| e.finish()).chain([enc.finish()]));
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
    let data = slice.get_mapped_range();
    let mut out = Vec::with_capacity((w * ht * 4) as usize);
    for y in 0..ht {
        for px in data[(y * row) as usize..(y * row + w * 4) as usize].chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    out
}

/// Compares `rgba` with `tests/golden/images/<name>.png` (or writes it with
/// `UPDATE_GOLDEN=1`), see `render/golden.rs`. Tolerant of GPU / driver
/// rounding: mean channel difference under 2, and under 1% of pixels off
/// by more than 32 in any channel. A failing frame is saved beside it as
/// `<name>.actual.png`, with `<name>.diff.png`.
fn golden_image(name: &str, rgba: &[u8], w: u32, h: u32) {
    golden_image_within(name, rgba, w, h, super::golden::Tolerance::SCENE);
}

/// `golden_image` with its own tolerance.
fn golden_image_within(name: &str, rgba: &[u8], w: u32, h: u32, tolerance: super::golden::Tolerance) {
    if let Err(e) = super::golden::check(std::path::Path::new("tests/golden/images"), name, rgba, w, h, tolerance) {
        panic!("{e}");
    }
}

/// Golden images of fixed scenes (no AI, units holding fire, fixed
/// interpolation): the UEF start area close up (terrain shader, decals,
/// trees, models with team colour, sun shadows) and the whole map zoomed
/// out (strategic icons over the ground). Re-record after intended visual changes:
/// `UPDATE_GOLDEN=1 cargo test --bin rts-core-engine golden_images`.
#[test]
fn golden_images() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uel0202', 'uel0303', 'uel0105', 'uel0101'}
            for i = 0, 9 do
                local x, z = 660 + math.mod(i, 5) * 4, 360 + math.floor(i / 5) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 5) + 1], 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
            end
            for i = 0, 3 do
                local u = CreateUnitHPR('ual0201', 'ARMY_2', 670 + i * 4, GetTerrainHeight(670 + i * 4, 380), 380, 0, 3.1, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.ticks(1);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (480, 270);
    for (name, at, dist) in [("start_area", Vec3::new(668.0, 18.0, 366.0), 55.0), ("whole_map", Vec3::new(512.0, 18.0, 512.0), f32::MAX)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = at;
            c.zoom = dist.min(c.max_zoom);
        }
        h.frame();
        h.settle();
        let rgba = render_rgba(&mut h, w, ht);
        golden_image(name, &rgba, w, ht);
    }
}

/// Every look at every Fidelity, against its golden (`look_<look>_<fidelity>`):
/// ships of the four factions off Seton's Clutch's beach, close and nearly
/// level, so their hulls fill much of the frame (a look's unit shaders
/// change 3-4% of the pixels by more than the tolerance at High, 1.3% at
/// Medium) with their reflections, the water (refraction, crests; Low and
/// Medium's flat tints), the beach and the sky behind. (Tanks on the beach
/// and a submerged submarine are spawned too, mostly out of frame.) On
/// FAF's data, with the look forced: the classic and LOUD images pin our
/// ports of their shaders, not those games' own data. Low is the same in
/// every look, and LOUD's Medium is the classic one. Compared with
/// `Tolerance::WATER`'s higher mean (the GPUs' wave filtering).
#[test]
fn looks_and_fidelities() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local function depth(x, z) return GetSurfaceHeight(x, z) - GetTerrainHeight(x, z) end
            local function find(x0, z0, ok)
                for r = 0, 60, 2 do
                    for a = 0, 15 do
                        local x, z = x0 + r * math.cos(a * 0.39), z0 + r * math.sin(a * 0.39)
                        if ok(depth(x, z)) then return x, z end
                    end
                end
                return x0, z0
            end
            for i, id in { 'uel0201', 'url0107', 'ual0201', 'xsl0201' } do
                local x, z = find(392 + i * 5, 872, function(d) return d <= -0.3 end)
                CreateUnitHPR(id, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 2.5, 0):SetFireState(1)
            end
            for i, id in { 'ues0201', 'urs0201', 'uas0201', 'xss0201' } do
                local x, z = find(405 + i * 9, 852, function(d) return d >= 3 end)
                CreateUnitHPR(id, 'ARMY_2', x, GetSurfaceHeight(x, z), z, 0, 1.2, 0):SetFireState(1)
            end
            local x, z = find(430, 846, function(d) return d >= 4 end)
            IssueDive({ CreateUnitHPR('ues0203', 'ARMY_2', x, GetSurfaceHeight(x, z), z, 0, 0.4, 0) })
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(40);
    h.settle();
    h.ticks(1);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (480, 270);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(426.0, 17.5, 852.0);
        c.zoom = 13.0;
        // Tilted toward level, so the hulls' reflections lie on the water.
        c.spin(0.0, -50.0, w as f32);
    }
    for (look, name) in [(super::look::Look::Classic, "classic"), (super::look::Look::Faf, "faf"), (super::look::Look::Loud, "loud")] {
        for fidelity in 0..3u8 {
            h.settings.look = Some(look);
            h.settings.fidelity = fidelity;
            h.frame();
            h.settle();
            let rgba = render_rgba(&mut h, w, ht);
            // Mostly water: see `Tolerance::WATER`.
            golden_image_within(&format!("look_{name}_{fidelity}"), &rgba, w, ht, super::golden::Tolerance::WATER);
        }
    }
}

/// A camera turned and tilted by Space and the mouse (moho's spin): the
/// start area seen from the east, nearly level, against its golden; a tank
/// projects into the frame and the ground picked under it is the tank's.
#[test]
fn spun_camera_image() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uel0202', 'uel0303', 'uel0105', 'uel0101'}
            for i = 0, 9 do
                local x, z = 660 + math.mod(i, 5) * 4, 360 + math.floor(i / 5) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 5) + 1], 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.ticks(1);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (480, 270);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 366.0);
        c.zoom = 60.0;
        // A quarter turn to face west (from the east), tilted toward level.
        c.spin(-(w as f32) / 4.0, -40.0, w as f32);
    }
    h.settle();
    let rgba = render_rgba(&mut h, w, ht);
    golden_image("spun_camera", &rgba, w, ht);
    let cam = *h.world.camera().unwrap();
    assert!((cam.heading + std::f32::consts::FRAC_PI_2).abs() < 1e-3, "faces west: {}", cam.heading);
    let tank = h.scene.frame_entities().iter().find(|e| e.kind == crate::engine::snapshot::ViewKind::Unit).copied().expect("a tank");
    let [x, y] = cam.project(Vec3::from_array(tank.position) + Vec3::Y * 0.3, [w as f32, ht as f32]).expect("in front");
    assert!(x >= 0.0 && y >= 0.0 && x < w as f32 && y < ht as f32, "the tank is in view: {x}, {y}");
    let g = h.world.ground_at(x, y).expect("ground");
    assert!((g.x - tank.position[0]).abs() < 3.0 && (g.z - tank.position[2]).abs() < 3.0, "ground {g} under the tank");
}

/// Spread orders (FAF's spread attack, or units spread out): every unit has
/// its own waypoints and lines, drawn close up (waypoint icons following the
/// ground) and further out, against their goldens.
#[test]
fn spread_orders_command_graph_images() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local out = {}
            for i = 0, 47 do
                local x, z = 640 + math.mod(i, 8) * 8, 330 + math.floor(i / 8) * 8
                local u = CreateUnitHPR('uel0201', 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
                u:SetSpeedMult(0)
                for w = 1, 3 do
                    local tx, tz = 620 + math.mod(i * 37 + w * 101, 110), 310 + math.mod(i * 53 + w * 71, 90)
                    IssueMove({ u }, Vector(tx, GetTerrainHeight(tx, tz), tz))
                end
                table.insert(out, tonumber(u:GetEntityId()))
            end
            return out
            "#,
        )
        .eval()
        .expect("spawn");
    let mut selection: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    selection.sort_unstable();
    h.input.selection = selection.clone();
    h.input.show_orders = true;
    h.request.lock().unwrap().selection = selection;
    h.ticks(3);
    h.settle();
    h.ticks(2);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (960, 540);
    for (name, dist) in [("spread_orders_close", 100.0), ("spread_orders_far", 350.0)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(668.0, 18.0, 352.0);
            c.zoom = dist;
        }
        h.frame();
        h.settle();
        let rgba = render_rgba(&mut h, w, ht);
        golden_image(name, &rgba, w, ht);
    }
}

/// Big selections' own range rings against their goldens: a blob of
/// tanks with artillery inside (minimum range lines), a ring of tanks whose
/// lines all cross its centre, and a hollow ring of tanks, close up and
/// further out; and the same with every grid cell's list overflowed.
#[test]
fn selected_range_ring_images() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local out = {}
            local function put(bp, x, z)
                local u = CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
                u:SetSpeedMult(0)
                table.insert(out, tonumber(u:GetEntityId()))
            end
            for i = 0, 119 do
                put('uel0201', 650 + math.mod(i, 12) * 3, 340 + math.floor(i / 12) * 3)
            end
            for i = 0, 5 do
                put('uel0103', 655 + i * 5, 352)
            end
            for i = 0, 31 do
                local a = i * math.pi / 16
                put('uel0201', 600 + 18 * math.cos(a), 400 + 18 * math.sin(a))
                put('uel0201', 730 + 40 * math.cos(a), 400 + 40 * math.sin(a))
            end
            return out
            "#,
        )
        .eval()
        .expect("spawn");
    let mut selection: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    selection.sort_unstable();
    h.input.selection = selection.clone();
    h.request.lock().unwrap().selection = selection;
    let kind = |k: &str| crate::engine::snapshot::RANGE_KINDS.iter().position(|n| *n == k).unwrap();
    let mut styles = vec![None; crate::engine::snapshot::RANGE_KINDS.len()];
    styles[kind("DIRECTFIRE")] = Some(rts_core_engine::ui::RangeStyle { colors: [[1.0, 0.17, 0.17, 0.0]; 3], inner: [0.02, 2.0], outer: [0.04, 4.0] });
    styles[kind("INDIRECTFIRE")] = Some(rts_core_engine::ui::RangeStyle { colors: [[1.0, 0.8, 0.1, 0.1]; 3], inner: [0.02, 2.0], outer: [0.04, 4.0] });
    h.input.range_styles = std::sync::Arc::new(styles);
    h.ticks(3);
    h.settle();
    h.ticks(2);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    h.settings.smaa = false;
    let (w, ht) = (960, 540);
    for (name, at, dist) in [("rings_blob_close", Vec3::new(668.0, 18.0, 356.0), 155.0), ("rings_blob_far", Vec3::new(668.0, 18.0, 370.0), 480.0), ("rings_circles", Vec3::new(665.0, 18.0, 400.0), 350.0)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = at;
            c.zoom = dist;
        }
        h.frame();
        h.settle();
        let rgba = render_rgba(&mut h, w, ht);
        golden_image(name, &rgba, w, ht);
        // Every cell's list overflowed: each pixel tests all its group's
        // rings. The ring lines (opaque red and yellow) are the same pixels;
        // the rest of the scene can differ a little between two renders.
        let lists = render_rgba(&mut h, w, ht);
        h.scene.set_range_list_limit(Some(0));
        let over = render_rgba(&mut h, w, ht);
        let ring = |p: &[u8]| p[0] > 200 && p[2] < 100;
        let (mut lines, mut off) = (0, 0);
        for (a, b) in lists.chunks_exact(4).zip(over.chunks_exact(4)) {
            if ring(a) || ring(b) {
                lines += 1;
                assert_eq!(a, b, "{name}: the overflow path draws the lines the lists do");
            } else {
                off += (a != b) as usize;
            }
        }
        assert!(lines > 500, "{name}: ring lines drawn ({lines} pixels)");
        assert!(off * 100 < (w * ht) as usize, "{name}: {off} other pixels differ");
        h.scene.set_range_list_limit(None);
    }
}

/// The bloom adds what the real game's does to plain ground and water
/// (Seton's Clutch, bloom on against off; the real game: +1 a channel on
/// mid-tone land, none below 42 / 255, exactly 0 on open water). The
/// terrain's glow (0.01) is 2 / 255 in the game's frame alpha: as 3 / 255
/// the grass gained 5-6 levels and the water 9-13.
#[test]
fn bloom_gain_on_ground_and_water() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(3);
    h.settle();
    h.ticks(1);
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (480, 270);
    h.resize(w, ht);
    // Each channel's gain a pixel, bloom on against off, looking at `at`.
    let mut gains = |at: Vec3, zoom: f32| {
        let c = h.world.camera_mut().expect("camera");
        c.target = at;
        c.zoom = zoom;
        h.frame();
        h.settle();
        h.settings.bloom = false;
        let off = render_views_rgba(&mut h, w, ht, Vec::new());
        h.settings.bloom = true;
        let on = render_views_rgba(&mut h, w, ht, Vec::new());
        off.chunks_exact(4).zip(on.chunks_exact(4)).map(|(a, b)| [0, 1, 2].map(|i| (a[i], b[i] as i32 - a[i] as i32))).collect::<Vec<_>>()
    };
    // Grass on the south-west plateau: red and green (about 70) gain one
    // level, blue (about 36) next to none (0.15 in the real game).
    let grass = gains(Vec3::new(345.0, 19.0, 900.0), 40.0);
    let share = |i: usize, gain: i32| grass.iter().filter(|p| (48..112).contains(&p[i].0) && p[i].1 == gain).count() as f32 / grass.iter().filter(|p| (48..112).contains(&p[i].0)).count().max(1) as f32;
    assert!(share(0, 1) > 0.9 && share(1, 1) > 0.9, "mid-tone ground gains one level: red {} green {}", share(0, 1), share(1, 1));
    let blue = grass.iter().map(|p| p[2].1).sum::<i32>() as f32 / grass.len() as f32;
    assert!(blue < 0.4, "the grass's dark blue (under 42 / 255) gains next to nothing: {blue}");
    // Open water in the middle of the map.
    let water = gains(Vec3::new(512.0, 18.5, 700.0), 120.0);
    let lit = water.iter().filter(|p| p.iter().any(|c| c.1 != 0)).count();
    assert!(water.iter().filter(|p| p[2].0 > p[0].0 + 40).count() * 10 > water.len() * 9, "the view is open water");
    assert!(lit * 50 < water.len(), "open water doesn't bloom: {lit} of {} pixels changed", water.len());
}

/// FAF's split view: two world views side by side, each drawing its own
/// camera into its half (`WorldCamera` close on the UEF start area on the
/// left, `WorldCamera2` over the whole map on the right), matching their
/// golden (`UPDATE_GOLDEN=1` re-records it). Strategic icons are posed per
/// view (the zoomed-out right shows them, the close left doesn't), and a
/// point in a half is picked and found on the ground through that half's
/// camera.
#[test]
fn split_view_draws_each_camera_in_its_half() {
    use super::camera::View;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uel0202', 'uel0303', 'uel0105', 'uel0101'}
            for i = 0, 9 do
                local x, z = 660 + math.mod(i, 5) * 4, 360 + math.floor(i / 5) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 5) + 1], 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.ticks(1);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    let (w, ht) = (480, 270);
    let views = vec![View { camera: "WorldCamera".into(), rect: [0.0, 0.0, 237.0, 270.0], shapes: None }, View { camera: "WorldCamera2".into(), rect: [243.0, 0.0, 480.0, 270.0], shapes: None }];
    h.resize(w, ht);
    h.world.set_views(views.clone());
    for (name, at, dist) in [("WorldCamera", Vec3::new(668.0, 18.0, 366.0), 31.0f32), ("WorldCamera2", Vec3::new(512.0, 18.0, 512.0), f32::MAX)] {
        let c = h.world.cameras.get_mut(name).expect("a camera per view");
        c.target = at;
        c.zoom = dist.min(c.max_zoom);
    }
    h.frame();
    h.settle();
    let rgba = render_views_rgba(&mut h, w, ht, views.clone());
    golden_image("split_view", &rgba, w, ht);
    // The gap between the views stays clear: no view draws past its own
    // rectangle. (Without the bloom, which blurs the whole frame, so a
    // bright icon at a view's edge glows a few pixels across.)
    h.settings.bloom = false;
    let rgba = render_views_rgba(&mut h, w, ht, views.clone());
    h.settings.bloom = true;
    let gap = (0..ht).map(|y| &rgba[((y * w + 240) * 4) as usize..((y * w + 240) * 4 + 3) as usize]).filter(|p| p.iter().any(|&c| c > 8)).count();
    assert_eq!(gap, 0, "the gap between the views was drawn over");
    // Icons per view: the far camera's list, not the close one's.
    let shown = h.shown_icons();
    let own = |l: &Vec<u32>| l.iter().filter(|&&id| h.scene.frame_entities().iter().any(|e| e.id == id && e.army == 1)).count();
    assert_eq!(own(&shown[0]), 0, "the close view shows meshes, no icons");
    assert!(own(&shown[1]) >= 10, "the whole-map view shows the tanks' icons: {}", own(&shown[1]));
    assert!(shown[2].is_empty() && shown[super::frame_compute::MINIMAP_VIEW].is_empty(), "no third view, no minimap");
    // Each half picks and finds the ground through its own camera.
    let tank = h.scene.frame_entities().iter().find(|e| e.army == 1 && e.kind == crate::engine::snapshot::ViewKind::Unit).copied().expect("a tank");
    for (v, cam) in views.iter().map(|v| (v, *h.world.cameras.get(&v.camera).unwrap())) {
        let [x, y] = v.project(&cam, Vec3::from_array(tank.position) + Vec3::Y * 0.3).expect("in front");
        assert!(v.contains(x, y), "{}: the tank projects into its view", v.camera);
        let g = h.world.ground_at(x, y).expect("ground");
        assert!((g.x - tank.position[0]).abs() < 3.0 && (g.z - tank.position[2]).abs() < 3.0, "{}: ground {g} under the tank", v.camera);
    }
    let close = &views[0];
    let cam = *h.world.cameras.get(&close.camera).unwrap();
    let [x, y] = close.project(&cam, Vec3::from_array(tank.position) + Vec3::Y * 0.3).unwrap();
    assert!(h.world.pick(x, y).is_some(), "the close view picks the tank under the point");
}

/// With a renderer attached, each beat's `Sync` table reaches the scene
/// for the user layer (the AIs' units fill `Sync.UnitData` etc.).
#[test]
fn sim_sync_tables_reach_the_renderer() {
    let Some(mut h) = Harness::new(None, true, None) else { return };
    h.ticks(60);
    assert!(!h.world.pending_sync.is_empty(), "no Sync copies arrived");
}

/// The session's armies reach the scene for the user layer
/// (GetArmiesTable: names, factions, colours).
#[test]
fn armies_reach_the_renderer() {
    let Some(mut h) = Harness::new(None, true, None) else { return };
    h.ticks(2);
    let armies = h.world.armies.clone().expect("armies with the first snapshot");
    assert!(armies.len() >= 2 && armies.iter().all(|a| (1..=4).contains(&a.faction)), "{armies:?}");
}

/// The sim's alliances reach the scene for the user layer (IsAlly):
/// every army has its alliance with each other one set up at start.
#[test]
fn alliances_reach_the_renderer() {
    use crate::engine::sim::army::Alliance;
    let Some(mut h) = Harness::new(None, true, None) else { return };
    h.ticks(2);
    let a = h.world.alliances.clone().expect("alliances with the first snapshot");
    assert!(a.iter().any(|&(f, t, x)| (f, t) == (1, 2) && x == Alliance::Enemy), "{a:?}");
}

/// The sim's ScenarioInfo reaches the scene for the user layer, with its
/// options and the playable area moho adds.
#[test]
fn scenario_info_reaches_the_renderer() {
    use crate::engine::sync::SyncValue as V;
    let Some(mut h) = Harness::new(None, true, None) else { return };
    h.ticks(2);
    let info = h.world.scenario.clone().expect("scenario with the first snapshot");
    let V::Table(pairs) = &*info else { panic!("not a table") };
    let get = |k: &str| pairs.iter().find(|(key, _)| *key == V::Str(k.into())).map(|(_, v)| v.clone());
    assert_eq!(get("PlayableAreaWidth"), Some(V::Num(1024.0)));
    let Some(V::Table(opts)) = get("Options") else { panic!("no Options") };
    assert!(opts.iter().any(|(k, _)| *k == V::Str("Share".into())));
}

/// Build placement: the sim answers the renderer's query (open ground yes,
/// on top of a structure no) and the structure's mesh is drawn as FAF's
/// `UnitPlace` ghost; the structures around it show their skirts.
/// `GHOST_PNG=<dir>` saves the two frames to look at.
#[test]
fn build_placement_ghost() {
    use crate::render::scene::Ghost;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            for _, p in {{668, 366}, {668, 360}, {662, 366}, {662, 360}, {674, 356}} do
                CreateUnitHPR('ueb1101', 'ARMY_1', p[1], GetTerrainHeight(p[1], p[2]), p[2], 0, 0, 0)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(2);
    let bp = h.world.blueprints.as_ref().unwrap().iter().position(|b| b == "ueb0101").unwrap() as u32;
    let mesh = h.world.blueprint_meshes.as_ref().unwrap()[bp as usize];
    assert_ne!(mesh.mesh, u32::MAX, "the land factory's mesh is sent for placement");
    h.scene.record_all_bones = false;
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(672.0, 18.0, 366.0);
        c.zoom = 40.0;
    }
    for (name, x, want) in [("blocked", 668.0, false), ("open", 684.0, true)] {
        let p = Vec3::new(x, h.scene.height_at(x, 366.0), 366.0);
        h.request.lock().unwrap().placement = vec![("ueb0101".into(), p.to_array())];
        h.ticks(1);
        let answer = h.world.placement.first().cloned().expect("placement answered");
        assert_eq!((answer.0.as_str(), answer.1, answer.3), ("ueb0101", p.to_array(), want), "{name}");
        // The land factory's skirt round the spot, outlined like a queued
        // build's site.
        let site = answer.2.expect("the factory has a skirt");
        assert!(site[0] < p.x && site[2] > p.x && site[1] < p.z && site[3] > p.z, "{name}: skirt {site:?} round the spot");
        h.input.ghost = Some(Ghost { blueprint: bp, position: p, color: if want { [0.0, 216.0 / 255.0, 0.0] } else { [1.0, 0.15, 0.15] }, site: Some(site) });
        h.settle();
        assert!(h.scene.ghost_drawn(), "{name}: ghost drawn");
        assert!(h.scene.graph(0).expect("view prepared").sites.contains(&(site, false)), "{name}: its site outlined");
        // The power generators round it: their skirts outlined too.
        assert_eq!(h.scene.graph(0).expect("view prepared").nearby_sites.len(), 5, "{name}: the standing structures' skirts");
        if let Ok(dir) = std::env::var("GHOST_PNG") {
            let (w, ht) = (640, 360);
            let rgba = render_rgba(&mut h, w, ht);
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&dir).join(format!("ghost_{name}.png"))).unwrap()), w, ht);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
    }
}

/// The held right button's formation preview (moho's `UnitFormationPreview`):
/// zoomed in, each unit's mesh at its slot as a yellow `UnitPlace` ghost
/// raised by its `SizeY` (an aircraft's by its `Physics.Elevation` too);
/// zoomed out past the meshes' last LOD, each unit's `_over` strategic icon
/// in its army's colour instead. `FORMATION_PNG=<dir>` saves the frames.
#[test]
fn formation_preview_ghosts_then_icons() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for i, bp in {'uel0201', 'uel0201', 'uel0103', 'uea0102'} do
                local x, z = 380 + i * 3, 580
                table.insert(ids, tonumber(CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0):GetEntityId()))
            end
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    h.ticks(3);
    h.scene.record_all_bones = false;
    // A row 20 south of the units, facing east.
    let slots: Vec<(u32, [f32; 2])> = ids.iter().enumerate().map(|(i, &id)| (id, [384.0 + i as f32 * 4.0, 600.0])).collect();
    let look = |h: &mut Harness, zoom: f32| {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(390.0, h.scene.height_at(390.0, 600.0), 600.0);
            c.zoom = zoom;
        }
        h.frame();
    };
    let save = |h: &mut Harness, name: &str| {
        if let Ok(dir) = std::env::var("FORMATION_PNG") {
            let (w, ht) = (640, 360);
            let rgba = render_rgba(h, w, ht);
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&dir).join(format!("formation_{name}.png"))).unwrap()), w, ht);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
    };
    // Zoomed in: a ghost each, no icon.
    look(&mut h, 30.0);
    let (ghosts, icons) = h.world.formation_marks(&slots, 90);
    assert_eq!((ghosts.len(), icons.len()), (4, 0), "{ghosts:?} {icons:?}");
    let elevation = h.world.blueprint_elevation.clone().expect("elevations sent");
    for (g, &(id, [x, z])) in ghosts.iter().zip(&slots) {
        let e = h.world.entity(id).unwrap();
        assert_eq!((g.blueprint, g.facing), (e.blueprint, 90));
        let lift = 2.0 * e.half[1] + elevation[e.blueprint as usize];
        assert!(lift > 0.0 && (g.position - Vec3::new(x, h.world.surface_at(x, z) + lift, z)).length() < 1e-4, "{g:?}");
    }
    let plane = h.world.entity(ids[3]).unwrap();
    assert!(elevation[plane.blueprint as usize] > 5.0 && ghosts[3].position.y > ghosts[0].position.y + 5.0, "the interceptor's ghost at its flying height");
    h.input.formation_ghosts = ghosts;
    h.settle();
    assert_eq!(h.scene.formation_ghosts(), 4, "every ghost's mesh drawn");
    save(&mut h, "ghosts");
    // A unit that died shows nothing.
    assert_eq!(h.world.formation_marks(&[(u32::MAX - 1, [384.0, 600.0])], 0).0.len(), 0);
    // Zoomed out past the meshes: the icons, each unit's `_over` texture in
    // the army's colour, centred where its slot is on screen.
    look(&mut h, 600.0);
    let (ghosts, icons) = h.world.formation_marks(&slots, 90);
    assert_eq!((ghosts.len(), icons.len()), (0, 4), "{ghosts:?} {icons:?}");
    let army = h.world.army_rgb[0];
    for q in &icons {
        assert!(q.texture.starts_with("/textures/ui/common/game/strategicicons/") && q.texture.ends_with("_over.dds"), "{q:?}");
        assert_eq!((q.color, q.uv), (army, [0.0, 0.0, 1.0, 1.0]));
        assert!(q.rect[2] - q.rect[0] >= 8.0 && q.rect[0].fract() == 0.0, "{q:?}");
    }
    assert!(icons[0].rect[0] < icons[1].rect[0], "left to right as the slots are");
    // Drawn with the strategic icons' shader: the grey fill in the army's
    // colour.
    h.input.formation_ghosts = ghosts;
    h.frame();
    assert_eq!(h.scene.formation_ghosts(), 0);
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = h.icon_renderer();
    let (w, ht) = (h.world.head_views(0)[0].rect[2] as u32, h.world.head_views(0)[0].rect[3] as u32);
    ui.icon_quads = icons.clone();
    h.scene.sync_icons(&h.device, &h.queue, &mut ui);
    ui.prepare(&h.device, &h.queue, &[&[rts_core_engine::ui::controls::DrawItem::Quad { rect: [0.0, 0.0, w as f32, ht as f32], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [0.0, 0.0, 0.0, 1.0], tiled: false }]], super::ui::WorldIcons { at: 1, views: 0 }, [w as f32, ht as f32]);
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("formation icon test"),
        size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &super::ui::target_view_formats(format),
    });
    let view = target.create_view(&Default::default());
    let mut enc = h.device.create_command_encoder(&Default::default());
    ui.draw(&h.device, &mut enc, &target, None);
    h.queue.submit([enc.finish()]);
    let data = texture_levels(&h, &view).remove(0);
    let want = army.map(|c| (c * 255.0).round() as u8);
    for q in &icons {
        let [l, t, r, b] = q.rect.map(|v| v as u32);
        let tinted = (l..r).flat_map(|x| (t..b).map(move |y| (x, y))).filter(|&(x, y)| {
            let i = ((y * w + x) * 4) as usize;
            [data[i + 2], data[i + 1], data[i]].iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1)
        });
        assert!(tinted.count() > 8, "the icon's fill in the army's colour {want:?}: {q:?}");
    }
    save(&mut h, "icons_world");
}

/// Units under construction wear FAF's `<mesh>_build` blueprint and draw
/// with their faction's build-in technique (fraction complete passed on),
/// the UEF build cube with `UEFBuildCube`; the pattern textures load.
/// Visual check: `cargo run -- --script dev/scenes/visual/build_effects.lua`.
#[test]
fn units_under_construction_use_build_shaders() {
    use crate::engine::api::mesh::BuildShader;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local brain = ArmyBrains[1]
            brain:__engine_SetStorage('MASS', 50000) brain:__engine_SetStorage('ENERGY', 500000)
            brain:GiveResource('MASS', 50000) brain:GiveResource('ENERGY', 500000)
            local function at(x, z) return {x, GetTerrainHeight(x, z), z} end
            local uef = CreateUnitHPR('uel0105', 'ARMY_1', 664, GetTerrainHeight(664, 366), 366, 0, 0, 0)
            IssueBuildMobile({uef}, at(668.5, 366.5), 'ueb0101', {})
            local cyb = CreateUnitHPR('url0105', 'ARMY_1', 664, GetTerrainHeight(664, 380), 380, 0, 0, 0)
            IssueBuildMobile({cyb}, at(668.5, 380.5), 'urb0101', {})
            local sera = CreateUnitHPR('xsl0105', 'ARMY_1', 678, GetTerrainHeight(678, 366), 366, 0, 0, 0)
            IssueBuildMobile({sera}, at(682.5, 366.5), 'xsb0101', {})
            "#,
        )
        .exec()
        .expect("spawn");
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 373.0);
        c.zoom = 40.0;
    }
    h.ticks(60);
    h.settle();
    let drawn = h.scene.drawn_build_models(&h.device, &h.queue);
    for style in [BuildShader::Uef, BuildShader::Cybran, BuildShader::Seraphim] {
        let f = drawn.iter().find(|(s, _)| *s == style).unwrap_or_else(|| panic!("{style:?} build model drawn: {drawn:?}")).1;
        assert!(f > 0.0 && f < 1.0, "{style:?} fraction complete {f}");
    }
    assert!(drawn.iter().any(|(s, _)| *s == BuildShader::UefBuildCube), "the UEF build cube: {drawn:?}");
    let failed: Vec<String> = h.scene.asset_failures().into_iter().filter(|f| f.starts_with("secondary")).collect();
    assert!(failed.is_empty(), "build pattern textures load: {failed:?}");
}

/// A Cybran structure going up hides what's behind it: moho draws
/// `CybranBuild` in its depth stage, so the real game shows the structure's
/// nearest surface at 40% over black, not over the ground. A scorch decal
/// laid under a half-built power generator darkens the ground beside it but
/// not the structure; ours used to blend the structure over the ground, so
/// the scorch showed through at 60% and the structure read as glass.
/// Visual check (and against the real game): `dev/probes/maps/probe_cybranbuild`.
#[test]
fn cybran_build_hides_what_is_behind_it() {
    use crate::engine::api::mesh::BuildShader;
    use crate::engine::sim::math::Fx;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local brain = ArmyBrains[1]
            brain:__engine_SetStorage('MASS', 50000) brain:__engine_SetStorage('ENERGY', 500000)
            brain:GiveResource('MASS', 50000) brain:GiveResource('ENERGY', 500000)
            local e = CreateUnitHPR('url0105', 'ARMY_1', 668, GetTerrainHeight(668, 370), 370, 0, 0, 0)
            IssueBuildMobile({e}, {668, GetTerrainHeight(668, 366), 366}, 'urb1101', {})
            ForkThread(function()
                while not (e:GetFocusUnit() and e:GetFocusUnit():GetFractionComplete() > 0.1) do WaitTicks(1) end
                ProbeFocus = e:GetFocusUnit()
                IssueClearCommands({e})
            end)
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(80);
    let id: String = h.engine.sim_lua().load("return ProbeFocus:GetEntityId()").eval().expect("the structure going up");
    let id: u32 = id.parse().expect("entity id");
    // Half built; its engineer stopped, so the fraction stays put (and no
    // beams cross it).
    if let Some(mut w) = h.engine.sim_lua().app_data_mut::<crate::engine::sim::entity::EntityWorld>() {
        w.get_mut(id).expect("power generator").fraction_complete = Fx::from_num(0.5);
    }
    h.scene.record_all_bones = false;
    h.settings.smaa = false;
    let ground = h.scene.height_at(668.5, 366.5);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.5, ground, 366.5);
        c.zoom = 9.0;
    }
    h.ticks(30);
    h.settle();
    let drawn = h.scene.drawn_build_models(&h.device, &h.queue);
    assert!(drawn.iter().any(|&(s, f)| s == BuildShader::Cybran && (f - 0.5).abs() < 0.01), "the Cybran build mesh draws at 50%: {drawn:?}");
    let (w, ht) = (480, 270);
    let bare = render_rgba(&mut h, w, ht);
    h.engine.sim_lua().load("CreateDecal({668.5, GetTerrainHeight(668.5, 366.5), 366.5}, 0, 'scorch_001_albedo', '', 'Albedo', 9, 9, 1000, 0, 1)").exec().expect("decal");
    h.ticks(1);
    h.settle();
    let scorched = render_rgba(&mut h, w, ht);
    if let Ok(dir) = std::env::var("CYBRAN_BUILD_PNG") {
        for (name, img) in [("bare", &bare), ("scorched", &scorched)] {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&dir).join(format!("cybran_build_{name}.png"))).unwrap()), w, ht);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(img).unwrap();
        }
    }
    // Mean luma of the 7x7 pixels round world point (x, z).
    let patch = |img: &[u8], x: f32, z: f32| {
        let [sx, sy] = h.world.camera().unwrap().project(Vec3::new(x, h.scene.height_at(x, z), z), [w as f32, ht as f32]).expect("on screen");
        let mut sum = 0.0;
        for dy in -3..=3 {
            for dx in -3..=3 {
                let i = (((sy as i32 + dy) as u32 * w + (sx as i32 + dx) as u32) * 4) as usize;
                sum += 0.299 * img[i] as f32 + 0.587 * img[i + 1] as f32 + 0.114 * img[i + 2] as f32;
            }
        }
        sum / 49.0
    };
    // The ground beside it (outside the 2x2 skirt): the scorch drew.
    let (beside_bare, beside_scorched) = (patch(&bare, 670.5, 366.5), patch(&scorched, 670.5, 366.5));
    assert!(beside_scorched < beside_bare - 8.0, "the scorch darkens the ground beside the structure: {beside_bare:.1} -> {beside_scorched:.1}");
    // The structure itself: the same over either ground.
    let (on_bare, on_scorched) = (patch(&bare, 668.5, 366.5), patch(&scorched, 668.5, 366.5));
    assert!((on_bare - on_scorched).abs() < 2.0, "the ground doesn't show through the structure: {on_bare:.1} over bare ground, {on_scorched:.1} over the scorch");
}

/// Build beams draw with their texture wrapping along the beam (FA's
/// `BeamPS` samples `ParticleSampler0Wrap`): the Seraphim engineer's
/// `ser_plasma04` beams scroll by `VShift` and, clamped, showed only the
/// texture's black edge row. Visual check:
/// `cargo run -- --no-ai --script dev/scenes/visual/build_beams.lua --camera 394,610,36`.
#[test]
fn build_beams_wrap_their_texture() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local brain = ArmyBrains[1]
            brain:__engine_SetStorage('MASS', 50000) brain:__engine_SetStorage('ENERGY', 500000)
            brain:GiveResource('MASS', 50000) brain:GiveResource('ENERGY', 500000)
            local sera = CreateUnitHPR('xsl0105', 'ARMY_1', 668, GetTerrainHeight(668, 374), 374, 0, 0, 0)
            IssueBuildMobile({sera}, {668.5, GetTerrainHeight(668.5, 366.5), 366.5}, 'xsb0101', {})
            "#,
        )
        .exec()
        .expect("spawn");
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 370.0);
        c.zoom = 30.0;
    }
    h.ticks(60);
    h.settle();
    let beams = h.scene.stage.particles.beam_draws();
    let seraphim: Vec<_> = beams.iter().filter(|(t, _)| t.contains("ser_plasma04")).collect();
    assert!(!seraphim.is_empty(), "the Seraphim build beams draw: {beams:?}");
    assert!(seraphim.iter().all(|(_, wrap)| *wrap), "beam textures wrap along the beam: {beams:?}");
}

/// The sim's ground decals reach the map: resource deposit markers (FAF's
/// `CreateSplat`, the hydrocarbon one a 16-bit DDS) and a structure's tarmac
/// (`CreateDecal`, relative texture names) draw, with their textures loaded.
#[test]
fn script_decals_draw() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine.sim_lua().load("CreateUnitHPR('ueb0101', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)").exec().expect("spawn");
    h.ticks(5);
    h.settle();
    let (map, script) = h.scene.map.decal_counts();
    assert!(map > 0, "the map's decals draw");
    assert!(script >= 3, "markers and the factory's albedo + normal tarmac draw: {script} runs");
    let failed: Vec<String> = h.scene.asset_failures().into_iter().filter(|f| f.starts_with("decal")).collect();
    assert!(failed.is_empty(), "decal textures load: {failed:?}");
}

/// Zoomed out past `UI_ResourceLODCutoff` the map's deposits draw as
/// moho's resource icons (their textures load); zoomed in they don't.
#[test]
fn deposits_draw_resource_icons_zoomed_out() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(3);
    h.settle();
    let deposits = h.world.deposits.clone().expect("the map's deposits reach the scene");
    let &(_, x, z, _) = deposits.first().expect("a deposit");
    let at = Vec3::new(x as f32, 0.0, z as f32);
    let view = |h: &mut Harness, distance: f32| {
        let c = h.world.camera_mut().expect("camera");
        c.target = at;
        c.zoom = distance;
        h.frame();
        h.scene.deposit_icons(0)
    };
    assert!(view(&mut h, 400.0) > 0, "icons zoomed out");
    assert_eq!(view(&mut h, 20.0), 0, "no icons zoomed in");
    let failed: Vec<String> = h.scene.asset_failures().into_iter().filter(|f| f.starts_with("resource icon")).collect();
    assert!(failed.is_empty(), "icon textures load: {failed:?}");
}

/// The camera's LOD scale (`cam_SetLOD`, FAF's Level Of Detail option)
/// moves every LOD cutoff: a unit at the camera's target is `distance` deep,
/// so its mesh stops drawing at its last cutoff over the scale, and
/// the resource icons' cutoff moves with it.
#[test]
fn lod_scale_moves_the_cutoffs() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: String = h.engine.sim_lua().load("return CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0):GetEntityId()").eval().expect("spawn");
    let id: u32 = id.parse().expect("entity id");
    h.scene.record_all_bones = false;
    h.ticks(3);
    h.settle();
    let at = Vec3::new(400.0, h.scene.height_at(400.0, 580.0), 580.0);
    let drawn = |h: &mut Harness, distance: f32, scale: f32| {
        let c = h.world.camera_mut().expect("camera");
        (c.target, c.zoom, c.lod_scale) = (at, distance, scale);
        h.frame();
        h.scene.mesh_drawn(&h.device, &h.queue, id)
    };
    // Its last cutoff at scale 1, to 5 units.
    let cutoff = (1..200).map(|i| i as f32 * 5.0).find(|&d| !drawn(&mut h, d, 1.0)).expect("the mesh stops drawing zoomed out") - 5.0;
    assert!(cutoff > 50.0, "drawn up close (last cutoff {cutoff})");
    let past = cutoff + 10.0;
    assert!(!drawn(&mut h, past, 1.0), "past the cutoff at Medium (1.0)");
    assert!(drawn(&mut h, past, 0.7), "drawn there at FAF's Extreme (0.7)");
    assert!(drawn(&mut h, cutoff, 1.0), "drawn at the cutoff at Medium");
    assert!(!drawn(&mut h, cutoff, 1.2), "not drawn there at Low (1.2)");
    // Resource icons show past `UI_ResourceLODCutoff` (75) on the same plane.
    let deposits = h.world.deposits.clone().expect("the map's deposits reach the scene");
    let &(_, x, z, _) = deposits.first().expect("a deposit");
    let icons = |h: &mut Harness, distance: f32, scale: f32| {
        let c = h.world.camera_mut().expect("camera");
        (c.target, c.zoom, c.lod_scale) = (Vec3::new(x as f32, 0.0, z as f32), distance, scale);
        h.frame();
        h.scene.deposit_icons(0)
    };
    assert!(icons(&mut h, 120.0, 1.0) > 0, "icons at 120 at Medium");
    assert_eq!(icons(&mut h, 120.0, 0.5), 0, "none at 120 with a scale of 0.5");
}

/// Trees sway: a pine whose LOD0 is `UndulatingNormalMappedAlpha`
/// draws with FA's undulating vertex motion, by game time: the same frame
/// again with no tick between is the same picture (it stands still while
/// the game is paused, whatever the wall clock does), and ticks later the
/// tree has moved.
#[test]
fn trees_sway_with_game_time() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine.sim_lua().load("CreateProp({400, GetTerrainHeight(400, 580), 580}, '/env/evergreen/props/trees/pine06_big_prop.bp')").exec().expect("spawn");
    h.scene.record_all_bones = false;
    h.ticks(3);
    h.settle();
    h.scene.frozen_time = Some(0.0);
    let at = Vec3::new(400.0, h.scene.height_at(400.0, 580.0) + 4.0, 580.0);
    let c = h.world.camera_mut().expect("camera");
    (c.target, c.zoom) = (at, 14.0);
    h.frame();
    let motion = crate::engine::api::mesh::VertexMotion::Undulating as u32;
    assert!(h.scene.drawn_vertex_motions(&h.device, &h.queue).contains(&motion), "the pine draws with the undulating motion");
    let (w, ht) = (320, 240);
    let differs = |p: &[u8], q: &[u8]| (0..3).any(|i| (p[i] as i32 - q[i] as i32).abs() > 16);
    let changed = |a: &[u8], b: &[u8]| a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| differs(p, q)).count();
    render_rgba(&mut h, w, ht);
    let first = render_rgba(&mut h, w, ht);
    std::thread::sleep(Duration::from_millis(50));
    let again = render_rgba(&mut h, w, ht);
    // A few stray pixels can differ between identical frames: up to 8 of
    // the 76,800 under a loaded full test run. A sway moves 100+ (below).
    let still = changed(&first, &again);
    if still > 16 {
        // Where they are tells GPU noise (scattered) from a wall-clock leak
        // in the tree's motion (clustered on the tree, mid-frame).
        let (mut x0, mut y0, mut x1, mut y1) = (w, ht, 0, 0);
        for (n, _) in first.chunks_exact(4).zip(again.chunks_exact(4)).enumerate().filter(|(_, (p, q))| differs(p, q)) {
            let (x, y) = (n as u32 % w, n as u32 / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        panic!("no game time passed: the tree stands still ({still} pixels changed, within x {x0}..={x1}, y {y0}..={y1} of {w}x{ht})");
    }
    // sin^2 at 0.05 a tick: a sway every 63 ticks; 16 and 32 ticks on, at
    // least one of the two is well away from the first pose.
    let mut moved = 0;
    for _ in 0..2 {
        h.ticks(16);
        moved = moved.max(changed(&first, &render_rgba(&mut h, w, ht)));
    }
    assert!(moved > 100, "the tree moved with game time ({moved} pixels changed)");
}

/// Icon-less units draw nothing past their last LOD cutoff: the
/// Cybran build drones (`ura0001o`, one LOD, no strategic icon) drew small
/// army-coloured marker cubes zoomed out, reading as boxes; moho draws
/// nothing past the last cutoff. The mesh still draws zoomed in. (The
/// blueprint's cutoff of 215 is recalculated by FAF's `blueprints-lod.lua`
/// from the unit's size, so the drone's real single cutoff is about 56; the
/// distances sit either side of it.)
#[test]
fn iconless_units_draw_nothing_past_their_last_cutoff() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: String = h.engine.sim_lua().load("return CreateUnitHPR('ura0001o', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0):GetEntityId()").eval().expect("spawn");
    let id: u32 = id.parse().expect("entity id");
    h.scene.record_all_bones = false;
    h.ticks(3);
    h.settle();
    h.ticks(1);
    let at = Vec3::new(400.0, h.scene.height_at(400.0, 580.0), 580.0);
    let drawn = |h: &mut Harness, distance: f32| {
        let c = h.world.camera_mut().expect("camera");
        (c.target, c.zoom, c.lod_scale) = (at, distance, 1.0);
        h.frame();
        h.scene.mesh_drawn(&h.device, &h.queue, id)
    };
    assert!(drawn(&mut h, 50.0), "the drone's mesh draws zoomed in");
    assert!(!drawn(&mut h, 300.0), "past its last cutoff the mesh doesn't draw");
    // The marker the LOD pass used to stand in for icon-less units drew
    // through the box pipeline; nothing may (the count is the box pass's
    // instance uploads).
    assert_eq!(h.scene.drawn_box_instances(), 0, "nothing stands in past the cutoff");
    let failures = h.scene.asset_failures();
    assert!(failures.is_empty(), "{} assets failed to load:\n{}", failures.len(), failures.join("\n"));
}

/// FAF's Level Of Detail option's console commands set the world camera's
/// LOD scale: `SC_CameraScaleLOD` by level (Extreme's 2.1 reads as High),
/// `cam_SetLOD` by camera name, `cam_DefaultLOD` only for cameras made after.
#[test]
fn level_of_detail_commands_set_the_lod_scale() {
    use crate::render::console::lod;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.settle();
    let scale = |h: &Harness| h.world.camera().expect("camera").lod_scale;
    assert_eq!(scale(&h), 1.0, "Medium by default");
    for (level, want) in [("0", 1.2), ("1", 1.0), ("2", 0.9), ("2.1", 0.9)] {
        lod(&mut h.world, "sc_camerascalelod", level);
        assert_eq!((scale(&h), h.world.default_lod), (want, want), "SC_CameraScaleLOD {level}");
    }
    lod(&mut h.world, "sc_camerascalelod", "3");
    assert_eq!(scale(&h), 0.9, "no level 3");
    lod(&mut h.world, "cam_setlod", "WorldCamera 0.70");
    assert_eq!(scale(&h), 0.7, "FAF's Extreme");
    lod(&mut h.world, "cam_setlod", "WorldCamera2 0.5");
    assert_eq!(scale(&h), 0.7, "another camera's name changes nothing here");
    lod(&mut h.world, "cam_defaultlod", "1.2");
    assert_eq!((scale(&h), h.world.default_lod), (0.7, 1.2), "the default is for new cameras");
}

/// Tread marks and footprints: FAF lays a moving tank's tread marks
/// (`TreadComponent`, once the engine reports the terrain type it starts on)
/// and a walking ACU's footprints (`OnAnimCollision`) as timed splats, which
/// reach the terrain renderer.
#[test]
fn tanks_and_commanders_mark_the_ground() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let spawn = "
        local tank = CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0)
        local acu = CreateUnitHPR('uel0001', 'ARMY_1', 420, GetTerrainHeight(420, 580), 580, 0, 0, 0)
        IssueMove({ tank }, Vector(400, GetTerrainHeight(400, 620), 620))
        IssueMove({ acu }, Vector(420, GetTerrainHeight(420, 620), 620))";
    h.engine.sim_lua().load(spawn).exec().expect("spawn");
    h.ticks(3);
    h.settle();
    h.ticks(60);
    h.settle();
    h.ticks(10);
    let textures = h.scene.map.splat_textures();
    assert!(textures.iter().any(|t| t.contains("tank_treads")), "tank tread marks: {textures:?}");
    assert!(textures.iter().any(|t| t.contains("commanderprint")), "ACU footprints: {textures:?}");
}

/// A one-off `CreateSplat` whose texture hasn't been used yet still lands
/// in a splat ring: its own request starts the texture's load, and it waits
/// for it instead of being dropped.
#[test]
fn a_first_splat_waits_for_its_texture() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.settle();
    assert_eq!(h.scene.map.splat_count("scorch_001"), 0, "no scorch splat yet");
    h.engine.sim_lua().load("CreateSplat({400, GetSurfaceHeight(400, 580), 580}, 0, 'scorch_001_albedo', 2, 2, 200, 60, -1)").exec().expect("splat");
    h.ticks(1);
    h.settle();
    h.ticks(3);
    assert_eq!(h.scene.map.splat_count("scorch_001"), 1, "the first splat of a new texture is laid");
}

/// A timed splat isn't drawn any more once it has faded (its duration, then
/// two seconds), with no other splat laid after it.
#[test]
fn a_faded_splat_leaves_its_ring() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.settle();
    h.engine.sim_lua().load("CreateSplat({400, GetSurfaceHeight(400, 580), 580}, 0, 'scorch_001_albedo', 2, 2, 200, 3, -1)").exec().expect("splat");
    h.ticks(1);
    h.settle();
    h.ticks(20);
    assert_eq!(h.scene.map.splat_count("scorch_001"), 1, "drawn while it lasts");
    h.ticks(40);
    assert_eq!(h.scene.map.splat_count("scorch_001"), 0, "gone once faded");
}

/// The command graph: the selected units' queued orders draw as FAF's
/// styles say. Two tanks sharing a move and a patrol share their two
/// waypoints; a stop (no waypoint texture in FAF's params) draws none; the
/// params and every texture load.
#[test]
fn selected_orders_draw_the_command_graph() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            "local a = CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0)
             local b = CreateUnitHPR('uel0201', 'ARMY_1', 404, GetTerrainHeight(404, 580), 580, 0, 0, 0)
             IssueMove({ a, b }, Vector(420, GetTerrainHeight(420, 640), 640))
             IssuePatrol({ a, b }, Vector(440, GetTerrainHeight(440, 600), 600))
             IssuePatrol({ a, b }, Vector(450, GetTerrainHeight(450, 580), 580))
             -- (Out of build range of both sites: 21 from the factory's, which
             -- it reaches from 14, its 5 + footprint 1 + skirt 8.)
             local e = CreateUnitHPR('uel0105', 'ARMY_1', 372, GetTerrainHeight(372, 590), 590, 0, 0, 0)
             IssueBuildMobile({ e }, Vector(390.5, GetTerrainHeight(390.5, 600.5), 600.5), 'ueb0101', {})
             IssueBuildMobile({ e }, Vector(400, GetTerrainHeight(400, 610), 610), 'ueb1101', {})
             return { tonumber(a:GetEntityId()), tonumber(b:GetEntityId()), tonumber(e:GetEntityId()) }",
        )
        .eval()
        .expect("spawn");
    let mut selection: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    selection.sort_unstable();
    h.input.selection = selection.clone();
    h.request.lock().unwrap().selection = selection;
    h.ticks(3);
    h.settle();
    h.ticks(2);
    // Without Shift: no lines, waypoints or sites (the base game's), but
    // the queued builds' ghosts.
    let g = h.scene.graph(0).expect("view prepared");
    assert!(g.waypoints.is_empty() && g.lines.is_empty() && g.sites.is_empty(), "no command graph without Shift");
    assert_eq!(g.brackets, 3, "brackets show anyway");
    assert_eq!(h.scene.queued_ghosts(), 2, "ghosts show anyway");
    h.input.show_orders = true;
    h.ticks(2);
    let kinds: Vec<u8> = h.scene.graph(0).expect("view prepared").waypoints.iter().map(|w| w.kind).collect();
    use crate::engine::sim::command::CommandKind as K;
    assert_eq!(kinds.iter().filter(|&&k| matches!(K::from_u8(k), Some(K::Move | K::FormMove | K::Patrol | K::FormPatrol))).count(), 3, "one waypoint per shared order: {kinds:?}");
    assert_eq!(kinds.iter().filter(|&&k| K::from_u8(k) == Some(K::BuildMobile)).count(), 2, "{kinds:?}");
    // Build sites: the factory's 8x8 skirt (current), the generator's (queued).
    let mut sites = h.scene.graph(0).expect("view prepared").sites.clone();
    sites.sort_by_key(|s| std::cmp::Reverse(s.1));
    assert_eq!(sites.len(), 2, "{sites:?}");
    let ([x0, z0, x1, z1], current) = sites[0];
    assert!(current && (x1 - x0 - 8.0).abs() < 1e-3 && (z1 - z0 - 8.0).abs() < 1e-3, "factory skirt {:?}", sites[0]);
    assert!(!sites[1].1, "the generator is queued");
    // Ghosts for builds with no structure yet: the generator (and the
    // factory until its construction starts).
    assert_eq!(h.scene.queued_ghosts(), 2, "the factory and generator sites show ghosts");
    // ETAs grow down the queue.
    let etas: Vec<f32> = h.scene.graph(0).expect("view prepared").waypoints.iter().filter(|w| K::from_u8(w.kind) == Some(K::BuildMobile)).map(|w| w.eta).collect();
    assert!(etas.iter().all(|&t| t > 0.0), "{etas:?}");
    // The patrol loop closes: a line from the last patrol waypoint back to
    // the first (commands number in issue order).
    assert_eq!(h.scene.graph(0).expect("view prepared").brackets, 3, "a selection bracket per selected unit");
    let lines = &h.scene.graph(0).expect("view prepared").lines;
    assert!(lines.iter().any(|&(from, to)| from.is_some_and(|f| f > to)), "patrol loop line: {lines:?}");
    let failed: Vec<String> = h.scene.asset_failures().into_iter().filter(|f| f.starts_with("command graph")).collect();
    assert!(failed.is_empty(), "command graph assets load: {failed:?}");
}

/// Queued builds show as ghosts whether or not their engineer is
/// selected (the base game: `probe_rf_visual2` `eng-unsel`), once per
/// order, only the viewing army's.
#[test]
fn queued_builds_ghost_unselected() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            "local e = CreateUnitHPR('uel0105', 'ARMY_1', 372, GetTerrainHeight(372, 590), 590, 0, 0, 0)
             local f = CreateUnitHPR('uel0105', 'ARMY_1', 374, GetTerrainHeight(374, 590), 590, 0, 0, 0)
             IssueBuildMobile({ e, f }, Vector(400, GetTerrainHeight(400, 610), 610), 'ueb1101', {})
             IssueBuildMobile({ e }, Vector(410, GetTerrainHeight(410, 610), 610), 'ueb1101', {})
             local x = CreateUnitHPR('uel0105', 'ARMY_2', 472, GetTerrainHeight(472, 590), 590, 0, 0, 0)
             IssueBuildMobile({ x }, Vector(480, GetTerrainHeight(480, 610), 610), 'ueb1101', {})",
        )
        .exec()
        .expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    h.ticks(2);
    let builds = h.world.debug().map(|d| d.queued_builds.clone()).unwrap_or_default();
    assert_eq!(builds.len(), 2, "the shared order once, ARMY_2's not at all: {builds:?}");
    assert!(builds.iter().all(|b| b.position[0] < 450.0), "{builds:?}");
    assert_eq!(h.scene.queued_ghosts(), 2, "both drawn with nothing selected");
}

/// Over water a queued build's ghost stands where the structure will: a
/// naval factory on the surface, mass storage on the seabed.
#[test]
fn queued_ghosts_over_water_stand_where_they_are_built() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            "local e = CreateUnitHPR('uel0105', 'ARMY_1', 372, GetTerrainHeight(372, 590), 590, 0, 0, 0)
             IssueBuildMobile({ e }, Vector(410, 0, 336), 'ueb0103', {})
             IssueBuildMobile({ e }, Vector(430, 0, 336), 'ueb1106', {})",
        )
        .exec()
        .expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    h.ticks(2);
    let ghosts = h.scene.queued_ghost_positions();
    let at = |x: f32| *ghosts.iter().find(|p| (p.x - x).abs() < 3.0).unwrap_or_else(|| panic!("a ghost near {x}: {ghosts:?}"));
    let (factory, storage) = (at(410.0), at(430.0));
    let (surface, seabed) = (h.scene.surface_at(factory.x, factory.z), h.scene.height_at(storage.x, storage.z));
    assert!(surface - h.scene.height_at(factory.x, factory.z) > 5.0, "deep water there");
    assert_eq!(factory.y, surface, "the factory floats");
    assert_eq!(storage.y, seabed, "storage is on the seabed");
}

/// An order just given draws at once, before the sim has it: a build's
/// ghost always, a move's waypoint with the command graph shown
/// (`pending_orders`).
#[test]
fn orders_draw_before_the_sim_has_them() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("return tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 372, GetTerrainHeight(372, 590), 590, 0, 0, 0):GetEntityId())").eval().expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    assert_eq!(h.scene.queued_ghosts(), 0);
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    let at = |x: f64, z: f64| CommandTarget::Ground(crate::engine::sim::math::FxVec3::from_f64(x, 20.0, z));
    let sent = h.world.latest.as_ref().map_or(0, |l| l.local_acked) + 1;
    let (bps, skirts) = (h.world.blueprints.clone(), h.world.blueprint_skirts.clone());
    let mut pending = crate::render::pending_orders::PendingOrders::default();
    pending.add(CommandKind::BuildMobile, at(400.0, 610.0), false, Some("ueb1101"), &[id], sent, 1, bps.as_deref().map(|b| b.as_slice()), skirts.as_deref().map(|b| b.as_slice()), |id| Some((h.world.drawn_position(id)?, true)));
    pending.add(CommandKind::Move, at(420.0, 640.0), true, None, &[id], sent, 1, None, None, |id| Some((h.world.drawn_position(id)?, true)));
    h.input.pending_orders = pending;
    // A frame, no sim tick: the ghost shows; the move's waypoint only with
    // the graph shown.
    h.frame();
    h.settle();
    assert_eq!(h.scene.queued_ghosts(), 1, "the build's ghost, ahead of the sim");
    assert!(h.scene.graph(0).expect("view prepared").waypoints.is_empty());
    h.input.show_orders = true;
    h.frame();
    let mut kinds: Vec<u8> = h.scene.graph(0).expect("view prepared").waypoints.iter().map(|w| w.kind).collect();
    kinds.sort_unstable();
    assert_eq!(kinds, vec![CommandKind::Move as u8, CommandKind::BuildMobile as u8], "both waypoints, ahead of the sim");
    // Dragged elsewhere, still no tick (a paused game): its ghost moves.
    let command = h.input.pending_orders.builds().next().expect("the build").0;
    assert!(h.input.pending_orders.move_pending(command, at(410.0, 610.0), [410.0, 20.0, 610.0], |_| true));
    h.frame();
    let ghosts = h.scene.queued_ghost_positions();
    assert!(ghosts.len() == 1 && (ghosts[0].x - 410.0).abs() < 1.0, "{ghosts:?}");
}

/// The snapshot that first acknowledges a local command (`local_acked`) is
/// the first whose sim has it: the renderer's drawn-ahead order hands over
/// to the real one with no gap and no frame of both.
#[test]
fn a_local_command_is_acked_by_the_snapshot_that_has_it() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("return tonumber(CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0):GetEntityId())").eval().expect("spawn");
    let (tx, link) = crate::engine::sim::input::channel();
    h.engine.set_input_link(link);
    h.request.lock().unwrap().selection = vec![id];
    h.ticks(2);
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    let target = CommandTarget::Ground(crate::engine::sim::math::FxVec3::from_f64(420.0, 20.0, 640.0));
    tx.send(crate::engine::sim::input::PlayerCommand { army: 1, kind: CommandKind::Move, units: vec![id], target, queue: false, formation: None, facing: None, blueprint: None, count: 0, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None }).unwrap();
    let sent = tx.sent();
    let state = |h: &Harness| {
        let l = h.world.latest.as_ref().expect("a snapshot");
        (l.local_acked >= sent, l.debug.orders.iter().any(|(u, m)| *u == id && !m.is_empty()))
    };
    let mut seen = Vec::new();
    for _ in 0..4 {
        h.ticks(1);
        seen.push(state(&h));
    }
    // Each snapshot: acked exactly when the order is in it.
    assert!(seen.iter().all(|&(acked, has)| acked == has), "{seen:?}");
    assert_eq!((seen[0], seen[3]), ((false, false), (true, true)), "drawn ahead first, then handed over: {seen:?}");
}

/// Holding Shift shows existing orders (issue #9): the command graph draws
/// every unit of the player's army with orders, not only the selection's,
/// and never another army's.
#[test]
fn shift_shows_the_armys_orders() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            "local a = CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 580), 580, 0, 0, 0)
             local b = CreateUnitHPR('uel0201', 'ARMY_1', 430, GetTerrainHeight(430, 580), 580, 0, 0, 0)
             local c = CreateUnitHPR('uel0201', 'ARMY_2', 460, GetTerrainHeight(460, 580), 580, 0, 0, 0)
             IssueMove({ a }, Vector(400, GetTerrainHeight(400, 640), 640))
             IssueMove({ b }, Vector(430, GetTerrainHeight(430, 640), 640))
             IssueMove({ c }, Vector(460, GetTerrainHeight(460, 640), 640))
             return { tonumber(a:GetEntityId()), tonumber(b:GetEntityId()), tonumber(c:GetEntityId()) }",
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    h.input.selection = vec![a];
    h.input.show_orders = true;
    {
        let mut r = h.request.lock().unwrap();
        r.selection = vec![a];
        r.view = crate::engine::snapshot::View::Army(1);
    }
    h.ticks(2);
    let units = |h: &Harness| h.world.debug().map(|d| d.orders.iter().map(|(u, _)| *u).collect::<Vec<u32>>()).unwrap_or_default();
    assert_eq!(units(&h), vec![a], "without Shift: the selection's orders only");
    assert_eq!(h.scene.graph(0).expect("view prepared").waypoints.len(), 1);
    h.request.lock().unwrap().all_orders = true;
    h.ticks(2);
    assert_eq!(units(&h), vec![a, b], "Shift held: the army's orders, not the other army's ({c})");
    assert_eq!(h.scene.graph(0).expect("view prepared").waypoints.len(), 2, "both moves' waypoints draw");
    h.request.lock().unwrap().all_orders = false;
    h.ticks(2);
    assert_eq!(units(&h), vec![a], "Shift released: back to the selection");
    // An enemy selected: no command graph, and no queue for the
    // interface; observers see it.
    assert!(h.engine.sim_lua().load("return IsEnemy(1, 2)").eval::<bool>().unwrap());
    h.input.selection = vec![c];
    {
        let mut r = h.request.lock().unwrap();
        r.selection = vec![c];
        r.selected = Some(c);
    }
    h.ticks(2);
    assert!(units(&h).is_empty(), "the enemy's orders are hidden");
    let sel = h.world.debug().and_then(|d| d.selected.clone()).expect("inspected");
    assert!(sel.path.is_empty() && sel.orders.is_empty(), "and its path and orders in the inspector");
    let queue = |h: &Harness| h.world.debug().and_then(|d| d.units.iter().find(|u| u.id == c).map(|u| u.commands.len()));
    assert_eq!(queue(&h), Some(0), "its details come without its queue");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Observer;
    h.ticks(2);
    assert_eq!(units(&h), vec![c], "an observer sees every army's orders");
    assert_eq!(queue(&h), Some(1));
}

/// Snapshots with a selected unit carry its build restrictions (the
/// interface's locked tech tabs) without re-borrowing the entity world: an
/// ACU's T2/T3 come through restricted.
#[test]
fn selected_unit_details_carry_build_restrictions() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("local u = CreateUnitHPR('uel0001', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0) return tonumber(u:GetEntityId())").eval().expect("spawn");
    h.request.lock().unwrap().selection = vec![id];
    h.ticks(3);
    let detail = h.world.debug().and_then(|d| d.units.iter().find(|u| u.id == id).cloned()).expect("the ACU's details arrive");
    assert!(detail.restricted.iter().any(|b| b == "ueb1201"), "T2 power is restricted for a fresh ACU: {:?}", detail.restricted);
}

/// Props reach the renderer once, then as changes: one created mid-game
/// appears in the drawn entities and disappears when destroyed, and the
/// map's props are all there throughout.
#[test]
fn prop_changes_reach_the_scene() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(2);
    let props = |h: &Harness| h.scene.frame_entities().iter().filter(|e| e.kind == crate::engine::snapshot::ViewKind::Prop).count();
    let before = props(&h);
    assert!(before > 1000, "the map's props are drawn: {before}");
    let id: u32 = h
        .engine
        .sim_lua()
        .load("local p = CreatePropHPR('/env/common/props/hydrocarbonDeposit01_prop.bp', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0) _G.TestProp = p return tonumber(p:GetEntityId())")
        .eval()
        .expect("prop");
    h.ticks(2);
    assert!(h.scene.frame_entities().iter().any(|e| e.id == id), "the new prop is drawn");
    assert_eq!(props(&h), before + 1);
    h.engine.sim_lua().load("TestProp:Destroy()").exec().expect("destroy");
    h.ticks(2);
    assert!(!h.scene.frame_entities().iter().any(|e| e.id == id), "the destroyed prop is gone");
    assert_eq!(props(&h), before);
}


/// A weapon's overlay ring shows its `EffectiveRadius` when it has one: the
/// Fatboy's anti-air guns reach 55 but show 42.
#[test]
fn range_overlay_shows_effective_radius() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine.sim_lua().load("CreateUnitHPR('uel0401', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)").exec().expect("spawn");
    h.ticks(2);
    let bps = h.world.blueprints.clone().unwrap();
    let bp = bps.iter().position(|b| b == "uel0401").unwrap();
    let ranges = h.world.blueprint_ranges.clone().expect("ranges sent");
    let aa = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "ANTIAIR").unwrap() as u8;
    let radii: Vec<f32> = ranges[bp].iter().filter(|r| r.0 == aa).map(|r| r.2).collect();
    assert_eq!(radii, [42.0, 42.0]);
}

/// The strategic range overlays: with a direct fire filter on, a point
/// defence's range shows as a ring in the filter's colour on the ground at
/// its weapon's radius, and nothing changes without the filter.
#[test]
fn range_overlay_rings() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine.sim_lua().load("CreateUnitHPR('ueb2101', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)").exec().expect("spawn");
    h.ticks(2);
    let bps = h.world.blueprints.clone().unwrap();
    let bp = bps.iter().position(|b| b == "ueb2101").unwrap();
    let ranges = h.world.blueprint_ranges.clone().expect("ranges sent");
    let direct = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "DIRECTFIRE").unwrap() as u8;
    let radius = ranges[bp].iter().find(|r| r.0 == direct).expect("its gun's range").2;
    h.scene.record_all_bones = false;
    // The ring's own colour, not anti-aliasing's blend of its edge.
    h.settings.smaa = false;
    let ground = h.scene.height_at(668.0, 366.0);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, ground, 366.0);
        c.zoom = 265.0;
    }
    h.settle();
    let (w, ht) = (640, 360);
    let before = render_rgba(&mut h, w, ht);
    let red = [1.0, 0.17, 0.17, 0.0];
    h.input.range_filters = std::sync::Arc::new(vec![rts_core_engine::ui::OverlayFilter {
        name: "DirectFire".into(),
        colors: [red; 3],
        inner: [0.02, 2.0],
        outer: [0.04, 4.0],
        kinds: 1 << direct,
        members: (0..bps.len()).map(|i| i == bp).collect(),
    }]);
    let after = render_rgba(&mut h, w, ht);
    // A point on the ring, just inside its edge (the line's inside).
    let at = Vec3::new(668.0 + radius - 0.3, h.scene.height_at(668.0 + radius - 0.3, 366.0), 366.0);
    let [x, y] = h.world.camera().unwrap().project(at, [w as f32, ht as f32]).expect("on screen");
    let px = |img: &[u8]| {
        let i = ((y as u32 * w + x as u32) * 4) as usize;
        [img[i], img[i + 1], img[i + 2]]
    };
    let (b, a) = (px(&before), px(&after));
    assert!(a[0] > 200 && a[1] < 120 && a[2] < 120, "ring pixel red: before {b:?}, after {a:?}");
    // No tint inside the ring (the game leaves the ground as it is).
    let inside = Vec3::new(668.0 + radius * 0.5, h.scene.height_at(668.0 + radius * 0.5, 366.0), 366.0);
    let [ix, iy] = h.world.camera().unwrap().project(inside, [w as f32, ht as f32]).unwrap();
    let at = |img: &[u8]| {
        let i = ((iy as u32 * w + ix as u32) * 4) as usize;
        [img[i], img[i + 1], img[i + 2]]
    };
    assert_eq!(at(&before), at(&after), "ground inside the ring unchanged");
    // The placement ghost shows its ranges with no overlay on, each kind in
    // its own overlay's colour.
    h.input.range_filters = std::sync::Arc::new(Vec::new());
    let mut styles = vec![None; crate::engine::snapshot::RANGE_KINDS.len()];
    styles[direct as usize] = Some(rts_core_engine::ui::RangeStyle { colors: [red; 3], inner: [0.02, 2.0], outer: [0.04, 4.0] });
    h.input.range_styles = std::sync::Arc::new(styles);
    let ghost_at = Vec3::new(668.0, h.scene.height_at(668.0, 366.0), 366.0);
    h.input.ghost = Some(crate::render::scene::Ghost { blueprint: bp as u32, position: ghost_at, color: [0.0, 0.85, 0.0], site: None });
    let ghosted = render_rgba(&mut h, w, ht);
    let g = px(&ghosted);
    assert!(g[0] > 200 && g[1] < 120 && g[2] < 120, "the ghost's ring: {g:?}");
    if let Ok(dir) = std::env::var("RANGES_PNG") {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&dir).join("ranges.png")).unwrap()), w, ht);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&after).unwrap();
    }
}

/// The placement ghost of a unit with `AI.ShowAssistRangeOnSelect` (a
/// Cybran engineering station) draws its `GuardScanRadius` too (moho's ghost
/// rings, MohoEngine.dll 0x103b7e50), in the misc overlay's colour; a T1
/// engineer's ghost (no flag) doesn't, and neither do selected stations.
#[test]
fn placement_ghost_shows_its_assist_range() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(2);
    let bps = h.world.blueprints.clone().unwrap();
    let index = |id: &str| bps.iter().position(|b| b == id).unwrap();
    let assist = h.world.blueprint_assist_range.clone().expect("assist ranges sent");
    let station = assist[index("xrb0104")];
    assert!(station > 0.0, "the station's GuardScanRadius");
    assert_eq!(assist[index("uel0105")], 0.0, "no ShowAssistRangeOnSelect");
    let misc = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "MISC").unwrap();
    let yellow = [0.69, 0.57, 0.0, 0.0];
    let mut styles = vec![None; crate::engine::snapshot::RANGE_KINDS.len()];
    styles[misc] = Some(rts_core_engine::ui::RangeStyle { colors: [yellow, yellow, yellow], inner: [0.02, 2.0], outer: [0.04, 4.0] });
    h.input.range_styles = std::sync::Arc::new(styles);
    let rings = |h: &mut Harness| -> Vec<([f32; 4], f32)> { h.range_groups().iter().flat_map(|g| g.rings.iter().map(move |r| (g.color, r.radii[0]))).collect() };
    let at = Vec3::new(668.0, h.scene.height_at(668.0, 366.0), 366.0);
    h.input.ghost = Some(crate::render::scene::Ghost { blueprint: index("xrb0104") as u32, position: at, color: [0.0, 0.85, 0.0], site: None });
    assert!(rings(&mut h).contains(&(yellow, station)), "the station's ghost: its assist ring");
    h.input.ghost = Some(crate::render::scene::Ghost { blueprint: index("uel0105") as u32, position: at, color: [0.0, 0.85, 0.0], site: None });
    assert!(!rings(&mut h).iter().any(|r| r.1 == station), "an engineer's ghost: none");
}

/// A structure still being built draws no rings: a radar upgrading
/// shows only its own ring, not the next tier's, until the upgrade is done.
#[test]
fn unfinished_upgrade_shows_no_range_ring() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local r = CreateUnitHPR('ueb3101', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)
            IssueUpgrade({ r }, 'ueb3201')
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(20);
    let bps = h.world.blueprints.clone().unwrap();
    let ranges = h.world.blueprint_ranges.clone().expect("ranges sent");
    let radar = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "RADAR").unwrap() as u8;
    let radius = |id: &str| ranges[bps.iter().position(|b| b == id).unwrap()].iter().find(|r| r.0 == radar).expect("a radar ring").2;
    let (t1, t2) = (radius("ueb3101"), radius("ueb3201"));
    assert!(t2 > t1);
    let building = |h: &Harness| h.scene.frame_entities().iter().any(|e| bps.get(e.blueprint as usize).is_some_and(|b| b == "ueb3201") && e.build < 1.0);
    assert!(building(&h), "the T2 radar is being built");
    h.input.range_filters = std::sync::Arc::new(vec![rts_core_engine::ui::OverlayFilter {
        name: "Radar".into(),
        colors: [[0.1, 0.4, 0.5, 0.0]; 3],
        inner: [1.0, 1.0],
        outer: [0.02, 2.0],
        kinds: 1 << radar,
        members: bps.iter().map(|b| b == "ueb3101" || b == "ueb3201").collect(),
    }]);
    let radii = |h: &mut Harness| -> Vec<f32> { h.range_groups().iter().flat_map(|g| g.rings.iter().map(|r| r.radii[0])).collect() };
    assert_eq!(radii(&mut h), vec![t1], "only the T1 radar's ring while the upgrade is built");
}

/// Selected units show their build range with no overlay on (moho's
/// `range_RenderSelected`): an engineer's ring at FAF's overlay radius, in
/// the Build Range overlay's selected colour; none once the option is off.
#[test]
fn selected_engineer_shows_its_build_range() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let id: u32 = h.engine.sim_lua().load("return tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0):GetEntityId())").eval().expect("spawn");
    h.ticks(2);
    let bps = h.world.blueprints.clone().unwrap();
    let misc = crate::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "MISC").unwrap();
    let radius = h.world.blueprint_ranges.clone().unwrap()[bps.iter().position(|b| b == "uel0105").unwrap()].iter().find(|r| r.0 as usize == misc).expect("build range").2;
    let yellow = [0.74, 0.61, 0.0, 0.03];
    let mut styles = vec![None; crate::engine::snapshot::RANGE_KINDS.len()];
    styles[misc] = Some(rts_core_engine::ui::RangeStyle { colors: [[0.69, 0.57, 0.0, 0.0], yellow, [0.79, 0.65, 0.0, 0.06]], inner: [0.02, 2.0], outer: [0.04, 4.0] });
    h.input.range_styles = std::sync::Arc::new(styles);
    let rings = |h: &mut Harness| -> Vec<([f32; 4], f32)> { h.range_groups().iter().flat_map(|g| g.rings.iter().map(move |r| (g.color, r.radii[0]))).collect() };
    assert!(rings(&mut h).is_empty(), "nothing selected, no overlay: no rings");
    h.input.selection = vec![id];
    assert_eq!(rings(&mut h), vec![(yellow, radius)], "its build range in the selected colour");
    h.settings.range_selected = false;
    assert!(rings(&mut h).is_empty(), "range_RenderSelected off");
}

/// Selected structures show every ring they have with no overlay on:
/// a point defence's direct fire, artillery's indirect fire with its minimum
/// range, a radar's radar; each in its kind's selected colour.
#[test]
fn selected_units_show_all_their_rings() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for i, bp in { 'ueb2101', 'ueb2303', 'ueb3101' } do
                local x = 640 + i * 15
                table.insert(ids, tonumber(CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, 366), 366, 0, 0, 0):GetEntityId()))
            end
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    h.ticks(2);
    let bps = h.world.blueprints.clone().unwrap();
    let ranges = h.world.blueprint_ranges.clone().unwrap();
    let kind = |k: &str| crate::engine::snapshot::RANGE_KINDS.iter().position(|n| *n == k).unwrap();
    // Each kind its own selected colour (red channel = kind) to tell them apart.
    let styles: Vec<_> = (0..crate::engine::snapshot::RANGE_KINDS.len()).map(|k| Some(rts_core_engine::ui::RangeStyle { colors: [[0.0; 4], [k as f32, 1.0, 0.0, 0.0], [k as f32, 2.0, 0.0, 0.0]], inner: [0.02, 2.0], outer: [0.04, 4.0] })).collect();
    h.input.range_styles = std::sync::Arc::new(styles);
    h.input.selection = ids.clone();
    let mut got: Vec<(usize, f32, f32)> = h.range_groups().iter().flat_map(|g| g.rings.iter().map(move |r| (g.color[0] as usize, r.radii[2], r.radii[0]))).collect();
    got.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let expect = |bp: &str, k: &str| -> (usize, f32, f32) {
        let r = ranges[bps.iter().position(|b| b == bp).unwrap()].iter().find(|r| r.0 as usize == kind(k)).copied().expect("has that ring");
        (kind(k), r.1, r.2)
    };
    let (pd, arty, radar) = (expect("ueb2101", "DIRECTFIRE"), expect("ueb2303", "INDIRECTFIRE"), expect("ueb3101", "RADAR"));
    assert!(arty.1 > 0.0, "artillery has a minimum range");
    for want in [pd, arty, radar] {
        assert!(got.contains(&want), "{want:?} in {got:?}");
    }
    assert!(h.range_groups().iter().all(|g| g.color[1] == 1.0), "all in the selected colours");
}

/// A shield's strength reaches the frame: its generator's view
/// carries the ratio FAF's shield sets as it takes damage (the shield bar),
/// and units without shields carry none.
#[test]
fn shield_strength_reaches_the_frame() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('ENERGY', 1e6) b:GiveResource('ENERGY', 1e6)
            local gen = CreateUnitHPR('ueb4202', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)
            local pgen = CreateUnitHPR('ueb1101', 'ARMY_1', 676, GetTerrainHeight(676, 366), 366, 0, 0, 0)
            return { tonumber(gen:GetEntityId()), tonumber(pgen:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let (generator, pgen): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    h.ticks(80);
    let shield = |h: &Harness, id: u32| h.scene.frame_entities().iter().find(|e| e.id == id).map(|e| e.shield).unwrap();
    assert_eq!(shield(&h, generator), 1.0, "a full shield");
    assert_eq!(shield(&h, pgen), -1.0, "no shield");
    h.engine.sim_lua().load(format!("local s = GetUnitById('{generator}').MyShield s:ApplyDamage(nil, s:GetMaxHealth() / 2, Vector(0, 0, 0), 'Normal')")).exec().expect("damage");
    h.ticks(2);
    let s = shield(&h, generator);
    assert!(s > 0.4 && s < 0.6, "half its strength: {s}");
}

/// A strategic icon drawn by the interface pass leaves the pixels under
/// its transparent texels untouched: the icon textures carry grey colour
/// under alpha 0 around the shape (the `_selected` frame's footprint), and
/// a faint box there would mean the atlas, the sampler or the blend lets
/// that colour through.
#[test]
fn strategic_icon_transparent_texels_draw_nothing() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.frame();
    let vfs = h.world.models_vfs().expect("vfs");
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = super::ui::UiRenderer::new(&h.device, format, &super::ui::target_view_formats(format));
    ui.set_vfs(vfs);
    let (w, ht) = (64u32, 64u32);
    // The 16x16 icon at twice its size (a retina interface scale), tinted.
    let icon = "/textures/ui/common/game/strategicicons/icon_land1_directfire_rest.dds";
    let item = rts_core_engine::ui::controls::DrawItem::Quad { rect: [16.0, 16.0, 48.0, 48.0], texture: Some(icon.into()), uv: [0.0, 0.0, 1.0, 1.0], color: [0.1, 0.3, 0.9, 1.0], tiled: false };
    // And a half-transparent black panel in a corner (see below).
    let panel = rts_core_engine::ui::controls::DrawItem::Quad { rect: [0.0, 48.0, 16.0, 64.0], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [0.0, 0.0, 0.0, 0.5], tiled: false };
    ui.prepare(&h.device, &h.queue, &[&[item, panel]], super::ui::WorldIcons::default(), [w as f32, ht as f32]);
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("icon test"),
        size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &super::ui::target_view_formats(format),
    });
    let view = target.create_view(&Default::default());
    let row = (w * 4).div_ceil(256) * 256;
    let buffer = h.device.create_buffer(&wgpu::BufferDescriptor { label: Some("readback"), size: (row * ht) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut enc = h.device.create_command_encoder(&Default::default());
    // A flat mid-green ground.
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.2, g: 0.3, b: 0.1, a: 1.0 }), store: wgpu::StoreOp::Store } })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    ui.draw(&h.device, &mut enc, &target, None);
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(ht) } },
        wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
    );
    h.queue.submit([enc.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = h.device.poll(wgpu::PollType::wait_indefinitely());
    let data = slice.get_mapped_range();
    let px = |x: u32, y: u32| -> [u8; 3] {
        let i = (y * row + x * 4) as usize;
        [data[i + 2], data[i + 1], data[i]]
    };
    let ground = px(4, 4);
    // Texel (0, 0): white under alpha 0. Texel (2, 1) and (12, 10): grey
    // under alpha 0 (the box's footprint). Pixel centres of those texels at
    // twice the size.
    for (tx, ty) in [(0, 0), (2, 1), (12, 10), (2, 11), (15, 15)] {
        let p = px(16 + tx * 2 + 1, 16 + ty * 2 + 1);
        assert_eq!(p, ground, "texel ({tx}, {ty}) tinted the ground");
    }
    // The diamond's centre is drawn (the tint over the texture's grey).
    assert_ne!(px(32, 28), ground, "the icon itself drew nothing");
    // The interface blends as moho does, on the sRGB values: half-transparent
    // black halves what's under it (in linear light it would leave ~73%).
    let under = px(8, 56);
    for c in 0..3 {
        assert!((under[c] as i32 - ground[c] as i32 / 2).abs() <= 2, "half-transparent black over {ground:?} gave {under:?}");
    }
}

/// The world views' strategic icons (the entity table's, `icons.wesl`) draw
/// between the interface items before `at` and those after: over a quad
/// before it (seen through the icon's transparent texels), under one after
/// it, their grey fill replaced by the army's colour.
#[test]
fn table_strategic_icons_draw_between_the_items() {
    use rts_core_engine::ui::controls::DrawItem;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine.sim_lua().load("CreateUnitHPR('uel0201', 'ARMY_1', 512, GetTerrainHeight(512, 512), 512, 0, 0, 0)").exec().expect("spawn");
    h.ticks(2);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(512.0, 18.0, 512.0);
        c.zoom = 400.0;
    }
    h.frame();
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = h.icon_renderer();
    let (w, ht) = (640u32, 480u32);
    let quad = |rect: [f32; 4], color: [f32; 4]| DrawItem::Quad { rect, texture: None, uv: [0.0, 0.0, 1.0, 1.0], color, tiled: false };
    // A black quad under the icons, a white one over the frame's right half
    // (the tank's icon is at the middle: half under it).
    let items = [quad([0.0, 0.0, 640.0, 480.0], [0.0, 0.0, 0.0, 1.0]), quad([320.0, 0.0, 640.0, 480.0], [1.0; 4])];
    h.scene.sync_icons(&h.device, &h.queue, &mut ui);
    ui.prepare(&h.device, &h.queue, &[&items], super::ui::WorldIcons { at: 1, views: 1 }, [w as f32, ht as f32]);
    h.scene.compute.sync_entries(&h.device, &h.queue, &ui);
    // (The frame's uniform has the atlas's size from the entries.)
    h.frame();
    let target = h.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("icon test"),
        size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &super::ui::target_view_formats(format),
    });
    let view = target.create_view(&Default::default());
    let mut enc = h.device.create_command_encoder(&Default::default());
    h.scene.compute.encode(&mut enc);
    ui.draw(&h.device, &mut enc, &target, h.scene.compute.icon_pass().as_ref());
    h.queue.submit([enc.finish()]);
    let data = texture_levels(&h, &view).remove(0);
    let px = |x: u32, y: u32| -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [data[i + 2], data[i + 1], data[i]]
    };
    let army = h.input.army_rgb[0].map(|c| (c * 255.0).round() as u8);
    let near = |p: [u8; 3]| p.iter().zip(&army).all(|(a, b)| a.abs_diff(*b) <= 1);
    assert_eq!(px(100, 100), [0, 0, 0], "the quad before the icons, away from them");
    let tinted = |xs: std::ops::Range<u32>| xs.flat_map(|x| (220..260).map(move |y| (x, y))).filter(|&(x, y)| near(px(x, y))).count();
    assert!(tinted(300..320) > 8, "the icon's grey fill takes the army's colour {army:?} over the quad before it ({} pixels)", tinted(300..320));
    assert_eq!(tinted(320..340), 0, "the quad after the icons is over them");
    assert_eq!(px(325, 240), [255, 255, 255]);
}

/// The pause and stun badges draw on a unit zoomed in (no strategic icon
/// there) and over its icon zoomed out; an enemy shows only the stun, unless observing.
#[test]
fn badges_draw_on_paused_and_stunned_units() {
    use rts_core_engine::ui::controls::DrawItem;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let lua = |h: &Harness, code: &str| h.engine.sim_lua().load(code).exec().expect("sim code");
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let (w, ht) = (640u32, 480u32);
    // The pixels the icons draw over black, this frame.
    let draw = |h: &mut Harness, viewer: Option<u32>| -> Vec<u8> {
        h.frame();
        let mut ui = h.icon_renderer();
        let items = [DrawItem::Quad { rect: [0.0, 0.0, 640.0, 480.0], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [0.0, 0.0, 0.0, 1.0], tiled: false }];
        h.scene.compute.forget_icons();
        h.scene.sync_icons(&h.device, &h.queue, &mut ui);
        ui.prepare(&h.device, &h.queue, &[&items], super::ui::WorldIcons { at: 1, views: 1 }, [w as f32, ht as f32]);
        h.scene.compute.sync_entries(&h.device, &h.queue, &ui);
        h.input.overlays.rules.viewer = viewer;
        h.frame();
        let target = h.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("badge test"),
            size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &super::ui::target_view_formats(format),
        });
        let view = target.create_view(&Default::default());
        let mut enc = h.device.create_command_encoder(&Default::default());
        h.scene.compute.encode(&mut enc);
        ui.draw(&h.device, &mut enc, &target, h.scene.compute.icon_pass().as_ref());
        h.queue.submit([enc.finish()]);
        texture_levels(h, &view).remove(0)
    };
    for (viewer, army, pause) in [(Some(1), 1, true), (Some(1), 2, false), (None, 2, true)] {
        lua(&h, &format!("local old = rawget(_G, 'BadgeUnit') if old then old:Destroy() end rawset(_G, 'BadgeUnit', CreateUnitHPR('uel0105', 'ARMY_{army}', 512, GetTerrainHeight(512, 512), 512, 0, 0, 0))"));
        h.ticks(3);
        for (zoom, icon) in [(30.0, false), (400.0, true)] {
            if let Some(c) = h.world.camera_mut() {
                c.target = Vec3::new(512.0, 18.0, 512.0);
                c.zoom = zoom;
            }
            let plain = draw(&mut h, viewer);
            // (Lifebars are drawn here too: compare with the unit as it was.)
            let changed = |a: &[u8], b: &[u8]| a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a != b).count();
            lua(&h, "BadgeUnit:SetPaused(true)");
            h.ticks(2);
            let paused = draw(&mut h, viewer);
            lua(&h, "BadgeUnit:SetPaused(false) BadgeUnit:SetStunned(0.5)");
            h.ticks(2);
            let stunned = draw(&mut h, viewer);
            // The stun runs out.
            h.ticks(6);
            let after = draw(&mut h, viewer);
            assert_eq!(changed(&plain, &paused) > 10, pause, "viewer {viewer:?}, army {army}, icon {icon}: the pause badge ({} pixels)", changed(&plain, &paused));
            assert!(changed(&plain, &stunned) > 10, "army {army}, icon {icon}: the stun badge ({} pixels)", changed(&plain, &stunned));
            assert_eq!(changed(&plain, &after), 0, "army {army}, icon {icon}: gone after");
        }
    }
}

/// Icons piled on each other draw the same picture with their occluders
/// (`icons.wesl`: the texels under a later icon's opaque ones are never
/// shaded) as every icon drawn whole in order: two armies' units packed
/// together and zoomed out, some selected, one under the cursor.
#[test]
fn piled_strategic_icons_draw_the_same_with_their_occluders() {
    use rts_core_engine::ui::controls::DrawItem;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uea0102', 'ueb1101', 'uel0105', 'uel0001', 'uea0203'}
            for i = 0, 699 do
                local x, z = 480 + math.mod(i, 35) * 2, 480 + math.floor(i / 35) * 2
                local u = CreateUnitHPR(ids[math.mod(i, 6) + 1], math.mod(i, 2) == 0 and 'ARMY_2' or 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.scene.fixed_alpha = Some(0.4);
    let units: Vec<u32> = h.scene.frame_entities().iter().filter(|e| e.kind.is_unit()).map(|e| e.id).collect();
    h.input.selection = units.iter().copied().step_by(37).collect();
    h.input.icon_hover = Some(units[units.len() / 2]);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(515.0, 18.0, 500.0);
        c.zoom = 500.0;
    }
    h.frame();
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = h.icon_renderer();
    let (w, ht) = (640u32, 480u32);
    // (A grey quad under the icons, a strip over them.)
    let quad = |rect: [f32; 4], color: [f32; 4]| DrawItem::Quad { rect, texture: None, uv: [0.0, 0.0, 1.0, 1.0], color, tiled: false };
    let items = [quad([0.0, 0.0, 640.0, 480.0], [0.3, 0.3, 0.3, 1.0]), quad([330.0, 0.0, 340.0, 480.0], [1.0, 1.0, 1.0, 0.5])];
    h.scene.sync_icons(&h.device, &h.queue, &mut ui);
    ui.prepare(&h.device, &h.queue, &[&items], super::ui::WorldIcons { at: 1, views: 1 }, [w as f32, ht as f32]);
    h.scene.compute.sync_entries(&h.device, &h.queue, &ui);
    h.frame();
    let mut draw = |occlude: bool| {
        ui.occlude_icons = occlude;
        let target = h.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("icon test"),
            size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &super::ui::target_view_formats(format),
        });
        let view = target.create_view(&Default::default());
        let mut enc = h.device.create_command_encoder(&Default::default());
        h.scene.compute.encode(&mut enc);
        ui.draw(&h.device, &mut enc, &target, h.scene.compute.icon_pass().as_ref());
        h.queue.submit([enc.finish()]);
        texture_levels(&h, &view).remove(0)
    };
    let (whole, occluded) = (draw(false), draw(true));
    let background = [77u8, 77, 77];
    let drawn = whole.chunks_exact(4).filter(|p| p[..3] != background).count();
    assert!(drawn > 2000, "the icons cover a good part of the frame: {drawn} pixels");
    let differing = whole.chunks_exact(4).zip(occluded.chunks_exact(4)).filter(|(a, b)| a != b).count();
    assert_eq!(differing, 0, "pixels that differ with the occluders drawn");
}

/// The minimap's layers the GPU draws from its own data (`minimap_gpu.rs`),
/// against what the CPU images they replace drew: fog of war black at alpha
/// 0.33 on every pixel outside the frame's vision circles (a hard edge);
/// the range rings' outlines by the world views' rule, a line at least a
/// pixel wide; the units' icons; the main camera's outline on exactly the
/// pixels of a one-pixel line between its corners.
#[test]
fn minimap_layers_draw_fog_rings_icons_and_outline() {
    use super::ranges::{Group, Ring};
    use rts_core_engine::ui::controls::DrawItem;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            for i = 0, 2 do
                local x, z = 640 + i * 30, 350 + i * 12
                CreateUnitHPR('uel0201', 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
            end
            CreateUnitHPR('ual0201', 'ARMY_2', 760, GetTerrainHeight(760, 366), 366, 0, 0, 0)
            "#,
        )
        .exec()
        .expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    let map = h.scene.map_size.expect("map");
    let (w, ht) = (256u32, 256u32);
    let rect = [20.0, 30.0, 220.0, 230.0];
    let size = [200.0, 200.0];
    let mut camera = super::minimap::MinimapCamera::default();
    camera.fit(size, map);
    camera.snap(Some([680.0, 366.0]), Some(200.0), size, map);
    let map_rect = camera.map_rect(rect, map).expect("the map shows");
    // The main view's corners, somewhere on the minimap (a slanted box).
    let outline = [[60.3, 70.8], [180.2, 64.1], [171.9, 190.5], [52.4, 150.0]];
    let view = super::minimap::MinimapView { rect, map: map_rect, camera, fog: true, ranges: true, outline: Some(outline), line: 1.0 };
    h.input.minimap = Some(view.clone());
    h.frame();
    // Two overlapping rings and one with a minimum range, lines under a
    // pixel wide.
    let ring = |x: f32, z: f32, r: f32, min: f32| Ring { center_band: [x, z, f32::MIN, f32::MAX], radii: [r, 0.3, min, 0.3] };
    let groups = vec![Group { color: [1.0, 0.0, 0.0, 1.0], rings: vec![ring(650.0, 330.0, 40.0, 0.0), ring(690.0, 340.0, 30.0, 0.0), ring(720.0, 420.0, 35.0, 15.0)] }];
    let circles = h.scene.vision_circles();
    assert_eq!(circles.len(), 3, "the view army's three tanks see: {circles:?}");
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = h.icon_renderer();
    let draw = |h: &mut Harness, ui: &mut super::ui::UiRenderer, over: bool| -> Vec<[u8; 3]> {
        let white = DrawItem::Quad { rect: [0.0, 0.0, w as f32, ht as f32], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [1.0; 4], tiled: false };
        let items = [white, DrawItem::MinimapLayers { over }];
        h.scene.sync_icons(&h.device, &h.queue, ui);
        ui.prepare(&h.device, &h.queue, &[&items], super::ui::WorldIcons::default(), [w as f32, ht as f32]);
        h.scene.compute.sync_entries(&h.device, &h.queue, ui);
        h.frame();
        ui.minimap.prepare(&h.device, &h.queue, h.input.minimap.as_ref(), &groups, h.scene.minimap_layers().1, [w as f32, ht as f32]);
        let target = h.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("minimap test"),
            size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &super::ui::target_view_formats(format),
        });
        let texture_view = target.create_view(&Default::default());
        let mut enc = h.device.create_command_encoder(&Default::default());
        h.scene.encode_tables(&mut enc);
        ui.minimap.encode(&mut enc);
        ui.draw(&h.device, &mut enc, &target, h.scene.compute.icon_pass().as_ref());
        h.queue.submit([enc.finish()]);
        let data = texture_levels(h, &texture_view).remove(0);
        data.chunks_exact(4).map(|p| [p[2], p[1], p[0]]).collect()
    };
    // Under the icons: fog, then rings.
    let under = draw(&mut h, &mut ui, false);
    let px = |img: &[[u8; 3]], x: u32, y: u32| img[(y * w + x) as usize];
    let pixel_world = 1.0 / camera.scale(size);
    let (mut fogged, mut clear, mut ringed) = (0, 0, 0);
    for y in 0..ht {
        for x in 0..w {
            let got = px(&under, x, y);
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            if fx < map_rect[0] || fy < map_rect[1] || fx >= map_rect[2] || fy >= map_rect[3] {
                assert_eq!(got, [255; 3], "nothing outside the map's rectangle at {x},{y}");
                continue;
            }
            let [wx, wz] = camera.to_world(rect, [fx, fy]);
            let dist = |c: [f32; 2]| ((wx - c[0]).powi(2) + (wz - c[1]).powi(2)).sqrt();
            // The rings' rule (`ranges_walk.wesl`), every ring tested; a
            // pixel within a hair of a line's edge may go either way.
            let (mut inside, mut inner, mut min_line, mut edge) = (false, false, false, false);
            for r in &groups[0].rings {
                let d = dist([r.center_band[0], r.center_band[1]]);
                let (line, min_width) = (r.radii[1].max(pixel_world), r.radii[3].max(pixel_world));
                inside |= d <= r.radii[0];
                inner |= d <= r.radii[0] - line;
                min_line |= r.radii[2] > 0.0 && d <= r.radii[2] && d >= r.radii[2] - min_width;
                edge |= [r.radii[0], r.radii[0] - line, r.radii[2], r.radii[2] - min_width].iter().any(|e| (d - e).abs() < 0.02);
            }
            let on_ring = (inside && !inner) || min_line;
            let in_circle = circles.iter().any(|c| dist([c[0], c[1]]) <= c[2]);
            let circle_edge = circles.iter().any(|c| (dist([c[0], c[1]]) - c[2]).abs() < 0.02);
            if edge || circle_edge {
                continue;
            }
            let want = if on_ring { [255, 0, 0] } else if in_circle { [255; 3] } else { [171; 3] };
            assert_eq!(got, want, "at {x},{y} (world {wx}, {wz})");
            fogged += (want == [171; 3]) as u32;
            clear += (want == [255; 3]) as u32;
            ringed += on_ring as u32;
        }
    }
    assert!(fogged > 10_000 && clear > 1_000 && ringed > 300, "fogged {fogged}, clear {clear}, on a ring {ringed}");
    // Over them: the icons, then the camera's outline on the pixels of a
    // one-pixel line between its corners.
    let over = draw(&mut h, &mut ui, true);
    let mut line = std::collections::BTreeSet::new();
    for k in 0..4 {
        let (a, b) = (outline[k], outline[(k + 1) % 4]);
        let (x0, y0, x1, y1) = (a[0].floor() as i32, a[1].floor() as i32, b[0].floor() as i32, b[1].floor() as i32);
        let n = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for s in 0..=n {
            let t = s as f32 / n as f32;
            line.insert(((x0 as f32 + (x1 - x0) as f32 * t).round() as u32, (y0 as f32 + (y1 - y0) as f32 * t).round() as u32));
        }
    }
    let yellow: std::collections::BTreeSet<(u32, u32)> = (0..ht).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| px(&over, x, y) == [255, 255, 0]).collect();
    assert_eq!(yellow, line, "the outline's pixels");
    // (The enemy's tank is out of sight: no icon of its.)
    let tinted = |army: usize| {
        let rgb = h.input.army_rgb[army].map(|c| (c * 255.0).round() as u8);
        over.iter().filter(|p| p.iter().zip(&rgb).all(|(a, b)| a.abs_diff(*b) <= 1)).count()
    };
    assert!(tinted(0) > 20, "the view army's icons in its colour: {} pixels", tinted(0));
    assert_eq!(tinted(1), 0, "an enemy out of sight has no icon");
}

/// The fog's circles are binned once a tick, by what each sweeps between
/// the two ticks (`vision_blend.wesl` `cs_sweep`), and every frame of the
/// tick reads that grid: at any fraction the fog's pixels are the frame's
/// own circles', a scout plane's among them, that moves units a tick.
#[test]
fn fog_follows_moving_circles_through_a_tick_binned_once() {
    use rts_core_engine::ui::controls::DrawItem;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local tank = CreateUnitHPR('uel0201', 'ARMY_1', 640, GetTerrainHeight(640, 350), 350, 0, 0, 0)
            local still = CreateUnitHPR('uel0201', 'ARMY_1', 700, GetTerrainHeight(700, 380), 380, 0, 0, 0)
            local scout = CreateUnitHPR('uea0101', 'ARMY_1', 600, GetTerrainHeight(600, 400) + 12, 400, 0, 0, 0)
            IssueMove({ tank }, { 760, 0, 300 })
            IssueMove({ scout }, { 900, 0, 340 })
            "#,
        )
        .exec()
        .expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    h.ticks(40);
    let map = h.scene.map_size.expect("map");
    let (w, ht) = (256u32, 256u32);
    let rect = [0.0, 0.0, 256.0, 256.0];
    let size = [256.0, 256.0];
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut ui = h.icon_renderer();
    let (mut moved, mut edges) = (0.0f32, Vec::<Vec<[f32; 3]>>::new());
    for alpha in [0.0, 0.3, 0.7, 1.0, 0.1] {
        // (No tick between these: the grid is the first frame's.)
        h.scene.fixed_alpha = Some(alpha);
        h.frame();
        let circles = h.scene.vision_circles();
        assert_eq!(circles.len(), 3, "{circles:?}");
        let start: Vec<[f32; 3]> = edges.first().unwrap_or(&circles).clone();
        moved = moved.max(circles.iter().zip(&start).map(|(a, b): (&[f32; 3], &[f32; 3])| (a[0] - b[0]).hypot(a[1] - b[1])).fold(0.0, f32::max));
        edges.push(circles.clone());
        // On the fastest circle, where a stale or a too generous cell
        // would show.
        let scout = circles.iter().zip(&start).max_by(|a, b| (a.0[0] - a.1[0]).abs().total_cmp(&(b.0[0] - b.1[0]).abs())).map_or(circles[0], |c| *c.0);
        let mut camera = super::minimap::MinimapCamera::default();
        camera.fit(size, map);
        camera.snap(Some([scout[0], scout[1]]), Some(scout[2] * 3.0), size, map);
        let map_rect = camera.map_rect(rect, map).expect("the map shows");
        h.input.minimap = Some(super::minimap::MinimapView { rect, map: map_rect, camera, fog: true, ranges: false, outline: None, line: 1.0 });
        let white = DrawItem::Quad { rect: [0.0, 0.0, w as f32, ht as f32], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [1.0; 4], tiled: false };
        let items = [white, DrawItem::MinimapLayers { over: false }];
        h.scene.sync_icons(&h.device, &h.queue, &mut ui);
        ui.prepare(&h.device, &h.queue, &[&items], super::ui::WorldIcons::default(), [w as f32, ht as f32]);
        h.scene.compute.sync_entries(&h.device, &h.queue, &ui);
        h.frame();
        ui.minimap.prepare(&h.device, &h.queue, h.input.minimap.as_ref(), &[], h.scene.minimap_layers().1, [w as f32, ht as f32]);
        let target = h.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fog test"),
            size: wgpu::Extent3d { width: w, height: ht, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &super::ui::target_view_formats(format),
        });
        let texture_view = target.create_view(&Default::default());
        let mut enc = h.device.create_command_encoder(&Default::default());
        h.scene.encode_tables(&mut enc);
        ui.minimap.encode(&mut enc);
        ui.draw(&h.device, &mut enc, &target, h.scene.compute.icon_pass().as_ref());
        h.queue.submit([enc.finish()]);
        let data = texture_levels(&h, &texture_view).remove(0);
        let (mut fogged, mut clear) = (0, 0);
        for y in 0..ht {
            for x in 0..w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                if fx < map_rect[0] || fy < map_rect[1] || fx >= map_rect[2] || fy >= map_rect[3] {
                    continue;
                }
                let [wx, wz] = camera.to_world(rect, [fx, fy]);
                let dist = |c: &[f32; 3]| (wx - c[0]).hypot(wz - c[1]) - c[2];
                if circles.iter().any(|c| dist(c).abs() < 0.02) {
                    continue;
                }
                let want = if circles.iter().any(|c| dist(c) <= 0.0) { 255 } else { 171 };
                let got = data[((y * w + x) * 4) as usize];
                assert_eq!(got, want, "at {x},{y} (world {wx}, {wz}), fraction {alpha}: {circles:?}");
                fogged += (want == 171) as u32;
                clear += (want == 255) as u32;
            }
        }
        assert!(fogged > 5_000 && clear > 5_000, "fraction {alpha}: fogged {fogged}, clear {clear}");
    }
    assert!(moved > 1.0, "a circle moves over the tick: {moved}");
}

/// The main thread picks strategic icons on demand (`World::icons_at`): the
/// tick's cell grid gives the entities near the cursor, and the rule the
/// GPU lists them by says whose icon is there. In a world view and on the
/// minimap.
#[test]
fn icons_are_picked_on_demand_through_the_cell_grid() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local a = CreateUnitHPR('uel0201', 'ARMY_1', 300, GetTerrainHeight(300, 700), 700, 0, 0, 0)
            local b = CreateUnitHPR('uel0201', 'ARMY_2', 800, GetTerrainHeight(800, 200), 200, 0, 0, 0)
            local c = CreateUnitHPR('uea0102', 'ARMY_1', 300, GetTerrainHeight(300, 700) + 12, 700, 0, 0, 0)
            return { tonumber(a:GetEntityId()), tonumber(b:GetEntityId()), tonumber(c:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    h.ticks(3);
    let at = |h: &Harness, id: u32| Vec3::from_array(h.world.drawn_position(id).expect("drawn"));
    for zoom in [60.0f32, 900.0] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(512.0, 18.0, 512.0);
            c.zoom = zoom;
        }
        h.frame();
        h.frame();
        let (view, cam) = (h.world.views()[0].clone(), *h.world.camera().expect("camera"));
        let pixel = |h: &Harness, id: u32| view.project(&cam, at(h, id));
        if zoom < 130.0 {
            if let Some([x, y]) = pixel(&h, ids[0]) {
                assert!(h.world.icons_at(x, y).is_empty(), "zoomed in: meshes, no icons");
            }
            continue;
        }
        let [x, y] = pixel(&h, ids[1]).expect("in view");
        assert_eq!(h.world.icons_at(x + 3.0, y - 2.0), [ids[1]], "the far tank's icon");
        assert_eq!(h.world.icon_over(x, y), Some(ids[1]));
        assert!(h.world.icons_at(x + 30.0, y).is_empty(), "off its icon");
        // The fighter over the first tank: the aircraft's layer is on top;
        // selected, the tank's is.
        let [x, y] = pixel(&h, ids[0]).expect("in view");
        assert_eq!(h.world.icons_at(x, y), [ids[2], ids[0]], "topmost first");
        h.world.icon_rules.selection = vec![ids[0]];
        h.frame();
        assert_eq!(h.world.icons_at(x, y), [ids[0], ids[2]], "a selected unit's icon is on the top layer");
        h.world.icon_rules.selection.clear();
    }
    // On the minimap: its camera, every unit at any zoom.
    let map = h.scene.map_size.expect("map");
    let rect = [400.0, 20.0, 600.0, 220.0];
    let mut camera = super::minimap::MinimapCamera::default();
    camera.fit([200.0, 200.0], map);
    h.world.minimap = Some(super::minimap::MinimapPointer { rect, camera, map });
    h.frame();
    let p = at(&h, ids[1]);
    let [x, y] = camera.to_screen(rect, [p.x, p.z]);
    assert_eq!(h.world.icons_at(x, y), [ids[1]], "the tank under the cursor on the minimap");
    assert_eq!(h.world.pick(x, y), Some(ids[1]), "rolled over through the minimap");
    assert_eq!(h.world.icon_over(x, y), None, "the minimap's icons have no `_over` state");
    assert_eq!(h.world.pick(x + 40.0, y + 40.0), None, "open ground on the minimap picks nothing (never the world under it)");
}

/// The lists the GPU's passes make of what each view shows
/// (`frame_compute.wesl`) hold exactly the icons the CPU's rule gives
/// (`overlays::icon_shown`, which the picks use), in draw order: the layers
/// bottom first, entity order within one, the icon under the cursor last.
/// And the blend pass's instances are the entities where the CPU's blend
/// puts them.
#[test]
fn gpu_icon_lists_match_the_cpu_rule() {
    use super::overlays::{icon_shown, IconView, SELECTED_LAYER};
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uea0102', 'ueb1101', 'uel0105', 'uel0001', 'uea0203'}
            for i = 0, 29 do
                local x, z = 600 + math.mod(i, 6) * 25, 330 + math.floor(i / 6) * 20
                local u = CreateUnitHPR(ids[math.mod(i, 6) + 1], i < 18 and 'ARMY_1' or 'ARMY_2', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
                if math.mod(i, 4) == 0 then IssueMove({ u }, Vector(x + 40, GetTerrainHeight(x + 40, z), z + 10)) end
            end
            -- (Enough that the lists' counts span several blocks of words.)
            for i = 0, 699 do
                local x, z = 560 + math.mod(i, 40) * 5, 420 + math.floor(i / 40) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 4) + 1], math.mod(i, 2) == 0 and 'ARMY_2' or 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.scene.record_all_bones = false;
    h.scene.fixed_alpha = Some(0.4);
    let units: Vec<u32> = h.scene.frame_entities().iter().filter(|e| e.kind.is_unit()).map(|e| e.id).collect();
    assert!(units.len() >= 30);
    // A selection and an icon under the cursor.
    h.input.selection = vec![units[3], units[11]];
    h.input.icon_hover = Some(units[7]);
    h.ticks(2);
    for zoom in [40.0f32, 135.0, 250.0, 900.0] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(660.0, 18.0, 370.0);
            c.zoom = zoom;
        }
        h.frame();
        let (names, layers, fades) = (h.input.blueprint_icons.clone().expect("names"), h.input.blueprint_icon_layer.clone().expect("layers"), h.input.blueprint_icon_zoom.clone());
        let cutoffs = h.scene.last_cutoffs();
        let (view, cam) = (h.world.views()[0].clone(), *h.world.camera().expect("camera"));
        let icon_view = IconView { zoom: cam.zoom, lod: Some(super::scene::CamView::of(&cam).lod_plane()), always: false };
        let latest = h.scene.latest.clone().expect("a tick");
        let mut expected: Vec<(i16, u32)> = Vec::new();
        for e in &latest.entities {
            let all = &h.scene.frame_entities();
            let drawn = &all[all.binary_search_by_key(&e.id, |d| d.id).expect("drawn")];
            let bp = e.blueprint as usize;
            // A projectile with an icon: under every unit's, zoomed out.
            if e.kind == crate::engine::snapshot::ViewKind::Projectile {
                let icon = h.input.overlays.projectile_icons.get(bp).cloned().flatten();
                let on_view = view.project(&cam, Vec3::from_array(drawn.position)).is_some_and(|[x, y]| x >= view.rect[0] - 32.0 && y >= view.rect[1] - 32.0 && x <= view.rect[2] + 32.0 && y <= view.rect[3] + 32.0);
                if icon.is_some_and(|i| i.texture.is_some() || i.size > 0.0) && cam.zoom >= super::overlays::STRATEGIC_PROJECTILE_ZOOM && on_view {
                    expected.push((-1, e.id));
                }
                continue;
            }
            let named = names.get(bp).is_some_and(|n| !n.is_empty());
            let selected = h.input.selection.contains(&e.id);
            let Some(shown) = icon_shown(e, named, layers.get(bp).copied().unwrap_or(0), fades.as_ref().and_then(|f| f.get(bp).copied()), cutoffs.get(e.mesh as usize).copied().unwrap_or(f32::MAX), &icon_view, selected) else { continue };
            let Some([x, y]) = view.project(&cam, Vec3::from_array(drawn.position)) else { continue };
            if x < view.rect[0] - 32.0 || y < view.rect[1] - 32.0 || x > view.rect[2] + 32.0 || y > view.rect[3] + 32.0 {
                continue;
            }
            expected.push((i16::from(if h.input.icon_hover == Some(e.id) { SELECTED_LAYER + 1 } else { shown.layer }), e.id));
        }
        expected.sort();
        let expected: Vec<u32> = expected.into_iter().map(|(_, id)| id).collect();
        let mut ui = h.icon_renderer();
        h.scene.sync_icons(&h.device, &h.queue, &mut ui);
        let (views, instances) = h.scene.compute.read_back(&h.device, &h.queue);
        assert_eq!(views[0], expected, "zoom {zoom}: the view's icons in draw order");
        if zoom == 900.0 {
            assert!(expected.len() >= 30, "zoomed out, every unit's icon: {}", expected.len());
            assert_eq!(expected.last(), Some(&units[7]), "the icon under the cursor is drawn last");
        }
        // The blended instances: where the CPU's blend puts each entity
        // (the snapshot's; the props are kept apart, with no rows).
        assert_eq!(instances.len(), h.scene.latest.as_ref().expect("a tick").entities.len());
        for (id, rows) in &instances {
            let drawn = &h.scene.frame_entities();
            let e = &drawn[drawn.binary_search_by_key(id, |e| e.id).expect("drawn")];
            let m = glam::Mat4::from_translation(Vec3::from_array(e.position)) * glam::Mat4::from_quat(glam::Quat::from_array(e.rotation).normalize()) * glam::Mat4::from_scale(Vec3::from_array(e.scale));
            for (r, row) in rows.iter().enumerate() {
                let want = m.row(r).to_array();
                for c in 0..4 {
                    let tolerance = if c == 3 { 2e-3 } else { 2e-4 };
                    assert!((row[c] - want[c]).abs() <= tolerance * want[c].abs().max(1.0), "entity {id} row {r}: {row:?} against {want:?}");
                }
            }
        }
    }
}

/// Every mip level of `view`'s texture, read back from the GPU.
fn texture_levels(h: &Harness, view: &wgpu::TextureView) -> Vec<Vec<u8>> {
    device_texture_levels(&h.device, &h.queue, view)
}

/// [`texture_levels`] on any device.
fn device_texture_levels(device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) -> Vec<Vec<u8>> {
    let tex = view.texture();
    let block = tex.format().block_copy_size(None).expect("a copyable format");
    let (bw, bh) = tex.format().block_dimensions();
    (0..tex.mip_level_count())
        .map(|l| {
            let size = tex.size().mip_level_size(l, wgpu::TextureDimension::D2);
            let (cols, rows) = (size.width.div_ceil(bw), size.height.div_ceil(bh));
            let row = (cols * block).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("readback"), size: u64::from(row * rows), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: tex, mip_level: l, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(rows) } },
                wgpu::Extent3d { width: cols * bw, height: rows * bh, depth_or_array_layers: 1 },
            );
            queue.submit([enc.finish()]);
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            let data = slice.get_mapped_range();
            (0..rows).flat_map(|y| data[(y * row) as usize..(y * row + cols * block) as usize].to_vec()).collect()
        })
        .collect()
}

/// A BC7 `.dds` (DX10 header, a chain down to a block, as BC7 writers leave it) is
/// streamed straight to the GPU as BC7, sRGB or not as asked, holding what
/// the old path uploads; on a GPU without BC it's declined (decoded
/// instead, to RGBA).
#[test]
fn bc7_textures_stream_as_stored() {
    use rts_core_engine::engine::assets::{dds, mips};
    let Some((device, queue, _gpu_errors)) = device() else { return };
    let (w, h) = (64u32, 32u32);
    let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 4) as u8, (i / w * 8) as u8, 90, 255]).collect();
    let mut t = dds::read(&dds::write(&dds::Texture { width: w, height: h, format: dds::Format::Rgba8, levels: vec![rgba] }), false).unwrap();
    mips::complete(&mut t, false);
    let levels: Vec<Vec<u8>> = t.levels.iter().enumerate().take(mips::full_chain(dds::Format::Bc7, w, h)).map(|(l, px)| mips::encode_bc7(px, (w >> l).max(1), (h >> l).max(1))).collect();
    let bytes = dds::write(&dds::Texture { width: w, height: h, format: dds::Format::Bc7, levels });
    assert_eq!(&bytes[84..88], b"DX10");
    let bc = device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    for srgb in [true, false] {
        let mut enc = device.create_command_encoder(&Default::default());
        let new = super::texture_load::stream(&device, &mut enc, &mut std::io::Cursor::new(&bytes), srgb, bc, 0, "bc7").unwrap();
        queue.submit([enc.finish()]);
        let Some(new) = new else {
            assert!(!bc, "a BC7 texture wasn't streamed on a GPU with BC");
            let decoded = super::models::upload_texture(&device, &queue, &dds::read(&bytes, false).unwrap(), srgb, "decoded").expect("decoded upload");
            assert_eq!(decoded.texture().mip_level_count(), 4);
            continue;
        };
        assert_eq!(new.texture().format(), if srgb { wgpu::TextureFormat::Bc7RgbaUnormSrgb } else { wgpu::TextureFormat::Bc7RgbaUnorm });
        let old = super::models::upload_texture(&device, &queue, &dds::read(&bytes, true).unwrap(), srgb, "old").expect("old upload");
        assert_eq!(new.texture().mip_level_count(), 4, "64x32 to 8x4");
        assert!(device_texture_levels(&device, &queue, &old) == device_texture_levels(&device, &queue, &new), "levels differ");
    }
}

/// A texture streamed from its file into GPU memory (`texture_load`) holds
/// exactly what the old path uploaded (read whole, `dds::read`,
/// `write_texture`): every mip level, byte for byte, for unit textures from
/// the game's archive (DXT1 / DXT5, small mips through the padded path)
/// and a decal and a 32-bit BGRA unit texture from FAF's checkout (the
/// latter compared after swapping red and blue back).
#[test]
fn streamed_textures_match_the_old_upload() {
    use rts_core_engine::engine::assets::dds;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let vfs = h.scene.vfs().expect("vfs").clone();
    let paths = [
        "/units/uel0201/uel0201_albedo.dds",
        "/units/uel0201/uel0201_specteam.dds",
        "/units/uel0201/uel0201_normalsts.dds",
        "/units/xsl0401/xsl0401_albedo.dds",
        "/env/common/decals/scorch_001_albedo.dds",
        // 32-bit BGRA (FAF): streamed as Bgra8, decoded to Rgba8 the old way.
        "/units/dra0202/dra0202_specteam.dds",
    ];
    let mut checked = 0;
    for path in paths {
        let Ok(bytes) = vfs.read().unwrap().read(path) else { continue };
        let old = super::models::upload_texture(&h.device, &h.queue, &dds::read(&bytes, true).unwrap(), true, "old").expect("old upload");
        let new = super::texture_load::load(&h.device, &h.queue, &vfs, path, true, true, "new").expect("streamed upload");
        let mut new_levels = texture_levels(&h, &new);
        if path.ends_with("dra0202_specteam.dds") {
            assert_eq!(new.texture().format(), wgpu::TextureFormat::Bgra8UnormSrgb, "{path} isn't streamed");
            new_levels.iter_mut().flat_map(|l| l.chunks_exact_mut(4)).for_each(|p| p.swap(0, 2));
            assert_eq!(old.texture().format(), wgpu::TextureFormat::Rgba8UnormSrgb, "{path}");
        } else {
            assert_eq!(old.texture().format(), new.texture().format(), "{path}");
        }
        assert_eq!(old.texture().mip_level_count(), new.texture().mip_level_count(), "{path}");
        assert!(texture_levels(&h, &old) == new_levels, "{path}: levels differ");
        checked += 1;
    }
    assert!(checked >= 4, "only {checked} of the test textures were found");
}

/// `ren_MipSkipLevels`: a texture loaded skipping levels is the full one
/// without its largest, streamed or decoded (32-bit BGRA, decoded the old
/// way), and the skip never takes a BC texture below a whole block.
#[test]
fn skipped_mips_are_the_full_textures_smaller_levels() {
    use rts_core_engine::engine::assets::dds;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let vfs = h.scene.vfs().expect("vfs").clone();
    let mut checked = 0;
    for path in ["/units/uel0201/uel0201_albedo.dds", "/units/xsl0401/xsl0401_normalsts.dds", "/units/dra0202/dra0202_specteam.dds"] {
        let Ok(bytes) = vfs.read().unwrap().read(path) else { continue };
        let full = dds::read(&bytes, true).unwrap();
        let whole = texture_levels(&h, &super::models::upload_texture(&h.device, &h.queue, &full, true, "full").expect("full"));
        for skip in [1, 2] {
            let mut enc = h.device.create_command_encoder(&Default::default());
            let streamed = super::texture_load::load_into(&h.device, &h.queue, &mut enc, &vfs.read().unwrap(), path, true, true, skip, "skipped").expect("skipped load");
            h.queue.submit([enc.finish()]);
            assert_eq!(streamed.texture().width(), full.width >> skip, "{path} skip {skip}");
            let mut levels = texture_levels(&h, &streamed);
            if streamed.texture().format() == wgpu::TextureFormat::Bgra8UnormSrgb {
                levels.iter_mut().flat_map(|l| l.chunks_exact_mut(4)).for_each(|p| p.swap(0, 2));
            }
            assert!(levels == whole[skip as usize..], "{path} skip {skip}: streamed levels differ");
            let mut decoded = full.clone();
            super::texture_load::skip_levels(&mut decoded, skip);
            let decoded = texture_levels(&h, &super::models::upload_texture(&h.device, &h.queue, &decoded, true, "decoded").expect("decoded"));
            assert!(decoded == whole[skip as usize..], "{path} skip {skip}: decoded levels differ");
        }
        checked += 1;
    }
    assert!(checked >= 2, "only {checked} of the test textures were found");
    // An 8x8 BC1 with levels 8, 4: skipping 2 stops at 4 (the next would be 2x2).
    assert_eq!(super::texture_load::skip_for(dds::Format::Bc1, [(8, 8), (4, 4)].into_iter(), 2), 1);
    assert_eq!(super::texture_load::skip_for(dds::Format::Bgra8, [(8, 8), (4, 4), (2, 2), (1, 1)].into_iter(), 2), 2);
    assert_eq!(super::texture_load::skip_for(dds::Format::Bc3, [(8, 8)].into_iter(), 3), 0);
}

/// `ren_MipSkipLevels` on the map: a change loads the map's textures again
/// (the old ones drawing meanwhile), and then each stratum (albedo and
/// normals) and wave normal on the GPU is the full upload without its
/// largest levels, as many as the skip (fewer where a BC texture's next
/// level isn't whole blocks, never past its smallest); the strata masks
/// and the water map stay whole, as moho's do.
#[test]
fn terrain_textures_load_without_skipped_mips() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    h.ticks(1);
    h.settle();
    assert!(h.scene.map.is_ready(), "map textures not uploaded");
    // Albedo 0..10, normals 10..19, masks 19 and 20, water map 21, ramp 22,
    // waves 23..27; the water cube (27, whole) and a missing texture's 1x1
    // fallback are left out.
    let read = |v: &wgpu::TextureView| v.texture().width() > 1 && v.texture().dimension() == wgpu::TextureDimension::D2 && v.texture().depth_or_array_layers() == 1;
    let full: Vec<(wgpu::TextureView, Vec<Vec<u8>>)> = h.scene.map.texture_views().expect("views").iter().map(|v| (v.clone(), if read(v) { texture_levels(&h, v) } else { Vec::new() })).collect();
    let skip = 2u32;
    h.settings.mip_skip = skip;
    h.frame();
    assert!(h.scene.map.loading(), "a skip change starts loading the map's textures again");
    assert!(h.scene.map.is_ready(), "the old textures draw until the new are in");
    h.settle();
    let views = h.scene.map.texture_views().expect("views").to_vec();
    assert_eq!(views.len(), full.len());
    let mut skipped = 0;
    for (i, (view, (old, whole))) in views.iter().zip(&full).enumerate() {
        let (new, old) = (view.texture(), old.texture());
        if !read(view) {
            continue;
        }
        let k = (old.mip_level_count() - new.mip_level_count()) as usize;
        let expected = if matches!(i, 19..=21) { 0 } else { super::texture_load::skip_for(dds_format(old.format()), (0..old.mip_level_count()).map(|l| ((old.width() >> l).max(1), (old.height() >> l).max(1))), skip) };
        assert_eq!(k, expected, "texture {i} ({}x{}, {} levels): {k} levels skipped", old.width(), old.height(), old.mip_level_count());
        assert_eq!((new.width(), new.height()), ((old.width() >> k).max(1), (old.height() >> k).max(1)), "texture {i}");
        assert!(texture_levels(&h, view) == whole[k..], "texture {i}: levels differ from the full upload's");
        skipped += usize::from(k == skip as usize);
    }
    assert!(skipped >= 4, "only {skipped} map textures lost {skip} levels");
}

/// The `dds` format whose block rules `format` (an uploaded texture's) has.
fn dds_format(format: wgpu::TextureFormat) -> rts_core_engine::engine::assets::dds::Format {
    use rts_core_engine::engine::assets::dds::Format;
    match format {
        wgpu::TextureFormat::Bc1RgbaUnorm | wgpu::TextureFormat::Bc1RgbaUnormSrgb => Format::Bc1,
        f if f.is_compressed() => Format::Bc3,
        _ => Format::Rgba8,
    }
}

/// A texture stored without mips gets its levels generated, and a second
/// load streams them from the mip cache: the same levels on the GPU, with
/// nothing generated again.
#[test]
fn cached_mips_upload_as_generated() {
    use rts_core_engine::engine::assets::mip_cache::MipCache;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let vfs = h.scene.vfs().expect("vfs").clone();
    let dir = std::env::temp_dir().join(format!("rts-mip-cache-render-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cache = MipCache::new(dir.clone());
    // (Stored as one level in the base game.)
    let mut checked = 0;
    for path in ["/units/xsa0202/xsa0202_albedo.dds", "/env/crystalline/props/rocks/cryscrystal01_albedo.dds"] {
        let vfs = vfs.read().unwrap();
        if !vfs.contains(path) {
            continue;
        }
        let load = |h: &Harness| {
            let mut encoder = h.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            let view = super::texture_load::load_with_cache(&h.device, &h.queue, &mut encoder, &vfs, path, true, true, 0, "test", Some(&cache)).expect("load");
            h.queue.submit([encoder.finish()]);
            view
        };
        let generated = load(&h);
        let entries = std::fs::read_dir(&dir).map_or(0, |d| d.count());
        assert_eq!(entries, checked + 1, "{path}: generated levels cached");
        let cached = load(&h);
        assert!(generated.texture().mip_level_count() > 1, "{path}: levels generated");
        assert_eq!(generated.texture().mip_level_count(), cached.texture().mip_level_count(), "{path}");
        assert_eq!(generated.texture().format(), cached.texture().format(), "{path}");
        assert!(texture_levels(&h, &generated) == texture_levels(&h, &cached), "{path}: cached levels differ");
        checked += 1;
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(checked >= 1, "none of the test textures were found");
}

/// A texture through the shared cache is loaded once: every load of its
/// path (and colour space) gets the same texture.
#[test]
fn shared_textures_load_once() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let vfs = h.scene.vfs().expect("vfs").clone();
    let vfs = vfs.read().unwrap();
    let cache = super::texture_load::Cache::default();
    let path = "/units/uel0201/uel0201_albedo.dds";
    let a = cache.load(&h.device, &h.queue, &vfs, path, true, true, 0, "a").expect("loads");
    let b = cache.load(&h.device, &h.queue, &vfs, path, true, true, 0, "b").expect("loads");
    let linear = cache.load(&h.device, &h.queue, &vfs, path, false, true, 0, "c").expect("loads");
    assert!(a.texture() == b.texture());
    assert!(a.texture() != linear.texture());
    assert!(cache.load(&h.device, &h.queue, &vfs, "/no/such.dds", true, true, 0, "d").is_none());
}

/// A terrain change (a structure flattening its footprint) applied in
/// place, only the changed rows rewritten, leaves the same buffers, tile
/// bounds and height range as rebuilding the terrain whole.
#[test]
fn terrain_updates_in_place_like_a_full_upload() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let old = h.scene.terrain_view.clone().expect("terrain");
    let mut t = rts_core_engine::engine::snapshot::TerrainView { width: old.width, height: old.height, heights: old.heights.clone(), water: old.water, map: old.map.clone() };
    let stride = t.width + 1;
    // A raised rect, one in the same rows far off (two spans a row), one
    // on the far edge (clamped sample reads), one dug.
    for (x0, z0, x1, z1, y) in [(37, 41, 52, 49, 300.0), (400, 43, 409, 52, 120.0), (t.width - 3, t.height - 6, t.width, t.height, 1.0), (0, 0, 2, 0, -5.0)] {
        for z in z0..=z1 {
            for x in x0..=x1 {
                t.heights[(z * stride + x) as usize] = y;
            }
        }
    }
    let t = std::sync::Arc::new(t);
    let (updated, vertices, heights, bounds, range) = h.scene.apply_terrain(&h.device, &h.queue, t.clone(), true);
    assert!(updated, "not applied in place");
    let (_, full_vertices, full_heights, full_bounds, full_range) = h.scene.apply_terrain(&h.device, &h.queue, t, false);
    assert!(heights == full_heights, "heights differ");
    assert!(vertices == full_vertices, "vertices differ");
    assert_eq!(bounds, full_bounds);
    assert_eq!(range, full_range);
}

/// Water wholly under the ground isn't drawn (nor its reflection and
/// refraction passes); ground dug down to it, in place, shows it.
#[test]
fn water_under_all_the_ground_is_not_drawn() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let old = h.scene.terrain_view.clone().expect("terrain");
    let level = old.water.expect("a map with water");
    assert!(h.scene.shown_water().is_some(), "the map's own water is drawn");
    let with = |heights: Vec<f32>| std::sync::Arc::new(rts_core_engine::engine::snapshot::TerrainView { width: old.width, height: old.height, heights, water: old.water, map: old.map.clone() });
    let mut heights: Vec<f32> = old.heights.iter().map(|y| y.max(level + 1.0)).collect();
    h.scene.apply_terrain(&h.device, &h.queue, with(heights.clone()), true);
    assert!(h.scene.shown_water().is_none(), "all of it is under the ground");
    h.frame();
    heights[1000] = level - 1.0;
    let (in_place, ..) = h.scene.apply_terrain(&h.device, &h.queue, with(heights), true);
    assert!(in_place && h.scene.shown_water().is_some(), "dug down to it");
    h.frame();
}

/// A terrain change arriving while the last is still being worked out off
/// the render thread waits for it, then applies against the result: the
/// terrain ends up as the newest heightfield, as if uploaded whole.
#[test]
fn terrain_changes_queued_behind_one_another_end_at_the_newest() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.ticks(1);
    h.frame();
    let base = h.scene.terrain_view.clone().expect("terrain");
    let flatten = |from: &rts_core_engine::engine::snapshot::TerrainView, x0: u32, z0: u32, y: f32| {
        let mut t = rts_core_engine::engine::snapshot::TerrainView { width: from.width, height: from.height, heights: from.heights.clone(), water: from.water, map: from.map.clone() };
        for z in z0..z0 + 8 {
            for x in x0..x0 + 8 {
                t.heights[(z * (t.width + 1) + x) as usize] = y;
            }
        }
        std::sync::Arc::new(t)
    };
    let first = flatten(&base, 20, 30, 200.0);
    let second = flatten(&first, 300, 400, 150.0);
    let third = flatten(&second, 21, 31, 50.0);
    h.scene.queue_terrain(&h.device, &h.queue, first);
    h.scene.queue_terrain(&h.device, &h.queue, second);
    h.scene.queue_terrain(&h.device, &h.queue, third.clone());
    let (_, vertices, heights, bounds, range) = h.scene.apply_terrain(&h.device, &h.queue, third.clone(), true);
    let (_, full_vertices, full_heights, full_bounds, full_range) = h.scene.apply_terrain(&h.device, &h.queue, third, false);
    assert!(heights == full_heights, "heights differ");
    assert!(vertices == full_vertices, "vertices differ");
    assert_eq!(bounds, full_bounds);
    assert_eq!(range, full_range);
}

/// The lifebars the frame's compute passes list for a view (`table.wesl`
/// `bar_shown`, drawn by `icons.wesl` `vs_bar`) are the ones moho's rule
/// gives on the CPU (`overlays::bar_visible`): the units that can carry
/// one, whose mesh the view draws, nearer than `LIFEBAR_LOD`, the
/// player's own and allied (every army's when observing), an enemy's only
/// when forced or under the cursor; none with the bars off.
#[test]
fn gpu_bar_lists_match_the_cpu_rule() {
    use super::overlays::{bar_visible, BarRules, LIFEBAR_LOD};
    use super::scene::shows_bar;
    use crate::engine::sim::army::Alliance;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0001', 'ueb1101', 'uel0201', 'ueb0101'}
            for i = 0, 11 do
                local x, z = 648 + math.mod(i, 4) * 8, 362 + math.floor(i / 4) * 8
                local u = CreateUnitHPR(ids[math.mod(i, 4) + 1], i < 6 and 'ARMY_1' or 'ARMY_2', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
                if math.mod(i, 3) == 0 then u:SetHealth(u, u:GetMaxHealth() * 0.4) end
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.scene.record_all_bones = false;
    let units: Vec<u32> = h.scene.frame_entities().iter().filter(|e| e.kind.is_unit() && e.army == 2).map(|e| e.id).collect();
    assert!(units.len() >= 6);
    let mut some = 0;
    let rules = |render, force_enemy, viewer, hovered| BarRules { render, force_enemy, show_attached: true, viewer, hovered };
    for (zoom, r) in [
        (60.0f32, rules(true, false, Some(1), None)),
        (60.0, rules(true, true, Some(1), None)),
        (60.0, rules(true, false, Some(1), Some(units[2]))),
        (60.0, rules(true, false, Some(2), None)),
        (120.0, rules(true, false, None, None)),
        (60.0, rules(false, true, None, None)),
        (500.0, rules(true, true, None, None)),
    ] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(660.0, 18.0, 370.0);
            c.zoom = zoom;
        }
        h.input.overlays.rules = r;
        h.frame();
        let cam = *h.world.camera().expect("camera");
        let lod = super::scene::CamView::of(&cam).lod_plane();
        let allied = |army: u32| r.viewer.is_some_and(|v| v == army || h.input.overlays.alliances.as_deref().is_some_and(|l| l.iter().any(|&(f, t, x)| f == v && t == army && x == Alliance::Ally)));
        let mut expected = Vec::new();
        for e in h.scene.frame_entities() {
            if shows_bar(&e) && bar_visible(&e, allied(e.army), &r) && lod.forward.dot(Vec3::from_array(e.position) - lod.eye) < LIFEBAR_LOD && h.scene.mesh_drawn(&h.device, &h.queue, e.id) {
                expected.push(e.id);
            }
        }
        let shown = h.scene.shown_bars(&h.device, &h.queue);
        assert_eq!(shown[0], expected, "zoom {zoom}, {r:?}");
        assert!(shown[1..].iter().all(Vec::is_empty), "only the one world view has bars");
        some += expected.len();
    }
    assert!(some >= 20, "the cases show bars: {some}");
}

/// A structure the view army scouted but can't see now keeps its last-seen
/// look (the mesh at rest pose, darkened by the fog at its spot, no bar or
/// ranges) and its strategic icon stays, in its army's colour
/// (probe_re3_intel); seen again, all of it comes back live.
#[test]
fn scouted_structure_keeps_its_last_seen_look_and_icon() {
    use super::scene::shows_bar;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            r#"
            local a = CreateUnitHPR('uel0001', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)
            local b = CreateUnitHPR('ueb1101', 'ARMY_2', 674, GetTerrainHeight(674, 388), 388, 0, 0, 0)
            acu_harness_unit = a
            return { tonumber(a:GetEntityId()), tonumber(b:GetEntityId()) }
            "#,
        )
        .eval()
        .expect("spawn");
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let factory = ids[1];
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    let at = |h: &Harness| h.scene.frame_entities().iter().find(|e| e.id == factory).copied().expect("the factory is drawn");
    let inside = |h: &mut Harness, distance: f32| {
        let c = h.world.camera_mut().expect("camera");
        c.target = Vec3::new(674.0, 0.0, 388.0);
        c.zoom = distance;
        h.frame();
    };
    inside(&mut h, 400.0);
    let seen = at(&h);
    assert_eq!(seen.sighting, crate::engine::snapshot::Sighting::Seen, "in the ACU's vision");
    assert!(shows_bar(&seen), "in sight, a bar");
    assert!(h.scene.mesh_drawn(&h.device, &h.queue, factory), "in sight, the mesh draws");
    let icons = |h: &mut Harness| h.shown_icons()[0].iter().filter(|&&id| id == factory).count();
    assert_eq!(icons(&mut h), 1, "in sight and zoomed out, its strategic icon");
    // The ACU walks away; past its vision the factory becomes remembered.
    h.engine.sim_lua().load("IssueMove({ acu_harness_unit }, Vector(868, GetTerrainHeight(868, 366), 366))").exec().expect("move");
    let mut remembered = None;
    for _ in 0..300 {
        h.engine.tick().expect("tick");
        h.frame();
        let s = h.scene.frame_entities().iter().find(|e| e.id == factory).map(|e| e.sighting);
        if matches!(s, Some(crate::engine::snapshot::Sighting::Remembered)) {
            remembered = Some(true);
            break;
        }
        if s.is_none() {
            remembered = Some(false);
            break;
        }
    }
    assert_eq!(remembered, Some(true), "the factory went out of vision and stayed");
    let out = at(&h);
    assert_eq!(out.army, 2, "shown as the owner's");
    assert_eq!((out.pose_start, out.pose_len), (0, 0), "the last-seen rest pose");
    assert!(!shows_bar(&out), "out of sight, no bar");
    h.input.overlays.rules = super::overlays::BarRules { render: true, force_enemy: true, show_attached: true, viewer: None, hovered: None };
    inside(&mut h, 60.0);
    assert!(!h.scene.shown_bars(&h.device, &h.queue)[0].contains(&factory), "not among the bars");
    // Zoomed in: the building remains as last seen (the fog's factor greys
    // it), without an icon; zoomed out: its icon, by the zoom as any
    // structure's (in its army's colour: it was scouted).
    inside(&mut h, 30.0);
    assert!(h.scene.mesh_drawn(&h.device, &h.queue, factory), "the last-seen building still draws");
    assert_eq!(icons(&mut h), 0, "zoomed in, no icon");
    inside(&mut h, 400.0);
    assert!(h.scene.mesh_drawn(&h.device, &h.queue, factory), "the last-seen building still draws, zoomed out");
    assert_eq!(icons(&mut h), 1, "zoomed out, its remembered icon");
    h.ticks(2);
    assert_eq!(at(&h).sighting, crate::engine::snapshot::Sighting::Remembered, "still there without a sighting");
}

/// Waypoint ETAs on a shared build: three engineers on one
/// build order count their build rates together (moho's command graph);
/// two more sent to help (repair orders on the structure) add theirs and
/// share the structure's one ETA, so it's drawn once. With the energy gone
/// the build stalls and its ETA holds (moho's leaves the economy out).
#[test]
fn shared_build_eta() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    let ids: mlua::Table = h
        .engine
        .sim_lua()
        .load(
            "local brain = ArmyBrains[1]
             brain:__engine_SetStorage('MASS', 5000) brain:GiveResource('MASS', 5000)
             brain:__engine_SetStorage('ENERGY', 5000) brain:GiveResource('ENERGY', 5000)
             local e = {}
             for i = 1, 5 do e[i] = CreateUnitHPR('uel0105', 'ARMY_1', 401 + i * 3, GetTerrainHeight(401 + i * 3, 592), 592, 0, 0, 0) end
             IssueBuildAllMobile({ e[1], e[2], e[3] }, Vector(410.5, GetTerrainHeight(410.5, 602.5), 602.5), 'ueb0102', {})
             _G.eta_engineers = e
             local out = {}
             for i = 1, 5 do out[i] = tonumber(e[i]:GetEntityId()) end
             return out",
        )
        .eval()
        .expect("spawn");
    let mut selection: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    selection.sort_unstable();
    h.input.selection = selection.clone();
    h.input.show_orders = true;
    h.request.lock().unwrap().selection = selection;
    h.ticks(10);
    h.settle();
    use crate::engine::sim::command::CommandKind as K;
    // (The air factory: BuildTime 300; UEF T1 engineers build at 5 each.)
    let done = |h: &mut Harness| -> f32 { h.engine.sim_lua().load("return _G.eta_engineers[1]:GetFocusUnit():GetFractionComplete()").eval::<f32>().expect("fraction") };
    let etas = |h: &mut Harness| -> Vec<(u8, f32)> { h.scene.graph(0).expect("view prepared").waypoints.iter().map(|w| (w.kind, w.eta)).collect() };
    h.ticks(2);
    let (left, got) = (1.0 - done(&mut h), etas(&mut h));
    let build: Vec<f32> = got.iter().filter(|w| K::from_u8(w.0) == Some(K::BuildMobile)).map(|w| w.1).collect();
    assert_eq!(build.len(), 1, "one waypoint for the shared order: {got:?}");
    // Three at work: 300 / 15 = 20 s for the whole (a tick or two behind the fraction).
    assert!((build[0] - left * 20.0).abs() < 0.4, "three engineers' summed rate: {build:?}, {left} left");
    // Two more help build it.
    h.engine.sim_lua().load("local e = _G.eta_engineers IssueRepair({ e[4], e[5] }, e[1]:GetFocusUnit())").exec().expect("repair");
    h.ticks(30);
    let (left, got) = (1.0 - done(&mut h), etas(&mut h));
    assert_eq!(got.len(), 2, "the build and the repair waypoints: {got:?}");
    assert_eq!(got[0].1, got[1].1, "one ETA for the structure: {got:?}");
    assert!((got[0].1 - left * 12.0).abs() < 0.4, "five engineers' summed rate (12 s for the whole): {got:?}, {left} left");
    // The energy runs out: the build stalls, its ETA holds still.
    h.engine.sim_lua().load("ArmyBrains[1]:TakeResource('ENERGY', ArmyBrains[1]:GetEconomyStored('ENERGY'))").exec().expect("drain");
    h.ticks(5);
    let held = etas(&mut h);
    h.ticks(20);
    let later = etas(&mut h);
    assert!(held.iter().zip(&later).all(|(a, b)| (a.1 - b.1).abs() < 0.25), "a stalled build's ETA holds: {held:?} then {later:?}");
}

/// Fog of war's clear ground: an ACU and two scouts of the view army
/// with overlapping vision are drawn as three circles round them (moho's
/// vision volumes), the enemy tank's vision not among them. With
/// `FOG_PNG=<dir>` the frame is saved as `fog_circles.png` (close) and
/// `fog_circles_far.png`.
#[test]
fn fog_circles_frame() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local function spawn(bp, army, x, z) return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0) end
            spawn('uel0001', 'ARMY_1', 668, 366)
            spawn('uel0101', 'ARMY_1', 690, 356)
            spawn('uel0101', 'ARMY_1', 656, 384)
            spawn('uel0201', 'ARMY_2', 712, 392)
            "#,
        )
        .exec()
        .expect("spawn");
    h.request.lock().unwrap().view = crate::engine::snapshot::View::Army(1);
    h.ticks(3);
    h.settle();
    for (name, zoom) in [("fog_circles", 90.0), ("fog_circles_far", 220.0)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(675.0, 0.0, 372.0);
            c.zoom = zoom;
        }
        h.frame();
        let mut circles = h.scene.vision_circles().to_vec();
        circles.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let at: Vec<[f32; 2]> = circles.iter().map(|c| [c[0].round(), c[1].round()]).collect();
        assert_eq!(at, vec![[656.0, 384.0], [668.0, 366.0], [690.0, 356.0]], "{name}: the view army's three sources, not the enemy's");
        assert!(circles.iter().all(|c| c[2] >= 20.0), "{name}: their vision radii {circles:?}");
        if let Ok(dir) = std::env::var("FOG_PNG") {
            let (w, ht) = (1280, 720);
            let rgba = render_rgba(&mut h, w, ht);
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap()), w, ht);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
    }
}

/// A shield bubble's surface scrolls its textures over the sphere's own
/// UVs: FAF's `ShieldNormalVS` writes `texcoord0 * texScaleN` (a float4)
/// into each float2 set, so all four sets come from the first UV channel.
/// FAF's `Sphere01` has one constant second UV, (0, 1), on every vertex:
/// read from it, the whole Aeon dome sampled a single scrolling texel, and
/// the reflection of that one normal swept across the bubble every second
/// (the bubble seemed to turn back and forth). Half a second apart, the
/// frame now changes a quarter as much.
#[test]
fn shield_bubble_surface_holds_still() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('ENERGY', 1e6) b:GiveResource('ENERGY', 1e6)
            CreateUnitHPR('uab4202', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0)
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(80);
    h.settle();
    h.scene.record_all_bones = false;
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 366.0);
        c.zoom = 22.0;
    }
    let (w, ht) = (480, 360);
    let mut frames = Vec::new();
    // The shield's shader clock is the game's (`fa_time`): half a second
    // is five ticks.
    h.scene.frozen_time = Some(0.0);
    for i in 0..3 {
        if i > 0 {
            h.ticks(5);
        }
        h.frame();
        frames.push(render_rgba(&mut h, w, ht));
    }
    for pair in frames.windows(2) {
        let sum: u64 = pair[0].chunks_exact(4).zip(pair[1].chunks_exact(4)).map(|(a, b)| (0..3).map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs() as u64).sum::<u64>()).sum();
        let mean = sum as f64 / (w * ht * 3) as f64;
        eprintln!("shield frame diff {mean:.2}");
        // Fixed: ~4.5 (the surface's slow drift, water, effects); the
        // single-texel sampling swept the dome at ~18.
        assert!(mean < 9.0, "the bubble's surface changed by {mean:.2} per channel in half a second");
    }
}

/// A shield bubble draws its whole front face over its own `ShieldFill`:
/// the fill (a second entity, the same sphere at the same transform)
/// writes the depth the shield then passes `LessEqual` on, so any
/// difference between the two would leave holes. Along the row through the
/// bubble's centre, every pixel between its edges changes when the shield
/// goes down.
#[test]
fn shield_bubble_draws_whole_over_its_fill() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('ENERGY', 1e6) b:GiveResource('ENERGY', 1e6)
            rawset(_G, 'shield_gen', CreateUnitHPR('ueb4202', 'ARMY_1', 668, GetTerrainHeight(668, 366), 366, 0, 0, 0))
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(80);
    h.settle();
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 366.0);
        c.zoom = 60.0;
    }
    let (w, ht) = (480, 360);
    h.frame();
    let up = render_rgba(&mut h, w, ht);
    let fills = h.scene.frame_entities().iter().filter(|e| h.scene.stage.models.ready(e.mesh).is_some_and(|m| m.shading == crate::engine::api::mesh::Shading::ShieldFill)).count();
    assert_eq!(fills, 1, "the bubble's fill entity is in the frame");
    h.engine.sim_lua().load("shield_gen.MyShield:TurnOff()").exec().expect("turn off");
    h.ticks(2);
    h.settle();
    h.frame();
    let down = render_rgba(&mut h, w, ht);
    let row = (ht / 2) as usize;
    let changed: Vec<bool> = (0..w as usize).map(|x| {
        let i = (row * w as usize + x) * 4;
        (0..3).any(|c| up[i + c] != down[i + c])
    }).collect();
    let first = changed.iter().position(|&c| c).expect("the shield shows");
    // The bubble is centred in the view, so its right edge mirrors its
    // left one. Pixels further right change too (the effects of switching
    // the shield off), and aren't the bubble's.
    let last = (w as usize - 1 - first).min(changed.iter().rposition(|&c| c).unwrap());
    let span = &changed[first..=last];
    let holes = span.iter().filter(|&&c| !c).count();
    eprintln!("shield row: {first}..{last}, {holes} unchanged");
    assert!(last - first > w as usize / 4, "the bubble spans the view: {first}..{last}");
    assert!(holes * 50 < span.len(), "{holes} of {} pixels across the bubble unchanged (its fill hid them)", span.len());
}

/// A texture detail change reaches the models with the input that carries
/// it (the frame it was set in).
#[test]
fn texture_detail_set_in_a_frame_applies_with_its_input() {
    let Some(mut h) = Harness::new(None, false, None).map(Harness::full_detail) else { return };
    h.frame();
    assert_eq!(h.scene.stage.models.mip_skip(), 0);
    h.settings.mip_skip = 2;
    h.sync();
    assert_eq!(h.scene.stage.models.mip_skip(), 2, "applied with the input");
}

/// Largest difference between the bone matrices the GPU's pose pass made
/// for the posed entities drawn this frame (`pose.wesl`, read back) and the
/// CPU evaluator's (`render_pose::evaluate` over `interpolate`d ops, which
/// effects' anchors still use), relative to each entry's size; with how
/// many entities and bones were compared, how many of the entities play a
/// bound clip, and the longest skeleton among them.
fn gpu_vs_cpu_poses(h: &Harness) -> (f32, usize, usize, usize, usize) {
    use rts_core_engine::render_pose::{evaluate, interpolate, Scratch};
    let drawn = h.scene.drawn().expect("a tick");
    let models = h.scene.stage.models.view();
    let (instances, palette) = h.scene.compute.read_bones(&h.device, &h.queue);
    let (mut worst, mut entities, mut bones, mut clips, mut longest) = (0.0f32, 0, 0, 0, 0);
    let mut scratch = Scratch::default();
    for (e, before) in drawn.pairs() {
        let ops = drawn.ops(e);
        // (Posed where its first level is loaded: that one draws here.)
        let Some(m) = models.ready(e.mesh).filter(|m| !ops.is_empty() && !m.skeleton.is_empty()) else { continue };
        let slot = h.scene.compute.slot_of(e.id).expect("a slot") as usize;
        let base = instances[slot].bits[0];
        assert_ne!(base, super::frame_compute::NONE, "entity {} has pose ops and a skeleton, but no run of the palette", e.id);
        let ops_before = drawn.ops_before(before);
        let mut cpu = Vec::new();
        evaluate(&m.skeleton, ops.iter().map(|op| interpolate(op, ops_before, drawn.alpha)), |c| models.clip_for(e.mesh, c), &mut scratch, &mut cpu);
        if ops.iter().any(|op| matches!(op.op, crate::engine::snapshot::PoseOp::Clip { clip, .. } if models.clip_for(e.mesh, clip).is_some())) {
            clips += 1;
        }
        for (b, want) in cpu.iter().enumerate() {
            let got = palette[base as usize + b];
            // (Translations are tens of units; a hidden bone's rotation
            // part is a millionth.)
            let size = want.iter().flatten().fold(1e-3f32, |m, v| m.max(v.abs()));
            for r in 0..3 {
                for c in 0..4 {
                    let d = (got[r][c] - want[c][r]).abs() / size.max(1.0);
                    assert!(d < 2e-3, "entity {} (mesh {}) bone {b} of {}: row {r} is {:?}, the CPU's column entries {:?}; ops {ops:?}", e.id, e.mesh, cpu.len(), got[r], [want[0][r], want[1][r], want[2][r], want[3][r]]);
                    worst = worst.max(d);
                }
            }
        }
        entities += 1;
        bones += cpu.len();
        longest = longest.max(cpu.len());
    }
    (worst, entities, bones, clips, longest)
}

/// The GPU poses bones as the CPU does: turrets aimed off to the side (aim
/// manipulators), walkers mid-stride (walk clips, blended between two ticks
/// and across the loop's end), radars spinning (rotators), partway between
/// two ticks.
#[test]
fn gpu_poses_match_the_cpu_evaluator() {
    let Some(mut h) = Harness::new(Some("dev/scenes/visual/animation.lua"), false, None) else { return };
    h.ticks(20);
    h.settle();
    let mut most_clips = 0;
    for alpha in [1.0, 0.35, 0.0, 0.7] {
        h.scene.fixed_alpha = Some(alpha);
        h.world.fixed_blend = Some(alpha);
        h.ticks(7);
        h.settle();
        let (worst, entities, bones, clips, _) = gpu_vs_cpu_poses(&h);
        eprintln!("gpu poses at alpha {alpha}: {entities} entities, {bones} bones, {clips} playing clips, worst difference {worst:.2e}");
        assert!(entities >= 8, "the scene's tanks, walkers and radars are posed: {entities}");
        most_clips = most_clips.max(clips);
    }
    assert!(most_clips >= 2, "the walkers' clips are loaded and bound: {most_clips}");
    // (A turning dish or a walking leg changes a record or two of its
    // block a tick: those went up through the scatter pass.)
    let scattered = h.scene.table.as_ref().expect("no job running").scattered_uploads();
    assert!(scattered > 0, "changed op records were scattered into place");
}

/// Every unit in the game, posed by the GPU as the CPU poses it: every
/// skeleton (the longest, the Continental's 120 bones, among them) and
/// whatever each blueprint's script does to its bones at rest (hidden
/// bones, idle animations, spinning dishes).
#[test]
fn gpu_poses_match_the_cpu_evaluator_for_every_unit() {
    let Some(mut h) = Harness::heavy(Some("dev/scenes/visual/all_units.lua"), false, Some("/maps/SCMP_040/SCMP_040_scenario.lua")) else { return };
    h.scene.fixed_alpha = Some(0.5);
    h.world.fixed_blend = Some(0.5);
    h.ticks(30);
    h.settle();
    h.ticks(3);
    h.settle();
    let unloaded = h.scene.unloaded_meshes();
    assert!(unloaded.len() < 20, "{} meshes never loaded: {:?}", unloaded.len(), &unloaded[..unloaded.len().min(10)]);
    let (worst, entities, bones, clips, longest) = gpu_vs_cpu_poses(&h);
    eprintln!("gpu poses, every unit: {entities} entities, {bones} bones, {clips} playing clips, the longest skeleton {longest} bones, worst difference {worst:.2e}");
    assert!(entities >= 300, "every unit with pose ops: {entities}");
    assert!(longest >= 100, "the longest skeleton is posed: {longest}");
}

/// The mesh passes' indirect arguments stay inside the family's run of the
/// list whatever the counts they are made from say (`mesh_compute.wesl`
/// `bucket_args`): an end before the start draws nothing (the subtraction
/// would wrap to ~4e9 instances, a draw no GPU finishes: the hang seen on
/// an Adreno X1-45), an end past the run draws the run, a run outside the
/// order draws nothing, and a level placed after a garbled one starts at
/// the run's end at most.
#[test]
fn gpu_mesh_args_are_clamped_to_their_run() {
    use super::frame_compute::{asset, AssetRow, FamilyRow, FrameCompute, LEVELS, MESH_LISTS, NONE};
    let Some((device, queue, errors)) = device() else { return };
    let compute = FrameCompute::new(&device);
    // 128 entries (5 words: one spare), one world view.
    let (entries, words) = (128u32, 5u32);
    // (run start, run length) per family; family 4 has two levels.
    let runs = [[0, 10], [10, 30], [120, 20], [40, 30], [80, 40]];
    let family = |assets: &[u32]| FamilyRow { cutoffs: [1e9; 4], assets: std::array::from_fn(|l| assets.get(l).copied().unwrap_or(assets[0])), meta: [assets.len() as u32, NONE, 0, 0], past: [1e9; 4] };
    let families = [family(&[0]), family(&[1]), family(&[2]), family(&[3]), family(&[4, 5])];
    let ticks: Vec<[u32; 4]> = runs.iter().map(|r| [r[0], r[1], NONE, 0]).collect();
    let row = |family: u32, level: u32| AssetRow { index_count: 36, flags: asset::READY | level << 16, radius: 1.0, family, ..Default::default() };
    let assets = [row(0, 0), row(1, 0), row(2, 0), row(3, 0), row(4, 0), row(4, 1)];
    let lists = MESH_LISTS as u32 * LEVELS as u32;
    let mut bits = vec![0u32; ((lists + 1) * words) as usize];
    let mut counts = vec![0u32; (lists * words) as usize];
    // List 0, level 0: the first 10 entries (family 0's run) in.
    bits[0] = 0x3ff;
    // Garbage counts: list 0 level 0 says 0 before word 1 (an end before
    // family 1's start) and 5000 before word 3 (past family 4's run);
    // list 1 level 0 says 1000 before word 2 (past family 3's run).
    counts[3] = 5000;
    counts[(LEVELS as u32 * words + 2) as usize] = 1000;
    let args = compute.run_mesh_args(&device, &queue, [entries, words, 1, assets.len() as u32], &families, &ticks, &assets, &bits, &counts);
    errors.check();
    // (first instance, instance count) of an asset in a list.
    let at = |list: u32, a: usize| {
        let i = (list as usize * assets.len() + a) * 5;
        (args[i + 4], args[i + 1])
    };
    assert_eq!(at(0, 0), (0, 10), "family 0, list 0: its run's 10 entries");
    assert_eq!(at(0, 1), (10, 0), "family 1, list 0: an end before the start draws nothing");
    assert_eq!(at(0, 2), (0, 0), "family 2: a run past the order draws nothing");
    assert_eq!(at(1, 3), (entries + 40, 30), "family 3, list 1: an end past the run draws the run");
    assert_eq!(at(0, 4), (80, 40), "family 4 level 0, list 0: an end past the run draws the run");
    assert_eq!(at(0, 5), (120, 0), "family 4 level 1, list 0: placed after a garbled level, at the run's end");
    for list in 0..MESH_LISTS as u32 {
        for (a, row) in assets.iter().enumerate() {
            let [start, len] = runs[row.family as usize];
            let (first, n) = at(list, a);
            assert!(n <= len, "list {list} asset {a}: {n} instances, the run has {len}");
            if n > 0 {
                assert!(first >= list * entries + start && first + n <= list * entries + start + len, "list {list} asset {a}: {first}+{n} outside the run");
            }
        }
    }
}

/// What the GPU's mesh passes list for a view is what the CPU's rule says
/// the view draws (`scene::mesh_shown`: sighting, the family's levels of
/// detail, the frustum), each bucket in entity order; the props are among
/// them (their rows are written when they change); and a sun shadow
/// cascade's casters are in its column, on screen or not.
#[test]
fn gpu_mesh_lists_match_the_cpu_rule() {
    use super::frame_compute::MAIN_LIST;
    let Some(mut h) = Harness::new(None, false, None) else { return };
    // Units of two armies, some on the move, among the map's trees.
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uea0102', 'ueb1101', 'uel0105', 'uel0001', 'uea0203'}
            for i = 0, 29 do
                local x, z = 600 + math.mod(i, 6) * 25, 330 + math.floor(i / 6) * 20
                local u = CreateUnitHPR(ids[math.mod(i, 6) + 1], i < 18 and 'ARMY_1' or 'ARMY_2', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
                if math.mod(i, 4) == 0 then IssueMove({ u }, Vector(x + 40, GetTerrainHeight(x + 40, z), z + 10)) end
            end
            -- (Enough that the lists' counts span several blocks of words.)
            for i = 0, 699 do
                local x, z = 560 + math.mod(i, 40) * 5, 420 + math.floor(i / 40) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 4) + 1], math.mod(i, 2) == 0 and 'ARMY_2' or 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.scene.record_all_bones = false;
    h.scene.fixed_alpha = Some(0.4);
    h.world.fixed_blend = Some(0.4);
    h.settings.shadows = true;
    let mut most = (0, 0, 0);
    for zoom in [30.0f32, 80.0, 200.0, 420.0, 1200.0] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::new(660.0, 18.0, 370.0);
            c.zoom = zoom;
        }
        h.ticks(2);
        h.settle();
        let lists = h.scene.compute.read_meshes(&h.device, &h.queue);
        let drawn = h.scene.drawn().expect("a tick");
        let models = h.scene.stage.models.view();
        let sights = h.scene.sights();
        // (Slot -> entity; a prop's slot is no entity's.)
        let slot_of: std::collections::HashMap<u32, u32> = drawn.latest.entities.iter().map(|e| (h.scene.compute.slot_of(e.id).expect("a slot"), e.id)).collect();
        let main = &lists[0][MAIN_LIST];
        // Each bucket in entity order, each entity drawn once.
        let mut last: Option<(u32, u32)> = None;
        for &(slot, asset) in main {
            let Some(&id) = slot_of.get(&slot) else { continue };
            if let Some((a, before)) = last.filter(|l| l.0 == asset) {
                assert!(before < id, "zoom {zoom}: mesh {a}'s instances are in entity order ({before} before {id})");
            }
            last = Some((asset, id));
        }
        let mut gpu: Vec<u32> = main.iter().filter_map(|(slot, _)| slot_of.get(slot).copied()).collect();
        gpu.sort_unstable();
        assert!(gpu.windows(2).all(|w| w[0] != w[1]), "zoom {zoom}: an entity is listed twice");
        // The CPU's rule, with slack either way at the frustum's edge and
        // the LOD cutoffs.
        let (mut must, mut may) = (Vec::new(), Vec::new());
        for (e, before) in drawn.pairs() {
            let blended = drawn.blend(e, before);
            if super::scene::mesh_shown(&blended, e.position, &models, &sights, false, -0.5) {
                must.push(e.id);
            }
            if super::scene::mesh_shown(&blended, e.position, &models, &sights, false, 0.5) {
                may.push(e.id);
            }
        }
        for id in &must {
            assert!(gpu.binary_search(id).is_ok(), "zoom {zoom}: entity {id}'s mesh draws by the CPU's rule, and isn't in the GPU's list");
        }
        for id in &gpu {
            assert!(may.binary_search(id).is_ok(), "zoom {zoom}: entity {id} is in the GPU's list, and doesn't draw by the CPU's rule");
        }
        // The props: as many as the rule says, give or take its slack.
        let props = main.iter().filter(|(slot, _)| !slot_of.contains_key(slot)).count();
        let frame = h.scene.frame_entities();
        let count = |grow: f32| frame.iter().filter(|p| p.kind == crate::engine::snapshot::ViewKind::Prop && drawn.latest.entities.binary_search_by_key(&p.id, |e| e.id).is_err() && super::scene::mesh_shown(p, p.position, &models, &sights, false, grow)).count();
        assert!(count(-0.5) <= props && props <= count(0.5), "zoom {zoom}: {props} props drawn, the rule says {} to {}", count(-0.5), count(0.5));
        // Shadow casters: each within its cascade's column.
        let casters = h.scene.shadow_caster_counts(&h.device, &h.queue);
        eprintln!("gpu mesh lists at zoom {zoom}: {} entities and {props} props drawn ({} to {} by the rule), casters per cascade {casters:?}", gpu.len(), must.len(), may.len());
        most = (most.0.max(gpu.len()), most.1.max(props), most.2.max(casters.iter().sum::<u32>()));
        if zoom == 1200.0 {
            assert!(gpu.is_empty(), "zoomed out past every unit's last cutoff none draws: {}", gpu.len());
        }
    }
    assert!(most.0 >= 5 && most.1 >= 20 && most.2 > 0, "units, props and shadow casters were drawn at some zoom: {most:?}");
}

/// Projectiles show as strategic icons zoomed out past moho's
/// `UI_StrategicProjectileLOD`, under the units' icons, from the entity
/// table's icon lists; nearer than that they don't.
#[test]
fn projectile_icons_are_listed_zoomed_out() {
    let Some(mut h) = Harness::new(Some("tests/scenarios/fatboy.lua"), false, None) else { return };
    h.scene.record_all_bones = false;
    let icon = |h: &Harness, e: &crate::engine::snapshot::EntityView| e.kind == crate::engine::snapshot::ViewKind::Projectile && h.input.overlays.projectile_icons.get(e.blueprint as usize).cloned().flatten().is_some_and(|i| i.texture.is_some() || i.size > 0.0);
    // Until shots with an icon are in the air.
    let mut flying = Vec::new();
    for _ in 0..400 {
        h.ticks(1);
        flying = h.scene.latest.as_ref().expect("a tick").entities.iter().filter(|e| icon(&h, e)).map(|e| (e.id, e.position)).collect();
        if flying.len() >= 2 {
            break;
        }
    }
    assert!(flying.len() >= 2, "the Fatboy's shells are in the air");
    for (zoom, shown) in [(300.0f32, true), (100.0, false)] {
        if let Some(c) = h.world.camera_mut() {
            c.target = Vec3::from_array(flying[0].1);
            c.zoom = zoom;
        }
        h.frame();
        let icons = h.shown_icons();
        let first = icons[0].first().copied();
        let listed = flying.iter().filter(|(id, _)| icons[0].contains(id)).count();
        if shown {
            assert!(listed >= 1, "zoom {zoom}: the shells' icons are listed: {:?}", icons[0]);
            assert!(flying.iter().any(|(id, _)| Some(*id) == first), "zoom {zoom}: under the units' icons (first in draw order): {:?}", icons[0]);
        } else {
            assert_eq!(listed, 0, "zoom {zoom}: nearer than the projectiles' icon zoom");
        }
    }
}

/// The particle pool and its order, on the GPU (`Particles::check_pool`).
#[test]
fn particles_are_pooled_in_runs_freed_together() {
    let Some((device, queue, _errors)) = device() else { return };
    super::particles::Particles::check_pool(&device, &queue);
}

/// A device of the test's own to lose: its errors are counted, not a
/// failure (every call on a lost device is one).
fn device_to_lose() -> Option<(wgpu::Device, wgpu::Queue, Arc<std::sync::atomic::AtomicU32>)> {
    let (_, adapter) = pollster::block_on(rts_core_engine::hardware::windowless_adapter()).ok()?;
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("render tests: a device to lose"),
        required_features: super::required_features(&adapter) | super::gpu_prof::features(&adapter, false),
        required_limits: super::required_limits(&adapter),
        ..Default::default()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&descriptor)).ok()?;
    let errors = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = errors.clone();
    device.on_uncaptured_error(Arc::new(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
    }));
    Some((device, queue, errors))
}

/// Loses `device` as a driver reset does, for this test's thread: wgpu
/// destroys its buffers once its queue is empty.
fn lose(device: &wgpu::Device) {
    device.destroy();
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    super::LOST_HERE.set(true);
}

/// The crash of the report (a Windows driver reset mid-game): the GPU
/// timing's readback was mapped when the device went, and reading it
/// panicked ("Buffer with 'GPU timing: readback' label has been
/// destroyed"). A lost device's readbacks are skipped.
#[test]
fn a_lost_devices_readbacks_are_skipped() {
    let Some((device, queue, _errors)) = device_to_lose() else { return };
    // A timed frame, its readback mapped.
    let mut prof = super::gpu_prof::GpuProfiler::new(&device, &queue, false);
    if let Some(prof) = prof.as_mut() {
        let mut encoder = device.create_command_encoder(&Default::default());
        prof.begin_frame();
        prof.start_bracket(&mut encoder);
        prof.end_bracket(&mut encoder);
        prof.resolve(&mut encoder);
        queue.submit([encoder.finish()]);
        prof.after_submit();
    }
    // And a plain readback, as a saved frame's.
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("test: readback"), size: 256, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("mapped"));
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    assert!(super::mapped(&buffer).is_some(), "a live device's readback is read");
    lose(&device);
    // wgpu's own call panics now; ours reads nothing.
    assert!(super::guarded(|| drop(buffer.slice(..).get_mapped_range())).is_none(), "wgpu no longer panics on a lost device's mapped range: `render::mapped` may be simpler now");
    assert!(super::mapped(&buffer).is_none());
    if let Some(prof) = prof.as_mut() {
        prof.collect(&device);
        // (And the frames after it.)
        prof.begin_frame();
        prof.collect(&device);
    }
    // A background load on it gives up instead of ending the process.
    let (tx, rx) = std::sync::mpsc::channel();
    let lost_device = device.clone();
    rayon::spawn(move || {
        super::LOST_HERE.set(true);
        let made = super::guarded(|| {
            use wgpu::util::DeviceExt;
            lost_device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("test: made on a lost device"), contents: &[0; 64], usage: wgpu::BufferUsages::VERTEX })
        });
        super::LOST_HERE.set(false);
        let _ = tx.send(made.is_some());
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the load came back");
    super::LOST_HERE.set(false);
}

/// A lost device's scene is made again from nothing (`recovery.rs`): a
/// device, an empty scene, and the sim asked to send again what it sends a
/// scene once (`DebugRequest::resync`). The new scene draws what the lost
/// one drew: the terrain and its textures, the props, the units.
#[test]
fn a_scene_made_again_draws_what_the_lost_one_drew() {
    let Some(mut h) = Harness::new(None, false, None) else { return };
    h.engine
        .sim_lua()
        .load(
            r#"
            local ids = {'uel0201', 'uel0202', 'uel0303', 'uel0105', 'uel0101'}
            for i = 0, 9 do
                local x, z = 660 + math.mod(i, 5) * 4, 360 + math.floor(i / 5) * 5
                local u = CreateUnitHPR(ids[math.mod(i, 5) + 1], 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0.3 * i, 0)
                u:SetFireState(1)
            end
            "#,
        )
        .exec()
        .expect("spawn");
    h.ticks(3);
    h.settle();
    h.ticks(1);
    h.scene.record_all_bones = false;
    h.scene.frozen_time = Some(0.0);
    if let Some(c) = h.world.camera_mut() {
        c.target = Vec3::new(668.0, 18.0, 366.0);
        c.zoom = 55.0;
    }
    h.frame();
    h.settle();
    let (w, ht) = (480, 270);
    let before = render_rgba(&mut h, w, ht);
    // The device goes, and everything made on it: another, with a scene
    // that has nothing in it.
    let (device, queue, errors) = device().expect("a second device");
    let mut scene = Scene::new(&device, &queue, wgpu::TextureFormat::Bgra8Unorm, 640, 480);
    scene.fixed_alpha = Some(1.0);
    scene.frozen_time = Some(0.0);
    scene.set_mip_skip(TEST_MIP_SKIP);
    drop(std::mem::replace(&mut h.scene, scene));
    drop((std::mem::replace(&mut h.device, device), std::mem::replace(&mut h.queue, queue)));
    drop(std::mem::replace(&mut h.gpu_errors, errors));
    h.world.scene_started_over();
    // A snapshot made before the sim hears of it brings only changes,
    // which the new scene couldn't place: it isn't handed on.
    h.ticks(1);
    assert!(h.scene.vfs().is_none(), "the new scene was handed a snapshot of changes");
    // The sim's next one brings everything again.
    h.request.lock().expect("request").resync = true;
    h.ticks(2);
    assert!(h.scene.vfs().is_some(), "the snapshot after a resync request carries the file system");
    assert!(!h.request.lock().expect("request").resync, "the request is taken once");
    h.settle();
    let after = render_rgba(&mut h, w, ht);
    let tolerance = super::golden::Tolerance::SCENE;
    let d = super::golden::difference(&after, &before, tolerance.off_by);
    assert!(d.within(tolerance), "the scene made again draws another picture: {d:?}");
    // (And it is a picture: not the empty scene's clear colour.)
    let first = &after[..4];
    let varied = after.chunks_exact(4).filter(|p| *p != first).count() as f64 / (after.len() / 4) as f64;
    assert!(varied > 0.5, "the scene made again draws nothing ({varied:.2} of its pixels differ from the first)");
}
