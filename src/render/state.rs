use crate::debug_ui::DebugUiState;
use crate::render::pointer::{inside, WindowState, CAN_HOLD};
use std::sync::{Arc, Mutex};
use winit::window::Window;

pub struct RenderState {
    pub window: Arc<Window>,
    /// The surface's configuration as the main thread last set it (its
    /// size, present mode); the presenter holds the surface.
    pub surface_config: wgpu::SurfaceConfiguration,
    pub egui_ctx: egui::Context,
    pub egui_state: egui_winit::State,
    pub collector: egui_tracing::EventCollector,
    pub debug_ui: Arc<Mutex<DebugUiState>>,
    /// The window's GPU side (the scene, the interface's and egui's passes,
    /// the surface), on its own thread.
    pub presenter: super::present::PresentThread,
    /// What the last frame handed back (timings, the interface's draw count).
    pub present_out: super::present::PresentOut,
    /// Images the interface draws by name that the presenter has.
    pub ui_images: std::collections::BTreeSet<String>,
    /// The main thread's world: snapshot data, cameras and views, the last
    /// frame's entities for picking.
    pub world: super::world::World,
    /// The render settings (console, options, debug windows) and the
    /// frame's input for the GPU side, filled each frame.
    pub settings: super::world::RenderSettings,
    pub frame_input: super::world::FrameInput,
    /// CPU time to build each frame (ms, without waiting on the swapchain:
    /// vsync pacing isn't work), eased, and its recent window.
    pub cpu_frame_ms: f32,
    pub cpu_times: Percentiles,
    /// GPU time per frame (ms), eased (0: not measured).
    pub gpu_frame_ms: f32,
    /// The time frames are held for the GPU to finish earlier ones (ms, eased).
    pub gpu_wait_ms: f32,
    /// Process memory and GPU memory (bytes), sampled twice a second.
    pub memory: super::memory::MemorySample,
    pub snapshots: std::sync::mpsc::Receiver<crate::engine::snapshot::Snapshot>,
    pub input: Input,
    pub last_frame: std::time::Instant,
    /// Smoothed real time between frames (seconds), for the FPS readout.
    pub frame_interval: f32,
    /// Recent frame intervals and sim tick times (ms), for the status
    /// bar's p50 / p99.
    pub frame_times: Percentiles,
    pub tick_times: Percentiles,
    /// Frames over 100 ms (stutter), for the log.
    pub slow_frames: rts_core_engine::diagnostics::Hitches,
    /// When the heads were last told the player is at a window
    /// (`present::Command::Wake`).
    pub last_wake: std::time::Instant,
    /// The sim tick whose time `tick_times` last took.
    pub timed_tick: u64,
    /// `--screenshot <png> [--screenshot-tick <n>]`: save a frame once the
    /// sim reaches tick n, then exit (visual checks without screen access).
    pub screenshot: Option<(std::path::PathBuf, u64)>,
    /// `Dump_Frame` (Ctrl-F): this frame is to be saved.
    pub screenshot_request: Option<super::present::Capture>,
    /// Screenshots written in the background (`present::Capture::Dump`):
    /// their files, or why not, for the chat feed.
    pub screenshot_tx: std::sync::mpsc::Sender<Result<std::path::PathBuf, String>>,
    pub screenshot_rx: std::sync::mpsc::Receiver<Result<std::path::PathBuf, String>>,
    /// The front end's confirmation of the last `Dump_Frame`.
    pub screenshot_note: Option<super::screenshot_note::Note>,
    /// See `Options::exit_when_sim_ends`.
    pub exit_when_sim_ends: bool,
    /// `--camera x,z,distance`: initial camera (applied once the map loads).
    pub camera_override: Option<(f32, f32, f32)>,
    /// See `Options::camera_path`.
    pub camera_path: Vec<super::camera_path::Key>,
    /// Overlays / selection the renderer asks the sim to include.
    pub request: crate::engine::snapshot::SharedDebugRequest,
    /// Game speed / pause shared with the sim loop.
    pub control: std::sync::Arc<crate::engine::snapshot::SimControl>,
    /// Selection and orders.
    pub player: super::player::PlayerControl,
    /// The held right button's formation preview.
    pub formation_preview: super::formation_preview::FormationPreview,
    /// The user layer (FAF's UI scripts), booted once the VFS arrives.
    pub ui: Option<rts_core_engine::ui::UserVm>,
    /// The interface VM once its blueprints and `userInit.lua` have run,
    /// waiting for the session (armies, scenario) to build the panels.
    pub ui_booting: Option<rts_core_engine::ui::UserVm>,
    /// The interface that launched a match, showing moho's loading dialog
    /// until the game's interface is up.
    pub loading_ui: Option<rts_core_engine::ui::UserVm>,
    /// The session starting is the command line's (`--session`, `--replay`):
    /// no interface launched it, so the game's own shows the loading dialog.
    pub command_line_start: bool,
    /// Until this time at most, the game interface's boot (which blocks this
    /// thread) waits for the loading movie to have shown a frame.
    pub loading_wait: Option<std::time::Instant>,
    /// The startup movies are still to play (`Options::splash`).
    pub splash: bool,
    /// The user layer failed to start (don't retry every frame).
    pub ui_failed: bool,
    /// Snapshot tick the UI last had its beat for.
    pub ui_tick: u64,
    /// Snapshots taken when the UI last read one (`World::snapshots`): a
    /// paused sim offers its tick again with what the UI asked for.
    pub ui_snapshots: u64,
    /// Mouse buttons held, as bits (1 << button), for the interface.
    pub ui_buttons: u8,
    /// The selection the interface holds (`GetSelectedUnits`).
    pub ui_selection: Vec<u32>,
    /// Automatic selection updates (selected units lost, their command data
    /// changed) not yet given to FAF's `OnSelectionChanged`: rate-limited
    /// by [`super::frame::SelectionPacing`], as each run costs time in the selection's size.
    pub ui_selection_pacing: super::frame::SelectionPacing,
    /// The `Game.prefs` the interface loads and saves to.
    pub prefs: rts_core_engine::install::Prefs,
    /// Cameras following entities (`UI_TrackUnit` the main one,
    /// `TrackEntities` any), each until moved by hand or every entity it
    /// follows is gone.
    pub tracks: Vec<(String, Vec<u32>)>,
    /// Followed cameras switched to a projectile their entity launched
    /// (`frame::ProjectileFollow`).
    pub projectile_follows: Vec<super::frame::ProjectileFollow>,
    /// Timed camera moves the interface asked for, under way, at most one
    /// per camera.
    pub camera_moves: Vec<(String, super::camera::CameraMove)>,
    /// The game clock, seconds (`frame::advance_game_clock`): what cameras
    /// on `UseGameClock` time their moves by.
    pub game_time: f64,
    /// Camera requests for a camera not made yet, and the frames each has
    /// waited.
    pub camera_waiting: Vec<(u32, rts_core_engine::ui::CameraRequest)>,
    /// Shift held as last told to the interface (FAF's command graph).
    pub ui_shift: bool,
    /// Drag building: where the drag began (snapped), while the button is
    /// held in build mode on a `DRAGBUILD` structure.
    pub build_drag: Option<glam::Vec3>,
    /// Hovering a waypoint that converts the selection's moves into a
    /// patrol: each group of units with the same route, and that route.
    pub patrol_convert: Option<Vec<(Vec<u32>, Vec<glam::Vec3>)>>,
    /// The right button went down to convert (the order goes on release).
    pub patrol_converting: bool,
    /// The waypoint under the cursor (a unit on its order, and the order),
    /// and the one being dragged.
    pub hover_command: Option<(u32, rts_core_engine::engine::snapshot::OrderMarker)>,
    pub command_drag: Option<crate::render::player::CommandDrag>,
    /// Orders just given or dragged elsewhere, drawn until a snapshot shows
    /// it.
    pub pending_orders: crate::render::pending_orders::PendingOrders,
    /// The window resized since the interface was last told.
    pub ui_resized: bool,
    /// Physical pixels per logical pixel (the window's scale factor, the
    /// web's devicePixelRatio): FAF's interface is laid out in logical
    /// pixels and drawn at this scale.
    pub scale_factor: f32,
    /// The alliances last given to the user layer.
    pub ui_alliances: Option<std::sync::Arc<Vec<(u32, u32, crate::engine::sim::army::Alliance)>>>,
    /// The army display the user layer has (`Scene::army_display`).
    pub ui_army_display: Option<std::sync::Arc<Vec<crate::engine::snapshot::ArmyDisplay>>>,
    /// The custom names the user layer has (`Scene::custom_names`).
    pub ui_custom_names: Option<std::sync::Arc<Vec<(u32, String)>>>,
    /// The `TeamColorMode` version the scene has.
    pub ui_team_colors: u64,
    /// The interface's draw list this frame (physical pixels), drawn over
    /// the strategic icons.
    pub ui_items: Vec<rts_core_engine::ui::controls::DrawItem>,
    /// Where the interface's minimap is this frame (screen pixels).
    pub minimap_rect: Option<[f32; 4]>,
    /// Where the map itself is in the minimap (inside its black bars).
    pub minimap_map_rect: Option<[f32; 4]>,
    /// What the GPU side draws of the minimap this frame (none: no minimap
    /// shows): goes with the frame's input.
    pub minimap_view: Option<super::minimap::MinimapView>,
    /// The minimap's pictures of the map, made once a session.
    pub minimap: super::frame::MinimapPreview,
    /// `--select`: re-applied once the interface is up (FAF's startup
    /// clears the selection).
    pub pending_select: Vec<u32>,
    /// `--ui-lua`: run in the interface with the start-up selection.
    pub pending_ui_lua: Option<String>,
    /// `--player-bot`, and whether it is still to start in this game's
    /// interface (each game launched starts it again).
    pub player_bot: Option<rts_core_engine::ui::player_bot::PlayerBot>,
    pub player_bot_pending: bool,
    /// The interface's build-ghost checks (`__engine_placement`), asked
    /// of the sim beside the cursor's ghost.
    pub ghost_checks: crate::render::frame::GhostChecks,
    /// Lua run in the game's interface as soon as it exists, not after
    /// its opening seconds as `pending_ui_lua` is (the model viewer's
    /// windows: `--model-viewer`, `LaunchModelViewer`).
    pub startup_ui_lua: Option<String>,
    /// Watching a recording (`--replay`).
    pub replay: bool,
    /// The recording's timeline (`Replay.GetEvents`), while watching one.
    pub timeline: Option<std::sync::Arc<rts_core_engine::engine::replay::Timeline>>,
    /// A replay seek under way (`Replay.Seek`).
    pub seek: Option<Seek>,
    /// The watched replay's keyframes (`docs/architecture/replays.md`): where a seek
    /// can start from.
    pub keyframes: Option<Keyframes>,
    /// No session: the interface is the main menu (moho's front end).
    pub front_end: bool,
    /// Where a lobby's launch goes (`Options::launch`).
    pub launch: Option<std::sync::mpsc::Sender<crate::engine::session::Launch>>,
    /// The front end's preferences, for the game's fresh interface VM.
    pub carried_prefs: Option<crate::engine::sim::lua_data::LuaData>,
    /// The egui debug windows (Ctrl+` toggles; hidden at start, the game's
    /// own interface is the HUD).
    pub show_debug: bool,
    /// The egui stats bar along the bottom (its own button toggles it).
    pub show_status: bool,
    /// The stats bar's network panel and its view of the links.
    pub bar: crate::render::status_bar::BarUi,
    /// `--no-aa`: anti-aliasing off whatever the interface's settings say.
    pub no_aa: bool,
    /// `--window-size`: the window keeps that size (the profile's display
    /// mode isn't applied).
    pub fixed_size: bool,
    /// `--ui-scale`: the interface's scale doesn't follow the display's.
    pub fixed_scale: bool,
    /// `--hold-shift`: Shift counts as held (screenshots).
    pub hold_shift: bool,
    /// Interface options read from the profile ([`crate::render::console::read_profile_options`]).
    pub profile: crate::render::console::ProfileOptions,
    /// The unit under the cursor this frame (not over a panel).
    pub rollover: Option<u32>,
    /// The cursor FAF wants, and the one the window has (`None`: not
    /// known, e.g. egui-winit or the OS may have changed it; set again).
    pub ui_cursor: rts_core_engine::ui::cursor::Wanted,
    pub os_cursor: Option<rts_core_engine::ui::cursor::Wanted>,
    /// What egui-winit last did to the main window's cursor ([`crate::render::app::EguiCursor`]).
    pub egui_cursor: crate::render::app::EguiCursor,
    /// The pointer is over an egui window: its cursor is egui's.
    pub egui_owns_cursor: bool,
    /// The pointer is in the main window: since a `CursorMoved`, until a
    /// `CursorLeft` (as egui-winit tracks it) or a loss of focus. A drag that
    /// leaves the window sets it again (`window_state` asks the position too).
    pub pointer_in_main: bool,
    /// Hardware cursors made from FAF's textures, by path (`None`: failed).
    pub os_cursors: std::collections::BTreeMap<String, Option<winit::window::CustomCursor>>,
    /// The present modes the surface offers (FAF's Vertical Sync option
    /// picks among them).
    pub present_modes: Vec<wgpu::PresentMode>,
    /// FAF's Frametime option (`sc_FrameTimeClamp`): the shortest time a
    /// frame takes (a frame rate cap; zero: none).
    pub min_frame: std::time::Duration,
    /// The Lock ... Cursor To Window and Screen Edge Pans Main View options.
    pub pointer: super::pointer::PointerOptions,
    /// What the window was last told about holding the cursor (`hold_cursor`); `None`: tell it again (the OS drops the hold
    /// when the window loses focus, moves or changes mode).
    pub cursor_held: Option<bool>,
    /// [`super::Options::unattended`].
    pub unattended: bool,
    /// FAF's Pan Speed and Accelerated Pan Speed Multiplier (`ui_KeyboardPanSpeed`, `..AccelerateMultiplier`).
    pub pan_speed: f32,
    pub pan_accelerate: f32,
    /// Space and the mouse are spinning this camera; the cursor (hidden
    /// meanwhile) goes back to where it was when it ends.
    pub spinning: Option<(String, (f64, f64))>,
    /// `cam_Free` ("Allow the camera to remain rotated", FAF's Ctrl-V): a
    /// spin isn't undone when Space is let go, and works at any zoom.
    pub cam_free: bool,
    /// FAF's Primary Adapter value in effect (`windowed`, `w,h,hz`).
    pub display_mode: String,
    /// The Primary Display option: the monitor the main window goes on
    /// ([`monitors`] key; empty: the system's main display).
    pub primary_display: String,
    /// The Secondary Display option: the second head's monitor (empty: the
    /// first other than the main window's).
    pub secondary_display: String,
    /// The interface saved its preferences this frame: the display options
    /// are read again after it.
    pub displays_saved: bool,
    /// The graphics device in use, and what a second head is made with (its
    /// surface from the same instance, on the same device). `None`: lost,
    /// and not made again yet.
    pub gpu: Option<Gpu>,
    /// What a device made again goes back to (the instance, the backend).
    pub kept: Option<rts_core_engine::hardware::Kept>,
    /// How far the memory the graphics use has been stepped down after
    /// running out (`recovery::LowMemory`): over the player's settings,
    /// for this run only.
    pub low_memory: super::recovery::LowMemory,
    /// `--gpu-passes` (a device made again is asked for its features too).
    pub gpu_passes: bool,
    /// What is being done about a lost graphics device (`recovery.rs`).
    pub recovery: super::recovery::Recovery,
    /// egui's renderer started over: the next frame carries its whole font
    /// texture again (egui sends that once, then what changed).
    pub egui_resend: bool,
    /// FAF's second head, once made (`make_second_head`).
    pub second: Option<SecondHead>,
    /// The second head to make (the window needs the event loop: `app.rs`
    /// makes it after the frame that asked) and its size, decided once
    /// (moho reads Secondary Adapter as it makes the device: a change takes
    /// a restart).
    pub second_wanted: Option<(SecondHeadSpec, u32, u32, f32)>,
    pub second_decided: bool,
    /// `--second-head`: overrides the Secondary Adapter option.
    pub second_head_flag: Option<SecondHeadSpec>,
    /// The cursor is on head 1's window.
    pub cursor_head: usize,
    /// FAF's Vertical Sync option is on.
    pub vsync: bool,
    /// The windows are Wayland's: vsync presents by Mailbox
    /// ([`present_mode`]).
    pub wayland: bool,
    /// Whether the main window can be seen ([`RenderState::apply_visibility`]).
    pub visibility: Visibility,
    /// Present threads ask for frames through it.
    pub proxy: winit::event_loop::EventLoopProxy<super::app::UserEvent>,
    /// `--bench-window` without `--prefs`: the frame cap (and, unless
    /// `vsync` says, vsync) go off as the interface starts
    /// (`console::apply_profile`).
    pub bench_uncapped: bool,
    /// `--vsync on|off`, applied after the profile.
    pub force_vsync: Option<bool>,
    /// When `--bench-window`'s record of the heads' configuration was last
    /// refreshed (`render::bench`).
    pub bench_refreshed: Option<std::time::Instant>,
}

