mod app;
/// The render thread's own rayon pool: the tick jobs run on it, and the
/// frame's parallel work (a tick's particle placement and emission, the
/// encoders' finishing) splits over it. The global pool is the sim's (and background
/// loading's: scripts, models, effects, textures): in a big battle the sim
/// keeps it full for most of every tick, and rayon tasks run to completion,
/// so frame work queued there would wait behind the sim's stages.
pub fn pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::LazyLock<rayon::ThreadPool> = std::sync::LazyLock::new(|| {
        let threads = (rts_core_engine::threads::cores() / 3).clamp(2, 6);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("render worker {i}"))
            .start_handler(|_| {
                rts_core_engine::engine::tracy::name_current();
                prioritise_render_thread();
            })
            .build()
            .expect("render pool")
    });
    &POOL
}

/// Opts the process out of the OS's background throttling for its lifetime.
/// Without it a window that isn't frontmost (alt-tabbed, covered, or
/// started from a terminal) gets the whole process throttled, which in a
/// lockstep game slows every player:
/// - macOS (App Nap): the process is demoted to the background tier, every
///   sim worker drops to priority 0 on throttled efficiency cores and ticks
///   take about twice as long;
/// - Windows 11 (power throttling / EcoQoS): the process can be moved to
///   efficiency cores at low clocks, and its timer resolution requests are
///   ignored (sleeps round up to ~15 ms, uneven real-time pacing).
pub fn keep_awake() {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
            &NSString::from_str("running the game"),
        );
        // Ended only by the process ending.
        std::mem::forget(activity);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        };
        // A bit set in the control mask and clear in the state mask turns
        // that throttling off. Windows 10 rejects the timer flag (it came in
        // Windows 11), so fall back to execution speed alone.
        let opt_out = |mask: u32| {
            let state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: mask, StateMask: 0 };
            // SAFETY: the current process's pseudo-handle and a live struct of the size passed.
            unsafe {
                SetProcessInformation(
                    GetCurrentProcess(),
                    ProcessPowerThrottling,
                    (&raw const state).cast(),
                    size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                ) != 0
            }
        };
        if !opt_out(PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION)
            && !opt_out(PROCESS_POWER_THROTTLING_EXECUTION_SPEED)
        {
            tracing::warn!("couldn't opt out of power throttling: the game may slow down when not in front");
        }
    }
}

/// Puts the calling thread ahead of the sim's workers for the CPU (macOS:
/// user-interactive QoS; Windows: above-normal priority; Linux: nothing
/// without privileges). The sim keeps every core busy in a big battle and
/// rayon tasks run to completion, so a render worker that loses its core
/// mid-pass costs a whole frame (60-90 ms stalls in the pose pass and the
/// beam walk were seen with the sim at 250 ms a tick).
pub fn prioritise_render_thread() {
    #[cfg(target_os = "macos")]
    // SAFETY: sets the calling thread's own QoS class; no pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    #[cfg(windows)]
    // SAFETY: the calling thread's pseudo-handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

/// A view of all of `texture`, labelled (wgpu doesn't carry a texture's
/// label to its views; captures list them separately).
pub(crate) fn view(texture: &wgpu::Texture, label: &str) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor { label: Some(label), ..Default::default() })
}

/// A WGSL shader module, labelled `label` as [`shader_label`] writes it.
/// Every module goes through here (`shader_tests::every_shader_module_is_made_by_shader_module`).
pub(crate) fn shader_module(device: &wgpu::Device, label: &str, wgsl: &str) -> wgpu::ShaderModule {
    let label = shader_label(label);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(&label), source: wgpu::ShaderSource::Wgsl(wgsl.into()) });
    #[cfg(any(windows, test))]
    dx12_shaders::note_module(device, &module, &label, wgsl);
    module
}

/// A bind group layout. Every one is made here, as are pipeline layouts and
/// pipelines (`shader_tests::every_pipeline_is_made_through_render`), so a
/// DX12 device can take their shaders precompiled (`dx12_shaders`).
pub(crate) fn bind_group_layout(device: &wgpu::Device, desc: &wgpu::BindGroupLayoutDescriptor) -> wgpu::BindGroupLayout {
    let layout = device.create_bind_group_layout(desc);
    #[cfg(any(windows, test))]
    dx12_shaders::note_bind_group_layout(device, &layout, desc.entries);
    layout
}

/// A pipeline layout ([`bind_group_layout`]).
pub(crate) fn pipeline_layout(device: &wgpu::Device, desc: &wgpu::PipelineLayoutDescriptor) -> wgpu::PipelineLayout {
    let layout = device.create_pipeline_layout(desc);
    #[cfg(any(windows, test))]
    dx12_shaders::note_pipeline_layout(device, &layout, desc);
    layout
}

