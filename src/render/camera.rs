//! RTS camera: looks down at a point on the map from a zoom-dependent
//! height and tilt. Screen-up is map north (-z), screen-right is +x. The
//! look-at point rests where the view line meets the surface (terrain or
//! water), as moho's, so `SnapTo(position)` keeps `position` in the middle
//! of the view whatever its height.

use glam::{Mat4, Vec3};

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// Point on the map the camera looks at: moho's look-at point (+0x360),
    /// resting on the surface (terrain or water) along the view line each
    /// update ([`Camera::rest_on`]).
    pub target: Vec3,
    /// Moho's zoom: the width of ground across the view's longer side at
    /// the target (the eye backs off to fit it: [`Camera::eye_distance`]).
    pub zoom: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
    /// The view's width / height.
    pub aspect: f32,
    /// Tilt from horizontal at the nearest / farthest zoom, degrees (moho's
    /// `cam_NearPitch` / `cam_FarPitch`).
    pub near_pitch: f32,
    pub far_pitch: f32,
    /// Field of view across the view's longer side at the nearest /
    /// farthest zoom, degrees (`cam_NearFOV` / `cam_FarFOV`).
    pub near_fov: f32,
    pub far_fov: f32,
    /// Zoom per wheel notch (moho's `cam_ZoomAmount`, FAF's zoom-speed
    /// option /100): each notch scales the zoom by 2^-amount.
    pub zoom_amount: f32,
    /// How far past the whole-map view the camera may zoom out (moho's
    /// `cam_MaxZoomMult`; FAF's world views set 1.4 with `SetMaxZoomMult`).
    pub max_zoom_mult: f32,
    /// The zoom at which the whole map fills the view.
    fit_zoom: f32,
    /// Moho's LOD scale (`SetLODScale`, the console's `cam_SetLOD`):
    /// every `LODCutoff` is compared with view depth times this, so below 1
    /// detail reaches further. New cameras take `cam_DefaultLOD`.
    pub lod_scale: f32,
    /// Which way the camera faces, radians about the vertical (moho's
    /// heading, camera +0x34c): pi looks north (-z), the default.
    pub heading: f32,
    /// The pitch while the rotation is held (moho's +0x344).
    held_pitch: f32,
    /// The rotation is held (moho's +0x33d): heading and pitch are the
    /// player's (Space and the mouse, Insert / Delete, `HoldRotation`),
    /// not the zoom's.
    pub rotation_held: bool,
    /// Easing back to the zoom's pitch and the default heading (moho's
    /// +0x33e, set by `RevertRotation`).
    reverting: bool,
    /// A wheel zoom under way: `zoom` is easing to its goal.
    wheel: Option<WheelZoom>,
    /// The camera times its moves and spin on the game clock
    /// (`UseGameClock`, camera +0x3bc = 1: the cinematics' moves slow with
    /// the game and stop when it pauses), else the system clock
    /// (`UseSystemClock`, 0, the default).
    pub game_clock: bool,
    /// The game clock when the camera last read it (moho's +0x3c8): its
    /// moves advance by the game time since.
    pub game_clock_at: f64,
    /// Timed moves ease in and out (`EnableEaseInOut`, camera +0x3cc, on by
    /// default); off (`DisableEaseInOut`), a move goes at an even pace.
    pub ease: bool,
    /// `Spin(headingRate, zoomRate)` (camera mode 4, rates +0x374 / +0x378):
    /// turns per second about the vertical and zoom per second, until the
    /// camera is moved, reset or its rotation reverted.
    pub spin: Option<(f32, f32)>,
    /// The tangents of the last move made without easing (x, y, z, zoom,
    /// heading, pitch: that move's whole change; moho's +0x3f8..+0x424,
    /// zero from the constructor). Eased moves use them as they are, so
    /// after a `DisableEaseInOut` move later eased moves keep its pace
    /// (`probe_cam_clock`: `EnableEaseInOut` doesn't bring the easing back).
    pub move_tangents: [f32; 6],
}

/// A wheel zoom the camera is easing through (moho's target zoom, camera
/// +0x358, which the zoom the view uses, +0x354, chases each frame).
#[derive(Clone, Copy, Debug)]
struct WheelZoom {
    goal: f32,
    /// The zoom the ease last left. A zoom set since by anything else (a
    /// timed move, `SetZoom`, a restored view) ends the ease.
    at: f32,
    /// The window pixel the cursor is on (moho's +0x36c, set through
    /// vtable +0x78 at the wheel, 0x8764d3, and by each mouse move over the
    /// view after, 0x8766be): zooming in closes on the ground under it.
    cursor: Option<(f32, f32)>,
}

/// Moho's LOD plane (`GeomCamera3::LODBasis`, the view plane times the LOD
/// scale; MohoEngine.dll 0x1002dff0): what every level-of-detail cutoff
/// (meshes, decals, splats, emitters, beams, trails, resource icons) is
/// measured with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodPlane {
    pub eye: Vec3,
    /// The view direction (unit).
    pub forward: Vec3,
    pub scale: f32,
}

impl LodPlane {
    pub fn new(eye: Vec3, target: Vec3, scale: f32) -> Self {
        Self { eye, forward: (target - eye).normalize_or(Vec3::NEG_Y), scale }
    }

    /// `GeomCamera3::LODMetric` (0x1002df90): `p`'s depth along the view
    /// times `scale` ([`Camera::lod_factor`]: the LOD scale times the view's
    /// width per unit of depth).
    pub fn metric(&self, p: Vec3) -> f32 {
        self.forward.dot(p - self.eye) * self.scale
    }
}