/// The main window's graphics from the adapter up. Everything made on the
/// device comes from one of these ([`Stack::start`]: the scene, the
/// interface's and egui's renderers, the GPU timing, all the present
/// thread's), so a lost device's is let go whole and made again from
/// another (`render::recovery`).
pub struct Stack {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub surface: wgpu::Surface<'static>,
    pub caps: wgpu::SurfaceCapabilities,
    /// `hardware::indirect_validation`'s answer the instance was made with.
    pub indirect_validation: (bool, &'static str),
    /// The DX12 shader compiler the instance was made with, and why.
    pub dx12: Option<wgpu::Dx12Compiler>,
    pub dx12_why: Option<String>,
}

impl Stack {
    /// The first backend with an adapter for the window
    /// (`hardware::graphics`: `--gpu-backend`, wgpu's environment
    /// variables, the build's default), in an instance made as the adapter
    /// needs it, the window's surface, and a device. The same choice each
    /// time it's asked. A device made again (`again`: what the lost one
    /// was made from) comes from the lost one's own instance where that
    /// still gives an adapter (`hardware::graphics_again`), so on its
    /// backend and with its indirect call validation; the log's `graphics`
    /// line says which (`instance`).
    pub async fn new(window: &Arc<Window>, gpu_passes: bool, again: Option<&rts_core_engine::hardware::Kept>) -> Result<Self, String> {
        let surface = |instance: &wgpu::Instance| instance.create_surface(window.clone()).map(Some).map_err(|e| format!("no surface for the window: {e}"));
        let (found, how) = match again {
            Some(kept) => rts_core_engine::hardware::graphics_again(kept, surface).await?,
            None => (rts_core_engine::hardware::graphics(surface).await?, "new"),
        };
        let indirect_validation = found.indirect_validation;
        let (dx12, dx12_why, dx12_shaders) = (found.dx12, found.dx12_compiler, found.dx12_shaders);
        let (instance, adapter) = (found.instance, found.adapter);
        let surface = found.surface.ok_or("no surface for the window")?;
        // For bug reports: the GPU and driver.
        let info = adapter.get_info();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("rts-core-engine"),
                required_features: super::required_features(&adapter) | super::gpu_prof::features(&adapter, gpu_passes),
                required_limits: super::required_limits(&adapter),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("{} ({:?}) gave no device: {e}", info.name, info.backend))?;
        // (And every graphics error, logged, not a crash; and its loss.)
        super::use_device(&device);
        // DX12: shaders from the precompiled set, where it has them.
        let dx12_shaders = dx12_shaders.map(|(set, why)| {
            #[cfg(windows)]
            if let Some(path) = set
                && let Err(e) = super::dx12_shaders::use_set(&device, &path)
            {
                return format!("compiled at run time: {e}");
            }
            #[cfg(not(windows))]
            let _ = set;
            why
        });
        // (And the limits the entity table's passes depend on: an adapter
        // offering fewer storage buffers than they bind can't run them.)
        let (limits, offered) = (device.limits(), adapter.limits());
        tracing::info!(
            storage_buffers_per_stage = limits.max_storage_buffers_per_shader_stage,
            offered_storage_buffers_per_stage = offered.max_storage_buffers_per_shader_stage,
            sampled_textures_per_stage = limits.max_sampled_textures_per_shader_stage,
            storage_binding_mb = limits.max_storage_buffer_binding_size / (1 << 20),
            indirect_first_instance = adapter.features().contains(wgpu::Features::INDIRECT_FIRST_INSTANCE),
            "graphics limits"
        );
        if let Ok(switches) = std::env::var("RTS_GFX_DEBUG") {
            tracing::warn!(%switches, rest_pose = super::gfx_debug("rest-pose"), no_cull = super::gfx_debug("no-cull"), "graphics debug switches (RTS_GFX_DEBUG)");
        }
        if indirect_validation.1.contains("ignored") {
            tracing::warn!("WGPU_VALIDATION_INDIRECT_CALL=0 ignored: the DX12 backend needs wgpu's indirect call validation (a draw's first instance reaches the shader through it)");
        }
        tracing::info!(
            gpu = %info.name,
            kind = ?info.device_type,
            backend = ?info.backend,
            asked = %rts_core_engine::hardware::gpu_backend_asked(),
            indirect_validation = indirect_validation.1,
            dx12_compiler = dx12_why.as_deref().unwrap_or("-"),
            dx12_shaders = dx12_shaders.as_deref().unwrap_or("-"),
            driver = %info.driver,
            driver_info = %info.driver_info,
            vendor = format!("{:04x}", info.vendor),
            device = format!("{:04x}", info.device),
            number = super::device_number(),
            instance = how,
            "graphics"
        );
        let caps = surface.get_capabilities(&adapter);
        tracing::info!(target: "graphics", present_modes = ?caps.present_modes, usages = ?caps.usages, formats = caps.formats.len(), "the window's surface offers");
        if caps.formats.is_empty() || caps.alpha_modes.is_empty() {
            return Err(format!("{} ({:?}) can't draw to the window", info.name, info.backend));
        }
        Ok(Self { instance, adapter, device, queue, surface, caps, indirect_validation, dx12, dx12_why })
    }