/// A render pipeline: on a DX12 device with precompiled shaders, from them
/// when they have its stages (`dx12_shaders`); else compiled by wgpu.
pub(crate) fn render_pipeline(device: &wgpu::Device, desc: &wgpu::RenderPipelineDescriptor) -> wgpu::RenderPipeline {
    #[cfg(any(windows, test))]
    if let Some(pipeline) = dx12_shaders::render_pipeline(device, desc) {
        return pipeline;
    }
    device.create_render_pipeline(desc)
}

/// A compute pipeline ([`render_pipeline`]).
pub(crate) fn compute_pipeline(device: &wgpu::Device, desc: &wgpu::ComputePipelineDescriptor) -> wgpu::ComputePipeline {
    #[cfg(any(windows, test))]
    if let Some(pipeline) = dx12_shaders::compute_pipeline(device, desc) {
        return pipeline;
    }
    device.create_compute_pipeline(desc)
}

/// `label` as a plain file name: `scene: shader` is `scene.shader`,
/// `frame compute: meshes` `frame_compute.meshes` (`: ` and `:` become `.`;
/// anything else outside `A-Z a-z 0-9 _ . -` becomes `_`).
///
/// wgpu's DX12 backend gives DXC a module's label as the source's file
/// name (wgpu-hal `dx12/shader_compilation.rs` `compile_dxc`: its first
/// argument, the main file of an in-memory source). DXC (1.7.2308,
/// 1.8.2502 and 1.10.2611) can fail to read that source back when the name has a colon
/// followed by white space (`error: error reading 'scene: shader'`; not
/// every time: after other compiles it often passes). On Windows with an
/// RTX 2080 Ti about 750 such errors a run left most of the fragment and
/// compute pipelines invalid. Names of `A-Z a-z 0-9 _ . -` never failed;
/// FXC takes any name. The same names on every backend keep logs and
/// captures alike.
pub(crate) fn shader_label(label: &str) -> String {
    label.replace(": ", ".").chars().map(|c| match c {
        ':' => '.',
        c if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') => c,
        _ => '_',
    }).collect()
}

pub mod bench;
pub mod bloom;
pub mod camera;
pub mod camera_path;
pub mod command_graph;
pub mod console;
pub mod debug_lines;
#[cfg(any(windows, test))]
pub mod dx12_shaders;
#[cfg(target_os = "macos")]
mod drawables;
pub mod formation_preview;
pub mod frame;
pub mod frame_compute;
pub mod globals;
#[cfg(test)]
mod gpu_budget;
pub mod headless_ui;
pub mod gpu_prof;
pub mod look;
pub mod memory;
pub mod minimap;
pub mod minimap_gpu;
pub mod mod_shaders;
pub mod models;
pub mod overlays;
pub mod selection_box;
pub mod particles;
pub mod pending_orders;
pub mod player;
pub mod pointer;
pub mod present;
pub mod ranges;
pub mod recovery;
pub mod resource_icons;
#[cfg(test)]
mod golden;
#[cfg(test)]
mod render_tests;
pub mod scene;
mod screenshot_note;
#[cfg(test)]
mod shader_tests;
pub mod shadows;
pub mod sky;
pub mod smaa;
pub mod state;
pub mod status_bar;
pub mod table;
pub mod techniques;
pub mod terrain;
pub mod texture_load;
pub mod ui;
pub mod vision;
pub mod world;

/// The device limits the renderer asks for, over wgpu's defaults:
/// - sampled textures: the terrain shader samples 33 (FA's 10 albedo + 9
///   normal strata, masks, water, ramp, waves, sky, the normal buffer, sun
///   shadows, horizon), above the default 16;
/// - storage buffers: the entity table's passes bind 14 in a stage
///   (`frame_compute.rs`), above the default 8. Metal offers 31 buffers of
///   all kinds, desktop Vulkan drivers far more;
/// - a storage buffer's size: up to 512 MB when offered (the default lets
///   one bind 128 MB), for the particle pool at the Particle Limit
///   option's higher settings (`particles.rs`: 96 bytes a record).
pub fn required_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
    let offered = adapter.limits();
    wgpu::Limits {
        max_sampled_textures_per_shader_stage: offered.max_sampled_textures_per_shader_stage.min(64),
        max_storage_buffers_per_shader_stage: offered.max_storage_buffers_per_shader_stage.min(16),
        max_storage_buffer_binding_size: offered.max_storage_buffer_binding_size.min(512 << 20),
        max_buffer_size: offered.max_buffer_size.min(512 << 20),
        ..wgpu::Limits::default()
    }
}