/// Moho's camera defaults (SupremeCommander.exe .data 0xfb7e98..: the
/// console variables' initial values).
pub const NEAR_ZOOM: f32 = 5.0;
pub const NEAR_FOV: f32 = 65.0;
pub const FAR_FOV: f32 = 60.0;
pub const NEAR_PITCH: f32 = 40.0;
pub const FAR_PITCH: f32 = 89.9;
pub const ZOOM_AMOUNT: f32 = 0.4;
/// `cam_DefaultLOD`'s default (MohoEngine.dll .data 0x1089a0d0), the LOD
/// scale a new camera takes.
pub const DEFAULT_LOD: f32 = 1.0;
/// FAF's Level Of Detail option (`SC_CameraScaleLOD n`, Low / Medium /
/// High): the LOD scale by `n` (SupremeCommander.exe .data 0xfb8d4c, read
/// by the command at 0x912500, which then runs `cam_DefaultLOD` and
/// `cam_SetLOD WorldCamera` with it).
pub const SCALE_LOD: [f32; 3] = [1.2, 1.0, 0.9];
/// `cam_MaxZoomMult`'s default (MohoEngine.dll .data 0x10899280: 1.1, "Extra
/// zoom out buffer so we can see the borders of the map clearly").
pub const MAX_ZOOM_MULT: f32 = 1.1;
/// The heading a camera faces until rotated: north.
pub const DEFAULT_HEADING: f32 = std::f32::consts::PI;
/// `cam_SpinSpeed`'s default (SupremeCommander.exe .data 0xfb7ebc): degrees
/// the camera turns as the mouse crosses the view's width.
pub const SPIN_SPEED: f32 = 360.0;
/// `cam_MinSpinPitch`'s default (.data 0xfb7ecc, radians): a spin tilts
/// the camera no flatter than this.
pub const MIN_SPIN_PITCH: f32 = 0.1;
/// The steepest a spin tilts it (0x7ae32d: .rdata 0xea2b74, radians).
pub const MAX_SPIN_PITCH: f32 = 1.560_796_4;
/// `ren_BgLowerBound`'s default (.data 0xfb7964): Space and the mouse spin
/// the camera only zoomed in closer than this (unless `cam_Free`).
pub const SPIN_ZOOM_LIMIT: f32 = 125.0;
/// `ui_KeyboardRotateSpeed` ("How fast ins/del rotate camera", .data
/// 0xfb7970): pixels of mouse spin Insert / Delete give a frame, times
/// `ui_KeyboardRotateAccelerateMultiplier` (0xfb7974, 2) with Ctrl.
pub const KEYBOARD_ROTATE_SPEED: f32 = 10.0;
pub const KEYBOARD_ROTATE_ACCELERATE: f32 = 2.0;
/// How far a reverting camera turns back in a frame, radians (0x7b0fe2:
/// .rdata 0xe4cea4). Moho steps it each camera update, so it is taken as
/// a 60 Hz frame's here.
pub const REVERT_STEP: f32 = 0.1;
/// `cam_ZoomSpeedSmall` / `cam_ZoomSpeedLarge` ("How fast the camera
/// actually moves in response to a small / large zoom", .data 0xfb7eb0 /
/// 0xfb7eb4): a wheel zoom closes its gap at small + large x gap, in
/// doublings of the zoom a second.
pub const ZOOM_SPEED_SMALL: f32 = 0.5;
pub const ZOOM_SPEED_LARGE: f32 = 5.0;
/// `ui_KeyboardPanSpeed` ("How fast arrow keys pans camera", .data
/// 0xfb7968): pixels of ground the keys and the window's edges move the view
/// a frame (the world view's frame, 0x876d6f, with no frame time: taken as a
/// 60 Hz frame's here), times `ui_KeyboardPanAccelerateMultiplier` (0xfb796c)
/// with Ctrl. The defaults of the Pan Speed options.
pub const KEYBOARD_PAN_SPEED: f32 = 90.0;
pub const KEYBOARD_PAN_ACCELERATE: f32 = 4.0;

impl Camera {
    pub fn new(map_w: f32, map_h: f32) -> Self {
        let mut c = Self {
            target: Vec3::new(map_w / 2.0, 0.0, map_h / 2.0),
            zoom: 0.0,
            min_zoom: NEAR_ZOOM,
            max_zoom: 0.0,
            aspect: 16.0 / 9.0,
            near_pitch: NEAR_PITCH,
            far_pitch: FAR_PITCH,
            near_fov: NEAR_FOV,
            far_fov: FAR_FOV,
            zoom_amount: ZOOM_AMOUNT,
            max_zoom_mult: MAX_ZOOM_MULT,
            fit_zoom: 0.0,
            lod_scale: DEFAULT_LOD,
            heading: DEFAULT_HEADING,
            held_pitch: 0.0,
            rotation_held: false,
            reverting: false,
            wheel: None,
            game_clock: false,
            game_clock_at: 0.0,
            ease: true,
            spin: None,
            move_tangents: [0.0; 6],
        };
        c.fit_map(map_w, map_h);
        c.zoom = c.max_zoom;
        c
    }

    /// Farthest zoom: the map's width, or its height at the view's aspect,
    /// whichever is wider (moho's `GetMaxZoom`, SupremeCommander.exe
    /// 0x7ae8fb), times `max_zoom_mult` to see past the map's edges.
    pub fn fit_map(&mut self, map_w: f32, map_h: f32) {
        self.fit_zoom = map_w.max(map_h * self.aspect);
        self.max_zoom = (self.fit_zoom * self.max_zoom_mult).max(self.min_zoom + 1.0);
    }

    /// `SetMaxZoomMult`: the farthest zoom becomes the whole-map view times
    /// `mult` (the camera keeps its zoom where it still can).
    pub fn set_max_zoom_mult(&mut self, mult: f32) {
        self.max_zoom_mult = mult.max(0.1);
        self.max_zoom = (self.fit_zoom * self.max_zoom_mult).max(self.min_zoom + 1.0);
        self.zoom = self.zoom.min(self.max_zoom);
    }

    /// Where the zoom sits between nearest and farthest, on a log scale
    /// (moho interpolates pitch and field of view this way:
    /// SupremeCommander.exe 0x7b0ae0 / 0x7b0f00).
    fn zoom_fraction(&self) -> f32 {
        let (lo, hi) = (self.min_zoom.ln(), self.max_zoom.ln());
        ((self.zoom.clamp(self.min_zoom, self.max_zoom).ln() - lo) / (hi - lo).max(1e-6)).clamp(0.0, 1.0)
    }

    /// Tilt from horizontal: `cam_NearPitch` fully zoomed in to
    /// `cam_FarPitch` (straight down) fully out.
    pub fn pitch(&self) -> f32 {
        if self.rotation_held { self.held_pitch } else { self.zoom_pitch() }
    }

    /// The pitch the zoom gives (with the rotation not held).
    fn zoom_pitch(&self) -> f32 {
        (self.near_pitch + (self.far_pitch.min(89.9) - self.near_pitch) * self.zoom_fraction()).to_radians()
    }

    /// Field of view across the view's longer side, `cam_NearFOV` in to
    /// `cam_FarFOV` out.
    pub fn fov(&self) -> f32 {
        (self.near_fov + (self.far_fov - self.near_fov) * self.zoom_fraction()).to_radians()
    }

    /// The tangents of half the horizontal and vertical fields of view.
    /// Moho's projection (SupremeCommander.exe 0x4f68d0) puts the field of
    /// view on the longer side, so widening a window keeps the ground's
    /// width and shows less of its depth.
    pub fn half_tangents(&self) -> (f32, f32) {
        let t = (self.fov() * 0.5).tan();
        let a = self.aspect.max(1e-3);
        if a >= 1.0 { (t, t / a) } else { (t * a, t) }
    }

    /// How far the eye sits from the target: far enough for `zoom` to span
    /// the longer side (moho: zoom x 0.5 / tan(fov / 2), 0x7b18c0).
    pub fn eye_distance(&self) -> f32 {
        self.zoom * 0.5 / (self.fov() * 0.5).tan()
    }

    /// The view direction (unit): `heading` about the vertical, `pitch`
    /// down from level (moho 0x7b0a00).
    pub fn forward(&self) -> Vec3 {
        let (p, h) = (self.pitch(), self.heading);
        Vec3::new(h.sin() * p.cos(), -p.sin(), h.cos() * p.cos())
    }

    pub fn eye(&self) -> Vec3 {
        self.target - self.forward() * self.eye_distance()
    }