    /// What a device made again after this one's loss goes back to.
    pub fn kept(&self) -> rts_core_engine::hardware::Kept {
        rts_core_engine::hardware::Kept {
            instance: self.instance.clone(),
            backend: self.adapter.get_info().backend,
            indirect_validation: self.indirect_validation,
            dx12: self.dx12.clone(),
            dx12_why: self.dx12_why.clone(),
        }
    }

    /// The surface's configuration for a `w` x `h` window: `mode`, if the
    /// surface offers it (the mode the window had), else the one for
    /// `vsync`.
    pub fn config(&self, w: u32, h: u32, vsync: bool, wayland: bool, mode: Option<wgpu::PresentMode>) -> wgpu::SurfaceConfiguration {
        let format = surface_format(&self.caps.formats);
        // COPY_SRC (when offered) lets a frame to save be read back from the
        // window; without it, that frame is drawn offscreen.
        let copy = self.caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | if copy { wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::empty() },
            format,
            width: w.max(1),
            height: h.max(1),
            present_mode: mode.filter(|m| self.caps.present_modes.contains(m)).unwrap_or_else(|| present_mode(vsync, &self.caps.present_modes, wayland)),
            alpha_mode: self.caps.alpha_modes[0],
            // (The interface draws through the plain view: `UiRenderer::new`.)
            view_formats: if self.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS) { super::ui::target_view_formats(format) } else { Vec::new() },
            desired_maximum_frame_latency: 2,
        }
    }

    /// Everything on the device for the main window, and its present
    /// thread: the surface configured, a scene with nothing in it yet, the
    /// interface's renderer. The window draws on that thread, paced by its
    /// swapchain; each frame it starts asks the main thread for the next.
    /// On the calling thread (the main one at start-up; a thread of its
    /// own for a device made again, `render::recovery`: the scene's
    /// pipelines take seconds on DX12), which may use the device until the
    /// present thread has it (`make_second_head`).
    ///
    /// `Err`: the surface couldn't be configured (after a device loss on
    /// DX12 the window's old swapchain may not be gone yet: "Access is
    /// denied"); nothing is kept. `hold`: the window isn't drawn to until
    /// a frame has the world in it ([`super::present::Presenter::hold_window`]).
    pub fn start(self, config: &wgpu::SurfaceConfiguration, screenshot_run: bool, gpu_passes: bool, hold: bool, proxy: winit::event_loop::EventLoopProxy<super::app::UserEvent>) -> Result<(Gpu, super::present::PresentThread), String> {
        let Self { instance, adapter, device, queue, surface, .. } = self;
        super::present::configure_surface(&surface, &device, config).map_err(|e| format!("the window's surface couldn't be configured: {e}"))?;
        let scene = super::scene::Scene::new(&device, &queue, config.format, config.width, config.height);
        let ui_renderer = super::ui::UiRenderer::new(&device, config.format, &config.view_formats);
        let scene = super::present::Shared::new(scene);
        let mut presenter = super::present::Presenter::new(device.clone(), queue.clone(), Some(surface), config.clone(), scene.clone(), 0, ui_renderer, screenshot_run, gpu_passes);
        if hold {
            presenter.hold_window();
        }
        let presenter = super::present::PresentThread::spawn(move || presenter, "present", move || {
            let _ = proxy.send_event(super::app::UserEvent::PresentReady(0));
        });
        Ok((Gpu { instance, adapter, device, queue, scene }, presenter))
    }
}

