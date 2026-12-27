//! The window's GPU side: the scene, the interface's and egui's passes, the
//! surface and its present. The main thread (events, input, the interface's
//! Lua) hands it each frame as one [`Frame`]: the input (cameras, views,
//! selection), the interface's draw list and egui's output; the snapshots
//! it takes go to the scene the heads share ([`Shared`]). The present thread asks for the next frame as it
//! takes this one, so the main thread makes it while this one is prepared,
//! encoded and presented. It hands back [`PresentOut`]: what the frame
//! worked out (the cell grid for picking) and its timings.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::scene::Scene;
use super::world::{FrameInput, FrameResults, SceneDelta};

/// The scene the heads draw, one frame at a time ([`Presenter::frame`]),
/// and the snapshots the main thread has taken for it since a frame last
/// looked (`World::receive`'s, in order): whichever head draws next takes
/// them in, so a tick's job starts with the first frame after its
/// snapshot, and a frame made after a snapshot is never drawn without it
/// (`--screenshot`: each head's frame at the held tick is of that tick).
pub struct Shared {
    pub scene: parking_lot::Mutex<Scene>,
    pub snapshots: parking_lot::Mutex<Vec<SceneDelta>>,
}

pub type SharedScene = Arc<Shared>;

impl Shared {
    pub fn new(scene: Scene) -> SharedScene {
        Arc::new(Self { scene: parking_lot::Mutex::new(scene), snapshots: Default::default() })
    }
}

/// A frame from the main thread.
pub struct Frame {
    /// When the main thread made it (having taken the snapshots there
    /// were: [`Shared::snapshots`]): it reads entities as blended then
    /// (`World::blend`), and the scene draws them so.
    pub at: Instant,
    /// The input: cameras, views, selection, ghosts, the interface's
    /// meshes. `None`: the last frame's (a frame drawn again).
    pub input: Option<FrameInput>,
    /// The interface's draw list (physical pixels) and its scale. Shared,
    /// not copied: kept to draw again if the next frame is late, and a
    /// second head sends the same list until the interface makes another.
    pub ui_items: Arc<Vec<rts_core_engine::ui::controls::DrawItem>>,
    pub ui_scale: f32,
    /// egui's debug windows and status bar: tessellated, with their texture
    /// changes, at `pixels_per_point`.
    pub egui: Arc<Vec<egui::ClippedPrimitive>>,
    pub egui_textures: egui::TexturesDelta,
    pub pixels_per_point: f32,
    /// Save this frame (`--screenshot`, `Dump_Frame`).
    pub capture: Option<Capture>,
}

/// A frame to save as a PNG.
#[derive(Clone, Debug)]
pub enum Capture {
    /// `--screenshot`: the frame as shown (debug windows and all), written
    /// to `path` before the next frame; then the process exits if `exit`
    /// (the main head's, last; a second head's goes first and doesn't).
    Run { path: PathBuf, exit: bool },
    /// `Dump_Frame` (Ctrl-F): the game's picture (no debug windows or stats
    /// bar), written in the background as `<dir>/<name>.png` (`<name>_2.png`
    /// ... when taken); its path, or why it failed, goes to `done`.
    Dump { dir: PathBuf, name: String, done: Sender<Result<PathBuf, String>> },
}

impl Capture {
    /// Taken after the debug windows are drawn.
    fn with_debug_windows(&self) -> bool {
        matches!(self, Self::Run { .. })
    }
}

/// A frame copied out of its texture, being mapped for the CPU to read.
struct Readback {
    buffer: wgpu::Buffer,
    format: wgpu::TextureFormat,
    w: u32,
    h: u32,
    /// Bytes per row in `buffer` (padded to wgpu's 256).
    row: u32,
    /// Set by the map's callback.
    mapped: Arc<OnceLock<Result<(), String>>>,
}

impl Readback {
    /// Starts mapping the buffer (once the frame's commands are submitted).
    fn map(&self) {
        let mapped = self.mapped.clone();
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = mapped.set(r.map_err(|e| e.to_string()));
        });
    }

    /// The mapped frame's pixels, RGBA without row padding, or why the map
    /// failed.
    fn rgba(&self) -> Result<Vec<u8>, String> {
        if let Some(Err(e)) = self.mapped.get() {
            return Err(format!("couldn't read the frame back: {e}"));
        }
        let pixels = {
            let Some(data) = super::mapped(&self.buffer) else { return Err("couldn't read the frame back: the graphics device is lost".into()) };
            let bgra = matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
            let mut pixels = Vec::with_capacity((self.w * self.h * 4) as usize);
            for y in 0..self.h {
                let line = &data[(y * self.row) as usize..(y * self.row + self.w * 4) as usize];
                for px in line.chunks_exact(4) {
                    if bgra {
                        pixels.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    } else {
                        pixels.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
            }
            pixels
        };
        self.buffer.unmap();
        Ok(pixels)
    }

    /// Writes `rgba` (from [`Readback::rgba`]) to `file` as a PNG.
    fn write_png(&self, file: std::fs::File, rgba: &[u8]) -> Result<(), String> {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), self.w, self.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut wr| wr.write_image_data(rgba)).map_err(|e| e.to_string())
    }
}

/// A `Dump_Frame` waiting for its readback; then written on a thread of its
/// own (encoding a 4K PNG takes a few hundred milliseconds).
struct PendingSave {
    readback: Readback,
    dir: PathBuf,
    name: String,
    done: Sender<Result<PathBuf, String>>,
}

impl PendingSave {
    /// The file written: `<dir>/<name>.png`, or `<name>_2.png` ... when
    /// taken (made with `create_new`, so it never replaces a file).
    fn write(&self) -> Result<PathBuf, String> {
        let rgba = self.readback.rgba()?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("couldn't make {}: {e}", self.dir.display()))?;
        let (path, file) = (1u32..)
            .map(|n| self.dir.join(if n == 1 { format!("{}.png", self.name) } else { format!("{}_{n}.png", self.name) }))
            .find_map(|path| match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                file => Some(file.map(|f| (path.clone(), f)).map_err(|e| format!("couldn't write {}: {e}", path.display()))),
            })
            .expect("names never run out")?;
        self.readback.write_png(file, &rgba).map_err(|e| {
            let _ = std::fs::remove_file(&path);
            format!("couldn't write {}: {e}", path.display())
        })?;
        Ok(path)
    }
}