    /// Moves the look-at point along the view line through it to where that
    /// line meets the surface (`surface`: the terrain, or the water where
    /// that is higher), coming from the sky: moho ends every camera update
    /// with this (SupremeCommander.exe 0x7b0a00, from 0x7b02d0 and the
    /// update's exits 0x7b0ea4 / 0x7b0ed1 / 0x7b111a): a line through the
    /// look-at point (+0x360) along the view direction, t from -inf to +inf
    /// (.bss 0x111ed60 / 0x111ed5c), cast against the map (0x57e690: the
    /// terrain, then the water plane at its elevation where that is higher);
    /// a hit becomes the look-at point. So `SnapTo(position)` keeps
    /// `position` itself (whatever its height) in the middle of the view and
    /// the eye on its line: real FAF `probe_gfx_campos`, every asked point
    /// projects to the view's centre and the focus is on the surface along
    /// the line (asked (420, 18.5, 870) at pitch 0.3 over water at 17.5:
    /// focus (420, 17.5, 866.77); asked at y 0, under the ground: the line
    /// back up to (420, 18.65, 930.29)). `top` is at least the highest
    /// ground; a line that never comes down onto it leaves the point alone.
    pub fn rest_on(&mut self, surface: impl Fn(f32, f32) -> f32, top: f32) {
        let (o, d) = (self.target, self.forward());
        let reach = self.eye_distance() * 6.0 + 1000.0;
        let above = |t: f32| {
            let p = o + d * t;
            p.y > surface(p.x, p.z)
        };
        // Start where the line is over all the ground (or as far back as it
        // reaches, for a level one).
        let start = if d.y < -1e-4 { ((top - o.y) / d.y).clamp(-reach, reach) } else { -reach };
        if !above(start) {
            return;
        }
        const STEP: f32 = 0.5;
        let mut t = start;
        while above(t) {
            t += STEP;
            if t > reach {
                return;
            }
        }
        let (mut lo, mut hi) = (t - STEP, t);
        for _ in 0..20 {
            let mid = 0.5 * (lo + hi);
            if above(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let p = o + d * hi;
        self.target = Vec3::new(p.x, surface(p.x, p.z), p.z);
    }

    /// Spins the camera by a mouse move of `dx`, `dy` pixels over a view
    /// `width` pixels wide (moho's `CameraImpl` vtable +0x6c,
    /// SupremeCommander.exe 0x7ae270): the heading turns `cam_SpinSpeed`
    /// degrees across the width, wrapped to +-pi; the pitch by as much,
    /// between `cam_MinSpinPitch` and nearly straight down. The rotation is
    /// held from then on.
    pub fn spin(&mut self, dx: f32, dy: f32, width: f32) {
        let per_pixel = (SPIN_SPEED / width.max(1.0)).to_radians();
        let pitch = self.pitch();
        let mut heading = (self.heading - dx * per_pixel) % std::f32::consts::TAU;
        if heading < -std::f32::consts::PI {
            heading += std::f32::consts::TAU;
        } else if heading > std::f32::consts::PI {
            heading -= std::f32::consts::TAU;
        }
        self.heading = heading;
        self.held_pitch = (pitch + dy * per_pixel).clamp(MIN_SPIN_PITCH, MAX_SPIN_PITCH);
        self.rotation_held = true;
        self.reverting = false;
    }

    /// `HoldRotation` (0x7ae370): the camera keeps its heading and pitch as
    /// it zooms.
    pub fn hold_rotation(&mut self) {
        if !self.rotation_held {
            self.held_pitch = self.pitch();
        }
        self.rotation_held = true;
        self.reverting = false;
    }

    /// `RevertRotation` (vtable +0x74, 0x7ae3d0): a held rotation eases
    /// back to the zoom's pitch and the default heading.
    pub fn revert_rotation(&mut self) {
        self.spin = None;
        self.heading = nearest_heading(0.0, self.heading);
        if self.rotation_held {
            self.reverting = true;
        }
    }

    /// `SnapTo` / `MoveTo`'s orientation (the camera's vtable +0x38,
    /// SupremeCommander.exe 0x7b02d0, with no time): the heading (radians,
    /// pi faces north, wrapped to +-pi: 0x7afe30) and pitch (radians down
    /// from level, as given) are held from now on, as `HoldRotation` holds
    /// them, until `RevertRotation` or a reset.
    pub fn set_rotation(&mut self, heading: f32, pitch: f32) {
        self.heading = nearest_heading(0.0, heading);
        self.held_pitch = pitch;
        self.rotation_held = true;
        self.reverting = false;
    }

    /// Drops any rotation at once (a reset view).
    pub fn clear_rotation(&mut self) {
        self.spin = None;
        (self.heading, self.rotation_held, self.reverting) = (DEFAULT_HEADING, false, false);
    }

    /// `Spin` (SupremeCommander.exe 0x7b4ea0 sets it; the camera update
    /// 0x7b070e turns it): the heading turns `heading_rate` turns a second
    /// and the zoom moves `zoom_rate` a second, held as `HoldRotation`
    /// holds it, `dt` seconds on the camera's clock.
    pub fn start_spin(&mut self, heading_rate: f32, zoom_rate: f32) {
        self.hold_rotation();
        self.spin = Some((heading_rate, zoom_rate));
    }

    /// Advances a spin by `dt` seconds (of the camera's clock).
    pub fn step_spin(&mut self, dt: f32) {
        let Some((heading_rate, zoom_rate)) = self.spin else { return };
        // Moho's heading runs on unwrapped (`probe_cam_clock`: 3.14 to 6.29
        // over a turn); a revert wraps it first.
        self.heading += heading_rate * dt * std::f32::consts::TAU;
        self.zoom = (self.zoom + zoom_rate * dt).clamp(self.min_zoom, self.max_zoom);
    }

    /// Eases a reverting camera back by `dt` seconds (moho's camera update,
    /// 0x7b0f7b): the pitch toward the zoom's and the heading toward the
    /// nearer of +-pi, each at most [`REVERT_STEP`] a frame; within a step
    /// of both, it lets go of the rotation.
    pub fn step_revert(&mut self, dt: f32) {
        if !self.reverting {
            return;
        }
        let step = REVERT_STEP * dt * 60.0;
        let goal = self.zoom_pitch();
        self.held_pitch = goal.clamp(self.held_pitch - step, self.held_pitch + step);
        let home = if self.heading > 0.0 { std::f32::consts::PI } else { -std::f32::consts::PI };
        self.heading = home.clamp(self.heading - step, self.heading + step);
        if (self.heading - home).abs() < step && (self.held_pitch - goal).abs() < step {
            self.clear_rotation();
        }
    }

    pub fn lod_plane(&self) -> LodPlane {
        LodPlane::new(self.eye(), self.target, self.lod_factor())
    }

    /// What view depth is multiplied by to give moho's LOD metric: the LOD
    /// scale times the view's width at unit depth, `2 tan(fov_x / 2)`. So
    /// the metric is the width of ground the view spans at that depth (at
    /// the look-at point, the zoom), not the depth itself.
    /// `GeomCamera3::Init` (MohoEngine.dll 0x1006d550, the basis at
    /// 0x1006df38..0x1006e014) unprojects NDC (-1, 0) and (1, 0) at the
    /// near and far planes through the inverse projection, takes the two
    /// widths, and builds the LOD basis as `slope * view z + (near width -
    /// near z * slope)` with `slope = (far width - near width) / (far z -
    /// near z)`: for a centred frustum, `2 tan(fov_x / 2) * z`. `SetLODScale`
    /// (0x1006e030) multiplies the basis by the scale.
    pub fn lod_factor(&self) -> f32 {
        self.lod_scale * 2.0 * self.half_tangents().0
    }

    pub fn view_proj(&self) -> Mat4 {
        let view = glam::camera::rh::view::look_at_mat4(self.eye(), self.target, Vec3::Y);
        let d = self.eye_distance();
        let near = (d * 0.01).max(0.5);
        // Tilted toward the horizon the ground reaches far off: moho's far
        // plane is the eye distance + 17000 (0x7b1925).
        let far = if self.rotation_held { d + 17000.0 } else { d * 4.0 + 500.0 };
        // wgpu clip space: depth 0..1, y up (DirectX convention).
        let (tw, th) = self.half_tangents();
        let range = far / (near - far);
        let proj = Mat4::from_cols(
            glam::Vec4::new(1.0 / tw, 0.0, 0.0, 0.0),
            glam::Vec4::new(0.0, 1.0 / th, 0.0, 0.0),
            glam::Vec4::new(0.0, 0.0, range, -1.0),
            glam::Vec4::new(0.0, 0.0, range * near, 0.0),
        );
        proj * view
    }

    /// Screen-right and screen-down along the ground (unit, level): east
    /// and south at the default heading.
    pub fn ground_axes(&self) -> (Vec3, Vec3) {
        let (sin, cos) = self.heading.sin_cos();
        (Vec3::new(-cos, 0.0, sin), Vec3::new(-sin, 0.0, -cos))
    }

    /// Pan by screen-space amounts (fractions of the view's longer side),
    /// scaled by zoom, along the ground as the camera faces.
    pub fn pan(&mut self, right: f32, down: f32) {
        let (r, d) = self.ground_axes();
        self.target += (r * right + d * down) * self.zoom;
    }

    /// The zoom the camera is heading for: a wheel zoom's goal while one is
    /// under way, else its zoom.
    pub fn zoom_goal(&self) -> f32 {
        self.wheel.filter(|w| w.at == self.zoom).map_or(self.zoom, |w| w.goal)
    }

    /// Zoom by wheel steps (positive = in) with the cursor on window pixel
    /// `cursor`: the zoom's goal scales by 2^(-cam_ZoomAmount * steps)
    /// (moho: target zoom +0x358 *= exp(amount * wheel * -ln 2), clamped,
    /// SupremeCommander.exe 0x7af7f0) and [`Camera::step_zoom`] eases the
    /// zoom to it.
    pub fn zoom(&mut self, steps: f32, cursor: Option<(f32, f32)>) {
        let goal = (self.zoom_goal() * (-self.zoom_amount * steps).exp2()).clamp(self.min_zoom, self.max_zoom);
        self.wheel = Some(WheelZoom { goal, at: self.zoom, cursor });
    }

    /// The cursor moved to window pixel `cursor` over this camera's view: a
    /// wheel zoom under way closes on the ground under it there from now
    /// on (moho's world view hands the camera every mouse move, 0x8766be).
    pub fn zoom_cursor(&mut self, cursor: (f32, f32)) {
        if let Some(w) = self.wheel.as_mut().filter(|w| w.cursor.is_some()) {
            w.cursor = Some(cursor);
        }
    }

    /// Eases a wheel zoom by `dt` seconds (moho's camera update, 0x7b0b80):
    /// with the gap to the goal in doublings (log2), the zoom closes
    /// (`cam_ZoomSpeedSmall` + `cam_ZoomSpeedLarge` x gap) x dt of it, so a
    /// notch takes about a third of a second and a long spin not much
    /// longer (FAF probe `probe_camzoom`: 0.50 and 5.00 fitted, the settle
    /// times to the frame). Gives the cursor's pixel when the zoom closed in: the
    /// ground under it is to stay under it (moho moves the look-at point
    /// toward that ground by new / old zoom, 0x7b0ca1..0x7b0da3; zooming
    /// out leaves the look-at point alone).
    pub fn step_zoom(&mut self, dt: f32) -> Option<(f32, f32)> {
        let w = self.wheel.take().filter(|w| w.at == self.zoom)?;
        let (from, to) = (self.zoom.max(1e-3).log2(), w.goal.max(1e-3).log2());
        let gap = to - from;
        let step = (gap.abs() * ZOOM_SPEED_LARGE + ZOOM_SPEED_SMALL) * dt;
        let old = self.zoom;
        if step >= gap.abs() {
            self.zoom = w.goal;
        } else {
            self.zoom = (from + step.copysign(gap)).exp2().clamp(self.min_zoom, self.max_zoom);
            self.wheel = Some(WheelZoom { at: self.zoom, ..w });
        }
        w.cursor.filter(|_| self.zoom < old)
    }

    /// Keeps the target over the area `[x0, z0, x1, z1]` (the map, or a
    /// campaign's playable area), nearer its middle the further out the
    /// zoom (moho 0x7b08b0): it stays the zoom's share of the farthest zoom
    /// times half the area's size from each edge, so fully zoomed out the
    /// view is centred on the area and fully in it reaches the edges. `free`
    /// (`cam_Free`, which skips moho's clamp) only keeps it on the area.
    pub fn clamp_to(&mut self, [x0, z0, x1, z1]: [f32; 4], free: bool) {
        let share = if free { 0.0 } else { (self.zoom / self.max_zoom.max(1e-3)).clamp(0.0, 1.0) * 0.5 };
        let (mx, mz) = ((x1 - x0) * share, (z1 - z0) * share);
        self.target.x = self.target.x.clamp(x0 + mx, x1 - mx);
        self.target.z = self.target.z.clamp(z0 + mz, z1 - mz);
    }

    /// World position -> screen pixels (`None` if behind the camera).
    pub fn project(&self, p: Vec3, screen: [f32; 2]) -> Option<[f32; 2]> {
        Projector { view_proj: self.view_proj(), size: screen, origin: [0.0; 2] }.project(p)
    }
}

/// A camera's projection made once, for projecting many points (the
/// strategic icons): `Camera::project` builds its matrices per call.
#[derive(Clone, Copy, Debug)]
pub struct Projector {
    view_proj: Mat4,
    size: [f32; 2],
    origin: [f32; 2],
}

impl Projector {
    /// World position -> pixels (`None` if behind the camera).
    #[inline]
    pub fn project(&self, p: Vec3) -> Option<[f32; 2]> {
        let clip = self.view_proj * p.extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some([(ndc.x * 0.5 + 0.5) * self.size[0] + self.origin[0], (0.5 - ndc.y * 0.5) * self.size[1] + self.origin[1]])
    }
}

/// The main world view's camera (moho's `WorldCamera`): the one the
/// interface's camera commands, the minimap and sounds follow.
pub const MAIN: &str = "WorldCamera";

/// The world's cameras by name, in the order they were made: `WorldCamera`,
/// FAF's split view's `WorldCamera2`, a second head's `CameraHead2`. Names
/// match without case (moho's console finds `worldcamera` too).
#[derive(Clone, Default)]
pub struct Cameras(Vec<(String, Camera)>);

impl Cameras {
    pub fn main(&self) -> Option<&Camera> {
        self.get(MAIN)
    }

    pub fn main_mut(&mut self) -> Option<&mut Camera> {
        self.get_mut(MAIN)
    }

    pub fn get(&self, name: &str) -> Option<&Camera> {
        self.0.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, c)| c)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Camera> {
        self.0.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, c)| c)
    }

    /// Adds `camera` as `name` (replacing one of that name).
    pub fn insert(&mut self, name: &str, camera: Camera) {
        match self.get_mut(name) {
            Some(c) => *c = camera,
            None => self.0.push((name.to_owned(), camera)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Camera)> {
        self.0.iter().map(|(n, c)| (n.as_str(), c))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut Camera)> {
        self.0.iter_mut().map(|(n, c)| (n.as_str(), c))
    }
}

/// A world view this frame: the camera it shows and the part of the window
/// it fills (physical pixels, whole: left, top, right, bottom). FAF's split
/// view is two side by side; without an interface, one fills the window.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub camera: String,
    pub rect: [f32; 4],
    /// Its interface world shapes this frame (`OnRenderWorld`).
    pub shapes: Option<std::sync::Arc<rts_core_engine::engine::api::debug_draw::DebugDraw>>,
}