/// The graphics device in use and what else of it the main thread keeps
/// (for a second head, the snapshots' way to the scene). Let go whole when
/// the device is lost (`render::recovery`): `RenderState::gpu` is `None`
/// until another is made.
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The scene, which every head draws.
    pub scene: super::present::SharedScene,
}

/// How FAF's second head shows (`secondary_adapter`, `--second-head`).
#[derive(Clone, Debug, PartialEq)]
pub enum SecondHeadSpec {
    /// Borderless fullscreen on another monitor (the option's
    /// `width,height,refresh`: the monitor's desktop mode is kept).
    Mode(u32, u32, u32),
    /// A window on the same display (dev, testing on one monitor).
    Windowed,
    /// No window: drawn offscreen (tests, `--screenshot` of both heads).
    Offscreen,
}

impl SecondHeadSpec {
    /// FAF's Secondary Adapter value: `width,height,refresh`, the engine's
    /// `windowed`, or none (`disabled`; `overridden`, which FAF reads as
    /// disabled).
    pub fn from_option(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "windowed" => Some(Self::Windowed),
            v => parse_mode(v).map(|(w, h, hz)| Self::Mode(w, h, hz)),
        }
    }

    /// `windowed`, `offscreen`, or `width,height,refresh`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "windowed" => Some(Self::Windowed),
            "offscreen" => Some(Self::Offscreen),
            v => parse_mode(v).map(|(w, h, hz)| Self::Mode(w, h, hz)),
        }
    }
}

/// FAF's second head: root frame 1 (`GetFrame(1)`, where FAF puts its
/// `CameraHead2` world view) in its own window, drawn by its own present
/// thread at its own display's vsync.
pub struct SecondHead {
    /// `None`: drawn offscreen.
    pub window: Option<Arc<Window>>,
    pub presenter: super::present::PresentThread,
    /// Its size (physical pixels) and scale (physical per logical pixel).
    pub size: (u32, u32),
    pub scale_factor: f32,
    /// Root frame 1's draw list (physical pixels), made in the main
    /// window's frame (the interface runs once per main frame); shared
    /// with the frames that draw it.
    pub ui_items: std::sync::Arc<Vec<rts_core_engine::ui::controls::DrawItem>>,
    /// `--screenshot`: saved here, before the main window's: asked for by
    /// the main frame, sent with this head's next frame, then saved.
    pub capture: Option<std::path::PathBuf>,
    pub capture_requested: bool,
    pub capture_sent: bool,
    pub captured: bool,
    /// It has a window (its frames wait on vsync): the main window paces
    /// its frames too ([`RenderState::pace_main`]).
    pub paced: bool,
    /// Its last frame's CPU time (ms): the render thread's, and the main
    /// thread's (`second_frame`).
    pub cpu_ms: f32,
    pub main_ms: f32,
    /// Its latest timed frame's GPU time (ms; 0: not measured), and how
    /// long its latest frame was held for the GPU.
    pub gpu_ms: f32,
    pub gpu_wait_ms: f32,
    /// Its surface's present mode (as last set).
    pub present_mode: wgpu::PresentMode,
    /// The time between its frames (s), eased, for its FPS readout.
    pub frame_interval: f32,
    /// Its FPS readout's egui (no input: nothing on it is clicked).
    pub egui_ctx: egui::Context,
    /// Whether its window can be seen.
    pub visibility: Visibility,
    /// When its last frame started (its cameras step by the time since).
    pub last_frame: std::time::Instant,
}

/// Camera input gathered from window events between frames.
#[derive(Default)]
pub struct Input {
    pub keys: std::collections::BTreeSet<winit::keyboard::KeyCode>,
    pub wheel: f32,
    /// Precise-scroll gesture / momentum state (issue #3).
    pub scroll: super::app::ScrollState,
    pub middle_down: bool,
    pub cursor: Option<(f64, f64)>,
    /// Middle-drag motion since the last frame, in pixels.
    pub drag: (f64, f64),
    /// Raw mouse motion since the last frame (the device's, so it goes on
    /// with the cursor held still): what a Space spin turns by.
    pub motion: (f64, f64),
    /// Selection / order input since the last frame, with the modifiers
    /// held at the time.
    pub events: Vec<(super::player::Event, super::player::Mods)>,
    pub mods: super::player::Mods,
}

impl Input {
    /// A cursor move (physical pixels). A high-polling mouse sends many per
    /// frame, and only the latest position is used: one queued move with
    /// nothing after it is replaced instead of piling up, which keeps the
    /// interface's per-event hit tests to one a frame.
    pub fn cursor_moved(&mut self, x: f64, y: f64, mods: super::player::Mods) {
        match self.events.last_mut() {
            Some((super::player::Event::Move(px, py), last)) => {
                *px = x;
                *py = y;
                *last = mods;
            }
            _ => self.events.push((super::player::Event::Move(x, y), mods)),
        }
    }
}