/// `surface.configure`, with what it said: wgpu reports a configuration
/// that failed (DX12: "Access is denied" while the window's last swapchain
/// is still there; out of memory) only to the device's error handler, and
/// leaves the surface unconfigured, which panics when it is next asked for
/// a texture. The error scopes are this thread's, so the handler
/// (`render::use_device`) doesn't see it.
pub fn configure_surface(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> Result<(), String> {
    let scopes = [wgpu::ErrorFilter::Internal, wgpu::ErrorFilter::OutOfMemory, wgpu::ErrorFilter::Validation].map(|filter| device.push_error_scope(filter));
    surface.configure(device, config);
    // (Innermost first.)
    let errors: Vec<String> = scopes.into_iter().rev().filter_map(|scope| pollster::block_on(scope.pop())).map(|e| e.to_string().lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(": ")).collect();
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

/// Changes outside the frame's flow.
pub enum Command {
    /// The window's new size (physical pixels).
    Resize(u32, u32),
    /// The surface's present mode, and whether it stands for vsync on
    /// (Fifo; Mailbox on Wayland, [`super::state::present_mode`]).
    PresentMode { mode: wgpu::PresentMode, vsync: bool },
    /// The window is hidden (occluded, minimised), or shown again; while
    /// hidden the surface isn't touched (an acquire or present on a hidden
    /// window can wait on a vblank that never comes, holding the device
    /// both heads share) and frames draw offscreen, one per interval.
    Hidden(Option<Duration>),
    /// FAF's Frametime option: the shortest a frame may take.
    MinFrame(Duration),
    /// Whether a movie is playing ([`frame_floor`]).
    Movie(bool),
    /// The monitor's refresh period, for a head that paces its own frames
    /// ([`Presenter::pace`]); `None`: it doesn't.
    VsyncPeriod(Option<Duration>),
    /// The interface's textures come from here.
    UiVfs(std::sync::Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>),
    /// An image the interface draws by name: made (`replace`) or its pixels
    /// rewritten (same size).
    Image { name: String, w: u32, h: u32, rgba: Vec<u8>, replace: bool },
    /// The player did something in the window (a key, the mouse): a
    /// surface left alone ([`Presenter::rest_surface`]) is asked again now
    /// (the display is likely awake).
    Wake,
}

/// What a frame hands back to the main thread.
#[derive(Clone, Default)]
pub struct PresentOut {
    /// `None`: nothing was prepared (no snapshot yet).
    pub results: Option<FrameResults>,
    /// Bounds of meshes loaded since the last frame (`Models::take_new_bounds`).
    pub mesh_bounds: Vec<(u32, [f32; 6])>,
    pub ui_draws: u32,
    /// GPU time per frame (eased; 0: not measured) and the frame's CPU time
    /// here (not waiting on the swapchain).
    pub gpu_ms: f32,
    pub cpu_ms: f32,
    /// The GPU time of the latest frame timed (not eased; 0: not measured).
    pub gpu_last_ms: f32,
    /// How long this frame was held for the GPU to finish an earlier one
    /// ([`Presenter::wait_for_gpu`]): the GPU is what limits the frames,
    /// whatever its timer says (a tile-based GPU's stamps read low: passes
    /// overlap, `gpu_prof.rs`).
    pub gpu_wait_ms: f32,
    /// This frame was saved (`Capture::Run`).
    pub captured: bool,
}

/// Where a frame's time went on the present thread ([`Presenter::note_slow`]).
#[derive(Default)]
struct Times {
    snapshots: Duration,
    prepare: Duration,
    gpu_wait: Duration,
    acquire: Duration,
    encode: Duration,
    submit: Duration,
    capture: Duration,
    present: Duration,
}

/// Frame interval while drawing offscreen: a `--screenshot` run's or a
/// head without a window's, and a hidden window's (occluded, minimised,
/// another desktop: the interface keeps running, but at ~10 Hz rather than
/// spinning a core).
pub const OFFSCREEN_FRAME: Duration = Duration::from_millis(16);
pub const HIDDEN_FRAME: Duration = Duration::from_millis(100);
/// The most frames a head has with the GPU (submitted, not yet finished)
/// when it starts another: see [`Presenter::wait_for_gpu`].
const MAX_FRAMES_IN_FLIGHT: u64 = 2;
/// The longest a frame waits for the GPU to finish an earlier one (a lost
/// device never finishes it).
const GPU_WAIT_LIMIT: Duration = Duration::from_secs(1);
/// How long before a drawable is due a paced head asks for it
/// ([`Presenter::pace`]): its slack for a late estimate.
const PACE_MARGIN: Duration = Duration::from_millis(2);
/// The Frametime cap the engine starts with: moho's `sc_FrameTimeClamp`
/// default, which holds until an interface sets another (FAF's does as a game
/// starts, `gamemain.AdjustFrameRate`, and when the option is changed).
pub const DEFAULT_MIN_FRAME: Duration = Duration::from_millis(10);
/// While a movie plays, each of moho's frames waits for the movie library's
/// own "vsync", which a timer raises 60 times a second whatever the display
/// (ForgedAlliance.exe 0x00B06E60; probed: the menu at 60 fps on a 120 Hz
/// screen).
const MOVIE_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// How long a surface that held a frame up is left alone, at first and at
/// most ([`Presenter::rest_surface`]).
const SURFACE_REST_MIN: Duration = Duration::from_secs(1);
const SURFACE_REST_MAX: Duration = Duration::from_secs(60);
/// An acquire or a present that takes this long held the frame up (a
/// refresh is 4 to 33 ms; wgpu's own timeouts are a second each).
const SURFACE_SLOW: Duration = Duration::from_millis(250);
/// The longest a `--screenshot` frame is waited for.
const CAPTURE_WAIT: Duration = Duration::from_secs(30);
/// A frame that takes this long is logged with where the time went.
const SLOW_FRAME: Duration = Duration::from_millis(500);
/// Configures of a window's surface that may fail in a row before its
/// device is given up for another ([`Presenter::configure`]).
const CONFIGURE_TRIES: u32 = 3;
/// The longest a head made after a device loss keeps its window's last
/// picture while the scene loads ([`Presenter::hold_window`]).
const HOLD_MAX: Duration = Duration::from_secs(3);
/// How long a head ending on a lost device waits for the device's queue to
/// let go of what it holds ([`Presenter`]'s `Drop`).
const LOST_QUEUE_WAIT: Duration = Duration::from_millis(500);
/// How often a head without a device asks for a frame: the main thread
/// goes on (the interface's Lua, the snapshots, the steps that make the
/// device again), ten times a second.
const LOST_FRAME: Duration = Duration::from_millis(100);

/// A frame that can't be drawn (no device): what it hands back, its
/// capture let go. A `Dump_Frame` is told; a `--screenshot` frame is asked
/// for again by the main thread once there is a picture to save (or the
/// run ends, if the device can't be made again).
fn no_device(capture: Option<Capture>) -> PresentOut {
    if let Some(Capture::Dump { done, .. }) = capture {
        let _ = done.send(Err("the graphics device is lost".into()));
    }
    PresentOut::default()
}

/// A head's stand-in while there is no device to draw with (lost, being
/// made again, or given up on): it draws nothing and keeps asking the
/// main thread for frames, so the game's interface runs on.
struct NoDevice;

impl Head for NoDevice {
    fn command(&mut self, _: Command) {}
    fn frame(&mut self, f: Frame, _: &mut dyn FnMut()) -> (PresentOut, Duration) {
        (no_device(f.capture), LOST_FRAME)
    }
}

/// A window's GPU side: see the module docs.
pub struct Presenter {
    device: wgpu::Device,
    /// The device's number (`render::device_number` as it was made).
    number: u64,
    queue: wgpu::Queue,
    /// `None`: a head with no window (`--second-head offscreen`), drawn
    /// offscreen.
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    /// The scene every head draws, and which of its heads this is
    /// (`scene::Head`): taken for each frame ([`Self::frame`]).
    scene: SharedScene,
    head: u32,
    ui_renderer: super::ui::UiRenderer,
    egui_renderer: egui_wgpu::Renderer,
    /// The world overlays (order ETAs, the drag box): their own
    /// egui context, drawn between the scene and the interface.
    world_ctx: egui::Context,
    world_renderer: egui_wgpu::Renderer,
    gpu_prof: Option<super::gpu_prof::GpuProfiler>,
    gpu_ms: f32,
    gpu_last_ms: f32,
    icon_cache: super::overlays::IconCache,
    /// When the current frame began (its CPU time), and the time spent
    /// waiting on the swapchain in it.
    started: Instant,
    min_frame: Duration,
    /// [`Command::Movie`].
    movie: bool,
    /// When the cap ([`frame_floor`]) last let a frame start: the next may
    /// start that long after it (a schedule, so the time outside a frame
    /// and sleep's overshoot don't add to the cap: 8 ms measured from each
    /// frame's start ran 120 Hz at ~116).
    frame_due: Instant,
    /// [`Command::VsyncPeriod`], and when the last acquire returned (a
    /// drawable was free then; the next is about a period later).
    vsync_period: Option<Duration>,
    last_acquired: Option<Instant>,
    /// The present mode stands for vsync on ([`Command::PresentMode`]).
    vsync: bool,
    /// [`Command::Hidden`]: the frame interval while the window is hidden.
    hidden: Option<Duration>,
    /// `--screenshot` runs: offscreen frames paced faster than a hidden
    /// window's.
    screenshot_run: bool,
    /// `Dump_Frame`s whose readback hasn't finished.
    saves: Vec<PendingSave>,
    /// The frames submitted, and how many of them the GPU has finished
    /// (counted by each one's `on_submitted_work_done`).
    frames_submitted: u64,
    frames_done: Arc<AtomicU64>,
    /// The last frame went to the window (not offscreen, which is followed
    /// by a long pause: see [`Presenter::frame`]'s `prepared`).
    presented_last: bool,
    /// The head's own target: what a frame is drawn into when it isn't
    /// drawn into the window's drawable (remade when the size changes).
    target: Option<wgpu::Texture>,
    /// Acquires that gave no texture, and surface calls that held a frame
    /// up (logged: see the acquire).
    acquire_failures: u64,
    surface_stalls: u64,
    /// After the surface held a frame up: when it is asked again, and how
    /// long the wait was ([`Presenter::surface_rested`]).
    surface_retry: Option<Instant>,
    surface_backoff: Duration,
    surface_rest_from: Instant,
    /// The surface is configured: only then is it asked for a texture
    /// (wgpu panics when one that never was is asked). And the configures
    /// that failed in a row ([`Presenter::configure`]).
    surface_ok: bool,
    configure_failures: u32,
    /// Since when the window is held ([`Presenter::hold_window`]).
    hold: Option<Instant>,
    /// Frames given up on ([`Presenter::wait_for_gpu`] ran out): counted
    /// as finished.
    frames_written_off: u64,
    /// Slow frames logged ([`SLOW_FRAME`]).
    slow_frames: u64,
    /// macOS, vsync off: the window's drawables, taken off this thread
    /// (`drawables.rs`). Made when vsync first goes off.
    #[cfg(target_os = "macos")]
    drawables: Option<super::drawables::Drawables>,
}

impl Presenter {
    /// A head of `scene`: `head` its number there (0: the one the scene
    /// was made with; [`Scene::add_head`]'s otherwise).
    #[allow(clippy::too_many_arguments)]
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, surface: Option<wgpu::Surface<'static>>, config: wgpu::SurfaceConfiguration, scene: SharedScene, head: u32, ui_renderer: super::ui::UiRenderer, screenshot_run: bool, gpu_passes: bool) -> Self {
        let egui_renderer = egui_wgpu::Renderer::new(&device, config.format, egui_wgpu::RendererOptions::default());
        let world_renderer = egui_wgpu::Renderer::new(&device, config.format, egui_wgpu::RendererOptions::default());
        let gpu_prof = super::gpu_prof::GpuProfiler::new(&device, &queue, gpu_passes);
        let mut ui_renderer = ui_renderer;
        {
            let mut scene = scene.scene.lock();
            ui_renderer.set_table_layout(&device, scene.compute.icon_layout());
            scene.wait_for_ticks = screenshot_run;
        }
        tracing::info!(gpu_timing = gpu_prof.is_some(), "graphics timing");
        #[cfg(windows)]
        if let Some((precompiled, compiled, check_ms)) = super::dx12_shaders::summary(&device) {
            tracing::info!(target: "graphics", precompiled, compiled, check_ms = format!("{check_ms:.0}"), "DX12 shaders so far (stages)");
        }
        Self {
            device,
            number: super::device_number(),
            queue,
            surface,
            config,
            scene,
            head,
            ui_renderer,
            egui_renderer,
            world_ctx: egui::Context::default(),
            world_renderer,
            gpu_prof,
            gpu_ms: 0.0,
            gpu_last_ms: 0.0,
            icon_cache: Default::default(),
            started: Instant::now(),
            min_frame: DEFAULT_MIN_FRAME,
            movie: false,
            frame_due: Instant::now(),
            vsync_period: None,
            last_acquired: None,
            // Surfaces are made with vsync on (a second head made after
            // it was turned off is told so).
            vsync: true,
            hidden: None,
            screenshot_run,
            saves: Vec::new(),
            frames_submitted: 0,
            frames_done: Arc::default(),
            presented_last: true,
            target: None,
            acquire_failures: 0,
            surface_stalls: 0,
            surface_retry: None,
            surface_backoff: Duration::ZERO,
            surface_rest_from: Instant::now(),
            surface_ok: true,
            configure_failures: 0,
            hold: None,
            frames_written_off: 0,
            slow_frames: 0,
            #[cfg(target_os = "macos")]
            drawables: None,
        }
    }

    /// The window isn't drawn to until a frame has the world in it (or
    /// [`HOLD_MAX`] has passed): frames go to the head's own target, and
    /// the window keeps what it showed. For a head on a device made again
    /// mid-game, whose first frames are of a scene still empty (black,
    /// then the map without its units).
    pub fn hold_window(&mut self) {
        self.hold = Some(Instant::now());
    }

    /// The surface it was made with couldn't be configured: it is tried
    /// again before it is first asked for a texture.
    pub fn surface_unconfigured(&mut self) {
        self.surface_ok = false;
    }

    /// Configures the window's surface (its size, its present mode; again
    /// when it is out of date). One that can't be is left alone for a
    /// while and tried again ([`Self::acquire`]), the frames drawn
    /// offscreen meanwhile; [`CONFIGURE_TRIES`] failures in a row and the
    /// device is given up for another (`render::retire_device`: a
    /// swapchain DX12 refuses stays refused on that device).
    fn configure(&mut self) {
        let Some(s) = &self.surface else { return };
        let asked = Instant::now();
        match configure_surface(s, &self.device, &self.config) {
            Ok(()) => {
                self.surface_ok = true;
                self.configure_failures = 0;
            }
            Err(e) => {
                self.surface_ok = false;
                self.configure_failures += 1;
                tracing::warn!(target: "graphics", failures = self.configure_failures, of = CONFIGURE_TRIES, "the window's surface couldn't be configured: {e}");
                if self.configure_failures >= CONFIGURE_TRIES {
                    super::retire_device(self.number, "the window's surface can't be configured");
                } else {
                    self.rest_surface("configure failed", asked.elapsed());
                }
            }
        }
    }

    pub fn command(&mut self, c: Command) {
        // (Nothing of a lost device's is configured or resized: every call
        // on it is an error in the log.)
        let lost = super::lost_since(self.number);
        match c {
            Command::Resize(w, h) if lost => {
                if w > 0 && h > 0 {
                    (self.config.width, self.config.height) = (w, h);
                }
            }
            Command::PresentMode { mode, vsync } if lost => (self.vsync, self.config.present_mode) = (vsync, mode),
            Command::Image { .. } if lost => {}
            Command::Resize(w, h) => {
                if w == 0 || h == 0 {
                    return;
                }
                (self.config.width, self.config.height) = (w, h);
                self.surface_retry = None;
                self.configure();
                let mut scene = self.scene.scene.lock();
                scene.enter(&self.device, self.head);
                scene.resize(&self.device, w, h);
            }
            Command::PresentMode { mode, vsync } => {
                self.vsync = vsync;
                self.surface_retry = None;
                if mode != self.config.present_mode {
                    tracing::info!(?mode, "vertical sync");
                    self.config.present_mode = mode;
                    self.configure();
                }
                self.sync_drawables();
            }
            Command::MinFrame(d) => self.min_frame = d,
            Command::Movie(on) => self.movie = on,
            Command::VsyncPeriod(p) => self.vsync_period = p,
            Command::Hidden(interval) => {
                if interval.is_some() != self.hidden.is_some() {
                    tracing::info!(thread = std::thread::current().name().unwrap_or_default(), hidden = interval.is_some(), "window visibility");
                }
                self.hidden = interval;
                // Shown again: the next acquire starts a fresh estimate.
                self.last_acquired = None;
                self.surface_retry = None;
                self.sync_drawables();
            }
            Command::UiVfs(vfs) => self.ui_renderer.set_vfs(vfs),
            Command::Image { name, w, h, rgba, replace: true } => self.ui_renderer.set_image(&name, w, h, rgba),
            Command::Image { name, w, h, rgba, replace: false } => self.ui_renderer.update_image(&self.queue, &name, w, h, &rgba),
            // (Not sooner than the shortest rest: input every frame
            // would have a surface that can't present asked every frame.)
            Command::Wake => self.surface_retry = self.surface_retry.map(|at| at.min(self.surface_rest_from + SURFACE_REST_MIN)),
        }
    }

    /// Frames are drawn into the head's own target and shown through
    /// `drawables.rs`: macOS, a window that isn't hidden, vsync off.
    fn mailbox(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.drawables.is_some() && self.surface.is_some() && self.hidden.is_none() && !self.vsync && self.config.present_mode == wgpu::PresentMode::Immediate;
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Whether the surface is asked for a texture this frame: not for a
    /// while after it held a frame up. A surface with no display behind it
    /// (no monitor, or one that is asleep, with vsync on) has no texture
    /// to give or nowhere to present one, and its acquire and present wait
    /// out the driver's and wgpu's timeouts (a second each on Vulkan)
    /// holding the device's fence lock, so every submit on the device
    /// waits with it: the tick jobs', the other head's. Asked every frame,
    /// such a surface would stall every frame and every tick. The frames
    /// between are drawn offscreen like a hidden window's. (A guard: the
    /// stalls first put down to a sleeping display on Windows were the
    /// GPU timing's resolve, `gpu_prof::GpuProfiler::fill`, and the
    /// surface there presents at speed.)
    fn surface_rested(&self) -> bool {
        self.surface_retry.is_none_or(|at| Instant::now() >= at)
    }

    /// The surface held a frame up (an acquire that timed out, an acquire
    /// or present that took [`SURFACE_SLOW`], frames the GPU never
    /// finished): it is left alone for a second, then twice as long each
    /// time up to [`SURFACE_REST_MAX`], until a frame goes through it at
    /// speed. A change to the window (its size, its present mode, shown
    /// again) or the player's input ([`Command::Wake`]) asks at once. A
    /// `--screenshot` run doesn't ask again: its picture is the file, and
    /// each try costs it the stall.
    fn rest_surface(&mut self, why: &'static str, took: Duration) {
        self.surface_backoff = (self.surface_backoff * 2).clamp(SURFACE_REST_MIN, SURFACE_REST_MAX);
        let rest = if self.screenshot_run { Duration::from_secs(24 * 60 * 60) } else { self.surface_backoff };
        self.surface_rest_from = Instant::now();
        self.surface_retry = Some(self.surface_rest_from + rest);
        self.surface_stalls += 1;
        if self.surface_stalls <= 5 || self.surface_stalls.is_multiple_of(20) {
            tracing::warn!(target: "graphics", why, ms = took.as_millis() as u64, count = self.surface_stalls, rest_s = rest.as_secs(), in_flight = self.frames_in_flight(), mode = ?self.config.present_mode, "the window's surface held a frame up: frames are drawn offscreen for a while");
        }
    }

    /// Starts or stops taking the window's drawables off this thread, after
    /// a change to what [`Self::mailbox`] reads.
    fn sync_drawables(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if self.drawables.is_none() && !self.vsync && self.config.present_mode == wgpu::PresentMode::Immediate {
                self.drawables = self.surface.as_ref().and_then(super::drawables::Drawables::new);
            }
            if let Some(d) = &self.drawables {
                d.set_wanted(self.mailbox());
            }
        }
    }

    /// The head's own target, at the frame's size.
    fn own_target(&mut self) -> wgpu::Texture {
        let size = wgpu::Extent3d { width: self.config.width, height: self.config.height, depth_or_array_layers: 1 };
        if self.target.as_ref().is_none_or(|t| t.size() != size || t.format() != self.config.format) {
            self.target = Some(self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("frame: the head's own target"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.config.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &self.config.view_formats,
            }));
        }
        self.target.clone().expect("made above")
    }

    /// Another session's engine started: a fresh scene (nothing of the last
    /// session's meshes, terrain, effects or decals) in the place of
    /// `scene`, for every head.
    fn new_session(&mut self, scene: &mut Scene) {
        let _s = rts_core_engine::prof_span!("present: new session");
        let mut fresh = Scene::new(&self.device, &self.queue, self.config.format, self.config.width, self.config.height);
        fresh.adopt_heads(&self.device, scene);
        fresh.wait_for_ticks = self.screenshot_run;
        *scene = fresh;
        self.ui_renderer.set_table_layout(&self.device, scene.compute.icon_layout());
    }

    /// Draws a frame: its snapshots taken in, the scene prepared with its
    /// input, the world overlays laid out, then everything encoded,
    /// submitted and presented. Returns what the frame worked out and how
    /// long to wait before the next ([`frame_floor`]; offscreen
    /// frames' pacing). `prepared` runs as the frame is taken (the main
    /// thread can make the next while this one is drawn: see [`run`]); not
    /// when this frame is likely drawn offscreen (the window hidden, the
    /// screen locked: the last one was), which is followed by a pause of up
    /// to 100 ms that the next frame would be made before.
    pub fn frame(&mut self, frame: Frame, prepared: &mut dyn FnMut()) -> (PresentOut, Duration) {
        let _frame = rts_core_engine::prof_span!("present: frame");
        self.started = Instant::now();
        if self.presented_last && self.hidden.is_none() && self.surface.is_some() {
            prepared();
        }
        let late = frame;
        if super::lost_since(self.number) {
            return (self.lost(late.capture), LOST_FRAME);
        }
        let mut times = Times::default();
        let mut waited = Duration::ZERO;
        // The window's texture first, before the scene is taken: its wait
        // (a refresh with vsync on) is then no other head's.
        let acquire = Instant::now();
        // A `--screenshot` frame is drawn offscreen, whatever the window
        // can do (the file is the run's picture, and the surface's waits
        // would be the run's); a `Dump_Frame` too, from a surface that
        // can't be copied from (no COPY_SRC). The window keeps its last.
        let unreadable = match &late.capture {
            Some(Capture::Run { .. }) => true,
            Some(Capture::Dump { .. }) => !self.config.usage.contains(wgpu::TextureUsages::COPY_SRC),
            None => false,
        };
        let gpu_wait = self.wait_for_gpu();
        times.gpu_wait = gpu_wait;
        // (Shown through a drawable taken off this thread: nothing to wait
        // for here.)
        let mailbox = self.mailbox();
        // (A window nobody can see, which such a head isn't otherwise told
        // of: drawn as a hidden one, offscreen and paced. `drawables.rs`.)
        #[cfg(target_os = "macos")]
        let unseen = mailbox && self.drawables.as_ref().is_some_and(|d| d.occluded());
        #[cfg(not(target_os = "macos"))]
        let unseen = false;
        let mailbox = mailbox && !unseen;
        // Window hidden (`Command::Hidden`, which doesn't ask the surface),
        // or no texture from it (a timeout, a surface just configured
        // again, one being left alone): drawn offscreen, so the interface
        // keeps running (a hidden lobby still answers its peers) and
        // `--screenshot` works without a visible window. Paced below:
        // there is no vsync to wait on. (Or `mailbox`: the frame is copied
        // to a drawable if one is free.)
        // (Or the window is held: `hold_window`.)
        let held = self.hold.is_some_and(|since| since.elapsed() < HOLD_MAX);
        if !held {
            self.hold = None;
        }
        let (surface_texture, configured) = if self.hidden.is_none() && !unreadable && !mailbox && !unseen && !held && self.surface_rested() { self.acquire(gpu_wait) } else { (None, false) };
        times.acquire = acquire.elapsed().saturating_sub(gpu_wait);
        waited += acquire.elapsed();
        // The scene, which every head draws, is this head's from here to
        // the frame's submit: what the frame writes for its passes (the
        // tick it commits, the particles' and the models' uploads) is drawn
        // by this frame, in order.
        let shared = self.scene.clone();
        let mut scene = {
            let _s = rts_core_engine::prof_span!("wait: the scene (another head's frame)");
            shared.scene.lock()
        };
        scene.enter(&self.device, self.head);
        let taken = Instant::now();
        {
            let _s = rts_core_engine::prof_span!("present: snapshots");
            let deltas = std::mem::take(&mut *shared.snapshots.lock());
            for delta in deltas {
                if delta.new_session {
                    self.new_session(&mut scene);
                }
                scene.apply(&self.device, delta);
            }
        }
        times.snapshots = taken.elapsed();
        if let Some(input) = late.input {
            scene.set_input(&self.device, input);
            scene.blend_at = Some(late.at);
        }
        let results = {
            let _s = rts_core_engine::prof_span!("prepare scene");
            let t = Instant::now();
            let results = scene.prepare_frame(&self.device, &self.queue).then(|| scene.results());
            times.prepare = t.elapsed();
            results
        };
        // (The world is in this frame: the next goes to the window.)
        if held && results.is_some() && scene.map.is_ready() {
            self.hold = None;
        }
        let screen = [self.config.width as f32, self.config.height as f32];
        // The interface's vertices. The world views' strategic icons (the
        // projectiles' under the units') draw under it from the entity
        // table (no vertices: `ui.rs`), under the econ labels.
        {
            let _s = rts_core_engine::prof_span!("strategic icons");
            scene.sync_icons(&self.device, &self.queue, &mut self.ui_renderer);
            let sources = super::overlays::Sources { scene: &scene, input: scene.input() };
            let items = super::overlays::econ_items(&sources, &mut self.ui_renderer, &mut self.icon_cache);
            let at = 0;
            let _u = rts_core_engine::prof_span!("interface upload");
            self.ui_renderer.scale = late.ui_scale;
            // (The formation preview's icons, over the world's own.)
            self.ui_renderer.icon_quads.clone_from(&scene.input().formation_icons);
            let icons = super::ui::WorldIcons { at, views: scene.input().views.len().min(super::scene::MAX_VIEWS) };
            // (The interface's list after them, drawn where it is.)
            self.ui_renderer.prepare(&self.device, &self.queue, &[&items, &late.ui_items], icons, screen);
            // (Where the icons' textures are in the atlas, when that changed.)
            scene.compute.sync_entries(&self.device, &self.queue, &self.ui_renderer);
            // The minimap's own layers: fog, range rings, the camera's outline.
            let (rings, vision) = scene.minimap_layers();
            self.ui_renderer.minimap.prepare(&self.device, &self.queue, scene.input().minimap.as_ref(), &rings, vision, screen);
        }
        // The world overlays, in their own egui context (logical points).
        let ppp = late.pixels_per_point;
        if self.world_ctx.pixels_per_point() != ppp {
            self.world_ctx.set_pixels_per_point(ppp);
        }
        let points = [screen[0] / ppp, screen[1] / ppp];
        let world_input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(points[0], points[1]))), ..Default::default() };
        let world_output = {
            let _s = rts_core_engine::prof_span!("world overlays");
            let sources = super::overlays::Sources { scene: &scene, input: scene.input() };
            self.world_ctx.run_ui(world_input, |ui| super::overlays::draw_world_overlays(ui.ctx(), &sources))
        };
        let world_primitives = self.world_ctx.tessellate(world_output.shapes, world_output.pixels_per_point);

        let offscreen = surface_texture.is_none().then(|| self.own_target());
        let frame_texture: &wgpu::Texture = match (&surface_texture, &offscreen) {
            (Some(t), _) => &t.texture,
            (None, Some(t)) => t,
            (None, None) => unreachable!(),
        };
        let view = super::view(frame_texture, "frame: target");
        let screen_descriptor = egui_wgpu::ScreenDescriptor { size_in_pixels: [self.config.width, self.config.height], pixels_per_point: ppp };

        // The frame's command buffers, submitted in order: the GPU timing
        // bracket's start, the scene's (two per world view, then its post
        // passes), then the interface's.
        let encode = rts_core_engine::prof_span!("encode");
        let encode_start = Instant::now();
        let mut bracket = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: start (GPU timing)") });
        if let Some(g) = self.gpu_prof.as_mut() {
            let _s = rts_core_engine::prof_span!("encode: gpu timing collect");
            g.collect(&self.device);
            if g.frame_ms > 0.0 {
                self.gpu_ms += (g.frame_ms - self.gpu_ms) * if self.gpu_ms == 0.0 { 1.0 } else { 0.1 };
                self.gpu_last_ms = g.frame_ms;
            }
            g.size = (self.config.width, self.config.height);
            g.begin_frame();
            g.start_bracket(&mut bracket);
        }
        // Only when the pass runs (unwritten queries would read as garbage).
        let normals_zone = if scene.map.is_ready() { self.gpu_prof.as_mut().and_then(|g| g.zone(super::gpu_prof::gpu_zone!("terrain normals pass"))) } else { None };
        let scene_zone = self.gpu_prof.as_mut().and_then(|g| g.zone(super::gpu_prof::gpu_zone!("scene pass")));
        let ui_zone = self.gpu_prof.as_mut().and_then(|g| g.zone(super::gpu_prof::gpu_zone!("ui pass")));
        {
            let _s = rts_core_engine::prof_span!("encode: egui textures");
            for (id, delta) in &late.egui_textures.set {
                self.egui_renderer.update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        let scene_encoders = scene.draw(&self.device, &view, self.gpu_prof.as_ref().and_then(|g| g.writes(scene_zone)), self.gpu_prof.as_ref().and_then(|g| g.writes(normals_zone)));
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: overlays + interface + debug windows") });
        // (The zones whose pass didn't run are still written: `fill`.)
        if let Some(g) = self.gpu_prof.as_ref() {
            let (scene_stamped, normals_stamped) = scene.stamped.get();
            if !scene_stamped {
                g.fill(&mut encoder, scene_zone);
            }
            if !normals_stamped {
                g.fill(&mut encoder, normals_zone);
            }
        }
        self.ui_renderer.minimap.encode(&mut encoder);
        // The world overlays over the scene, under the interface.
        let world_span = rts_core_engine::prof_span!("encode: world overlays");
        for (id, delta) in &world_output.textures_delta.set {
            self.world_renderer.update_texture(&self.device, &self.queue, *id, delta);
        }
        let world_cmd_bufs = self.world_renderer.update_buffers(&self.device, &self.queue, &mut encoder, &world_primitives, &screen_descriptor);
        if !world_primitives.is_empty() {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("world overlays (selection, drag box)"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                    depth_stencil_attachment: None,
                    timestamp_writes: super::gpu_prof::pass_writes("world overlays (selection, drag box)"),
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            self.world_renderer.render(&mut pass, &world_primitives, &screen_descriptor);
        }
        for id in &world_output.textures_delta.free {
            self.world_renderer.free_texture(id);
        }
        drop(world_span);
        // The SupCom interface over the scene (under the debug windows).
        {
            let _s = rts_core_engine::prof_span!("encode interface");
            self.ui_renderer.draw(&self.device, &mut encoder, frame_texture, scene.compute.icon_pass().as_ref());
        }
        // `Dump_Frame`: the game's picture, before the debug windows.
        let mut readback = late.capture.as_ref().filter(|c| !c.with_debug_windows()).map(|_| self.copy_out(&mut encoder, frame_texture));
        let debug_span = rts_core_engine::prof_span!("encode: debug windows");
        let extra_cmd_bufs = self.egui_renderer.update_buffers(&self.device, &self.queue, &mut encoder, &late.egui, &screen_descriptor);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("debug windows (egui)"),
                    // Over the scene.
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                    depth_stencil_attachment: None,
                    timestamp_writes: self.gpu_prof.as_ref().and_then(|g| g.writes(ui_zone)).or_else(|| super::gpu_prof::pass_writes("debug windows (egui)")),
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            self.egui_renderer.render(&mut pass, &late.egui, &screen_descriptor);
        }
        for id in &late.egui_textures.free {
            self.egui_renderer.free_texture(id);
        }
        drop(debug_span);
        // `--screenshot`: the frame as shown. Where frames reach the
        // window through a drawable taken off this thread (`mailbox`), the
        // file is the drawable's picture, copied back out of it below:
        // what the window is given, not the target it was copied from.
        let via_drawable = cfg!(target_os = "macos") && mailbox && late.capture.as_ref().is_some_and(Capture::with_debug_windows) && self.config.usage.contains(wgpu::TextureUsages::COPY_SRC);
        if late.capture.as_ref().is_some_and(Capture::with_debug_windows) && !via_drawable {
            readback = Some(self.copy_out(&mut encoder, frame_texture));
        }
        if let Some(g) = self.gpu_prof.as_mut() {
            let _s = rts_core_engine::prof_span!("encode: gpu timing resolve");
            g.end_bracket(&mut encoder);
            g.resolve(&mut encoder);
        }
        drop(encode);
        times.encode = encode_start.elapsed();
        let submit_span = rts_core_engine::prof_span!("submit");
        let submit_start = Instant::now();
        // Finishing an encoder is where wgpu replays its recorded passes
        // (0.1 to 0.3 ms each): the scene's finish on the render pool
        // while this thread finishes the rest (the bracket, the post
        // passes, the interface: about half the work), in order. All of
        // them on the pool left this thread idle through the workers'
        // wake-up, which is most of a millisecond when nothing else keeps
        // them awake between frames (0.9 ms for encoders that take 0.3 ms
        // at most each).
        let mut encoders = vec![bracket];
        encoders.extend(scene_encoders);
        encoders.push(encoder);
        let n = encoders.len();
        let finish_span = rts_core_engine::prof_span!("submit: finish encoders");
        let finish = move |i: usize, e: wgpu::CommandEncoder| {
            // One span per encoder, so a trace shows which pass costs.
            let _s = match i {
                0 => rts_core_engine::prof_span!("finish bracket"),
                i if i + 1 == n => rts_core_engine::prof_span!("finish interface"),
                i if i + 2 == n => rts_core_engine::prof_span!("finish post"),
                i if i % 2 == 1 => rts_core_engine::prof_span!("finish shadows + terrain (worker)"),
                _ => rts_core_engine::prof_span!("finish scene (worker)"),
            };
            e.finish()
        };
        let mut finished: Vec<Option<wgpu::CommandBuffer>> = (0..n).map(|_| None).collect();
        super::pool().in_place_scope(|scope| {
            let mut here = Vec::with_capacity(3);
            for (i, (slot, e)) in finished.iter_mut().zip(encoders).enumerate() {
                if i == 0 || i + 2 >= n {
                    here.push((i, slot, e));
                } else {
                    scope.spawn(move |_| *slot = Some(finish(i, e)));
                }
            }
            for (i, slot, e) in here {
                *slot = Some(finish(i, e));
            }
        });
        let finished = finished.into_iter().flatten();
        drop(finish_span);
        // The frame into the window's drawable, if one is free (`mailbox`).
        let drawable_span = rts_core_engine::prof_span!("submit: into a drawable");
        // (A frame to save through it waits for one.)
        #[cfg(target_os = "macos")]
        let shown = mailbox
            .then(|| {
                let drawables = self.drawables.as_ref()?;
                if via_drawable { drawables.wait(Duration::from_secs(1)) } else { drawables.take() }
            })
            .flatten()
            .and_then(|drawable| {
                // The texture the drawable is copied back into, cleared
                // first by wgpu (which would otherwise clear it before its
                // first read, over the copy).
                let back = via_drawable.then(|| {
                    let back = self.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("frame: the drawable, copied back (screenshot)"),
                        size: frame_texture.size(),
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: frame_texture.format(),
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    let mut clear = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: the drawable's copy, cleared") });
                    clear.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("frame: the drawable's copy, cleared"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &super::view(&back, "frame: the drawable's copy"), resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    (back, clear.finish())
                });
                let mut copy = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: into the drawable, and its present") });
                let drawable = drawable.present(&mut copy, frame_texture, back.as_ref().map(|(b, _)| b))?;
                // (All kept until the GPU is done with them: see `present`.)
                Some((copy.finish(), drawable, frame_texture.clone(), back))
            });
        #[cfg(not(target_os = "macos"))]
        let shown: Option<(wgpu::CommandBuffer, (), (), Option<(wgpu::Texture, wgpu::CommandBuffer)>)> = None;
        // In order: the copy's target cleared, the frame into the drawable
        // and the drawable into the copy, the copy read back.
        let mut tail: Vec<wgpu::CommandBuffer> = Vec::new();
        let kept = match shown {
            Some((copy, drawable, frame, back)) => {
                let back = back.map(|(back, clear)| {
                    tail.push(clear);
                    back
                });
                tail.push(copy);
                if let Some(back) = &back {
                    let mut read = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: the drawable's copy, read back") });
                    readback = Some(self.copy_out(&mut read, back));
                    tail.push(read.finish());
                }
                Some((drawable, frame, back))
            }
            None => None,
        };
        let through_drawable = via_drawable && readback.is_some();
        // (No drawable came for the frame to save: the target's picture.)
        if via_drawable && readback.is_none() {
            let mut read = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame: read back") });
            readback = Some(self.copy_out(&mut read, frame_texture));
            tail.push(read.finish());
            tracing::warn!("screenshot: no drawable came for it: saved from the frame's own target");
        }
        drop(drawable_span);
        let queue_span = rts_core_engine::prof_span!("submit: queue");
        self.queue.submit(world_cmd_bufs.into_iter().chain(extra_cmd_bufs).chain(finished).chain(tail));
        drop(queue_span);
        self.frames_submitted += 1;
        let done = self.frames_done.clone();
        self.queue.on_submitted_work_done(move || {
            done.fetch_add(1, Ordering::Release);
            // (Kept until here.)
            let _kept = kept;
        });
        times.submit = submit_start.elapsed();
        if let Some(g) = self.gpu_prof.as_mut() {
            g.after_submit();
        }
        // The frame is with the GPU: the scene is the next head's (the
        // one that has waited longest, so a head drawing flat out doesn't
        // keep it from the other).
        let mesh_bounds = scene.take_new_mesh_bounds();
        parking_lot::MutexGuard::unlock_fair(scene);
        let mut captured = false;
        if let (Some(capture), Some(readback)) = (late.capture, readback) {
            readback.map();
            match capture {
                // A run waits for its file: the process may exit next.
                Capture::Run { path, exit } => {
                    let r = results.clone().unwrap_or_default();
                    tracing::info!(draws_models = r.model_draws, draws_particles = r.particle_draws, draws_ui = self.ui_renderer.draw_count(), particles = r.particles, entities = r.grid_of.as_ref().map_or(0, |s| s.entities.len()), gpu_ms = self.gpu_ms, through_drawable, "screenshot frame");
                    // Waited for, but not for ever: a GPU that never
                    // finishes the frame (its device lost, its driver
                    // stuck) fails the run rather than hanging it.
                    let wait = Instant::now();
                    while readback.mapped.get().is_none() && wait.elapsed() < CAPTURE_WAIT && !super::lost_since(self.number) {
                        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_millis(100)) });
                    }
                    let saved = match readback.mapped.get() {
                        Some(_) => readback.rgba().and_then(|rgba| std::fs::File::create(&path).map_err(|e| e.to_string()).and_then(|f| readback.write_png(f, &rgba))),
                        None => Err(format!("the GPU hadn't finished the frame after {:.0} s", wait.elapsed().as_secs_f32())),
                    };
                    times.capture = wait.elapsed();
                    match &saved {
                        Ok(()) => tracing::info!(path = %path.display(), "screenshot saved"),
                        Err(e) => tracing::error!(path = %path.display(), "screenshot not saved: {e}"),
                    }
                    if exit {
                        std::process::exit(if saved.is_ok() { 0 } else { 1 });
                    }
                    captured = true;
                }
                Capture::Dump { dir, name, done } => self.saves.push(PendingSave { readback, dir, name, done }),
            }
        }
        self.start_saves();
        drop(submit_span);
        let presented = surface_texture.is_some() || mailbox;
        self.presented_last = presented;
        if let Some(t) = surface_texture {
            let _s = rts_core_engine::prof_span!("present");
            let present = Instant::now();
            t.present();
            times.present = present.elapsed();
            waited += times.present;
            if times.present >= SURFACE_SLOW {
                self.rest_surface("present", times.present);
            } else if times.acquire < SURFACE_SLOW && gpu_wait < GPU_WAIT_LIMIT {
                // (Through at speed.)
                self.surface_backoff = Duration::ZERO;
            }
        }
        self.note_slow(&times, presented);
        let cpu = self.started.elapsed().saturating_sub(waited).as_secs_f32() * 1000.0;
        // A live view: the next frame at once. With vsync on, the display
        // paces it and FAF's Frametime cap is ignored (it only ever made
        // frames later than the refresh); off, the cap's shortest frame
        // first. A playing movie holds it to 60 a second either way
        // ([`frame_floor`]). Offscreen frames have no vsync: paced, rather
        // than spinning and taking CPU from the sim; but one drawn offscreen
        // only to be saved (`unreadable`) is followed by the window's at
        // once, and one drawn offscreen as its surface was configured again
        // by the surface's first soon.
        let floor = frame_floor(self.vsync, self.min_frame, self.movie);
        let delay = if unreadable || (presented && floor.is_zero()) {
            Duration::ZERO
        } else if configured || held {
            // (Its new configuration's first texture soon.)
            OFFSCREEN_FRAME
        } else if presented {
            let now = Instant::now();
            let due = self.frame_due + floor;
            // A frame or more behind: the schedule starts again from now.
            self.frame_due = if due + floor < now { now } else { due };
            self.frame_due.saturating_duration_since(now)
        } else if self.screenshot_run || self.surface.is_none() {
            OFFSCREEN_FRAME
        } else {
            self.hidden.unwrap_or(HIDDEN_FRAME)
        };
        let mut out = self.out(results, cpu, gpu_wait);
        out.captured = captured;
        out.mesh_bounds = mesh_bounds;
        (out, delay)
    }

    /// A head with a [`Command::VsyncPeriod`] (the second) waits for its
    /// drawable here, until [`PACE_MARGIN`] before it is due, rather than in
    /// `get_current_texture`: wgpu-core holds the device's fence lock through
    /// that wait, and every `Queue::submit` on the shared device (the main
    /// window's) waits on it (a 60 Hz head held the main window's submits
    /// ~13 ms a frame). Each acquire re-anchors the estimate, so it doesn't
    /// drift; vsync off (no wait in the acquire): no pacing. Vsync by
    /// Mailbox (Wayland) has no wait in the acquire either: this is all its
    /// pacing, one whole period from the last acquire.
    fn pace(&self) {
        let (Some(period), Some(at), Some(_)) = (self.vsync_period, self.last_acquired, &self.surface) else { return };
        if !self.vsync {
            return;
        }
        let margin = if self.config.present_mode == wgpu::PresentMode::Mailbox { Duration::ZERO } else { PACE_MARGIN };
        let due = at + period.saturating_sub(margin);
        let now = Instant::now();
        if due > now {
            let _s = rts_core_engine::prof_span!("pace (vsync)");
            std::thread::sleep(due - now);
        }
    }

    /// Asks the window's surface for this frame's texture (after
    /// [`Self::pace`]). `None`: the frame is drawn offscreen. No texture
    /// from a window that is shown is said in the log (the first few, then
    /// one in a hundred), with what the frame waited for: nothing else
    /// tells a stalled swapchain from a hidden window. A surface that is
    /// out of date or lost is configured again (the second value: the next
    /// frame asks it soon); one that took [`SURFACE_SLOW`] to answer, or
    /// gave nothing in wgpu's time, is left alone for a while
    /// ([`Self::rest_surface`]).
    fn acquire(&mut self, gpu_wait: Duration) -> (Option<wgpu::SurfaceTexture>, bool) {
        if self.surface.is_none() {
            return (None, false);
        }
        // Never one that isn't configured: wgpu takes that for a fatal
        // error and panics ("Surface is not configured for presentation").
        if !self.surface_ok {
            self.configure();
            if !self.surface_ok {
                return (None, false);
            }
        }
        let Some(s) = &self.surface else { return (None, false) };
        self.pace();
        let _a = rts_core_engine::prof_span!("acquire");
        let asked = Instant::now();
        let current = s.get_current_texture();
        let took = asked.elapsed();
        self.last_acquired = Some(Instant::now());
        let status = match &current {
            wgpu::CurrentSurfaceTexture::Success(_) | wgpu::CurrentSurfaceTexture::Suboptimal(_) => None,
            wgpu::CurrentSurfaceTexture::Timeout => Some("timeout"),
            wgpu::CurrentSurfaceTexture::Occluded => Some("occluded"),
            wgpu::CurrentSurfaceTexture::Outdated => Some("outdated"),
            wgpu::CurrentSurfaceTexture::Lost => Some("lost"),
            wgpu::CurrentSurfaceTexture::Validation => Some("validation error"),
        };
        if let Some(status) = status {
            self.acquire_failures += 1;
            if self.acquire_failures <= 5 || self.acquire_failures.is_multiple_of(100) {
                tracing::warn!(target: "graphics", status, count = self.acquire_failures, acquire_ms = took.as_millis() as u64, gpu_wait_ms = gpu_wait.as_millis() as u64, in_flight = self.frames_in_flight(), mode = ?self.config.present_mode, "no surface texture");
            }
        }
        let (texture, configured) = match current {
            // (A slow one's texture is still this frame's: it is in hand.)
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => (Some(t), false),
            // Stale or lost surface config: configured again.
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.configure();
                (None, true)
            }
            // An error from the surface or the device (out of memory, a
            // lost device: `render::use_device` has it). On a device that
            // isn't lost the surface is configured again before it is
            // next asked, after a rest.
            wgpu::CurrentSurfaceTexture::Validation => {
                if !super::lost_since(self.number) {
                    self.surface_ok = false;
                    self.rest_surface("acquire failed", took);
                }
                (None, false)
            }
            _ => (None, false),
        };
        if matches!(status, Some("timeout")) {
            self.rest_surface("acquire timed out", took);
        } else if took >= SURFACE_SLOW {
            self.rest_surface("acquire", took);
        }
        (texture, configured)
    }

    /// The device is lost (the driver reset it, the GPU was removed):
    /// nothing more can be drawn with it, and wgpu's calls on it from here
    /// on are errors or panics (a mapped staging buffer). The window keeps
    /// its last frame until the main thread ends this head for one on a
    /// device made again (`render::recovery`); the frame's capture, if
    /// any, isn't taken ([`no_device`]).
    fn lost(&mut self, capture: Option<Capture>) -> PresentOut {
        self.presented_last = false;
        // (The snapshots left for the scene are never taken in: let go.)
        self.scene.snapshots.lock().clear();
        no_device(capture)
    }

    /// A frame that took [`SLOW_FRAME`] or more, with where its time went
    /// (the first few, then one in fifty): which of the scene, the GPU,
    /// the surface's acquire or its present held it.
    fn note_slow(&mut self, t: &Times, presented: bool) {
        let total = self.started.elapsed();
        if total < SLOW_FRAME {
            return;
        }
        self.slow_frames += 1;
        if self.slow_frames <= 10 || self.slow_frames.is_multiple_of(50) {
            let ms = |d: Duration| d.as_millis() as u64;
            tracing::warn!(
                target: "graphics",
                count = self.slow_frames,
                total_ms = ms(total),
                snapshots_ms = ms(t.snapshots),
                prepare_ms = ms(t.prepare),
                gpu_wait_ms = ms(t.gpu_wait),
                acquire_ms = ms(t.acquire),
                encode_ms = ms(t.encode),
                submit_ms = ms(t.submit),
                capture_ms = ms(t.capture),
                present_ms = ms(t.present),
                presented,
                in_flight = self.frames_in_flight(),
                mode = ?self.config.present_mode,
                "slow frame on the present thread"
            );
        }
    }

    /// The frames submitted that the GPU hasn't finished (or that were
    /// given up on).
    fn frames_in_flight(&self) -> u64 {
        self.frames_submitted - self.frames_done.load(Ordering::Acquire).max(self.frames_written_off)
    }

    /// Holds a frame back while [`MAX_FRAMES_IN_FLIGHT`] earlier ones are
    /// still with the GPU. Nothing else ties submitting to the GPU keeping
    /// up when no display paces the frames (vsync off, a display that's
    /// asleep, offscreen frames): a GPU slower than the frames are made
    /// then queues them without bound, each holding its command buffers and
    /// their memory (Metal: up to wgpu's 4096 command buffers, gigabytes),
    /// and the picture runs that many frames late. A poll each turn rather
    /// than one wait in wgpu, which would hold the device's fence lock and
    /// with it the other head's submits (as in [`Self::pace`]). Returns
    /// how long it held the frame.
    ///
    /// Frames not finished in [`GPU_WAIT_LIMIT`] are given up on (counted
    /// as finished), so the frames after don't each wait the limit for
    /// them; and since frames that never finish are likeliest waiting on
    /// the window (a swapchain image that never comes back), its surface
    /// is left alone for a while ([`Self::rest_surface`]).
    fn wait_for_gpu(&mut self) -> Duration {
        if self.frames_in_flight() < MAX_FRAMES_IN_FLIGHT {
            return Duration::ZERO;
        }
        let _s = rts_core_engine::prof_span!("wait (gpu behind)");
        let start = Instant::now();
        loop {
            // Runs the finished submissions' callbacks.
            let _ = self.device.poll(wgpu::PollType::Poll);
            if self.frames_in_flight() < MAX_FRAMES_IN_FLIGHT {
                return start.elapsed();
            }
            if start.elapsed() >= GPU_WAIT_LIMIT || super::lost_since(self.number) {
                self.frames_written_off = self.frames_submitted;
                self.rest_surface("frames the GPU didn't finish", start.elapsed());
                return start.elapsed();
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    fn out(&self, results: Option<FrameResults>, cpu_ms: f32, gpu_wait: Duration) -> PresentOut {
        PresentOut { results, mesh_bounds: Vec::new(), ui_draws: self.ui_renderer.draw_count(), gpu_ms: self.gpu_ms, cpu_ms, gpu_last_ms: self.gpu_last_ms, gpu_wait_ms: gpu_wait.as_secs_f32() * 1000.0, captured: false }
    }

    /// Records a copy of `texture` (the frame as drawn so far) into a buffer
    /// the CPU can read once it's mapped.
    fn copy_out(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) -> Readback {
        let (w, h) = (self.config.width, self.config.height);
        let row = (w * 4).div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("frame: screenshot readback"), size: (row * h) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        Readback { buffer, format: self.config.format, w, h, row, mapped: Arc::default() }
    }

    /// Hands each `Dump_Frame` whose readback finished to a thread that
    /// writes it, never waiting on the GPU (a poll only runs what's done).
    fn start_saves(&mut self) {
        if self.saves.is_empty() {
            return;
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.saves).into_iter().partition(|s| s.readback.mapped.get().is_some());
        self.saves = waiting;
        for save in ready {
            let done = save.done.clone();
            let spawned = std::thread::Builder::new().name("screenshot".into()).spawn(move || {
                let written = save.write();
                match &written {
                    Ok(path) => tracing::info!(path = %path.display(), "screenshot saved"),
                    Err(e) => tracing::warn!("screenshot not saved: {e}"),
                }
                let _ = save.done.send(written);
            });
            if let Err(e) = spawned {
                tracing::warn!("screenshot not saved: no thread to write it: {e}");
                let _ = done.send(Err(e.to_string()));
            }
        }
    }
}

/// What the main thread sends the present thread, in order.
pub enum Message {
    Frame(Box<Frame>),
    Command(Command),
}

/// How long the present thread waits for the main thread's frame before
/// drawing the last one again (its interface and cameras; the entities
/// blended afresh, so units keep moving): a slow interface frame (a Lua
/// hitch, the interface starting up) doesn't stop the picture. Longer than
/// a frame that brings a tick takes the main thread (the interface's beat),
/// which is waited for, not drawn around.
const MAIN_WAIT: Duration = Duration::from_millis(12);

/// The main thread's handle on the present thread.
pub struct PresentThread {
    tx: std::sync::mpsc::Sender<Message>,
    out: std::sync::Arc<std::sync::Mutex<Option<PresentOut>>>,
    /// Set as the thread ends, its presenter (and surface) dropped.
    ended: Arc<std::sync::atomic::AtomicBool>,
}

impl PresentThread {
    /// Starts a head's thread, paced by its swapchain: `make` its
    /// presenter, made there (a head made while another draws configures
    /// its surface and makes its part of the scene off the main thread,
    /// which must not wait on the device: a present on another thread can
    /// be holding it while it waits for the main thread's message loop).
    /// `ready` tells the main thread to make the next frame (one asked for
    /// at a time: see [`run`]).
    pub fn spawn(make: impl FnOnce() -> Presenter + Send + 'static, name: &str, ready: impl Fn() + Send + 'static) -> Self {
        Self::start(make, name, ready, true)
    }

    /// A head's thread with no device behind it ([`NoDevice`]): what the
    /// main thread puts in a head's place while its device is lost.
    pub fn stand_in(name: &str, ready: impl Fn() + Send + 'static) -> Self {
        Self::start(|| NoDevice, name, ready, false)
    }

    fn start<P: Head>(make: impl FnOnce() -> P + Send + 'static, name: &str, ready: impl Fn() + Send + 'static, draws: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let o = out.clone();
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let e = ended.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                rts_core_engine::engine::tracy::name_current();
                if draws {
                    super::prioritise_render_thread();
                }
                // (A lost device's presenter can panic as it is made or
                // let go too.) Any other panic has been logged as a crash:
                // with no thread to draw it the game would run on behind a
                // dead window (and a `--screenshot` run never end), so the
                // process ends.
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::guarded(|| run(make(), rx, o, ready))));
                e.store(true, Ordering::Release);
                if ran.is_err() {
                    tracing::error!(target: "graphics", "a present thread crashed: the game can't draw any more and exits");
                    super::exit_now(101);
                }
            })
            .expect("present thread");
        Self { tx, out, ended }
    }

    /// Ends the head: its thread stops after the frame it is drawing and
    /// drops its presenter, the surface with it. The flag is set once it
    /// has (a window's next surface can be made then).
    pub fn end(self) -> Arc<std::sync::atomic::AtomicBool> {
        self.ended.clone()
    }

    pub fn command(&self, c: Command) {
        let _ = self.tx.send(Message::Command(c));
    }

    pub fn frame(&self, f: Frame) {
        let _ = self.tx.send(Message::Frame(Box::new(f)));
    }

    /// The latest frame's output, if one finished since the last call.
    pub fn take_out(&self) -> Option<PresentOut> {
        self.out.lock().ok()?.take()
    }
}