impl View {
    /// The main camera over the whole `w` x `h` window.
    pub fn full(w: f32, h: f32) -> Self {
        Self { camera: MAIN.to_owned(), rect: [0.0, 0.0, w, h], shapes: None }
    }

    pub fn size(&self) -> [f32; 2] {
        [self.rect[2] - self.rect[0], self.rect[3] - self.rect[1]]
    }

    pub fn aspect(&self) -> f32 {
        let [w, h] = self.size();
        w.max(1.0) / h.max(1.0)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && y >= self.rect[1] && x < self.rect[2] && y < self.rect[3]
    }

    /// Window pixel (x, y) in the view's own pixels.
    pub fn local(&self, x: f32, y: f32) -> [f32; 2] {
        [x - self.rect[0], y - self.rect[1]]
    }

    /// World position -> window pixels through `cam` (`None` if behind it).
    pub fn project(&self, cam: &Camera, p: Vec3) -> Option<[f32; 2]> {
        cam.project(p, self.size()).map(|[x, y]| [x + self.rect[0], y + self.rect[1]])
    }

    /// `project` through `cam` for many points, its matrices made once.
    pub fn projector(&self, cam: &Camera) -> Projector {
        Projector { view_proj: cam.view_proj(), size: self.size(), origin: [self.rect[0], self.rect[1]] }
    }