impl RenderState {
    pub async fn new(
        window: Arc<Window>,
        collector: egui_tracing::EventCollector,
        debug_ui: Arc<Mutex<DebugUiState>>,
        snapshots: std::sync::mpsc::Receiver<crate::engine::snapshot::Snapshot>,
        request: crate::engine::snapshot::SharedDebugRequest,
        control: std::sync::Arc<crate::engine::snapshot::SimControl>,
        options: super::Options,
        proxy: winit::event_loop::EventLoopProxy<super::app::UserEvent>,
    ) -> Self {
        let scale_factor = options.ui_scale.unwrap_or(window.scale_factor() as f32);
        let size = window.inner_size();

        let stack = Stack::new(&window, options.gpu_passes, None).await.unwrap_or_else(|e| panic!("{e}"));
        let kept = stack.kept();
        if let Some(m) = window.current_monitor() {
            let s = m.size();
            tracing::info!(monitor = m.name().unwrap_or_default(), width = s.width, height = s.height, refresh_hz = m.refresh_rate_millihertz().map_or(0, |r| r / 1000), scale = window.scale_factor(), "screen");
        }
        let wayland = is_wayland(&window);
        let surface_config = stack.config(size.width, size.height, true, wayland, None);
        let present_modes = stack.caps.present_modes.clone();

        let egui_ctx = egui::Context::default();
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::viewport::ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            None,
            Some(2048),
        );
        let world = super::world::World::new(surface_config.width, surface_config.height);
        let settings = super::world::RenderSettings { smaa: options.aa, ..Default::default() };
        let (gpu, presenter) = stack.start(&surface_config, options.screenshot.is_some(), options.gpu_passes, false, proxy.clone()).unwrap_or_else(|e| panic!("{e}"));
        let (screenshot_tx, screenshot_rx) = std::sync::mpsc::channel();
        Self {
            window,
            surface_config,
            egui_ctx,
            egui_state,
            collector,
            debug_ui,
            presenter,
            present_out: Default::default(),
            ui_images: Default::default(),
            world,
            settings,
            frame_input: Default::default(),
            snapshots,
            input: Input { cursor: options.cursor, ..Input::default() },
            last_frame: std::time::Instant::now(),
            frame_interval: 1.0 / 60.0,
            frame_times: Percentiles::new(600),
            cpu_frame_ms: 0.0,
            cpu_times: Percentiles::new(600),
            gpu_frame_ms: 0.0,
            gpu_wait_ms: 0.0,
            memory: Default::default(),
            slow_frames: rts_core_engine::diagnostics::Hitches::new("frame"),
            last_wake: std::time::Instant::now(),
            tick_times: Percentiles::new(300),
            timed_tick: 0,
            screenshot: options.screenshot,
            screenshot_request: None,
            screenshot_tx,
            screenshot_rx,
            screenshot_note: None,
            exit_when_sim_ends: options.exit_when_sim_ends,
            camera_override: options.camera,
            camera_path: options.camera_path.clone(),
            request,
            control,
            player: super::player::PlayerControl::new(options.player, options.select.clone(), options.orders),
            formation_preview: Default::default(),
            ui: None,
            ui_booting: None,
            loading_ui: None,
            command_line_start: true,
            loading_wait: None,
            splash: options.splash,
            ui_failed: false,
            ui_tick: 0,
            ui_snapshots: 0,
            ui_buttons: 0,
            ui_selection: Vec::new(),
            ui_selection_pacing: Default::default(),
            ui_alliances: None,
            ui_army_display: None,
            ui_custom_names: None,
            ui_team_colors: 0,
            ui_shift: false,
            build_drag: None,
            patrol_convert: None,
            patrol_converting: false,
            hover_command: None,
            command_drag: None,
            pending_orders: Default::default(),
            tracks: Vec::new(),
            projectile_follows: Vec::new(),
            camera_moves: Vec::new(),
            game_time: 0.0,
            camera_waiting: Vec::new(),
            ui_resized: false,
            scale_factor,
            ui_items: Vec::new(),
            minimap_rect: None,
            minimap_map_rect: None,
            minimap_view: None,
            minimap: Default::default(),
            pending_select: options.select,
            pending_ui_lua: options.ui_lua,
            player_bot_pending: options.player_bot.is_some(),
            player_bot: options.player_bot,
            ghost_checks: Default::default(),
            startup_ui_lua: options.startup_lua,
            replay: options.replay.is_some(),
            timeline: options.replay.as_deref().and_then(read_timeline),
            seek: None,
            keyframes: options.replay.as_deref().and_then(Keyframes::for_replay),
            front_end: options.front_end,
            launch: options.launch.clone(),
            carried_prefs: None,
            no_aa: !options.aa,
            fixed_size: options.window_size.is_some(),
            fixed_scale: options.ui_scale.is_some(),
            hold_shift: options.hold_shift,
            profile: Default::default(),
            rollover: None,
            show_debug: false,
            show_status: true,
            bar: Default::default(),
            ui_cursor: rts_core_engine::ui::cursor::Wanted::System,
            os_cursor: None,
            egui_cursor: Default::default(),
            egui_owns_cursor: false,
            pointer_in_main: false,
            os_cursors: Default::default(),
            prefs: options.prefs.clone(),
            present_modes,
            min_frame: std::time::Duration::ZERO,
            pointer: Default::default(),
            cursor_held: None,
            unattended: options.unattended,
            pan_speed: super::camera::KEYBOARD_PAN_SPEED,
            pan_accelerate: super::camera::KEYBOARD_PAN_ACCELERATE,
            spinning: None,
            cam_free: false,
            display_mode: "windowed".into(),
            primary_display: String::new(),
            secondary_display: String::new(),
            displays_saved: false,
            gpu: Some(gpu),
            kept: Some(kept),
            low_memory: Default::default(),
            gpu_passes: options.gpu_passes,
            recovery: Default::default(),
            egui_resend: false,
            second: None,
            second_wanted: None,
            second_decided: false,
            second_head_flag: options.second_head.clone(),
            cursor_head: 0,
            vsync: true,
            wayland,
            visibility: Visibility::default(),
            proxy,
            bench_uncapped: options.bench_uncapped,
            force_vsync: options.vsync,
            bench_refreshed: None,
        }
    }

    /// Physical pixels per logical (interface) pixel.
    pub fn ui_scale(&self) -> f32 {
        self.scale_factor.max(0.25)
    }

    /// A point on the cursor's head's window (physical pixels) where the
    /// interface sees it (logical pixels): every position handed to the
    /// user VM goes through this.
    pub fn ui_point(&self, x: f64, y: f64) -> (f32, f32) {
        let scale = self.head_scale(self.cursor_head);
        (x as f32 / scale, y as f32 / scale)
    }

    /// FAF's Vertical Sync option (`SC_VerticalSync`): the surface
    /// presents in step with the display, or as soon as a frame is ready.
    pub fn set_vsync(&mut self, on: bool) {
        let mode = present_mode(on, &self.present_modes, self.wayland);
        if mode != self.surface_config.present_mode || on != self.vsync {
            self.vsync = on;
            self.surface_config.present_mode = mode;
            self.command_heads(|| super::present::Command::PresentMode { mode, vsync: on });
            if let Some(h) = &mut self.second {
                h.present_mode = mode;
            }
            self.pace_main();
        }
    }

    /// What the window is doing, for the cursor lock and edge panning
    /// (`render/pointer.rs`).
    pub fn window_state(&self) -> WindowState {
        WindowState {
            fullscreen: self.window.fullscreen().is_some(),
            in_game: !self.front_end && self.ui.is_some(),
            focused: self.window.has_focus(),
            // (A drag that leaves the window reports its moves after the `CursorLeft`, so the position is asked too.)
            pointer_inside: self.pointer_in_main && self.input.cursor.is_some_and(|at| inside(at, (self.surface_config.width, self.surface_config.height))),
            modal: self.ui.as_ref().is_some_and(|vm| vm.modal_open()),
            second_window: self.second.as_ref().is_some_and(|h| h.window.is_some()),
            unattended: self.unattended,
        }
    }

    /// Holds the cursor inside the window, or frees it, as the options and
    /// the window ask. The OS is told on a change, and again once it may have
    /// dropped the hold (`cursor_held` cleared). macOS can't confine the
    /// cursor (winit: only lock it in place), so there it stays free.
    pub fn hold_cursor(&mut self) {
        use winit::window::CursorGrabMode;
        // A Space turn has its own hold (`spin_camera`).
        if self.spinning.is_some() {
            return;
        }
        let hold = CAN_HOLD && self.pointer.holds(&self.window_state());
        if self.cursor_held == Some(hold) {
            return;
        }
        let mode = if hold { CursorGrabMode::Confined } else { CursorGrabMode::None };
        let told = self.window.set_cursor_grab(mode);
        if let Err(e) = &told {
            tracing::debug!(?mode, "cursor hold: {e}");
        }
        self.cursor_held = told.is_ok().then_some(hold);
    }

    /// FAF's Primary Adapter (`SC_PrimaryAdapter`): `windowed`, or
    /// fullscreen at `width,height,refresh`: always borderless over the
    /// window's monitor, at the desktop's mode. Never exclusive: on Windows
    /// winit's exclusive fullscreen changes the display mode and keeps the
    /// window always-on-top, so Alt-Tab can't bring anything in front of it.
    pub fn set_display_mode(&mut self, value: &str) {
        let value = value.trim().to_ascii_lowercase();
        if value == self.display_mode || self.fixed_size {
            return;
        }
        let fullscreen = parse_mode(&value).map(|_| winit::window::Fullscreen::Borderless(self.primary_monitor()));
        tracing::info!(mode = value, "display mode");
        self.window.set_fullscreen(fullscreen);
        self.display_mode = value;
        self.cursor_held = None;
    }

    /// The Primary Display's fullscreen modes as (width, height, refresh
    /// Hz), largest first, one per size and rate (FAF's Primary Adapter
    /// list).
    pub fn display_modes(&self) -> Vec<(u32, u32, u32)> {
        let Some(monitor) = self.primary_monitor() else { return Vec::new() };
        let mut modes: Vec<(u32, u32, u32)> = monitor.video_modes().map(|v| (v.size().width, v.size().height, (v.refresh_rate_millihertz() + 500) / 1000)).collect();
        modes.sort_unstable_by(|a, b| b.cmp(a));
        modes.dedup();
        modes
    }

    /// Sends a command to every head's presenter.
    pub fn command_heads(&self, make: impl Fn() -> super::present::Command) {
        self.presenter.command(make());
        if let Some(h) = &self.second {
            h.presenter.command(make());
        }
    }

    /// Physical pixels per logical pixel on head `head`.
    pub fn head_scale(&self, head: usize) -> f32 {
        match (head, &self.second) {
            (1, Some(h)) => h.scale_factor.max(0.25),
            _ => self.ui_scale(),
        }
    }

    /// Decides on FAF's second head, once (moho reads Secondary Adapter as
    /// it makes the device): `--second-head`, else `option` (the profile's
    /// Secondary Adapter). A fullscreen head goes on a monitor other than
    /// the main window's (none: no second head). Its size is known now (the
    /// interface lays out root frame 1 before the window is made).
    pub fn decide_second_head(&mut self, option: Option<&str>) {
        if std::mem::replace(&mut self.second_decided, true) {
            return;
        }
        tracing::info!(option, flag = ?self.second_head_flag, "secondary adapter");
        let Some(spec) = self.second_head_flag.clone().or_else(|| option.and_then(SecondHeadSpec::from_option)) else { return };
        let scale = self.ui_scale();
        let (w, h, scale) = match &spec {
            SecondHeadSpec::Offscreen => (1280, 720, scale),
            SecondHeadSpec::Windowed => ((1024.0 * scale) as u32, (768.0 * scale) as u32, scale),
            SecondHeadSpec::Mode(..) => match self.other_monitor() {
                Some(m) => (m.size().width, m.size().height, m.scale_factor() as f32),
                None => {
                    tracing::warn!(?spec, "second head: no second monitor (it stays off)");
                    return;
                }
            },
        };
        tracing::info!(?spec, width = w, height = h, scale, "second head");
        self.second_wanted = Some((spec, w, h, scale));
    }

    /// The fullscreen modes of a monitor other than the main window's
    /// (FAF's Secondary Adapter list; none with one monitor).
    pub fn second_display_modes(&self) -> Vec<(u32, u32, u32)> {
        let Some(monitor) = self.other_monitor() else { return Vec::new() };
        let mut modes: Vec<(u32, u32, u32)> = monitor.video_modes().map(|v| (v.size().width, v.size().height, (v.refresh_rate_millihertz() + 500) / 1000)).collect();
        modes.sort_unstable_by(|a, b| b.cmp(a));
        modes.dedup();
        modes
    }

    /// The second head's monitor: the Secondary Display, else the first
    /// other than the Primary Display (none: one monitor).
    fn other_monitor(&self) -> Option<winit::monitor::MonitorHandle> {
        let primary = self.primary_monitor();
        let others: Vec<(String, winit::monitor::MonitorHandle)> = monitors(&self.window).into_iter().filter(|(_, m)| Some(m) != primary.as_ref()).collect();
        others.iter().find(|(k, _)| *k == self.secondary_display).or(others.first()).map(|(_, m)| m.clone())
    }

    /// The Primary Display's monitor (unset or gone: the system's main
    /// display, else the window's).
    pub fn primary_monitor(&self) -> Option<winit::monitor::MonitorHandle> {
        monitors(&self.window)
            .into_iter()
            .find(|(k, _)| !self.primary_display.is_empty() && *k == self.primary_display)
            .map(|(_, m)| m)
            .or_else(|| self.window.primary_monitor())
            .or_else(|| self.window.current_monitor())
    }

    /// The Primary Display option is `key`: the main window moves there
    /// (centred; fullscreen again on it).
    pub fn set_primary_display(&mut self, key: &str) {
        let key = if key == DEFAULT_DISPLAY { "" } else { key };
        if key == self.primary_display {
            return;
        }
        self.primary_display = key.to_owned();
        let Some(monitor) = self.primary_monitor() else { return };
        tracing::info!(monitor = monitor.name().unwrap_or_default(), "primary display");
        if self.window.fullscreen().is_some() {
            let mode = std::mem::take(&mut self.display_mode);
            self.set_display_mode(&mode);
        } else {
            self.window.set_outer_position(centred(&monitor, self.window.outer_size()));
        }
    }

    /// Makes the second head decided on (`decide_second_head`): its window
    /// (borderless fullscreen on its monitor, a plain window, or none), its
    /// surface on the same device, and its present thread, which draws the
    /// one scene (`scene::Head`). The thread configures the surface and
    /// makes the head's part of the scene and its interface renderer: this
    /// thread only makes the window and its surface (calls on the device
    /// from here can wait on a lock the main window's present holds while
    /// it waits for this thread's message loop; a second head never came
    /// up on Windows for that).
    pub fn make_second_head(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        let Some((spec, w, h, scale)) = self.second_wanted.take() else { return };
        let attributes = Window::default_attributes().with_title("RTS Core Engine (second head)").with_active(false);
        let window = match &spec {
            SecondHeadSpec::Offscreen => None,
            // On its monitor when there is another (else beside the main
            // window, as the system places it).
            SecondHeadSpec::Windowed => Some(match self.other_monitor() {
                Some(m) => attributes.with_inner_size(winit::dpi::PhysicalSize::new(w, h)).with_position(centred(&m, winit::dpi::PhysicalSize::new(w, h))),
                None => attributes.with_inner_size(winit::dpi::PhysicalSize::new(w, h)),
            }),
            SecondHeadSpec::Mode(mw, mh, hz) => {
                let Some(monitor) = self.other_monitor() else { return };
                if (monitor.size().width, monitor.size().height) != (*mw, *mh) {
                    tracing::info!(monitor = monitor.name().unwrap_or_default(), width = monitor.size().width, height = monitor.size().height, asked = format!("{mw}x{mh}@{hz}"), "second head: the monitor's own mode kept (borderless)");
                }
                // Borderless over the monitor; not native fullscreen (on macOS
                // that is a Space of its own, and depends on "Displays have
                // separate Spaces").
                let a = attributes.with_decorations(false).with_position(monitor.position()).with_inner_size(monitor.size());
                #[cfg(not(target_os = "macos"))]
                let a = a.with_fullscreen(Some(winit::window::Fullscreen::Borderless(Some(monitor))));
                Some(a)
            }
        };
        let window = match window.map(|a| event_loop.create_window(a)).transpose() {
            Ok(w) => w.map(Arc::new),
            Err(e) => {
                tracing::error!("second head: no window: {e}");
                return;
            }
        };
        #[cfg(target_os = "macos")]
        if let (Some(win), SecondHeadSpec::Mode(..)) = (&window, &spec) {
            use winit::platform::macos::WindowExtMacOS;
            win.set_simple_fullscreen(true);
        }
        let (w, h, scale) = match &window {
            Some(win) => (win.inner_size().width.max(1), win.inner_size().height.max(1), win.scale_factor() as f32),
            None => (w, h, scale),
        };
        let (presenter, mode) = match self.start_second_presenter(window.as_ref(), w, h, false) {
            Ok(started) => started,
            Err(e) => {
                tracing::error!("second head: {e}");
                return;
            }
        };
        let paced = window.is_some();
        self.world.resize_head(1, w, h);
        // `--screenshot x.png`: head 2 saved first, as `x-head2.png`.
        let capture = self.screenshot.as_ref().map(|(p, _)| {
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            p.with_file_name(format!("{stem}-head2.png"))
        });
        tracing::info!(?spec, width = w, height = h, windowed = window.is_some(), "second head made");
        self.second = Some(SecondHead {
            window,
            presenter,
            size: (w, h),
            scale_factor: scale,
            ui_items: Default::default(),
            capture,
            capture_requested: false,
            capture_sent: false,
            captured: false,
            paced,
            cpu_ms: 0.0,
            main_ms: 0.0,
            gpu_ms: 0.0,
            gpu_wait_ms: 0.0,
            present_mode: mode,
            frame_interval: 1.0 / 60.0,
            egui_ctx: egui::Context::default(),
            last_frame: std::time::Instant::now(),
            visibility: Visibility::default(),
        });
        self.pace_main();
    }

    /// The second head's surface (`window`'s; none: drawn offscreen) on the
    /// device in use and its present thread, told what the main one was
    /// (the frame cap, the present mode, its monitor's refresh, where the
    /// interface's textures come from); and its present mode. The thread
    /// configures the surface and makes the head's part of the scene and
    /// its interface renderer ([`Self::make_second_head`] says why).
    pub fn start_second_presenter(&self, window: Option<&Arc<Window>>, w: u32, h: u32, hold: bool) -> Result<(super::present::PresentThread, wgpu::PresentMode), String> {
        let gpu = self.gpu.as_ref().ok_or("the graphics device is lost")?;
        let surface = window.map(|win| gpu.instance.create_surface(win.clone())).transpose().map_err(|e| format!("no surface: {e}"))?;
        let mut config = wgpu::SurfaceConfiguration { width: w, height: h, ..self.surface_config.clone() };
        if let Some(surface) = &surface {
            let caps = surface.get_capabilities(&gpu.adapter);
            if caps.formats.is_empty() || caps.alpha_modes.is_empty() {
                return Err("the adapter can't draw to its window".into());
            }
            if !caps.formats.contains(&config.format) {
                config.format = surface_format(&caps.formats);
                if !config.view_formats.is_empty() {
                    config.view_formats = super::ui::target_view_formats(config.format);
                }
            }
            if !caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
                config.usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
            }
            config.alpha_mode = caps.alpha_modes[0];
            if !caps.present_modes.contains(&config.present_mode) {
                config.present_mode = present_mode(self.vsync, &caps.present_modes, self.wayland);
            }
        }
        let mode = config.present_mode;
        let (device, queue, scene, screenshot_run) = (gpu.device.clone(), gpu.queue.clone(), gpu.scene.clone(), self.screenshot.is_some());
        let make = move || {
            // (One that fails is tried again by the presenter, and never
            // asked for a texture meanwhile.)
            let configured = surface.as_ref().is_none_or(|surface| super::present::configure_surface(surface, &device, &config).inspect_err(|e| tracing::warn!(target: "graphics", "the second head's surface couldn't be configured: {e}")).is_ok());
            let head = scene.scene.lock().add_head(&device, &queue, config.format, w, h);
            let ui_renderer = super::ui::UiRenderer::new(&device, config.format, &config.view_formats);
            // (Pass timing is the main head's: the heads would share its queries.)
            let mut presenter = super::present::Presenter::new(device, queue, surface, config, scene, head, ui_renderer, screenshot_run, false);
            if !configured {
                presenter.surface_unconfigured();
            }
            if hold {
                presenter.hold_window();
            }
            presenter
        };
        let proxy = self.proxy.clone();
        let presenter = super::present::PresentThread::spawn(make, "present (head 2)", move || {
            let _ = proxy.send_event(super::app::UserEvent::PresentReady(1));
        });
        presenter.command(super::present::Command::MinFrame(self.min_frame));
        presenter.command(super::present::Command::PresentMode { mode, vsync: self.vsync });
        presenter.command(super::present::Command::VsyncPeriod(window.and_then(|w| vsync_period(w))));
        if let Some(vfs) = self.world.models_vfs() {
            presenter.command(super::present::Command::UiVfs(vfs));
        }
        Ok((presenter, mode))
    }

    /// The second head's window was closed: the head goes, the game runs
    /// on (moho exits; issue #25). Its present thread ends with its
    /// channel and frees its surface and scene. The interface is down to
    /// one head: root frame 1's controls stay, drawn nowhere, and what
    /// asks `GetNumRootFrames` from here on opens on the main window. It
    /// isn't made again this run (Secondary Adapter is read once).
    pub fn close_second_head(&mut self) {
        let Some(h) = self.second.take() else { return };
        // Off the screen now (the thread drops the window after its frame).
        if let Some(window) = &h.window {
            window.set_visible(false);
        }
        drop(h);
        self.cursor_head = 0;
        self.input.cursor = None;
        self.world.set_head_views(1, Vec::new());
        self.world.set_active_head(0);
        for vm in self.ui.iter().chain(&self.ui_booting).chain(&self.loading_ui) {
            vm.set_heads(1);
        }
        tracing::info!("second head closed");
        self.pace_main();
        self.apply_visibility();
    }

    /// The main window paces its frames by its monitor's refresh while a
    /// second head with a window shares the device (`Presenter::pace`: each
    /// head's wait for a drawable otherwise holds up the other's submits);
    /// alone, it leaves vsync to wgpu.
    pub fn pace_main(&self) {
        let second_paced = self.second.as_ref().is_some_and(|h| h.paced);
        let period = pace_period(self.vsync, self.surface_config.present_mode, second_paced, vsync_period(&self.window), fallback_period(&self.window));
        self.presenter.command(super::present::Command::VsyncPeriod(period));
    }

    /// Tells each head's present thread whether its window is hidden
    /// (`Command::Hidden`). A hidden main window still runs the interface,
    /// which a shown second head's picture and input need: at that head's
    /// refresh then, else at [`super::present::HIDDEN_FRAME`].
    pub fn apply_visibility(&self) {
        use super::present::{Command, HIDDEN_FRAME};
        let second_shown = self.second.as_ref().filter(|h| h.window.is_some() && !h.visibility.hidden());
        let main_interval = match second_shown {
            Some(h) => h.window.as_deref().and_then(vsync_period).unwrap_or(super::present::OFFSCREEN_FRAME),
            None => HIDDEN_FRAME,
        };
        self.presenter.command(Command::Hidden(self.visibility.hidden().then_some(main_interval)));
        if let Some(h) = &self.second {
            h.presenter.command(Command::Hidden(h.visibility.hidden().then_some(HIDDEN_FRAME)));
        }
    }

    /// The second head's window resized.
    pub fn resize_second(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        let Some(h) = self.second.as_mut().filter(|_| size.width > 0 && size.height > 0) else { return };
        h.size = (size.width, size.height);
        h.presenter.command(super::present::Command::Resize(size.width, size.height));
        self.world.resize_head(1, size.width, size.height);
    }

    pub fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.surface_config.width = size.width;
        self.surface_config.height = size.height;
        self.presenter.command(super::present::Command::Resize(size.width, size.height));
        self.world.resize(size.width, size.height);
        self.ui_resized = true;
    }
}