impl Drop for Presenter {
    /// The head's part of the scene goes with it.
    fn drop(&mut self) {
        // (A lost device's scene goes whole: nothing is made on it for the
        // head that stays.)
        if super::lost_since(self.number) {
            // wgpu lets go of what a lost device's queue holds (the frames
            // it was given, the window's texture among them) only when the
            // device is polled or gone. Until then the window's swapchain
            // outlives its surface, and DX12 refuses the window another
            // ("Access is denied": one swapchain a window). So: the queue
            // first, then the surface, before the main thread is told this
            // head has ended (`PresentThread::end`).
            // (wgpu panics in the poll of a device its driver has lost:
            // nothing to say, the surface goes either way.)
            let _ = rts_core_engine::diagnostics::catch_panic(|| self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(LOST_QUEUE_WAIT) }));
            self.surface = None;
            return;
        }
        self.scene.scene.lock().remove_head(&self.device, self.head);
    }
}

/// The shortest a frame shown in the window may take: the Frametime option's
/// cap, which vsync overrides (the display paces frames; an engine choice),
/// and at least [`MOVIE_FRAME`] while a movie plays, vsync or not.
fn frame_floor(vsync: bool, min_frame: Duration, movie: bool) -> Duration {
    let cap = if vsync { Duration::ZERO } else { min_frame };
    if movie { cap.max(MOVIE_FRAME) } else { cap }
}