    /// Draws `pass` into this view only.
    pub fn bind(&self, pass: &mut wgpu::RenderPass<'_>) {
        let [l, t, r, b] = self.rect;
        pass.set_viewport(l, t, r - l, b - t, 0.0, 1.0);
        pass.set_scissor_rect(l as u32, t as u32, (r - l) as u32, (b - t) as u32);
    }
}

/// A timed camera move (FAF's `UIZoomTo(units, seconds)`, `MoveTo`,
/// `heading` as moho aims a camera's heading from `from` (0x7afe30): wrapped
/// to +-pi, then a turn the other way round if that is shorter, so a timed
/// move takes the short way.
fn nearest_heading(from: f32, heading: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let mut h = heading % TAU;
    if h < -PI {
        h += TAU;
    } else if h > PI {
        h -= TAU;
    }
    if (h - from).abs() > PI {
        if h >= from { h - TAU } else { h + TAU }
    } else {
        h
    }
}

/// `SetZoom(zoom, seconds)`: the game's opening zoom to the ACU): the look-at
/// point and zoom ease from where the camera was to the target. The zoom
/// moves evenly in log zoom, so a fly-in from the whole map slows as it
/// closes in rather than rushing the last part.
#[derive(Clone, Copy, Debug)]
pub struct CameraMove {
    /// Look-at point and zoom: (x, y, z, zoom).
    from: (f32, f32, f32, f32),
    to: (f32, f32, f32, f32),
    /// `MoveTo`'s orientation: (heading, pitch) from and to.
    rotation: Option<((f32, f32), (f32, f32))>,
    seconds: f32,
    elapsed: f32,
    /// Eased in and out, as the camera was set when the move began
    /// ([`Camera::ease`]; moho sets the move's curve up then, 0x7afed0).
    ease: bool,
    /// The curve's tangents (x, y, z, zoom, heading, pitch): not eased, the
    /// whole change (a straight pace); eased, the camera's
    /// [`Camera::move_tangents`] as they were (zero: smoothstep).
    tangents: [f32; 6],
}

impl CameraMove {
    /// From `cam`'s current view to look at `at` at `zoom` (the whole
    /// point, as moho's goal +0x380..+0x388: the camera update then rests
    /// it on the surface, [`Camera::rest_on`]).
    pub fn new(cam: &Camera, at: Vec3, zoom: f32, seconds: f32) -> Self {
        let tangents = if cam.ease { cam.move_tangents } else { [at.x - cam.target.x, at.y - cam.target.y, at.z - cam.target.z, zoom - cam.zoom, 0.0, 0.0] };
        Self { from: (cam.target.x, cam.target.y, cam.target.z, cam.zoom), to: (at.x, at.y, at.z, zoom), rotation: None, seconds, elapsed: 0.0, ease: cam.ease, tangents }
    }

    /// The move also turns the camera to `heading` and `pitch` (`MoveTo`'s
    /// orientation, 0x7b02d0 -> 0x7aea50 / 0x7afed0): from its heading and
    /// pitch now, the heading the short way round, along the move's own
    /// easing (moho's camera update 0x7b13c4..0x7b14ce: a Hermite curve
    /// whose tangents are the whole turn, so straight along the eased
    /// time). The rotation is held all the way and after.
    pub fn with_rotation(mut self, cam: &Camera, heading: f32, pitch: f32) -> Self {
        let ((h0, p0), (h1, p1)) = ((cam.heading, cam.pitch()), (nearest_heading(cam.heading, heading), pitch));
        self.rotation = Some(((h0, p0), (h1, p1)));
        if !self.ease {
            (self.tangents[4], self.tangents[5]) = (h1 - h0, p1 - p0);
        }
        self
    }

    /// A move made without easing leaves its tangents on the camera for
    /// the eased moves after it (moho writes them only then, 0x7afed0).
    pub fn keep_tangents(&self, cam: &mut Camera) {
        if !self.ease {
            cam.move_tangents = self.tangents;
        }
    }

    /// The move heads for `at` instead (a followed unit moved).
    pub fn retarget(&mut self, at: Vec3) {
        (self.to.0, self.to.1, self.to.2) = (at.x, at.y, at.z);
    }