/// One refresh of the monitor `window` is on (a second head paces its
/// frames by it: `Presenter::pace`).
/// A replay seek under way (`Replay.Seek`): fast-forwarding to `target`.
#[derive(Clone, Debug)]
pub struct Seek {
    pub target: u64,
    /// The world session (`World::session`) whose snapshots count: the
    /// next one when the seek restarted the replay.
    pub session: u64,
    /// The speed to carry on at once there.
    pub speed: u32,
    /// Where the main camera then looks.
    pub focus: Option<[f32; 3]>,
}

/// A watched replay's keyframe folder, listed now and then.
pub struct Keyframes {
    pub store: rts_core_engine::engine::keyframe::store::Store,
    /// The ticks with a keyframe, ascending (as last listed).
    pub ticks: std::sync::Arc<Vec<u64>>,
    pub listed: Option<std::time::Instant>,
}

impl Keyframes {
    /// The folder of the replay at `path` (`None`: no keyframes folder).
    pub fn for_replay(path: &std::path::Path) -> Option<Self> {
        use rts_core_engine::engine::keyframe::{recorder, store::Store};
        let dir = recorder::dir_for_replay(&recorder::root()?, path).ok()?;
        Some(Self { store: Store::new(dir, recorder::FULL_EVERY), ticks: Default::default(), listed: None })
    }