/// The device features the renderer asks for:
/// - BC sampling, when offered: unit textures upload as stored;
/// - `INDIRECT_FIRST_INSTANCE`, required: meshes draw with
///   `draw_indexed_indirect` from arguments the GPU writes, each bucket's
///   first instance its place in the frame's lists (`frame_compute.rs`).
///   Apple silicon has it; on Vulkan it is `drawIndirectFirstInstance`
///   (near universal on desktop);
/// - DX12: `PASSTHROUGH_SHADERS`, when offered (always): pipelines made
///   from precompiled DXIL (`dx12_shaders`).
pub fn required_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    let passthrough = if adapter.get_info().backend == wgpu::Backend::Dx12 { adapter.features() & wgpu::Features::PASSTHROUGH_SHADERS } else { wgpu::Features::empty() };
    (adapter.features() & wgpu::Features::TEXTURE_COMPRESSION_BC) | wgpu::Features::INDIRECT_FIRST_INSTANCE | passthrough
}

/// Whether `RTS_GFX_DEBUG` (a comma separated list) names `switch`: ways to
/// take one part of the entity passes out of a frame, for narrowing down a
/// graphics driver's fault on a machine we can't reach (the log names the
/// ones set):
/// - `rest-pose`: no instance reads the bone palette, so every mesh draws
///   in its rest pose whatever the pose pass wrote (`frame_compute.wesl`
///   `cs_blend`);
/// - `no-cull`: every mesh is listed at its first level of detail,
///   wherever it is (the tests' `OPTION_NO_CULL`): no frustum, no LOD
///   cutoffs, no cell grid.
pub(crate) fn gfx_debug(switch: &str) -> bool {
    static SET: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let set = SET.get_or_init(|| std::env::var("RTS_GFX_DEBUG").map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()).unwrap_or_default());
    set.iter().any(|s| s == switch)
}

use crate::debug_ui::DebugUiState;
use std::sync::{Arc, Mutex};
use winit::event_loop::{ControlFlow, EventLoop};

/// Renderer start-up options (from the command line).
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Save a frame here once the sim reaches the tick, then exit.
    pub screenshot: Option<(std::path::PathBuf, u64)>,
    /// `--ticks` in a window: close once the sim has run them and gone
    /// (a screenshot still to come is taken first).
    pub exit_when_sim_ends: bool,
    /// Initial camera (x, z, distance).
    pub camera: Option<(f32, f32, f32)>,
    /// `--bench-window`'s scripted camera, by sim tick (empty: none). It
    /// replaces `camera` and holds the main camera the whole run.
    pub camera_path: Vec<camera_path::Key>,
    /// Army the player commands (`--player`); `None` = observer who may
    /// order any army's units.
    pub player: Option<u32>,
    /// Entities selected at start (`--select`).
    pub select: Vec<u32>,
    /// Anti-aliasing (SMAA) on the finished frame (`--no-aa` turns it off).
    pub aa: bool,
    /// `--gpu-passes`: GPU time of every pass and debug group, logged.
    pub gpu_passes: bool,
    /// `--window-size`: the main window's size in pixels.
    pub window_size: Option<(u32, u32)>,
    /// `--ui-scale`: the interface's scale, whatever the display's.
    pub ui_scale: Option<f32>,
    /// `--hold-shift`: Shift counts as held.
    pub hold_shift: bool,
    /// Lua run in the game's interface as soon as it exists (the model
    /// viewer's windows).
    pub startup_lua: Option<String>,
    /// `--cursor`: where the cursor starts, window pixels.
    pub cursor: Option<(f64, f64)>,
    /// Interface Lua to run once it is up (`--ui-lua`).
    pub ui_lua: Option<String>,
    /// `--player-bot`: started in each game's interface once it is up.
    pub player_bot: Option<rts_core_engine::ui::player_bot::PlayerBot>,
    /// Watching a recording (`--replay`): the interface's `SessionIsReplay`
    /// and the replay timeline's events.
    pub replay: Option<std::path::PathBuf>,
    /// No session: the interface is the main menu (moho's front end).
    pub front_end: bool,
    /// The startup movies before the main menu (FAF's `splash.lua`), at the
    /// front end's first start.
    pub splash: bool,
    /// Where the front end's lobby sends its launch (the engine thread
    /// starts that session).
    pub launch: Option<std::sync::mpsc::Sender<crate::engine::session::Launch>>,
    /// The `Game.prefs` the interface loads and saves to
    /// ([`rts_core_engine::install::choose_prefs`]).
    pub prefs: rts_core_engine::install::Prefs,
    /// `--second-head`: FAF's second head, whatever the profile says.
    pub second_head: Option<state::SecondHeadSpec>,
    /// Where player orders go (the sim's command stream).
    pub orders: Option<crate::engine::sim::input::OrderSender>,
    /// `--bench-window` without `--prefs`: no frame cap and (unless
    /// `vsync` says) vsync off, whatever the options' defaults say.
    pub bench_uncapped: bool,
    /// `--vsync on|off`: vsync whatever the profile or the bench says.
    pub vsync: Option<bool>,
    /// A `--screenshot`, `--bench-window` or `--ticks` run: nobody is at the
    /// mouse, so the cursor is left alone.
    pub unattended: bool,
}