    /// Advances the move by `dt` and places `cam`. True once it has arrived.
    pub fn step(&mut self, cam: &mut Camera, dt: f32) -> bool {
        self.elapsed += dt;
        let t = (self.elapsed / self.seconds.max(1e-6)).clamp(0.0, 1.0);
        // Moho's move is a Hermite curve (0x7afed0 sets it up, the camera
        // update 0x7b1607 runs it) whose tangents are both `tangents`: zero
        // (eased, the default) is a smoothstep, the whole change (not eased)
        // a straight pace (`probe_cam_clock`).
        let (h01, h1x) = (t * t * (3.0 - 2.0 * t), t * (1.0 - t) * (1.0 - t) - t * t * (1.0 - t));
        let curve = |a: f32, b: f32, m: f32| a + (b - a) * h01 + m * h1x;
        let (x0, y0, z0, zoom0) = self.from;
        let (x1, y1, z1, zoom1) = self.to;
        let m = self.tangents;
        if let Some(((h0, p0), (h1, p1))) = self.rotation {
            (cam.heading, cam.held_pitch) = if t >= 1.0 { (h1, p1) } else { (curve(h0, h1, m[4]), curve(p0, p1, m[5])) };
            (cam.rotation_held, cam.reverting) = (true, false);
        }
        if t >= 1.0 {
            (cam.target, cam.zoom) = (Vec3::new(x1, y1, z1), zoom1);
            return true;
        }
        cam.target.x = curve(x0, x1, m[0]);
        cam.target.y = curve(y0, y1, m[1]);
        cam.target.z = curve(z0, z1, m[2]);
        // With no zoom tangent the zoom eases evenly in log zoom, so a
        // fly-in from the whole map slows as it closes in.
        cam.zoom = if m[3] == 0.0 { zoom0 * (zoom1 / zoom0.max(1e-3)).powf(h01) } else { curve(zoom0, zoom1, m[3]).max(1e-3) };
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moho's LOD metric: view depth times the view's width per unit of
    /// depth times the LOD scale, so at the target (the eye distance deep,
    /// whatever the pitch) it is the zoom: the ground the view spans there.
    #[test]
    fn lod_metric_is_the_view_width_at_the_depth() {
        let mut c = Camera::new(1024.0, 1024.0);
        c.zoom = 230.0;
        assert!((c.lod_plane().metric(c.target) - 230.0).abs() < 1e-2);
        // Beside the target, off the view's axis: the same depth, unlike
        // the distance to the eye.
        let side = c.target + Vec3::X * 150.0;
        assert!((c.lod_plane().metric(side) - 230.0).abs() < 1e-2);
        assert!(c.eye().distance(side) > c.eye_distance() + 40.0);
        // Deeper by `k`: the width there.
        let deeper = c.target + c.forward() * 50.0;
        assert!((c.lod_plane().metric(deeper) - 230.0 * (1.0 + 50.0 / c.eye_distance())).abs() < 1e-2);
        c.lod_scale = SCALE_LOD[2];
        assert!((c.lod_plane().metric(c.target) - 230.0 * 0.9).abs() < 1e-2);
    }

    /// Ground across the view at the target, in world units: (width, height)
    /// through the screen's middle row and column.
    fn ground_span(c: &Camera) -> (f32, f32) {
        let vp = c.view_proj();
        let inv = vp.inverse();
        let ground = |ndc: glam::Vec2| {
            let near = inv.project_point3(ndc.extend(0.0));
            let far = inv.project_point3(ndc.extend(1.0));
            let d = far - near;
            near + d * ((c.target.y - near.y) / d.y)
        };
        let w = ground(glam::Vec2::new(1.0, 0.0)).distance(ground(glam::Vec2::new(-1.0, 0.0)));
        let h = ground(glam::Vec2::new(0.0, 1.0)).distance(ground(glam::Vec2::new(0.0, -1.0)));
        (w, h)
    }

    /// Moho's projection (0x4f68d0) puts the field of view on the longer
    /// side, and the zoom is the ground across it: looking straight down,
    /// a wide view shows `zoom` across and `zoom / aspect` up; widening the
    /// window keeps the width and loses height. A tall view is the other
    /// way round.
    #[test]
    fn zoom_spans_the_longer_side() {
        for aspect in [4.0 / 3.0, 16.0 / 9.0, 1574.0 / 595.0, 9.0 / 16.0] {
            let mut c = Camera::new(1024.0, 1024.0);
            c.aspect = aspect;
            c.fit_map(1024.0, 1024.0);
            c.zoom = c.max_zoom;
            assert!((c.pitch().to_degrees() - 89.9).abs() < 0.01);
            let (w, h) = ground_span(&c);
            let long = w.max(h);
            assert!((long - c.zoom).abs() < c.zoom * 2e-3, "aspect {aspect}: longer side {long} vs zoom {}", c.zoom);
            assert!((w / h - aspect).abs() < 1e-2, "aspect {aspect}: ground {w} x {h} not stretched");
            let (tw, th) = c.half_tangents();
            let fov = if aspect >= 1.0 { tw } else { th };
            assert!((fov - (c.fov() * 0.5).tan()).abs() < 1e-6, "aspect {aspect}: field of view on the longer side");
        }
    }

    /// The default camera faces north, down at the zoom's pitch.
    #[test]
    fn default_heading_faces_north() {
        let c = Camera::new(512.0, 512.0);
        let f = c.forward();
        assert!(f.x.abs() < 1e-5 && f.z < 0.0 && f.y < 0.0, "{f}");
        let (right, down) = c.ground_axes();
        assert!((right - Vec3::X).length() < 1e-5 && (down - Vec3::Z).length() < 1e-5);
    }

    /// Moho's mouse spin (0x7ae270): `cam_SpinSpeed` (360) degrees across
    /// the view's width, the heading wrapped to +-pi; the pitch by as much,
    /// between `cam_MinSpinPitch` and nearly straight down; panning turns
    /// with the camera.
    #[test]
    fn spin_turns_by_the_mouse_across_the_view() {
        let mut c = Camera::new(512.0, 512.0);
        c.zoom = 60.0;
        let pitch = c.pitch();
        // A quarter of the width: a quarter turn.
        c.spin(250.0, 0.0, 1000.0);
        assert!(c.rotation_held);
        assert!((c.heading - std::f32::consts::FRAC_PI_2).abs() < 1e-4, "{}", c.heading);
        assert!((c.pitch() - pitch).abs() < 1e-6);
        // Facing east now: screen-right is south.
        let (right, _) = c.ground_axes();
        assert!((right - Vec3::Z).length() < 1e-4, "{right}");
        let at = c.target;
        c.pan(0.5, 0.0);
        assert!((c.target - at - Vec3::Z * 30.0).length() < 1e-3);
        // Three more quarters: back round, wrapped.
        c.spin(750.0, 0.0, 1000.0);
        assert!((c.heading.abs() - std::f32::consts::PI).abs() < 1e-4, "{}", c.heading);
        // Down the screen tilts it toward straight down, up toward level,
        // within the limits.
        c.spin(0.0, 10_000.0, 1000.0);
        assert!((c.pitch() - MAX_SPIN_PITCH).abs() < 1e-6);
        c.spin(0.0, -10_000.0, 1000.0);
        assert!((c.pitch() - MIN_SPIN_PITCH).abs() < 1e-6);
        // Held, zooming leaves the pitch alone.
        c.zoom = 30.0;
        assert!((c.pitch() - MIN_SPIN_PITCH).abs() < 1e-6);
    }

    /// `RevertRotation` eases back at most 0.1 radians a (60 Hz) frame in
    /// heading and pitch (0x7b0f7b), then lets go of the rotation.
    #[test]
    fn revert_eases_back_to_the_usual_view() {
        let mut c = Camera::new(512.0, 512.0);
        c.zoom = 60.0;
        let (pitch, eye) = (c.pitch(), c.eye());
        c.spin(100.0, -50.0, 1000.0);
        let turned = std::f32::consts::PI - c.heading;
        c.revert_rotation();
        c.step_revert(1.0 / 60.0);
        assert!(c.rotation_held, "one frame turns it back a step");
        assert!((std::f32::consts::PI - c.heading - (turned - REVERT_STEP)).abs() < 1e-4);
        let mut frames = 1;
        while c.rotation_held {
            c.step_revert(1.0 / 60.0);
            frames += 1;
            assert!(frames < 100);
        }
        // It snaps home once less than a step is left.
        assert_eq!(frames, (turned / REVERT_STEP) as i32);
        assert!((c.pitch() - pitch).abs() < 1e-6 && (c.eye() - eye).length() < 1e-3);
        // Not held: nothing to revert.
        c.revert_rotation();
        c.step_revert(1.0 / 60.0);
        assert!(!c.rotation_held && c.heading == DEFAULT_HEADING);
    }

    /// `HoldRotation` keeps the pitch the zoom gave as the camera zooms.
    #[test]
    fn hold_rotation_keeps_the_pitch() {
        let mut c = Camera::new(512.0, 512.0);
        c.zoom = 60.0;
        let pitch = c.pitch();
        c.hold_rotation();
        c.zoom = 400.0;
        assert!((c.pitch() - pitch).abs() < 1e-6);
        c.clear_rotation();
        assert!(c.pitch() > pitch + 0.1, "the zoom's pitch again");
    }

    /// `SnapTo`'s orientation is held as the camera zooms, its heading
    /// wrapped to +-pi (0x7b02d0, 0x7afe30), until `RevertRotation` eases it
    /// home.
    #[test]
    fn snap_rotation_is_held_until_reverted() {
        use std::f32::consts::{FRAC_PI_2, PI};
        let mut c = Camera::new(512.0, 512.0);
        c.zoom = 30.0;
        c.set_rotation(FRAC_PI_2 + 2.0 * PI, 0.2);
        assert!(c.rotation_held);
        assert!((c.heading - FRAC_PI_2).abs() < 1e-5, "{}", c.heading);
        assert_eq!(c.pitch(), 0.2);
        // Side-on: the view looks along +x (heading pi / 2), nearly level.
        let f = c.forward();
        assert!(f.x > 0.97 && f.z.abs() < 1e-4 && f.y < 0.0, "{f}");
        c.zoom = 300.0;
        assert_eq!(c.pitch(), 0.2, "held as it zooms");
        c.revert_rotation();
        for _ in 0..100 {
            c.step_revert(1.0 / 60.0);
        }
        assert!(!c.rotation_held && c.heading == DEFAULT_HEADING);
    }

    /// `MoveTo`'s orientation turns along the move (the short way round) and
    /// is held from its first step to after it arrives.
    #[test]
    fn timed_move_turns_the_short_way_and_holds() {
        use std::f32::consts::PI;
        let mut cam = Camera::new(512.0, 512.0);
        cam.zoom = 100.0;
        let pitch0 = cam.pitch();
        // From north (pi) to -0.75 pi: a quarter turn on through +-pi, not
        // three quarters back.
        let mut m = CameraMove::new(&cam, Vec3::new(200.0, 0.0, 200.0), 100.0, 1.0).with_rotation(&cam, -0.75 * PI, 0.3);
        assert!(!m.step(&mut cam, 0.0));
        assert!(cam.rotation_held && (cam.heading - PI).abs() < 1e-6 && (cam.pitch() - pitch0).abs() < 1e-6);
        assert!(!m.step(&mut cam, 0.5));
        assert!((cam.heading - 1.125 * PI).abs() < 1e-4, "halfway: {}", cam.heading);
        assert!((cam.pitch() - (pitch0 + 0.3) / 2.0).abs() < 1e-4);
        assert!(m.step(&mut cam, 0.5));
        assert!((cam.heading - 1.25 * PI).abs() < 1e-5 && cam.pitch() == 0.3 && cam.rotation_held);
        // 1.25 pi faces the same way as -0.75 pi.
        let f = cam.forward();
        assert!((f.x - (-0.75 * PI).sin() * 0.3f32.cos()).abs() < 1e-5);
    }

    /// `GetMaxZoom` (0x7ae8fb): the map's width or its height at the view's
    /// aspect, whichever is more, times the multiplier, so the whole map
    /// fits.
    #[test]
    fn farthest_zoom_fits_the_map() {
        let mut c = Camera::new(1024.0, 512.0);
        c.aspect = 16.0 / 9.0;
        c.fit_map(1024.0, 512.0);
        assert!((c.max_zoom - 1024.0f32.max(512.0 * 16.0 / 9.0) * MAX_ZOOM_MULT).abs() < 1e-3);
        c.aspect = 4.0 / 3.0;
        c.fit_map(1024.0, 512.0);
        assert!((c.max_zoom - 1024.0 * MAX_ZOOM_MULT).abs() < 1e-3);
        c.zoom = c.max_zoom;
        let (w, h) = ground_span(&c);
        assert!(w >= 1024.0 && h >= 512.0, "the whole map shows: {w} x {h}");
    }

    /// The farthest zoom is the whole-map view times the zoom-out room
    /// (moho's 1.1 by default, FAF's 1.4 through `SetMaxZoomMult`).
    #[test]
    fn max_zoom_mult_gives_room_past_the_map() {
        let mut cam = Camera::new(512.0, 512.0);
        let fit = cam.max_zoom / MAX_ZOOM_MULT;
        cam.set_max_zoom_mult(1.4);
        assert!((cam.max_zoom - fit * 1.4).abs() < 0.01);
        cam.zoom(-100.0, None);
        assert!((cam.zoom_goal() - fit * 1.4).abs() < 0.01, "zooms out to the new limit");
        while cam.zoom_goal() != cam.zoom {
            cam.step_zoom(1.0 / 60.0);
        }
        assert!((cam.zoom - fit * 1.4).abs() < 0.01);
        cam.set_max_zoom_mult(1.0);
        assert!((cam.zoom - fit).abs() < 0.01, "a lower limit pulls the camera in");
    }

    /// A timed move (the opening zoom to the ACU) starts where the camera is,
    /// is halfway in log zoom at half time and arrives at the end.
    #[test]
    fn timed_move_eases_from_the_whole_map_to_the_target() {
        let mut cam = Camera::new(512.0, 512.0);
        let (x0, d0) = (cam.target.x, cam.zoom);
        let mut m = CameraMove::new(&cam, Vec3::new(100.0, 0.0, 400.0), 40.0, 1.0);
        assert!(!m.step(&mut cam, 0.0));
        assert_eq!((cam.target.x, cam.zoom), (x0, d0), "starts from the current view");
        assert!(!m.step(&mut cam, 0.5));
        assert!((cam.zoom - (d0 * 40.0).sqrt()).abs() < 0.01, "halfway in log zoom: {}", cam.zoom);
        assert!((cam.target.x - (x0 + 100.0) / 2.0).abs() < 0.01);
        assert!(m.step(&mut cam, 0.5), "arrived");
        assert_eq!((cam.target.x, cam.target.z, cam.zoom), (100.0, 400.0, 40.0));
    }

    /// `DisableEaseInOut`: a move goes at an even pace (a quarter of the way
    /// at a quarter of the time); eased, it has gone less (smoothstep).
    #[test]
    fn a_move_without_ease_goes_at_an_even_pace() {
        let mut cam = Camera::new(512.0, 512.0);
        let x0 = cam.target.x;
        cam.ease = false;
        let mut m = CameraMove::new(&cam, Vec3::new(x0 + 100.0, cam.target.y, cam.target.z), cam.zoom, 1.0);
        cam.ease = true;
        m.step(&mut cam, 0.25);
        assert!((cam.target.x - (x0 + 25.0)).abs() < 1e-3, "{}", cam.target.x);
        let mut eased = Camera::new(512.0, 512.0);
        let mut m = CameraMove::new(&eased, Vec3::new(x0 + 100.0, eased.target.y, eased.target.z), eased.zoom, 1.0);
        m.step(&mut eased, 0.25);
        assert!((eased.target.x - (x0 + 15.625)).abs() < 1e-3, "{}", eased.target.x);
    }

    /// After a move without easing, `EnableEaseInOut` moves keep that
    /// move's pace: their tangents are the ones it left (`probe_cam_clock`,
    /// the real game's moves after `DisableEaseInOut` / `EnableEaseInOut`).
    #[test]
    fn eased_moves_keep_the_last_straight_moves_tangents() {
        let mut cam = Camera::new(512.0, 512.0);
        let x0 = cam.target.x;
        cam.ease = false;
        let m = CameraMove::new(&cam, Vec3::new(x0 + 100.0, cam.target.y, cam.target.z), cam.zoom, 1.0);
        m.keep_tangents(&mut cam);
        cam.ease = true;
        let mut m = CameraMove::new(&cam, Vec3::new(x0 + 100.0, cam.target.y, cam.target.z), cam.zoom, 1.0);
        m.step(&mut cam, 0.25);
        assert!((cam.target.x - (x0 + 25.0)).abs() < 1e-3, "{}", cam.target.x);
    }

    /// `Spin(0.25, -10)`: a quarter turn and 10 closer a second, held; a
    /// revert ends it.
    #[test]
    fn spin_turns_by_turns_a_second() {
        let mut cam = Camera::new(512.0, 512.0);
        let (h0, z0) = (cam.heading, cam.zoom);
        cam.start_spin(0.25, -10.0);
        cam.step_spin(1.0);
        cam.step_spin(1.0);
        // Unwrapped, as moho's (`probe_cam_clock`: 3.14 to 6.29 in a turn).
        assert!((cam.heading - h0 - std::f32::consts::PI).abs() < 1e-4, "{}", cam.heading);
        assert!((cam.zoom - (z0 - 20.0)).abs() < 1e-3);
        assert!(cam.rotation_held);
        cam.revert_rotation();
        assert!(cam.spin.is_none());
    }

    /// The wheel moves the zoom's goal and the zoom eases to it (moho
    /// 0x7af7f0 / 0x7b0b80): a notch is 2^-0.4, closed at 0.5 + 5 x the gap
    /// doublings a second, so in about ln(5) / 5 seconds; only zooming in
    /// asks for the ground under the cursor to be kept.
    #[test]
    fn wheel_zoom_eases_to_its_goal() {
        let mut c = Camera::new(1024.0, 1024.0);
        c.zoom = 200.0;
        c.zoom(1.0, Some((10.0, 20.0)));
        assert_eq!(c.zoom, 200.0, "nothing moves until the camera steps");
        let goal = 200.0 * (-0.4f32).exp2();
        assert!((c.zoom_goal() - goal).abs() < 1e-3);
        // The first 60 Hz frame closes (0.4 x 5 + 0.5) / 60 doublings.
        assert_eq!(c.step_zoom(1.0 / 60.0), Some((10.0, 20.0)));
        assert!((c.zoom.log2() - (200.0f32.log2() - 2.5 / 60.0)).abs() < 1e-4, "{}", c.zoom);
        let mut frames = 1;
        while c.zoom_goal() != c.zoom {
            c.step_zoom(1.0 / 60.0);
            frames += 1;
            assert!(frames < 100);
        }
        assert!((c.zoom - goal).abs() < 1e-3);
        assert!((frames as f32 / 60.0 - 5.0f32.ln() / 5.0).abs() < 0.05, "{frames} frames");
        assert_eq!(c.step_zoom(1.0 / 60.0), None, "arrived");
        // The cursor moving mid-zoom moves what it closes on.
        c.zoom(1.0, Some((10.0, 20.0)));
        c.zoom_cursor((30.0, 40.0));
        assert_eq!(c.step_zoom(1.0 / 60.0), Some((30.0, 40.0)));
        c.zoom(-1.0, Some((30.0, 40.0)));
        while c.zoom_goal() != c.zoom {
            c.step_zoom(1.0 / 60.0);
        }
        // More notches before it arrives add up.
        c.zoom(-1.0, Some((10.0, 20.0)));
        c.step_zoom(1.0 / 60.0);
        c.zoom(-1.0, Some((10.0, 20.0)));
        assert!((c.zoom_goal() - goal * 0.8f32.exp2()).abs() < 1e-2);
        // Zooming out doesn't close on the cursor.
        assert_eq!(c.step_zoom(1.0 / 60.0), None);
        assert!(c.zoom > goal);
        // A zoom set by anything else ends the ease.
        c.zoom = 50.0;
        assert_eq!(c.zoom_goal(), 50.0);
        c.step_zoom(1.0);
        assert_eq!(c.zoom, 50.0);
    }

    /// The look-at point keeps the zoom's share of half the map from each
    /// edge (moho 0x7b08b0): centred fully zoomed out, to the edges zoomed
    /// in; `cam_Free` only keeps it on the map.
    #[test]
    fn clamp_centres_the_view_as_it_zooms_out() {
        let mut c = Camera::new(1000.0, 500.0);
        c.zoom = c.max_zoom;
        c.target = Vec3::new(900.0, 0.0, 10.0);
        c.clamp_to([0.0, 0.0, 1000.0, 500.0], false);
        assert!((c.target.x - 500.0).abs() < 1e-3 && (c.target.z - 250.0).abs() < 1e-3, "{}", c.target);
        c.zoom = c.max_zoom * 0.25;
        c.target = Vec3::new(990.0, 0.0, 10.0);
        c.clamp_to([0.0, 0.0, 1000.0, 500.0], false);
        assert!((c.target.x - 875.0).abs() < 1e-3 && (c.target.z - 62.5).abs() < 1e-3, "{}", c.target);
        c.target = Vec3::new(1200.0, 0.0, 10.0);
        c.clamp_to([0.0, 0.0, 1000.0, 500.0], true);
        assert_eq!((c.target.x, c.target.z), (1000.0, 10.0));
    }

    /// Straight down zoomed out, `cam_NearPitch` fully in, linear in log
    /// zoom; the field of view widens from 60 to 65 degrees on the way in.
    #[test]
    fn pitch_tilts_as_it_zooms_in() {
        let mut c = Camera::new(1024.0, 1024.0);
        c.zoom = c.max_zoom;
        assert!((c.pitch().to_degrees() - 89.9).abs() < 0.01);
        assert!((c.fov().to_degrees() - 60.0).abs() < 0.01);
        c.zoom = c.min_zoom;
        assert!((c.pitch().to_degrees() - 40.0).abs() < 0.01);
        assert!((c.fov().to_degrees() - 65.0).abs() < 0.01);
        // Halfway on the log scale is halfway in pitch.
        c.zoom = (c.min_zoom * c.max_zoom).sqrt();
        assert!((c.pitch().to_degrees() - (40.0 + 89.9) / 2.0).abs() < 0.05);
        let mut last = 0.0;
        for i in 0..=20 {
            c.zoom = c.min_zoom + (c.max_zoom - c.min_zoom) * i as f32 / 20.0;
            assert!(c.pitch() >= last);
            last = c.pitch();
        }
    }

    /// The look-at point rests where the view line through it meets the
    /// surface, so the asked point stays in the middle of the view (real
    /// FAF `probe_gfx_campos`: asked (420, 18.5, 870), pitch 0.3, over water
    /// at 17.5 -> focus (420, 17.5, 866.767)).
    #[test]
    fn look_at_rests_on_the_surface_along_the_view_line() {
        let mut c = Camera::new(1024.0, 1024.0);
        c.set_rotation(std::f32::consts::PI, 0.3);
        c.zoom = 40.0;
        let water = |_: f32, _: f32| 17.5;
        c.target = Vec3::new(420.0, 18.5, 870.0);
        let line = c.forward();
        c.rest_on(water, 30.0);
        assert!((c.target - Vec3::new(420.0, 17.5, 866.767)).length() < 0.01, "{:?}", c.target);
        // Still on the asked point's line: it projects to the view's middle.
        let to = (Vec3::new(420.0, 18.5, 870.0) - c.target).normalize();
        assert!(to.dot(line).abs() > 0.99999);
        // Resting again leaves it there.
        let at = c.target;
        c.rest_on(water, 30.0);
        assert!((c.target - at).length() < 1e-3);
        // Asked under the ground: back up the line to where it comes out.
        let slope = |_: f32, z: f32| 10.0 + (z - 800.0) * 0.05;
        c.target = Vec3::new(420.0, 0.0, 870.0);
        c.rest_on(slope, 100.0);
        assert!(c.target.z > 870.0 && (c.target.y - slope(0.0, c.target.z)).abs() < 1e-3, "{:?}", c.target);
        assert!((c.target - Vec3::new(420.0, 0.0, 870.0)).normalize().dot(line).abs() > 0.99999);
    }
}