    /// Lists the folder again if a second has passed.
    pub fn refresh(&mut self) -> bool {
        if self.listed.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1)) {
            return false;
        }
        self.listed = Some(std::time::Instant::now());
        let mut ticks: Vec<u64> = self.store.entries().iter().map(|e| e.tick).collect();
        ticks.dedup();
        if ticks != *self.ticks {
            self.ticks = std::sync::Arc::new(ticks);
        }
        true
    }

    /// The latest keyframe at or before `tick`.
    pub fn at_or_before(&self, tick: u64) -> Option<u64> {
        self.ticks.iter().rev().find(|&&k| k <= tick).copied()
    }
}

/// A recording's timeline (`None` if it can't be read).
pub fn read_timeline(path: &std::path::Path) -> Option<std::sync::Arc<rts_core_engine::engine::replay::Timeline>> {
    let path = rts_core_engine::engine::replay::find_file(path);
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(std::sync::Arc::new(rts_core_engine::engine::replay::read_timeline(&text))),
        Err(e) => {
            tracing::warn!(path = %path.display(), "replay timeline: {e}");
            None
        }
    }
}

pub fn vsync_period(window: &Window) -> Option<std::time::Duration> {
    window.current_monitor().and_then(refresh_period)
}

/// One refresh of `monitor` (winit gives the rate in millihertz).
fn refresh_period(monitor: winit::monitor::MonitorHandle) -> Option<std::time::Duration> {
    let millihertz = monitor.refresh_rate_millihertz().filter(|&r| r > 0)?;
    Some(std::time::Duration::from_secs_f64(1000.0 / millihertz as f64))
}

/// A refresh period to pace by when the window's monitor isn't known yet
/// (Wayland has none until the surface has entered an output, a few frames
/// in): the primary monitor's, else the shortest of the monitors'.
fn fallback_period(window: &Window) -> Option<std::time::Duration> {
    window.primary_monitor().and_then(refresh_period).or_else(|| window.available_monitors().filter_map(refresh_period).min())
}

/// Pacing at 60 Hz when no monitor gives its refresh.
const DEFAULT_PERIOD: std::time::Duration = std::time::Duration::from_nanos(1_000_000_000 / 60);

/// The period the present thread paces the main window's frames by. Mailbox
/// (Wayland vsync) has no wait in the acquire, so it is never left unpaced:
/// the window's monitor's period, else `fallback`, else 60 Hz. With a paced
/// second head the pace is the monitor's alone (`None` if unknown). Fifo
/// alone leaves vsync to wgpu.
pub fn pace_period(vsync: bool, mode: wgpu::PresentMode, second_paced: bool, current: Option<std::time::Duration>, fallback: Option<std::time::Duration>) -> Option<std::time::Duration> {
    if vsync && mode == wgpu::PresentMode::Mailbox {
        return Some(current.or(fallback).unwrap_or(DEFAULT_PERIOD));
    }
    second_paced.then_some(current).flatten()
}

/// `window` is a Wayland surface.
fn is_wayland(window: &Window) -> bool {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window.window_handle().is_ok_and(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)))
}

/// Whether a window can be seen: winit says when one is fully covered
/// (macOS, X11; `Occluded`) and a minimised one is resized to nothing
/// (Windows). Wayland says neither: there Mailbox keeps a hidden window's
/// present from waiting ([`present_mode`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct Visibility {
    pub occluded: bool,
    pub minimised: bool,
}

impl Visibility {
    pub fn hidden(&self) -> bool {
        self.occluded || self.minimised
    }
}

/// The Primary / Secondary Display options' key for the default monitor.
pub const DEFAULT_DISPLAY: &str = "default";