/// The game's graphics devices are numbered as they are made (the first
/// is 1; [`recovery`] makes another when one is lost): the one in use,
/// and the latest one lost (its driver reset it, the GPU was removed: said
/// by the device's callback). Nothing can be drawn with a lost device
/// ([`present::Presenter`] stops; a tick's job and a load give up), and
/// work started on an earlier device than the one in use is on a lost one.
static DEVICE_IN_USE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DEVICE_LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The device in use is lost (and no other has been made yet).
pub fn device_lost() -> bool {
    lost_since(device_number())
}

/// The number of the device in use: what work on it takes along to ask
/// [`lost_since`] later.
pub fn device_number() -> u64 {
    DEVICE_IN_USE.load(std::sync::atomic::Ordering::Acquire)
}

/// Device `number` is lost.
pub fn lost_since(number: u64) -> bool {
    #[cfg(test)]
    if LOST_HERE.get() {
        return true;
    }
    number != 0 && DEVICE_LOST.load(std::sync::atomic::Ordering::Acquire) >= number
}

/// `device` is the game's from now on: its errors go to the log (the first
/// few in full, then one in a hundred: wgpu's default would abort the
/// game, and one a frame would drown the log), and its loss is noted.
pub fn use_device(device: &wgpu::Device) {
    let number = DEVICE_IN_USE.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    let errors = std::sync::atomic::AtomicU64::new(0);
    let quiet = std::sync::atomic::AtomicBool::new(false);
    device.on_uncaptured_error(std::sync::Arc::new(move |e: wgpu::Error| {
        // Out of memory: what was being made isn't there, and stays
        // missing from every frame after. The device is given up for one
        // that uses less (`recovery::LowMemory`).
        if matches!(e, wgpu::Error::OutOfMemory { .. }) {
            ran_out_of_memory(number, &e.to_string());
            return;
        }
        // A lost device's errors are expected (every call on it is one:
        // the frame being drawn, the loads under way), and say nothing
        // the loss didn't: one line for all of them.
        if lost_since(number) {
            if !quiet.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(target: "graphics", device = number, "errors from the lost graphics device are expected and not logged from here on (the first: {})", e.to_string().lines().next().unwrap_or_default());
            }
            return;
        }
        let n = errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 10 || n % 100 == 0 {
            tracing::error!(target: "graphics", count = n + 1, "graphics error: {e}");
        }
    }));
    device.set_device_lost_callback(move |reason, message| note_device_lost(number, reason, &message));
}

/// The latest device that ran out of memory (an allocation wgpu reported
/// as failed, or a loss whose message says so): the one made after it uses
/// less (`recovery::LowMemory`).
static DEVICE_OOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Device `number` ran out of memory.
pub fn out_of_memory(number: u64) -> bool {
    number != 0 && DEVICE_OOM.load(std::sync::atomic::Ordering::Acquire) == number
}

/// Device `number` failed to allocate (`what`: wgpu's error): noted, and
/// the device given up for another ([`retire_device`]), once.
fn ran_out_of_memory(number: u64, what: &str) {
    if DEVICE_OOM.fetch_max(number, std::sync::atomic::Ordering::AcqRel) < number {
        tracing::error!(target: "graphics", device = number, "the graphics device ran out of memory: {}", what.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(": "));
        retire_device(number, "out of video memory");
    }
}