/// What the present thread waits for.
enum Got {
    Frame(Box<Frame>),
    Timeout,
    Closed,
}

/// The last frame's interface, drawn again when the main thread is late
/// (shared with the frame it came in, not copied).
#[derive(Default)]
struct Last {
    ui_items: Arc<Vec<rts_core_engine::ui::controls::DrawItem>>,
    ui_scale: f32,
    egui: Arc<Vec<egui::ClippedPrimitive>>,
    pixels_per_point: f32,
}

impl Last {
    fn keep(&mut self, f: &Frame) {
        self.ui_items = f.ui_items.clone();
        self.ui_scale = f.ui_scale;
        self.egui = f.egui.clone();
        self.pixels_per_point = f.pixels_per_point;
    }

    /// The last frame again, over the input the scene has.
    fn again(&self) -> Frame {
        Frame {
            at: Instant::now(),
            input: None,
            ui_items: self.ui_items.clone(),
            ui_scale: self.ui_scale.max(0.25),
            egui: self.egui.clone(),
            egui_textures: Default::default(),
            pixels_per_point: self.pixels_per_point.max(0.25),
            capture: None,
        }
    }
}

/// What [`run`] drives: the [`Presenter`] (a stand-in in the tests).
trait Head {
    /// The number of the device it draws with (0: none).
    fn device(&self) -> u64 {
        0
    }
    fn command(&mut self, c: Command);
    /// Draws the frame, calling `prepared` as it takes it.
    fn frame(&mut self, f: Frame, prepared: &mut dyn FnMut()) -> (PresentOut, Duration);
}