/// The monitors as the display options name them, in the system's order:
/// each by its name (a second of the same name gets ` #2`, and so on).
pub fn monitors(window: &Window) -> Vec<(String, winit::monitor::MonitorHandle)> {
    let mut out: Vec<(String, winit::monitor::MonitorHandle)> = Vec::new();
    for m in window.available_monitors() {
        let name = m.name().unwrap_or_else(|| "Display".into());
        let same = out.iter().filter(|(k, _)| *k == name || k.starts_with(&format!("{name} #"))).count();
        out.push((if same == 0 { name } else { format!("{name} #{}", same + 1) }, m));
    }
    out
}

/// Where a window of `size` (physical) goes to sit in the middle of
/// `monitor`.
pub fn centred(monitor: &winit::monitor::MonitorHandle, size: winit::dpi::PhysicalSize<u32>) -> winit::dpi::PhysicalPosition<i32> {
    let (p, m) = (monitor.position(), monitor.size());
    let half = |a: u32, b: u32| (a as i32 - b as i32).max(0) / 2;
    winit::dpi::PhysicalPosition::new(p.x + half(m.width, size.width), p.y + half(m.height, size.height))
}

/// A Primary Adapter value `width,height,refresh` (`None`: windowed or
/// unreadable).
pub fn parse_mode(value: &str) -> Option<(u32, u32, u32)> {
    let mut parts = value.split(',').map(|p| p.trim().parse::<u32>().ok());
    let (w, h, hz) = (parts.next()??, parts.next()??, parts.next()??);
    (w > 0 && h > 0).then_some((w, h, hz))
}

/// The present mode for vsync `on` (Fifo, which every surface offers), or
/// off: the first the surface offers of Immediate (no wait, may tear) and
/// Mailbox (no wait, the newest frame shown at the next refresh).
///
/// On Wayland vsync is Mailbox when offered (the present thread paces it,
/// `Presenter::pace`): a compositor sends no frame callbacks to a covered
/// window, and Mesa's Fifo present waits for one, so a hidden window's
/// present waits until it is shown, holding the device both heads share,
/// and winit can't say a Wayland window is covered.
/// The window's format: a plain 8-bit one where offered. The frame holds
/// gamma-space bytes (`FRAME_FORMAT`) and moho's Direct3D 9 backbuffer shows
/// them as they are, so a plain surface takes them straight through. An sRGB
/// surface (only where nothing plain is offered) encodes what's written, so
/// the passes that write to it decode first (`SRGB_SURFACE` in the bloom and
/// SMAA shaders) and the interface draws through its plain view when it can
/// (`ui::target_view_formats`).
pub fn surface_format(offered: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    use wgpu::TextureFormat as F;
    [F::Bgra8Unorm, F::Rgba8Unorm, F::Bgra8UnormSrgb, F::Rgba8UnormSrgb].into_iter().find(|f| offered.contains(f)).unwrap_or(offered[0])
}

pub fn present_mode(on: bool, offered: &[wgpu::PresentMode], wayland: bool) -> wgpu::PresentMode {
    use wgpu::PresentMode::{Fifo, Immediate, Mailbox};
    if on {
        return if wayland && offered.contains(&Mailbox) { Mailbox } else { Fifo };
    }
    [Immediate, Mailbox].into_iter().find(|m| offered.contains(m)).unwrap_or(Fifo)
}

/// A rolling window of samples (the last `cap`) and its percentiles.
pub struct Percentiles {
    samples: std::collections::VecDeque<f32>,
    cap: usize,
}

impl Percentiles {
    pub fn new(cap: usize) -> Self {
        Self { samples: std::collections::VecDeque::with_capacity(cap), cap }
    }

    pub fn push(&mut self, v: f32) {
        if self.samples.len() == self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(v);
    }

    /// The window, oldest first.
    pub fn samples(&self) -> impl Iterator<Item = f32> + '_ {
        self.samples.iter().copied()
    }

    /// The newest `n` samples (or fewer), oldest first.
    pub fn recent(&self, n: usize) -> impl Iterator<Item = f32> + '_ {
        self.samples.iter().skip(self.samples.len().saturating_sub(n)).copied()
    }

    /// The `q` (0..1) percentile of the window, 0 when empty.
    pub fn get(&self, q: f32) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut v: Vec<f32> = self.samples.iter().copied().collect();
        v.sort_by(f32::total_cmp);
        v[((v.len() - 1) as f32 * q).round() as usize]
    }
}


#[cfg(test)]
mod tests {
    use super::{pace_period, present_mode};
    use wgpu::PresentMode::{AutoVsync, Fifo, Immediate, Mailbox};

    /// Vertical Sync on is Fifo; off, Immediate where offered, else Mailbox,
    /// else (a surface with neither) Fifo.
    /// Primary Adapter values: `w,h,hz` is a fullscreen mode, anything
    /// else (`windowed`, FAF's `overridden`) none.
    #[test]
    fn display_mode_values() {
        use super::parse_mode;
        assert_eq!(parse_mode("1920,1080,60"), Some((1920, 1080, 60)));
        assert_eq!(parse_mode("windowed"), None);
        assert_eq!(parse_mode("overridden"), None);
        assert_eq!(parse_mode("0,768,60"), None);
    }

    #[test]
    fn secondary_adapter_values() {
        use super::SecondHeadSpec;
        assert_eq!(SecondHeadSpec::from_option("windowed"), Some(SecondHeadSpec::Windowed));
        assert_eq!(SecondHeadSpec::from_option("1920,1080,60"), Some(SecondHeadSpec::Mode(1920, 1080, 60)));
        assert_eq!(SecondHeadSpec::from_option("disabled"), None);
        assert_eq!(SecondHeadSpec::from_option("overridden"), None);
        // Only `--second-head` draws offscreen.
        assert_eq!(SecondHeadSpec::from_option("offscreen"), None);
    }

    #[test]
    fn vsync_picks_a_present_mode() {
        assert_eq!(present_mode(true, &[Fifo, Immediate, Mailbox], false), Fifo);
        assert_eq!(present_mode(false, &[Fifo, Mailbox, Immediate], false), Immediate);
        assert_eq!(present_mode(false, &[Fifo, Mailbox], false), Mailbox);
        assert_eq!(present_mode(false, &[Fifo, AutoVsync], false), Fifo);
        // Wayland: vsync by Mailbox when offered.
        assert_eq!(present_mode(true, &[Fifo, Immediate, Mailbox], true), Mailbox);
        assert_eq!(present_mode(true, &[Fifo, Immediate], true), Fifo);
        assert_eq!(present_mode(false, &[Fifo, Mailbox, Immediate], true), Immediate);
    }

    /// A frame's worth of mouse motion is one event at the latest position
    /// (a high-polling mouse sends many), but events in between still order
    /// the ones around them.
    #[test]
    fn cursor_moves_coalesce_until_another_event() {
        use super::Input;
        use crate::render::player::{Event, Mods};
        let mut input = Input::default();
        input.cursor_moved(1.0, 2.0, Mods::default());
        input.cursor_moved(3.0, 4.0, Mods { shift: true, ..Default::default() });
        assert_eq!(input.events.len(), 1);
        let Some((Event::Move(x, y), m)) = input.events.first().copied() else { panic!("not a move") };
        assert_eq!((x, y), (3.0, 4.0));
        assert!(m.shift);
        input.events.push((Event::LeftDown(3.0, 4.0), Mods::default()));
        input.cursor_moved(5.0, 6.0, Mods::default());
        assert_eq!(input.events.len(), 3);
        let Some((Event::Move(x, y), _)) = input.events.last().copied() else { panic!("not a move") };
        assert_eq!((x, y), (5.0, 6.0));
    }

    /// Wayland's Mailbox has no wait in the acquire, so it is always paced,
    /// even before the window's monitor is known.
    #[test]
    fn mailbox_vsync_is_paced_without_a_current_monitor() {
        use std::time::Duration;
        let hz = |r: f64| Some(Duration::from_secs_f64(1.0 / r));
        let ms = |d: Option<Duration>| d.map(|d| d.as_secs_f64() * 1000.0);
        assert!((ms(pace_period(true, Mailbox, false, None, hz(144.0))).unwrap() - 1000.0 / 144.0).abs() < 1e-6);
        assert!((ms(pace_period(true, Mailbox, false, None, None)).unwrap() - 1000.0 / 60.0).abs() < 1e-6);
        assert!((ms(pace_period(true, Mailbox, false, hz(75.0), hz(144.0))).unwrap() - 1000.0 / 75.0).abs() < 1e-6);
        // Off, or Fifo alone: unpaced.
        assert_eq!(pace_period(false, Mailbox, false, hz(60.0), hz(60.0)), None);
        assert_eq!(pace_period(true, Fifo, false, hz(60.0), hz(60.0)), None);
        // A paced second head still paces by the monitor.
        assert!(pace_period(true, Fifo, true, hz(60.0), None).is_some());
    }
}