/// Device `number` isn't lost but can't be drawn with any more (out of
/// memory, a window's surface it can't configure): from here on it counts
/// as lost, and [`recovery`] makes another.
pub fn retire_device(number: u64, why: &str) {
    if !lost_since(number) {
        tracing::error!(target: "graphics", device = number, "the graphics device is given up ({why}): another is made");
        DEVICE_LOST.fetch_max(number, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Ends the process now, whatever its threads are doing: `exit` runs the
/// libraries' own shutdown, which can wait on a graphics driver that never
/// answers (a device being reset), so it is given a few seconds and then
/// the process is aborted.
pub fn exit_now(code: i32) -> ! {
    let _ = std::thread::Builder::new().name("exit".into()).spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        std::process::abort();
    });
    std::process::exit(code)
}

/// The dev trigger (`dev_lose_device`, `RTS_DEV_LOSE_DEVICE`): the device
/// in use is destroyed, which leaves it as a driver reset does (every
/// call on it an error, its buffers gone once its queue is empty). `oom`:
/// as a device that ran out of memory is lost.
pub fn lose_device(device: &wgpu::Device, oom: bool) {
    if device_lost() {
        return;
    }
    tracing::warn!(target: "graphics", oom, "dev: destroying the graphics device");
    if oom {
        DEVICE_OOM.fetch_max(device_number(), std::sync::atomic::Ordering::AcqRel);
    }
    device.destroy();
    DEVICE_LOST.fetch_max(device_number(), std::sync::atomic::Ordering::AcqRel);
}

#[cfg(test)]
thread_local! {
    /// A test lost its own device: lost for that test's thread only (the
    /// other tests' devices, running beside it, are not).
    pub(crate) static LOST_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What the device calls when it is lost. (Not when it is dropped: a
/// device let go of, as each test's is, is not a lost one.)
fn note_device_lost(number: u64, reason: wgpu::DeviceLostReason, message: &str) {
    if reason == wgpu::DeviceLostReason::Destroyed {
        return;
    }
    DEVICE_LOST.fetch_max(number, std::sync::atomic::Ordering::AcqRel);
    // (wgpu loses a device whose driver says it is out of memory.)
    if message.to_ascii_lowercase().contains("memory") {
        DEVICE_OOM.fetch_max(number, std::sync::atomic::Ordering::AcqRel);
    }
    // wgpu gives no more than this (`Unknown` and the backend's text): on
    // Windows the cause (a driver reset, a hang the system timed out, the
    // adapter removed) is in the system's event log.
    tracing::error!(target: "graphics", ?reason, device = number, "graphics device lost: {message}");
}

/// Why a panic is dropped while the device is lost ([`guarded`]).
const LOST_WHY: &str = "the graphics device is lost";

/// Runs `f`, work on the graphics device: a panic in it once the device is
/// lost is dropped (`None`). wgpu panics on a lost device's mapped buffers
/// (a staging buffer made mapped, a readback's range) where its other
/// calls only report an error.
pub fn guarded<R>(f: impl FnOnce() -> R) -> Option<R> {
    // (The device in use as the work starts: lost for it from then on,
    // whatever is made after.)
    let number = device_number();
    rts_core_engine::diagnostics::catch_expected(LOST_WHY, move || lost_since(number), f)
}

/// A background load that makes things on the graphics device (a model's
/// buffers, a texture's staging buffer), on rayon's pool: [`guarded`],
/// since a panic on a spawned task has nowhere to go and ends the game.
pub fn spawn_load(f: impl FnOnce() + Send + 'static) {
    let number = device_number();
    rayon::spawn(move || {
        if !lost_since(number) {
            rts_core_engine::diagnostics::catch_expected(LOST_WHY, move || lost_since(number), f);
        }
    });
}

/// The bytes of a buffer whose map finished, or `None` once they can't be
/// read: a lost device's buffers are destroyed under their owners, and
/// wgpu panics on a destroyed buffer's range (the GPU timing's readback
/// did, the frame the device went).
pub fn mapped(buffer: &wgpu::Buffer) -> Option<wgpu::BufferView> {
    if device_lost() {
        return None;
    }
    guarded(|| buffer.slice(..).get_mapped_range())
}

pub fn run(
    collector: egui_tracing::EventCollector,
    debug_ui: Arc<Mutex<DebugUiState>>,
    snapshots: std::sync::mpsc::Receiver<crate::engine::snapshot::Snapshot>,
    request: crate::engine::snapshot::SharedDebugRequest,
    control: std::sync::Arc<crate::engine::snapshot::SimControl>,
    options: Options,
) {
    // `--screenshot` runs are unattended: don't steal focus from whatever
    // the user is typing in.
    let unattended = options.screenshot.is_some();
    let mut builder = EventLoop::<app::UserEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_activate_ignoring_other_apps(!unattended);
    }
    let _ = unattended;
    let event_loop = builder.build().expect("failed to create event loop");
    // Frames come from the present thread (vsync paces it): the main thread
    // waits for them and for input.
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut app = app::App::new(collector, debug_ui, snapshots, request, control, options, proxy);
    event_loop.run_app(&mut app).expect("event loop error");
}