impl Head for Presenter {
    fn device(&self) -> u64 {
        self.number
    }
    fn command(&mut self, c: Command) {
        Presenter::command(self, c);
    }
    fn frame(&mut self, f: Frame, prepared: &mut dyn FnMut()) -> (PresentOut, Duration) {
        Presenter::frame(self, f, prepared)
    }
}

/// The present thread: each turn it asks the main thread for a frame,
/// takes it and draws it; a frame that doesn't come in time is the last
/// one's interface again.
///
/// The next frame is asked for as this one is taken (a frame drawn to the
/// window: an offscreen one's at the next turn, after its pause), so the
/// main thread makes it while this one is prepared, encoded and presented
/// (a frame's time is the slower thread's, not the two added). One frame
/// is asked for at a time: never another until the last one has come, so
/// at most one frame waits ahead of the one drawn, made after that one was
/// taken. (A frame drawn again while the main thread was late doesn't ask
/// for another: the main thread would make it straight after the late one,
/// and from then on every frame would be made a whole frame before it was
/// drawn.)
fn run<P: Head>(mut p: P, rx: Receiver<Message>, out: std::sync::Arc<std::sync::Mutex<Option<PresentOut>>>, ready: impl Fn()) {
    let mut last = Last::default();
    let number = p.device();
    // A frame is asked for and hasn't come.
    let mut asked = false;
    loop {
        if !asked {
            asked = true;
            ready();
        }
        let frame = match wait(&rx, &mut p) {
            Got::Frame(f) => {
                asked = false;
                last.keep(&f);
                *f
            }
            Got::Timeout => last.again(),
            Got::Closed => return,
        };
        let mut prepared = || {
            if !asked {
                asked = true;
                ready();
            }
        };
        // A device lost while the frame was being drawn can panic in wgpu
        // (a staging buffer that is no longer there): the frame is
        // dropped, and the frames after it draw nothing
        // (`Presenter::lost`). Any other panic is a crash, as before.
        let (o, delay) = rts_core_engine::diagnostics::catch_expected("the graphics device is lost", move || super::lost_since(number), || p.frame(frame, &mut prepared)).unwrap_or_else(|| (PresentOut::default(), LOST_FRAME));
        if let Ok(mut slot) = out.lock() {
            // (Results not yet taken are kept if this frame prepared none.)
            let kept = slot.take();
            let results = o.results.clone().or_else(|| kept.as_ref().and_then(|s| s.results.clone()));
            let captured = o.captured || kept.as_ref().is_some_and(|s| s.captured);
            // (Mesh bounds not yet taken are kept too: each comes once.)
            let mut mesh_bounds = kept.map(|s| s.mesh_bounds).unwrap_or_default();
            mesh_bounds.extend_from_slice(&o.mesh_bounds);
            *slot = Some(PresentOut { results, captured, mesh_bounds, ..o });
        }
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
}

/// The next frame, applying commands as they come; `Timeout` after
/// [`MAIN_WAIT`].
fn wait(rx: &Receiver<Message>, p: &mut impl Head) -> Got {
    let deadline = Instant::now() + MAIN_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // The time blocked, not the commands' (a span per message): ~0
        // when the frame was already queued (made while the last was
        // drawn).
        let got = {
            let _w = rts_core_engine::prof_span!("wait: main thread's frame");
            rx.recv_timeout(left)
        };
        match got {
            Ok(Message::Command(c)) => {
                let _s = rts_core_engine::prof_span!("present: command");
                p.command(c);
            }
            Ok(Message::Frame(f)) => return Got::Frame(f),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Got::Timeout,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Got::Closed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, PartialEq)]
    enum Ev {
        Ready,
        /// The main thread starts a frame, and has sent it.
        MainStart(u32),
        MainDone(u32),
        /// A frame's drawing, by its frame (`None`: the last one's again).
        DrawStart(Option<u32>),
        DrawEnd(Option<u32>),
    }

    /// How long the stand-in takes to draw a frame.
    const DRAW: Duration = Duration::from_millis(30);

    /// A [`Head`] that logs what it's given (frames by `hovered`; a frame
    /// drawn again has none) and takes [`DRAW`] to draw.
    struct Fake {
        log: Arc<Mutex<Vec<Ev>>>,
    }

    impl Head for Fake {
        fn command(&mut self, _: Command) {}
        fn frame(&mut self, f: Frame, prepared: &mut dyn FnMut()) -> (PresentOut, Duration) {
            let k = f.input.and_then(|i| i.hovered);
            self.log.lock().unwrap().push(Ev::DrawStart(k));
            prepared();
            std::thread::sleep(DRAW);
            self.log.lock().unwrap().push(Ev::DrawEnd(k));
            (PresentOut::default(), Duration::ZERO)
        }
    }

    fn input(k: u32) -> FrameInput {
        FrameInput { hovered: Some(k), ..Default::default() }
    }

    fn at(log: &[Ev], e: &Ev) -> usize {
        log.iter().position(|x| x == e).unwrap_or_else(|| panic!("no {e:?}: {log:?}"))
    }

    /// Moho's frames wait for its movie library's 60 Hz while a movie
    /// plays.
    #[test]
    fn frames_are_a_sixtieth_apart_while_a_movie_plays() {
        let sixtieth = Duration::from_secs(1) / 60;
        let ms = Duration::from_millis;
        assert_eq!(frame_floor(false, ms(10), true), sixtieth);
        assert_eq!(frame_floor(true, ms(10), true), sixtieth, "with vsync too");
        // A slower cap still holds, and without a movie nothing changes.
        assert_eq!(frame_floor(false, ms(20), true), ms(20));
        assert_eq!(frame_floor(false, ms(10), false), ms(10));
        assert_eq!(frame_floor(true, ms(10), false), Duration::ZERO);
    }

    /// The main thread makes the next frame while the present thread draws
    /// this one, and is never more than that one frame ahead, even after it
    /// was late with a frame (1 and 3: the last frame is drawn again
    /// meanwhile): every frame comes through once, in order.
    #[test]
    fn frames_overlap_one_ahead_after_a_late_frame() {
        const FRAMES: u32 = 6;
        // (Past the wait, which can start a drawing after the frame was sent.)
        let late_by = MAIN_WAIT + DRAW + Duration::from_millis(40);
        let log = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let (ask, asked) = std::sync::mpsc::channel();
        let head = Fake { log: log.clone() };
        let out = Arc::new(Mutex::new(None));
        let ready = {
            let log = log.clone();
            move || {
                log.lock().unwrap().push(Ev::Ready);
                let _ = ask.send(());
            }
        };
        let present = std::thread::spawn(move || run(head, rx, out, ready));
        for k in 0..FRAMES {
            asked.recv_timeout(Duration::from_secs(5)).expect("asked for a frame");
            log.lock().unwrap().push(Ev::MainStart(k));
            if k == 1 || k == 3 {
                std::thread::sleep(late_by);
            }
            let frame = Frame { at: Instant::now(), input: Some(input(k)), ui_items: Arc::default(), ui_scale: 1.0, egui: Arc::default(), egui_textures: Default::default(), pixels_per_point: 1.0, capture: None };
            tx.send(Message::Frame(Box::new(frame))).unwrap();
            log.lock().unwrap().push(Ev::MainDone(k));
        }
        // The last frame drawn, then the thread ends with the channel.
        asked.recv_timeout(Duration::from_secs(5)).expect("asked after the last frame");
        drop(tx);
        present.join().unwrap();
        let log = std::mem::take(&mut *log.lock().unwrap());

        // Never two frames asked for at once: the main thread is at most
        // one frame ahead of the frames taken.
        let mut out = 0i32;
        for e in &log {
            match e {
                Ev::Ready => out += 1,
                Ev::DrawStart(Some(_)) => out -= 1,
                _ => {}
            }
            assert!((0..=1).contains(&out), "{out} frames asked for at once: {log:?}");
        }
        // Each frame once, in order.
        let drawn: Vec<u32> = log.iter().filter_map(|e| if let Ev::DrawStart(Some(k)) = e { Some(*k) } else { None }).collect();
        assert_eq!(drawn, (0..FRAMES).collect::<Vec<_>>(), "{log:?}");
        // While the main thread was late the last frame was drawn again.
        for k in [1, 3] {
            let again = log[at(&log, &Ev::MainStart(k))..at(&log, &Ev::MainDone(k))].iter().filter(|e| **e == Ev::DrawStart(None)).count();
            assert!(again >= 1, "nothing drawn while frame {k} was late: {log:?}");
        }
        // The overlap: the main thread starts the next frame before this
        // one is drawn (not waiting for it to finish).
        for k in 0..FRAMES - 1 {
            assert!(at(&log, &Ev::MainStart(k + 1)) < at(&log, &Ev::DrawEnd(Some(k))), "frame {} waited for {k}'s drawing: {log:?}", k + 1);
        }
        // No lag: each frame is started only once the last one is taken.
        for k in 1..FRAMES {
            assert!(at(&log, &Ev::DrawStart(Some(k - 1))) < at(&log, &Ev::MainStart(k)), "frame {k} made before {} was taken: {log:?}", k - 1);
        }
    }
}
