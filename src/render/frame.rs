use crate::engine::vfs::tree::FsDir;
use crate::render::pointer::{edge_direction, CAN_HOLD, EDGE_ZONE};
use crate::render::state::RenderState;
use rts_core_engine::engine::sim::command::CommandTarget;

fn path_hash(path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    h.finish()
}

fn render_dir(
    builder: &mut egui_ltreeview::TreeViewBuilder<u64>,
    name: &str,
    dir: &FsDir,
    path: &str,
) {
    builder.dir(path_hash(path), name);
    for (dname, child) in &dir.dirs {
        let child_path = format!("{path}/{dname}");
        render_dir(builder, dname, child, &child_path);
    }
    for fname in &dir.files {
        let fpath = format!("{path}/{fname}");
        builder.leaf(path_hash(&fpath), fname.as_str());
    }
    builder.close_dir();
}


fn debug_windows(ctx: &egui::Context, scene: &crate::render::world::World, request: &crate::engine::snapshot::SharedDebugRequest, smaa: &mut bool) {
    let Ok(mut r) = request.lock() else { return };
    egui::Window::new("Overlays").default_open(false).anchor(egui::Align2::RIGHT_TOP, [-8.0, 8.0]).show(ctx, |ui| {
        ui.checkbox(smaa, "SMAA");
        ui.checkbox(&mut r.paths, "unit paths");
        ui.checkbox(&mut r.weapon_ranges, "weapon ranges");
        let layers = ["off", "land", "hover", "naval", "amphibious"];
        let mut nav = r.nav_layer.map_or(0, |l| l as usize + 1);
        egui::ComboBox::from_label("nav grid").selected_text(layers[nav]).show_ui(ui, |ui| {
            for (i, name) in layers.iter().enumerate() {
                ui.selectable_value(&mut nav, i, *name);
            }
        });
        r.nav_layer = (nav > 0).then(|| nav as u8 - 1);
        let mut threat = r.threat_army.unwrap_or(0);
        egui::ComboBox::from_label("threat (as army)").selected_text(if threat == 0 { "off".to_string() } else { threat.to_string() }).show_ui(ui, |ui| {
            for a in 0..=8u32 {
                ui.selectable_value(&mut threat, a, if a == 0 { "off".to_string() } else { a.to_string() });
            }
        });
        r.threat_army = (threat > 0).then_some(threat);
        let mut fog = r.fog_army.unwrap_or(0);
        egui::ComboBox::from_label("fog of war (as army)").selected_text(if fog == 0 { "off".to_string() } else { fog.to_string() }).show_ui(ui, |ui| {
            for a in 0..=8u32 {
                ui.selectable_value(&mut fog, a, if a == 0 { "off".to_string() } else { a.to_string() });
            }
        });
        r.fog_army = (fog > 0).then_some(fog);
        if r.nav_layer.is_some() && r.threat_army.is_some() {
            ui.weak("(nav grid shown; threat needs nav off)");
        }
    });
    let Some(id) = r.selected else { return };
    drop(r);
    let sel = scene.debug().and_then(|d| d.selected.clone());
    egui::Window::new("Selected").default_open(false).anchor(egui::Align2::RIGHT_BOTTOM, [-8.0, -40.0]).show(ctx, |ui| {
        let Some(sel) = sel.filter(|s| s.id == id) else {
            ui.label(format!("entity {id} (waiting for the sim / gone)"));
            return;
        };
        ui.heading(format!("{} #{}", sel.blueprint, sel.id));
        ui.label(format!("army {}  layer {}  speed {:.1}", sel.army, sel.layer, sel.speed));
        ui.label(format!("health {:.0} / {:.0}  built {:.0}%", sel.health.0, sel.health.1, sel.build * 100.0));
        if let Some(f) = sel.focus {
            ui.label(format!("working on entity {f}"));
        }
        ui.separator();
        ui.label(format!("orders ({})", sel.orders.len()));
        for o in &sel.orders {
            ui.monospace(o);
        }
        if !sel.weapons.is_empty() {
            ui.separator();
            ui.label("weapons");
            for w in &sel.weapons {
                ui.monospace(w);
            }
        }
    });
}

/// Pans / zooms head `head`'s cameras from this frame's input: the keys, a
/// followed unit and the interface's timed moves move the main view's
/// camera (FAF's `GetsGlobalCameraCommands` view); the wheel and a drag,
/// the camera of the view under the cursor. Each head steps the cameras it
/// shows, at its own rate ([`camera_head`]); the wheel and a drag wait for
/// the frame of the head the cursor is on.
fn update_camera(s: &mut RenderState, head: usize, dt: f32) {
    use winit::keyboard::KeyCode as K;
    let Some(map) = s.world.map_size else { return };
    let two = s.second.is_some();
    let owner = |s: &RenderState, name: &str| if two { camera_head(&s.world, name) } else { 0 };
    let pointer_here = !two || s.cursor_head == head;
    let cursor = s.input.cursor.map(|(x, y)| (x as f32, y as f32)).filter(|_| pointer_here);
    let main_here = owner(s, crate::render::camera::MAIN) == head;
    let keys = &s.input.keys;
    let axis = |neg: &[K], pos: &[K]| -> f32 {
        (pos.iter().any(|k| keys.contains(k)) as i32 - neg.iter().any(|k| keys.contains(k)) as i32) as f32
    };
    // The keys and the window's edges pan `ui_KeyboardPanSpeed` pixels of
    // ground a (60 Hz) frame, `ui_KeyboardPanAccelerateMultiplier` times that
    // with Ctrl (moho's world view, SupremeCommander.exe 0x876d6f); the
    // camera's pan (0x7ae490) takes a pixel as zoom / the view's width.
    let main_width = s.world.head_views(head).iter().find(|v| v.camera.eq_ignore_ascii_case(crate::render::camera::MAIN)).map_or(1.0, |v| v.size()[0]).max(1.0);
    let accelerate = if s.input.mods.ctrl { s.pan_accelerate } else { 1.0 };
    let speed = s.pan_speed * accelerate * dt * 60.0 / main_width;
    // The edges add to the keys: the same way twice as fast, opposite ways
    // not at all (moho's adds them up).
    let (px, pz) = match main_here {
        true => {
            let (ex, ez) = edge_pan(s);
            (axis(&[K::KeyA, K::ArrowLeft], &[K::KeyD, K::ArrowRight]) + ex, axis(&[K::KeyW, K::ArrowUp], &[K::KeyS, K::ArrowDown]) + ez)
        }
        false => (0.0, 0.0),
    };
    let turn = if main_here { axis(&[K::Delete], &[K::Insert]) } else { 0.0 };
    let (mut wheel, (mut dx, mut dy)) = match pointer_here {
        true => (std::mem::take(&mut s.input.wheel), std::mem::take(&mut s.input.drag)),
        false => (0.0, (0.0, 0.0)),
    };
    // Over the minimap the wheel zooms the minimap's camera toward the
    // cursor, and a middle drag pans it, not a world camera (FAF probes
    // `probe_gfx_minimapinput` / `2`: the main camera kept its zoom and
    // focus).
    if !s.input.middle_down {
        s.minimap.pan = None;
    }
    if head == 0
        && let Some((x, y)) = cursor
        && let Some(m) = s.world.minimap.clone()
        && (s.minimap.pan.is_some()
            || (m.contains(x, y)
                && s.world.minimap_under(x, y).is_some()
                && s.ui.as_ref().is_none_or(|vm| {
                    let (ux, uy) = s.ui_point(x as f64, y as f64);
                    vm.hit_minimap(ux, uy).unwrap_or(true)
                })))
    {
        let size = [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]];
        if wheel != 0.0 {
            let amount = s.world.camera().map_or(crate::render::camera::ZOOM_AMOUNT, |c| c.zoom_amount);
            s.minimap.camera.wheel(wheel, amount, [x, y], size, map);
        }
        if s.input.middle_down {
            // The real game's pan: each mouse move while held moves the
            // focus by the cursor's whole offset from the press, the
            // ground's way (10 px left of the press: 6.8 world units east
            // per move at zoom 605.9 on an 894 px minimap, i.e. a pixel's
            // worth of ground per pixel of offset; held still, nothing).
            // Ours moves once a frame the cursor moved.
            let from = *s.minimap.pan.get_or_insert([x - dx as f32, y - dy as f32]);
            if dx != 0.0 || dy != 0.0 {
                s.minimap.camera.pan([x - from[0], y - from[1]], size, map);
            }
        }
        (wheel, dx, dy) = (0.0, 0.0, 0.0);
    }
    if head == 0
        && let Some(rect) = s.world.minimap.as_ref().map(|m| m.rect) {
        s.minimap.camera.step(dt, rect, map);
    }
    // The view under the cursor (without one, as for a wheel the interface
    // passed on, the main view).
    let pointer = match cursor {
        Some((x, y)) => s.world.view_at(x, y).map(|(v, _)| v.clone()),
        None => s.world.head_views(head).first().cloned(),
    };
    // A camera moved by hand stops following and stops its timed move: the
    // keys move the main one, a drag the one under the cursor. The wheel
    // only zooms: it ends a timed move (which would set the zoom back) but
    // a followed camera keeps following, zooming about what it follows.
    if px != 0.0 || pz != 0.0 {
        forget(s, crate::render::camera::MAIN);
    }
    if let (true, Some(view)) = (dx != 0.0 || dy != 0.0, &pointer) {
        forget(s, &view.camera);
    }
    let pointer_tracked = pointer.as_ref().is_some_and(|v| s.tracks.iter().any(|(n, _)| n.eq_ignore_ascii_case(&v.camera)));
    if let (true, Some(view)) = (wheel != 0.0, &pointer) {
        s.camera_moves.retain(|(n, _)| !n.eq_ignore_ascii_case(&view.camera));
    }
    if main_here {
        if let Some(cam) = s.world.camera_mut() {
            cam.pan(px * speed, pz * speed);
        }
        // Insert / Delete turn the main camera (moho's world view,
        // SupremeCommander.exe 0x876e1c: a mouse spin of
        // `ui_KeyboardRotateSpeed` pixels a frame, twice that with Ctrl;
        // not with Alt, FAF's Alt-Delete is a debug key). It stays turned.
        if turn != 0.0 && !s.input.mods.alt {
            let step = crate::render::camera::KEYBOARD_ROTATE_SPEED * if s.input.mods.ctrl { crate::render::camera::KEYBOARD_ROTATE_ACCELERATE } else { 1.0 } * dt * 60.0;
            if let Some(cam) = s.world.camera_mut() {
                cam.spin(turn * step, 0.0, main_width);
            }
        }
    }
    if pointer_here {
        spin_camera(s, pointer.as_ref(), cursor);
    }
    // Followed entities: the camera looks at their middle (a timed move
    // under way heads there instead); a camera whose entities are all gone
    // stops following. One following a launcher follows what it fires with
    // `CameraFollowsProjectile`, holds where that ended, then goes back.
    let mut tracks = std::mem::take(&mut s.tracks);
    // A followed camera looks at its entities' whole position, not the
    // ground under them: moho's `TrackEntities` (SupremeCommander.exe
    // 0x7afd55) takes the entity's position (+0x84..+0x8c) as the camera's
    // focus (+0x380..+0x388), and resting it on the surface along the view
    // line keeps it there in the middle of the view, so a cinematic
    // following a gunship has it in the middle.
    let mut follows = std::mem::take(&mut s.projectile_follows);
    // (`eng_CameraFollowsProjectiles` off: the launches are dropped.)
    let launches = std::mem::take(&mut s.world.camera_follows);
    start_follows(&mut tracks, &mut follows, if s.settings.follow_projectiles { &launches } else { &[] });
    tracks.retain_mut(|(name, ids)| {
        if owner(s, name) != head {
            return true;
        }
        if let Some(i) = follows.iter().position(|f| f.camera.eq_ignore_ascii_case(name)) {
            // (Not pruned: the projectile shows in the frame a tick after
            // the launch reaches us.)
            let alive = ids.iter().any(|&i| s.world.entity(i).is_some());
            match follows[i].step(ids, alive, dt) {
                FollowStep::Following => {}
                FollowStep::Waiting | FollowStep::Holding => return true,
                FollowStep::Back => {
                    follows.remove(i);
                }
            }
        }
        let Some([x, y, z]) = middle(|id| s.world.drawn_position(id), ids) else { return false };
        match s.camera_moves.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some((_, m)) => m.retarget(glam::Vec3::new(x, y, z)),
            None => {
                if let Some(cam) = s.world.cameras.get_mut(name) {
                    cam.target = glam::Vec3::new(x, y, z);
                }
            }
        }
        true
    });
    follows.retain(|f| tracks.iter().any(|(n, _)| n.eq_ignore_ascii_case(&f.camera)));
    s.tracks = tracks;
    s.projectile_follows = follows;
    // Each camera's clock: the frame's time, or the game time since it last
    // looked (`UseGameClock`), which its timed move and spin go by.
    let game_time = s.game_time;
    let clock_dt: Vec<(String, f32)> = s
        .world
        .cameras
        .iter()
        .filter(|(name, _)| owner(s, name) == head)
        .map(|(name, _)| name.to_owned())
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|name| {
            let cam = s.world.cameras.get_mut(&name)?;
            let game_dt = (game_time - cam.game_clock_at).max(0.0) as f32;
            cam.game_clock_at = game_time;
            let dt = if cam.game_clock { game_dt } else { dt };
            cam.step_spin(dt);
            Some((name, dt))
        })
        .collect();
    let mut moves = std::mem::take(&mut s.camera_moves);
    moves.retain_mut(|(name, m)| {
        let Some(&(_, dt)) = clock_dt.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) else { return true };
        s.world.cameras.get_mut(name).is_some_and(|cam| !m.step(cam, dt))
    });
    s.camera_moves = moves;
    if let Some(view) = pointer
        && let Some(cam) = s.world.cameras.get_mut(&view.camera) {
        if wheel != 0.0 {
            // Toward the cursor (not for a followed camera, which stays on
            // what it follows).
            cam.zoom(wheel, cursor.filter(|_| !pointer_tracked));
        }
        if dx != 0.0 || dy != 0.0 {
            // The ground follows the cursor: zoom spans the longer side.
            let [w, h] = view.size();
            let long = w.max(h).max(1.0);
            cam.pan(-(dx as f32) / long, -(dy as f32) / long);
        }
    }
    // Wheel zooms ease to their goals. One closing in keeps the ground that
    // was under the cursor under it; zooming out leaves the look-at
    // point alone (moho's camera update, 0x7b0b80).
    let zooming: Vec<String> = s.world.cameras.iter().filter(|(name, c)| c.zoom_goal() != c.zoom && owner(s, name) == head).map(|(n, _)| n.to_owned()).collect();
    for name in zooming {
        let Some(before) = s.world.cameras.get(&name).copied() else { continue };
        let mut cam = before;
        // It closes on where the cursor is now, not where the wheel turned.
        if let Some((x, y)) = cursor.filter(|&(x, y)| s.world.view_at(x, y).is_some_and(|(v, _)| v.camera.eq_ignore_ascii_case(&name))) {
            cam.zoom_cursor((x, y));
        }
        if let Some((x, y)) = cam.step_zoom(dt)
            && let Some(view) = s.world.head_views(head).iter().find(|v| v.camera.eq_ignore_ascii_case(&name))
            && let (Some(was), Some(now)) = (s.world.ground_through(view, &before, x, y), s.world.ground_through(view, &cam, x, y)) {
            cam.target.x += was.x - now.x;
            cam.target.z += was.z - now.z;
        }
        s.world.cameras.insert(&name, cam);
    }
    // Every camera stays over the map, or over the playable area the sim
    // synced (a campaign's), nearer its middle the further out it is, its
    // look-at point resting on the surface along its view line (moho's
    // camera update: the clamp 0x7b08b0, then 0x7b0a00).
    let free = s.cam_free;
    let area = s.ui.as_ref().and_then(|vm| vm.playable_rect()).unwrap_or([0.0, 0.0, map.0, map.1]);
    let mine: Vec<bool> = s.world.cameras.iter().map(|(name, _)| owner(s, name) == head).collect();
    let world = &mut s.world;
    let (terrain, top) = (world.terrain_view.clone(), world.terrain_top);
    for ((_, cam), mine) in world.cameras.iter_mut().zip(mine) {
        if mine {
            cam.step_revert(dt);
            cam.clamp_to(area, free);
            if let Some(t) = &terrain {
                cam.rest_on(|x, z| crate::render::terrain::surface_height(t, x, z), top);
            }
        }
    }
}

/// Space held over a world view: the mouse spins its camera (moho's world
/// view, SupremeCommander.exe 0x876543 / 0x876dc4): the cursor hides and
/// stays put, and the camera turns with the mouse's motion while it is
/// zoomed in closer than `ren_BgLowerBound` (or with `cam_Free`). Letting
/// go of Space (or zooming out past that) eases it back to the usual view
/// unless `cam_Free` is on, and puts the cursor back.
fn spin_camera(s: &mut RenderState, pointer: Option<&crate::render::camera::View>, cursor: Option<(f32, f32)>) {
    let motion = std::mem::take(&mut s.input.motion);
    let held = s.input.keys.contains(&winit::keyboard::KeyCode::Space);
    let over_interface = |s: &RenderState| match (&s.ui, cursor) {
        (Some(vm), Some((x, y))) => {
            let (ux, uy) = s.ui_point(x as f64, y as f64);
            vm.hit_interface(ux, uy).unwrap_or(false)
        }
        _ => false,
    };
    let name = match &s.spinning {
        Some((name, _)) => Some(name.clone()),
        None if held && !over_interface(s) => pointer.map(|v| v.camera.clone()),
        None => None,
    };
    let free = s.cam_free;
    let allowed = name.as_deref().and_then(|n| s.world.cameras.get(n)).is_some_and(|c| free || c.zoom < crate::render::camera::SPIN_ZOOM_LIMIT);
    match (held && allowed, name) {
        (true, Some(name)) => {
            if s.spinning.is_none() {
                // The first motion only takes hold (as moho's first event).
                if motion == (0.0, 0.0) {
                    return;
                }
                let at = s.input.cursor.unwrap_or_default();
                tracing::info!(camera = %name, "camera spin: start");
                s.spinning = Some((name, at));
                s.window.set_cursor_visible(false);
                use winit::window::CursorGrabMode;
                if s.window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                    let _ = s.window.set_cursor_grab(CursorGrabMode::Confined);
                }
                return;
            }
            let width = s.world.views().iter().find(|v| v.camera.eq_ignore_ascii_case(&name)).map_or(1.0, |v| v.size()[0]);
            if let Some(cam) = s.world.cameras.get_mut(&name) {
                cam.spin(motion.0 as f32, motion.1 as f32, width);
            }
        }
        _ => {
            let Some((name, at)) = s.spinning.take() else { return };
            tracing::info!(camera = %name, free, "camera spin: end");
            if !free
                && let Some(cam) = s.world.cameras.get_mut(&name) {
                cam.revert_rotation();
            }
            // Shown first: winit keeps a hidden, held cursor at the window's centre, where the move back would be lost.
            s.window.set_cursor_visible(s.os_cursor != Some(rts_core_engine::ui::cursor::Wanted::Hidden));
            s.cursor_held = None;
            s.hold_cursor();
            let _ = s.window.set_cursor_position(winit::dpi::PhysicalPosition::new(at.0, at.1));
        }
    }
}

/// The pan the pointer at the window's edges asks for (`render/pointer.rs`):
/// none during a middle drag, a Space turn, with Alt held, or while the main
/// view's input is locked (cinematics; the original's world view skips its
/// panning then).
fn edge_pan(s: &RenderState) -> (f32, f32) {
    let size = (s.surface_config.width, s.surface_config.height);
    let pan = s.input.cursor.map_or((0.0, 0.0), |at| edge_direction(at, size, f64::from(EDGE_ZONE * s.ui_scale())));
    // Only at an edge is the rest worth asking (the input lock is a walk over the controls).
    let free = pan != (0.0, 0.0)
        && !s.input.middle_down
        && !s.input.mods.alt
        && s.spinning.is_none()
        && s.pointer.edges_pan(&s.window_state(), CAN_HOLD)
        && !s.ui.as_ref().is_some_and(|vm| vm.camera_input_locked(crate::render::camera::MAIN));
    if free { pan } else { (0.0, 0.0) }
}

/// Frames a camera request waits for its camera (a world view opened the
/// frame it asked: its camera is made when the view first shows).
const CAMERA_WAIT_FRAMES: u32 = 30;

/// Camera `name` follows entities `ids` (replacing what it followed).
pub fn track(s: &mut RenderState, name: &str, ids: Vec<u32>) {
    s.tracks.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    s.projectile_follows.retain(|f| !f.camera.eq_ignore_ascii_case(name));
    s.tracks.push((name.to_owned(), ids));
}

/// The game clock the cameras that ask for it go by (`UseGameClock`):
/// game seconds, running at the game's speed and held within the tick the
/// sim has reached, so it stops while the game is paused (or waits on a
/// slow sim) and catches up when the sim does.
fn advance_game_clock(s: &mut RenderState, dt: f32) {
    let rate = if s.control.paused() { 0.0 } else { f64::from(s.control.speed()) / 100.0 };
    let reached = s.world.sim_tick as f64 / 10.0;
    s.game_time = (s.game_time + f64::from(dt) * rate).clamp(reached, reached + 0.1);
}

/// Camera `name` was moved by hand: it stops following and its timed move
/// ends.
fn forget(s: &mut RenderState, name: &str) {
    s.tracks.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    s.projectile_follows.retain(|f| !f.camera.eq_ignore_ascii_case(name));
    s.camera_moves.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
}

/// A followed camera switched to a projectile its entity launched with
/// `Display.CameraFollowsProjectile` (moho's `CameraImpl::CameraFollow`,
/// MohoEngine.dll 0x10370500, and `UpdateTargets` 0x103722e0): it follows
/// the projectile alone; once that's gone it holds still for the
/// projectile's `CameraFollowTimeout` seconds, then follows what it followed
/// before.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectileFollow {
    pub camera: String,
    /// What it followed before.
    pub back: Vec<u32>,
    pub timeout: f32,
    /// Seconds left holding, once the projectile is gone.
    pub holding: Option<f32>,
    /// The projectile has shown in a frame (it's there a tick after its
    /// launch reaches the renderer).
    pub seen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowStep {
    /// The projectile isn't in the frame yet: the camera stays put.
    Waiting,
    /// Still on the projectile.
    Following,
    /// Holding where it ended.
    Holding,
    /// Back on what it followed before (`ids`).
    Back,
}

impl ProjectileFollow {
    /// A frame of `dt` seconds; `alive`: the projectile (`ids`) is still
    /// there.
    pub fn step(&mut self, ids: &mut Vec<u32>, alive: bool, dt: f32) -> FollowStep {
        if alive {
            (self.seen, self.holding) = (true, None);
            return FollowStep::Following;
        }
        let left = self.holding.get_or_insert(self.timeout);
        *left -= dt;
        if *left > 0.0 {
            // Not seen yet: waiting for it, as long as the hold would be.
            return if self.seen { FollowStep::Holding } else { FollowStep::Waiting };
        }
        *ids = std::mem::take(&mut self.back);
        FollowStep::Back
    }
}

/// Cameras following a projectile's launcher switch to it. Moho acts only
/// when the camera's current target is the launcher; ours follow a set, so
/// any set holding it (one already on a projectile doesn't hold it).
fn start_follows(tracks: &mut [(String, Vec<u32>)], follows: &mut Vec<ProjectileFollow>, launches: &[rts_core_engine::engine::sim::presentation::CameraFollow]) {
    for l in launches {
        for (name, ids) in tracks.iter_mut().filter(|(_, ids)| ids.contains(&l.launcher)) {
            follows.retain(|f| !f.camera.eq_ignore_ascii_case(name));
            follows.push(ProjectileFollow { camera: name.clone(), back: std::mem::replace(ids, vec![l.projectile]), timeout: l.timeout, holding: None, seen: false });
        }
    }
}

/// The middle of the entities `ids` that `at` still places (where each
/// is drawn this frame: `World::drawn_position`), dropping the ones gone;
/// `None` once none are left.
fn middle(at: impl Fn(u32) -> Option<[f32; 3]>, ids: &mut Vec<u32>) -> Option<[f32; 3]> {
    let mut sum = [0.0f32; 3];
    ids.retain(|&id| match at(id) {
        Some(position) => {
            for (s, p) in sum.iter_mut().zip(position) {
                *s += p;
            }
            true
        }
        None => false,
    });
    let n = ids.len() as f32;
    (n > 0.0).then(|| sum.map(|s| s / n))
}

/// The head whose frames step camera `name`: the second head for a camera
/// only it shows (FAF's `CameraHead2`), else the main window (the main
/// camera always: the keys and a followed unit move it).
fn camera_head(world: &crate::render::world::World, name: &str) -> usize {
    let on = |head: usize| world.head_views(head).iter().any(|v| v.camera.eq_ignore_ascii_case(name));
    match !name.eq_ignore_ascii_case(crate::render::camera::MAIN) && on(1) && !on(0) {
        true => 1,
        false => 0,
    }
}

/// The interface's screen height (logical pixels) in a window `window`
/// physical pixels tall whose bottom `bar` pixels the stats bar takes
/// (never more than half the window).
fn interface_height(window: f32, bar: f32, ui_scale: f32) -> f32 {
    (window - bar.clamp(0.0, window * 0.5)) / ui_scale
}

/// FAF's name for a key (`/lua/keymap/keyNames.lua`: Windows' virtual-key
/// codes by name). Keys are physical positions (winit's `KeyCode`, US
/// names), named as a US layout's virtual keys: the key left of 1 is
/// `Tilde` (VK_OEM_3), the extra key of ISO keyboards `Chevron`
/// (VK_OEM_102). On Windows the writing keys are named by the layout's
/// virtual key instead ([`layout_key_name`]), as moho names them, so a FAF
/// `Game.prefs` binding works on any layout: a Nordic keyboard's `§`
/// (left of 1) is VK_OEM_5, `Backslash` to FAF.
fn faf_key_name(k: winit::keyboard::KeyCode) -> Option<&'static str> {
    use winit::keyboard::KeyCode as K;
    #[cfg(windows)]
    if let Some(name) = layout_key_name(k) {
        return Some(name);
    }
    Some(match k {
        K::KeyA => "A", K::KeyB => "B", K::KeyC => "C", K::KeyD => "D", K::KeyE => "E", K::KeyF => "F", K::KeyG => "G",
        K::KeyH => "H", K::KeyI => "I", K::KeyJ => "J", K::KeyK => "K", K::KeyL => "L", K::KeyM => "M", K::KeyN => "N",
        K::KeyO => "O", K::KeyP => "P", K::KeyQ => "Q", K::KeyR => "R", K::KeyS => "S", K::KeyT => "T", K::KeyU => "U",
        K::KeyV => "V", K::KeyW => "W", K::KeyX => "X", K::KeyY => "Y", K::KeyZ => "Z",
        K::Digit0 => "0", K::Digit1 => "1", K::Digit2 => "2", K::Digit3 => "3", K::Digit4 => "4",
        K::Digit5 => "5", K::Digit6 => "6", K::Digit7 => "7", K::Digit8 => "8", K::Digit9 => "9",
        K::F1 => "F1", K::F2 => "F2", K::F3 => "F3", K::F4 => "F4", K::F5 => "F5", K::F6 => "F6",
        K::F7 => "F7", K::F8 => "F8", K::F9 => "F9", K::F10 => "F10", K::F11 => "F11", K::F12 => "F12",
        K::Escape => "Esc", K::Tab => "Tab", K::Space => "Space", K::Enter | K::NumpadEnter => "Enter", K::Backspace => "Backspace",
        K::Delete => "Delete", K::Insert => "Insert", K::Home => "Home", K::End => "End", K::PageUp => "PageUp", K::PageDown => "PageDown",
        K::ArrowUp => "UpArrow", K::ArrowDown => "DownArrow", K::ArrowLeft => "LeftArrow", K::ArrowRight => "RightArrow",
        K::Period => "Period", K::Comma => "Comma", K::Slash => "Slash", K::BracketLeft => "LeftBracket", K::BracketRight => "RightBracket",
        K::Minus => "Minus", K::Equal => "Equals", K::Pause => "Pause",
        K::Backquote => "Tilde", K::Backslash => "Backslash", K::IntlBackslash => "Chevron", K::Semicolon => "Semicolon", K::Quote => "Quote",
        K::NumpadAdd => "NumPlus", K::NumpadSubtract => "NumMinus", K::NumpadMultiply => "NumStar", K::NumpadDivide => "NumSlash",
        K::Numpad0 => "Num0", K::Numpad1 => "Num1", K::Numpad2 => "Num2", K::Numpad3 => "Num3", K::Numpad4 => "Num4",
        K::Numpad5 => "Num5", K::Numpad6 => "Num6", K::Numpad7 => "Num7", K::Numpad8 => "Num8", K::Numpad9 => "Num9",
        K::NumpadDecimal => "NumPeriod",
        _ => return None,
    })
}

/// FAF's name for a Windows virtual-key code of the keyboard's writing keys
/// (letters, digits, the OEM punctuation keys; `keyNames.lua`).
#[cfg(any(windows, test))]
fn vk_key_name(vk: u32) -> Option<&'static str> {
    const LETTERS: [&str; 26] = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z"];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    Some(match vk {
        0x30..=0x39 => DIGITS[(vk - 0x30) as usize],
        0x41..=0x5A => LETTERS[(vk - 0x41) as usize],
        0xBA => "Semicolon",
        0xBB => "Equals",
        0xBC => "Comma",
        0xBD => "Minus",
        0xBE => "Period",
        0xBF => "Slash",
        0xC0 => "Tilde",
        0xDB => "LeftBracket",
        0xDC => "Backslash",
        0xDD => "RightBracket",
        0xDE => "Quote",
        0xDF => "Backtick",
        0xE2 => "Chevron",
        _ => return None,
    })
}

/// On Windows, a writing key's name by the virtual key the keyboard layout
/// gives its position (as moho reads `WM_KEYDOWN`): AZERTY's A is `A`, a
/// Nordic `§` is `Backslash`. Other keys (F keys, arrows, the numpad) are
/// the same on every layout.
#[cfg(windows)]
fn layout_key_name(k: winit::keyboard::KeyCode) -> Option<&'static str> {
    use winit::keyboard::KeyCode as K;
    use winit::platform::scancode::PhysicalKeyExtScancode;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
    let writing = matches!(
        k,
        K::Backquote | K::Backslash | K::IntlBackslash | K::BracketLeft | K::BracketRight | K::Comma | K::Equal | K::Minus | K::Period | K::Quote | K::Semicolon | K::Slash
            | K::IntlRo | K::IntlYen
            | K::Digit0 | K::Digit1 | K::Digit2 | K::Digit3 | K::Digit4 | K::Digit5 | K::Digit6 | K::Digit7 | K::Digit8 | K::Digit9
            | K::KeyA | K::KeyB | K::KeyC | K::KeyD | K::KeyE | K::KeyF | K::KeyG | K::KeyH | K::KeyI | K::KeyJ | K::KeyK | K::KeyL | K::KeyM
            | K::KeyN | K::KeyO | K::KeyP | K::KeyQ | K::KeyR | K::KeyS | K::KeyT | K::KeyU | K::KeyV | K::KeyW | K::KeyX | K::KeyY | K::KeyZ
    );
    if !writing {
        return None;
    }
    let scancode = winit::keyboard::PhysicalKey::Code(k).to_scancode()?;
    // SAFETY: a plain lookup in the thread's keyboard layout.
    let vk = unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) };
    vk_key_name(vk)
}

/// Wheel rotation per notch in interface events (Windows' `WHEEL_DELTA`,
/// which moho passes on as `WheelRotation`).
const WHEEL_DELTA: f32 = 120.0;

/// The interface's view of a player-control event.
fn ui_mouse(ev: crate::render::player::Event) -> Option<(rts_core_engine::ui::controls::MouseEvent, f64, f64)> {
    use crate::render::player::Event as E;
    use rts_core_engine::ui::controls::MouseEvent as M;
    Some(match ev {
        E::LeftDown(x, y) => (M::Press(1), x, y),
        E::LeftUp(x, y) => (M::Release(1), x, y),
        E::RightDown(x, y) => (M::Press(2), x, y),
        E::RightUp(x, y) => (M::Release(2), x, y),
        E::Move(x, y) => (M::Move, x, y),
        E::Wheel(x, y, notches) => (M::Wheel(notches * WHEEL_DELTA), x, y),
        E::Key(_) | E::KeyRepeat(_) | E::Char(_) => return None,
    })
}

/// An interface draw item laid out in logical pixels, in physical pixels
/// (`scale` = the window's scale factor). Text grows in size too, so its
/// glyphs are rasterised sharp at the physical size. Any factor works,
/// fractional ones included (Windows, X11 and Wayland report 1.25, 1.5, ...).
fn to_physical(item: rts_core_engine::ui::controls::DrawItem, scale: f32) -> rts_core_engine::ui::controls::DrawItem {
    use rts_core_engine::ui::controls::DrawItem as D;
    // Edges on whole pixels: at fractional factors (Windows' 125% / 150%)
    // textures stay crisp, and edges two controls share still meet.
    let r = |r: [f32; 4]| r.map(|v| (v * scale).round());
    match item {
        D::Quad { rect, texture, uv, color, tiled } => D::Quad { rect: r(rect), texture, uv, color, tiled },
        D::Minimap { rect, cartographic, resources } => D::Minimap { rect: r(rect), cartographic, resources },
        D::World { rect, camera, shapes } => D::World { rect: r(rect), camera, shapes },
        D::Text { rect, text, family, size, color, shadow, vertical } => D::Text { rect: r(rect), text, family, size: size * scale, color, shadow, vertical },
        D::Movie { rect, movie, frame, color } => D::Movie { rect: r(rect), movie, frame, color },
        D::MinimapLayers { over } => D::MinimapLayers { over },
    }
}

/// Boots the user VM when the VFS is known, runs its frame and prepares
/// the interface pass. Failures are logged and leave the UI off.
/// Ghost colours: a spot the sim allows, and one it doesn't. FAF's
/// `UnitPlace` lights the instance colour the engine gives it: moho's
/// placement ghost gets ARGB `0xD800D800` (green 216; MohoEngine.dll
/// 0x10418889), and `0xD8D80000` (red 216) where the placement check
/// (0x10482e10) refuses the spot (0x104194d7, 0x1041955e; real FAF
/// `probe_gfx_ghost`: red over water and over a standing structure).
const GHOST_OK: [f32; 3] = [0.0, 216.0 / 255.0, 0.0];
const GHOST_BLOCKED: [f32; 3] = [216.0 / 255.0, 0.0, 0.0];

/// How near the cursor a deposit pulls an extractor onto it (world units).
const DEPOSIT_SNAP: f32 = 3.0;

/// Where build mode's click on the ground at `ground` puts `bp`, as its
/// ghost shows it: a deposit-bound structure on the deposit it snaps to
/// (`None` off every deposit: no order), anything else on the footprint
/// grid. The player bot's build clicks (`__engine_build_click`) land here
/// too, windowed and headless.
pub(crate) fn build_click_spot(world: &crate::render::world::World, vm: &rts_core_engine::ui::UserVm, bp: &str, ground: glam::Vec3) -> Option<glam::Vec3> {
    if vm.deposit_restriction(bp).ok().flatten().is_some() {
        return deposit_spot(world, vm, bp, ground);
    }
    Some(crate::render::player::snap_to_footprint(world, ground, vm.footprint(bp).unwrap_or((1.0, 1.0))))
}

/// The interface's build-ghost checks being answered (`__engine_placement`,
/// the player bot's look at the ghost before its build click): each
/// blueprint and spot as asked, where build mode puts it (`None`: off every
/// deposit, red at once), and whether the sim has answered.
#[derive(Default)]
pub(crate) struct GhostChecks {
    spots: Vec<(String, [f32; 3], Option<glam::Vec3>)>,
    open: bool,
}

impl GhostChecks {
    /// One beat: the sim's answers to the open checks go to the interface
    /// (once all are in, the checks close), then any it asked since take
    /// their place. The placement query's part for them: `None` unchanged.
    /// `army`: whose checks (the focus army that asked; -1 an observer).
    /// `in_way`: whether a queued build is in the way of a structure there.
    pub(crate) fn beat(&mut self, world: &crate::render::world::World, vm: &rts_core_engine::ui::UserVm, army: i64, in_way: impl Fn(&str, glam::Vec3) -> bool) -> Option<Vec<(String, [f32; 3])>> {
        let mut query = None;
        if self.open {
            let answers: Vec<(String, [f32; 3], bool)> = self
                .spots
                .iter()
                .filter_map(|(bp, at, spot)| match spot {
                    None => Some((bp.clone(), *at, false)),
                    Some(p) => placement_exact(&world.placement, bp, *p).map(|ok| (bp.clone(), *at, ok && !off_deposit(world, vm, bp, *p) && !in_way(bp, *p))),
                })
                .collect();
            if answers.len() == self.spots.len() {
                self.open = false;
                query = Some(Vec::new());
            }
            vm.set_ghost_answers(army, answers);
        }
        let asked = vm.take_ghost_checks(army);
        if !asked.is_empty() {
            self.spots = asked.into_iter().map(|(bp, at)| { let spot = build_click_spot(world, vm, &bp, glam::Vec3::from_array(at)); (bp, at, spot) }).collect();
            self.open = true;
            query = Some(self.query());
        }
        query
    }

    /// The open checks' spots, for the sim's placement query.
    pub(crate) fn query(&self) -> Vec<(String, [f32; 3])> {
        if !self.open {
            return Vec::new();
        }
        self.spots.iter().filter_map(|(bp, _, spot)| Some((bp.clone(), spot.as_ref()?.to_array()))).collect()
    }
}

/// The sim's verdict on exactly `bp` at `position`, if it has given one.
fn placement_exact(answers: &[(String, [f32; 3], Option<[f32; 4]>, bool)], bp: &str, position: glam::Vec3) -> Option<bool> {
    answers.iter().find(|a| a.0 == bp && (a.1[0] - position.x).abs() < 1e-3 && (a.1[2] - position.z).abs() < 1e-3).map(|a| a.3)
}

/// Whether a build already queued is in the way of `bp` at `at`: their build
/// skirts overlap (touching edges don't), whoever of the army builds it.
/// `moving`: the command being dragged, not in its own way. The interface's
/// rule only, as moho's (`USERUNIT_CanBeBuiltAt`, MohoEngine.dll
/// 0x10482e10): the sim takes such an order, and drops it if the first
/// structure stands there by then.
pub(crate) fn queued_in_way(world: &crate::render::world::World, pending: &crate::render::pending_orders::PendingOrders, bp: &str, at: glam::Vec3, moving: Option<u32>) -> bool {
    let (Some(latest), Some(blueprints), Some(skirts)) = (&world.latest, &world.blueprints, &world.blueprint_skirts) else { return false };
    let Some(index) = blueprints.iter().position(|b| b.eq_ignore_ascii_case(bp)) else { return false };
    let skirts = Some(skirts.as_slice());
    let Some(skirt) = ghost_outline(skirts, index, at) else { return false };
    pending
        .plans(&latest.debug.queued_builds)
        .filter(|q| Some(q.command) != moving)
        .any(|q| ghost_outline(skirts, q.blueprint as usize, glam::Vec3::from_array(q.position)).is_some_and(|other| rects_overlap(skirt, other)))
}

/// Whether two outlines (x0, z0, x1, z1) overlap; edges that touch don't.
fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Whether build mode may put `bp` at `at` (spot `i` of the placement
/// query): the sim allows it there ([`placement_allows`]), it isn't a
/// deposit-bound one off its deposit, and no queued build is in the way.
fn spot_allowed(s: &RenderState, i: usize, bp: &str, at: glam::Vec3, moving: Option<u32>) -> bool {
    placement_allows(&s.world.placement, i, bp, at) && !s.ui.as_ref().is_some_and(|vm| off_deposit(&s.world, vm, bp, at)) && !queued_in_way(&s.world, &s.pending_orders, bp, at, moving)
}

/// A deposit-bound structure (mass extractor, hydrocarbon plant) goes
/// exactly on the deposit nearest the cursor, as the game's ghost snaps
/// onto it; `None` when there's no such deposit near.
fn deposit_spot(world: &crate::render::world::World, vm: &rts_core_engine::ui::UserVm, bp: &str, ground: glam::Vec3) -> Option<glam::Vec3> {
    let kind = vm.deposit_restriction(bp).ok().flatten()?;
    let deposits = world.deposits.as_ref()?;
    let (x, z) = deposits
        .iter()
        .filter(|d| d.0 == kind)
        .map(|d| (d.1 as f32, d.2 as f32, d.3 as f32))
        .filter(|&(x, z, _)| (x - ground.x).hypot(z - ground.z) <= DEPOSIT_SNAP)
        .min_by(|a, b| (a.0 - ground.x).hypot(a.1 - ground.z).total_cmp(&(b.0 - ground.x).hypot(b.1 - ground.z)))
        // The centre of the deposit's cells (from round(position - size /
        // 2), halves to even: `Deposit::cells`), which is where the sim
        // lets it stand; a deposit at a whole number takes the even cell.
        .map(|(x, z, size)| ((x - size / 2.0).round_ties_even() + size / 2.0, (z - size / 2.0).round_ties_even() + size / 2.0))?;
    Some(glam::Vec3::new(x, world.height_at(x, z), z))
}

/// Whether `bp` is deposit-bound and `at` puts it on no deposit of its
/// kind: the sim's deposit rule (`Placement::allows`: its footprint's cells
/// and the deposit's, each from round(position - size / 2) halves to even,
/// hold one another), tested here from the map's deposits so a click off a
/// deposit is refused at once rather than after the sim's answer for that
/// spot arrives (an answer for another spot was being reused).
fn off_deposit(world: &crate::render::world::World, vm: &rts_core_engine::ui::UserVm, bp: &str, at: glam::Vec3) -> bool {
    let Some(kind) = vm.deposit_restriction(bp).ok().flatten() else { return false };
    let (fx, fz) = vm.footprint(bp).unwrap_or((1.0, 1.0));
    let (x0, z0) = ((at.x - fx / 2.0).round_ties_even(), (at.z - fz / 2.0).round_ties_even());
    let (x1, z1) = (x0 + fx.round(), z0 + fz.round());
    !world.deposits.as_ref().is_some_and(|deposits| {
        deposits.iter().filter(|d| d.0 == kind).any(|&(_, x, z, size)| {
            let (x, z, size) = (x as f32, z as f32, size as f32);
            let (dx0, dz0) = ((x - size / 2.0).round_ties_even(), (z - size / 2.0).round_ties_even());
            let (dx1, dz1) = (dx0 + size.round(), dz0 + size.round());
            (x0 <= dx0 && dx1 <= x1 && z0 <= dz0 && dz1 <= z1) || (dx0 <= x0 && x1 <= dx1 && dz0 <= z0 && z1 <= dz1)
        })
    })
}

/// A waypoint being dragged follows the cursor: over the ground (a build's
/// site snapped as build mode places it), or, for an order on a unit, onto
/// a unit of that unit's army (`commandgraph.lua`: "its node will snap to
/// units/blips in the same army"; off one, it stays put).
fn update_command_drag(s: &mut RenderState) {
    let Some(mut drag) = s.command_drag.take() else {
        s.frame_input.command_drag = None;
        return;
    };
    // An order given just before the drag began, and the sim's by now: the
    // drag goes on with that one.
    if s.pending_orders.drawn_ahead(drag.marker.command)
        && let Some(known) = s.world.latest.as_ref().and_then(|l| s.pending_orders.now_known(drag.owner, &drag.marker, &l.debug.orders))
    {
        drag.marker = known;
    }
    if let Some((x, y)) = s.input.cursor {
        drag.cursor_at((x, y));
        let (px, py) = (x as f32, y as f32);
        drag.to = match (drag.marker.target, &drag.marker.blueprint) {
            (Some(target), _) => {
                let view = |id: u32| s.world.entity(id);
                let army = view(target).map(|e| e.army);
                s.world.pick(px, py).and_then(view).filter(|e| e.kind.is_unit() && Some(e.army) == army).map(|e| (CommandTarget::Entity(e.id), glam::Vec3::from_array(e.position)))
            }
            (None, Some(bp)) => s.world.ground_at(px, py).map(|g| {
                let spot = match &s.ui {
                    Some(vm) => deposit_spot(&s.world, vm, bp, g).unwrap_or_else(|| crate::render::player::snap_to_footprint(&s.world, g, vm.footprint(bp).unwrap_or((1.0, 1.0)))),
                    None => g,
                };
                (ground_target(spot), spot)
            }),
            (None, None) => s.world.ground_at(px, py).map(|g| (ground_target(g), g)),
        };
    }
    s.frame_input.command_drag = drag.to.as_ref().filter(|_| drag.moved).map(|(_, p)| (drag.marker.command, p.to_array()));
    s.command_drag = Some(drag);
}

fn ground_target(p: glam::Vec3) -> CommandTarget {
    CommandTarget::Ground(rts_core_engine::engine::sim::math::FxVec3::from_f64(p.x as f64, p.y as f64, p.z as f64))
}

/// The order whose waypoint is under the cursor is cancelled (Shift+Ctrl+
/// right click): taken off every unit that has it, whatever kind it is; the
/// rest of their orders carry on. False with no such order of the player's.
fn cancel_hovered_order(s: &mut RenderState) -> bool {
    let Some((owner, marker)) = s.hover_command.clone().filter(|(owner, _)| s.player.commands(&s.world, *owner)) else { return false };
    let mut command = marker.command;
    if s.pending_orders.drawn_ahead(command) {
        // Still on its way (any order given while paused is).
        if let Some((units, sent)) = s.pending_orders.cancel_pending(command, |numbers| s.player.withdraw(numbers)) {
            if let Some(vm) = &s.ui
                && let Err(e) = vm.order_withdrawn(&units, sent)
            {
                tracing::warn!("UI order withdrawn: {e}");
            }
            return true;
        }
        // The sim's by now, if it is known by its own number yet.
        let Some(known) = s.world.latest.as_ref().and_then(|l| s.pending_orders.now_known(owner, &marker, &l.debug.orders)) else { return true };
        command = known.command;
    }
    if let Some(sent) = s.player.cancel_order(&s.world, owner, command) {
        s.pending_orders.order_cancelled(command, sent);
    }
    true
}

/// The drag let go at `at`: the order moves where it was shown going (a
/// build site only where the sim allows the structure: not on a red ghost),
/// and the interface hears the drag end (`OnCommandDragEnd(event, cmdId)`).
fn end_command_drag(s: &mut RenderState, at: (f64, f64)) {
    let Some(drag) = s.command_drag.take() else { return };
    s.frame_input.command_drag = None;
    if let Some((target, p)) = drag.to.filter(|_| drag.moved)
        && drag.marker.blueprint.as_deref().is_none_or(|bp| spot_allowed(s, 0, bp, p, Some(drag.marker.command))) {
        let (command, node) = (drag.marker.command, p.to_array());
        if s.pending_orders.drawn_ahead(command) {
            // Still on its way (any order given while paused is): it goes
            // there instead. (Taken by the sim this moment: it stays.)
            s.pending_orders.move_pending(command, target, node, |numbers| s.player.amend(numbers, target));
        } else if let Some(sent) = s.player.retarget(&s.world, drag.owner, command, target) {
            s.pending_orders.order_moved(command, target, node, sent);
        }
    }
    if let Some(vm) = &s.ui {
        let (ux, uy) = s.ui_point(at.0, at.1);
        if let Err(e) = vm.command_drag_end(ux, uy, drag.marker.command) {
            tracing::warn!("UI OnCommandDragEnd: {e}");
        }
    }
}

/// Build mode (FAF's command mode `build`): the structure's mesh as a
/// ghost under the cursor, snapped to the footprint grid, and the sim asked
/// whether it may go there (answered a snapshot later; the ghost shows the
/// latest answer for that structure). Its outline is always there.
fn update_build_ghost(s: &mut RenderState) {
    let builds = template_builds(s);
    let moving = s.command_drag.as_ref().map(|d| d.marker.command);
    let dragged_site = s.command_drag.as_ref().filter(|d| d.moved).and_then(|d| Some((d.marker.blueprint.clone()?, d.to.as_ref()?.1)));
    let spots: Vec<(String, glam::Vec3)> = match (&s.ui, s.input.cursor) {
        // A queued build's site being dragged: its ghost where it would go.
        _ if dragged_site.is_some() => dragged_site.into_iter().collect(),
        (Some(vm), Some((cx, cy))) => match vm.command_mode() {
            // A build template or a drag build's line: every structure is a
            // ghost the sim checks.
            Ok(Some((mode, _))) if mode == "build" && !builds.is_empty() => builds,
            Ok(Some((mode, name))) if mode == "build" => {
                let fp = vm.footprint(&name).unwrap_or((1.0, 1.0));
                s.world.ground_at(cx as f32, cy as f32).map(|g| (name.to_lowercase(), deposit_spot(&s.world, vm, &name, g).unwrap_or_else(|| crate::render::player::snap_to_footprint(&s.world, g, fp)))).into_iter().collect()
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    // The cursor's ghosts first (answers are matched by slot), then the
    // interface's own checks.
    let query: Vec<(String, [f32; 3])> = spots.iter().map(|(bp, p)| (bp.clone(), p.to_array())).chain(s.ghost_checks.query()).collect();
    // Who the player sees and hears as (fog of war, sound culling); a
    // window with no interface (yet) sees everything.
    let view = s.ui.as_ref().map_or(crate::engine::snapshot::View::Observer, |vm| vm.view());
    if let Ok(mut r) = s.request.lock() {
        if r.placement != query {
            r.placement = query;
        }
        r.view = view;
    }
    let mut ghosts: Vec<crate::render::scene::Ghost> = spots
        .iter()
        .enumerate()
        .filter_map(|(i, (bp, position))| {
            let index = s.world.blueprints.as_ref()?.iter().position(|b| b == bp)?;
            let (blueprint, site) = (index as u32, ghost_outline(s.world.blueprint_skirts.as_deref().map(Vec::as_slice), index, *position));
            let ok = spot_allowed(s, i, bp, *position, moving);
            Some(crate::render::scene::Ghost { blueprint, position: *position, color: if ok { GHOST_OK } else { GHOST_BLOCKED }, site })
        })
        .collect();
    s.frame_input.ghost = (!ghosts.is_empty()).then(|| ghosts.remove(0));
    s.frame_input.template_ghosts = ghosts;
}

/// The sim's latest verdict on spot `i` of the placement query (blueprint
/// `bp` at `position`): whether it may be built there. The answer for
/// exactly that spot if there is one, else the same slot's from a snapshot
/// ago (the cursor moved since); no answer yet: allowed.
fn placement_allows(answers: &[(String, [f32; 3], Option<[f32; 4]>, bool)], i: usize, bp: &str, position: glam::Vec3) -> bool {
    let here = |a: &&(String, [f32; 3], Option<[f32; 4]>, bool)| a.0 == bp && (a.1[0] - position.x).abs() < 1e-3 && (a.1[2] - position.z).abs() < 1e-3;
    answers.iter().find(here).or_else(|| answers.get(i).filter(|a| a.0 == bp)).is_none_or(|a| a.3)
}

/// The outline of blueprint `index`'s ghost at `position`: its build skirt
/// there, from the snapshot's list. Not from the sim's answer for the spot,
/// which comes a snapshot later, and not at all until the sim gets to it.
fn ghost_outline(skirts: Option<&[Option<[f32; 4]>]>, index: usize, position: glam::Vec3) -> Option<[f32; 4]> {
    let [x0, z0, x1, z1] = (*skirts?.get(index)?)?;
    Some([position.x + x0, position.z + z0, position.x + x1, position.z + z1])
}

/// The structures of `builds` that may go where they are ([`spot_allowed`]):
/// red ghosts are left out, the rest are still ordered.
fn placeable(s: &RenderState, builds: Vec<(String, glam::Vec3)>) -> Vec<(String, glam::Vec3)> {
    builds
        .into_iter()
        .enumerate()
        .filter(|(i, (bp, p))| spot_allowed(s, *i, bp, *p, None))
        .map(|(_, b)| b)
        .collect()
}

/// A build mode click with nowhere to build: no order, and the interface
/// hears so (`queue`: Shift held).
fn build_refused(s: &RenderState, queue: bool) {
    if let Some(vm) = &s.ui
        && let Err(e) = vm.build_refused(queue)
    {
        tracing::warn!("UI OnCommandIssued: {e}");
    }
}

/// The structures build mode would order now: a drag build's line from
/// where the drag began to the ground under the cursor, or the active build
/// template's structures (`SetActiveBuildTemplate`) about it, each snapped to
/// its footprint; empty otherwise.
fn template_builds(s: &RenderState) -> Vec<(String, glam::Vec3)> {
    let (Some(vm), Some((cx, cy))) = (&s.ui, s.input.cursor) else { return Vec::new() };
    let Ok(Some((mode, name))) = vm.command_mode() else { return Vec::new() };
    if mode != "build" {
        return Vec::new();
    }
    let Some(ground) = s.world.ground_at(cx as f32, cy as f32) else { return Vec::new() };
    if let Some(start) = s.build_drag {
        let fp = vm.footprint(&name).unwrap_or((1.0, 1.0));
        let spacing = vm.drag_spacing(&name).unwrap_or(fp);
        let bp = name.to_lowercase();
        return crate::render::player::drag_line(&s.world, start, ground, fp, spacing).into_iter().map(|p| (bp.clone(), p)).collect();
    }
    let Ok(Some(items)) = vm.build_template() else { return Vec::new() };
    items
        .into_iter()
        .map(|(bp, x, z)| {
            let fp = vm.footprint(&bp).unwrap_or((1.0, 1.0));
            let at = crate::render::player::snap_to_footprint(&s.world, glam::Vec3::new(ground.x + x, ground.y, ground.z + z), fp);
            (bp, at)
        })
        .collect()
}

/// Starts the game a lobby launched (or the recording the Replay dialog
/// picked, or the last session again): it goes to the engine thread, and
/// the current interface makes way for the game's.
fn launch_game(s: &mut RenderState, launched: rts_core_engine::engine::session::Launch) {
    use rts_core_engine::engine::session::Launch;
    let Some(launch) = &s.launch else { return };
    // A seek restarts the replay behind the interface's back (the real game
    // has no seek, so no loading dialog).
    let seek = matches!(launched, Launch::Seek(_));
    let replay = match &launched {
        Launch::Replay(path) => {
            s.timeline = crate::render::state::read_timeline(path);
            s.keyframes = crate::render::state::Keyframes::for_replay(path);
            // The player's keyframe options, for the engine thread's
            // keyframes of this replay.
            if let Some(settings) = s.ui.as_ref().and_then(|vm| vm.keyframe_settings().inspect_err(|e| tracing::warn!("keyframe options: {e}")).ok()) {
                rts_core_engine::engine::keyframe::recorder::set_settings(settings);
            }
            true
        }
        Launch::Restart | Launch::Seek(_) => s.replay,
        Launch::Game { .. } | Launch::Save(_) | Launch::Viewer { .. } => {
            s.timeline = None;
            s.keyframes = None;
            false
        }
    };
    // The game's interface waits for this game's mods, not the last one's.
    rts_core_engine::engine::mods::clear_session();
    if launch.send(launched).is_err() {
        tracing::error!("launch: the engine thread is gone");
        return;
    }
    // A replay: the interface's `SessionIsReplay`, and no army to command.
    s.replay = replay;
    tracing::info!(replay, "launched a game");
    s.carried_prefs = s.ui.as_ref().and_then(|vm| vm.prefs().inspect_err(|e| tracing::warn!("interface preferences: {e}")).ok());
    s.front_end = false;
    // The interface that launched the match shows moho's loading dialog
    // while the game's loads.
    s.command_line_start = false;
    if let Some(vm) = s.ui.take().filter(|_| !seek) {
        if let Err(e) = vm.start_loading_dialog() {
            tracing::warn!("loading dialog: {e}");
        }
        s.loading_ui = Some(vm);
        s.loading_wait = Some(std::time::Instant::now() + LOADING_WAIT);
    }
    s.ui_booting = None;
    s.ui_failed = false;
}

/// How long the game interface's boot waits at most for the loading movie
/// to show (it blocks the render thread: the screen keeps what was last
/// drawn).
const LOADING_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Ends the running session on the render side: its sim runs no more ticks
/// and the engine thread moves on to the next launch (`SimControl::close`);
/// the world, the camera work and the player's selection go with it (the
/// next engine's first snapshot starts the heads' scenes afresh), and on the
/// way to the front end the player's army too.
fn close_session(s: &mut RenderState, end: crate::render::player::SessionEnd) {
    s.control.close();
    s.settings.force_lod = None;
    s.settings.follow_projectiles = true;
    s.world.begin_session();
    s.world.silence();
    s.player.end_session(end);
    s.pending_orders.clear();
    s.ui_selection.clear();
    s.pending_select.clear();
    s.pending_ui_lua = None;
    s.tracks.clear();
    s.projectile_follows.clear();
    s.camera_moves.clear();
    s.camera_waiting.clear();
    s.minimap.end_session();
}

/// Starts the session again (`RestartSession`): this one closes and the
/// engine launches the last again, with a fresh interface.
fn restart_session(s: &mut RenderState) {
    tracing::info!("restarting the session");
    close_session(s, crate::render::player::SessionEnd::Restart);
    launch_game(s, rts_core_engine::engine::session::Launch::Restart);
}

/// Starts the replay again from its latest keyframe at or before `tick`
/// (from the start without one), with a fresh interface.
fn restart_session_at(s: &mut RenderState, tick: u64) {
    tracing::info!(tick, "restarting the replay at a keyframe");
    close_session(s, crate::render::player::SessionEnd::Restart);
    launch_game(s, rts_core_engine::engine::session::Launch::Seek(tick));
}

/// How far the camera is from the ground when a seek lands on an event.
const SEEK_ZOOM: f32 = 60.0;

/// Starts a replay seek (`Replay.Seek`): the sim runs flat out and holds at
/// the target tick (`SimControl::hold_at`). An earlier tick than now
/// restarts the replay from its latest keyframe at or before the target
/// (from the start without one), as does a later one with a keyframe more
/// than a keyframe interval ahead of now; then it runs flat out from there.
fn start_seek(s: &mut RenderState, request: rts_core_engine::ui::replay::SeekRequest) {
    use rts_core_engine::engine::snapshot::SimControl;
    // A seek on top of a seek keeps the speed from before the first.
    let speed = s.seek.as_ref().map_or_else(|| s.control.speed(), |k| k.speed);
    // No further than the recording goes (the replay ends there).
    let request = match s.timeline.as_ref().filter(|t| t.marked) {
        Some(t) => rts_core_engine::ui::replay::SeekRequest { tick: request.tick.min(t.length), ..request },
        None => request,
    };
    let back = request.tick < s.world.sim_tick;
    let every = rts_core_engine::engine::keyframe::recorder::settings().every;
    let ahead = s.keyframes.as_ref().and_then(|k| k.at_or_before(request.tick)).filter(|&k| k > s.world.sim_tick + every);
    let restart = back || ahead.is_some();
    tracing::info!(from = s.world.sim_tick, to = request.tick, back, keyframe = ?s.keyframes.as_ref().and_then(|k| k.at_or_before(request.tick)), "replay seek");
    s.seek = Some(crate::render::state::Seek { target: request.tick, session: s.world.session + restart as u64, speed, focus: request.focus });
    s.control.set_hold_at(request.tick);
    s.control.set_speed(SimControl::MAX);
    s.control.set_paused(false);
    if restart {
        restart_session_at(s, request.tick);
    }
}

/// A seek arrived (the world shows its session at the target tick): the
/// sim carries on at the speed from before, and the camera looks where the
/// seek asked.
fn update_seek(s: &mut RenderState) {
    // (The replay may end first: its last tick is as far as it goes.)
    let Some(seek) = s.seek.as_ref().filter(|k| s.world.session == k.session && (s.world.sim_tick >= k.target || s.world.game_over)).cloned() else { return };
    tracing::info!(tick = s.world.sim_tick, "replay seek arrived");
    s.control.set_hold_at(u64::MAX);
    s.control.set_speed(seek.speed);
    if let Some(focus) = seek.focus {
        let request = rts_core_engine::ui::CameraRequest { camera: None, focus: Some(focus), zoom: Some(SEEK_ZOOM), reset: false, wheel: None, seconds: 0.0, max_zoom_mult: None, track: None, hold_rotation: false, revert_rotation: false, rotation: None, ..Default::default() };
        s.camera_waiting.push((0, request));
    }
    s.seek = None;
}

/// Returns to the main menu (`ExitGame`): the session closes, and the
/// game's interface makes way for the front end's, fresh as at start-up.
fn return_to_front_end(s: &mut RenderState, carried: Option<crate::engine::sim::lua_data::LuaData>) {
    tracing::info!("the interface returned to the front end");
    close_session(s, crate::render::player::SessionEnd::FrontEnd);
    s.carried_prefs = carried;
    s.front_end = true;
    s.replay = false;
    s.timeline = None;
    s.keyframes = None;
    s.seek = None;
    s.ui = None;
    s.ui_booting = None;
    s.loading_ui = None;
    s.ui_failed = false;
}

/// Writes the interface's preferences to `path` (`SavePreferences`, and
/// at exit as moho does). No path: a `--screenshot` run, nothing saved.
pub fn save_prefs(path: Option<&std::path::Path>, vm: &rts_core_engine::ui::UserVm) {
    let Some(path) = path else { return };
    let saved = vm.prefs().map_err(|e| e.to_string()).and_then(|p| rts_core_engine::ui::prefs::save_file(path, &p).map_err(|e| e.to_string()));
    match saved {
        Ok(()) => tracing::info!("preferences saved to {}", path.display()),
        Err(e) => tracing::warn!("preferences {}: {e}", path.display()),
    }
}

/// Lays `vm`'s interface out on the heads' screens, in logical pixels. The
/// main one is laid out above the stats bar (#302), which egui draws over the
/// window's bottom; positions are from the top, so the mouse's are the same.
/// (Only a change lays it out again: `set_screen`.)
fn lay_out_interface(s: &RenderState, vm: &rts_core_engine::ui::UserVm) {
    let scale = s.ui_scale();
    let _ = vm.set_screen(s.surface_config.width as f32 / scale, interface_height(s.surface_config.height as f32, s.bar.reserve.height, scale));
    if let Some(h) = &s.second {
        let scale = s.head_scale(1);
        let _ = vm.set_head_screen(1, h.size.0 as f32 / scale, h.size.1 as f32 / scale);
    }
}

/// A loading dialog's draw list in physical pixels over black (moho's cleared
/// screen), on a head `size` physical pixels large.
fn over_black(list: mlua::Result<Vec<rts_core_engine::ui::controls::DrawItem>>, size: [f32; 2], scale: f32) -> Vec<rts_core_engine::ui::controls::DrawItem> {
    let black = rts_core_engine::ui::controls::DrawItem::Quad { rect: [0.0, 0.0, size[0], size[1]], texture: None, uv: [0.0, 0.0, 1.0, 1.0], color: [0.0, 0.0, 0.0, 1.0], tiled: false };
    let list = list.unwrap_or_else(|e| {
        tracing::warn!("loading dialog draw list: {e}");
        Vec::new()
    });
    std::iter::once(black).chain(list.into_iter().map(|i| to_physical(i, scale))).collect()
}

/// Runs and draws the loading dialog of the interface that launched the
/// match, or of the game's own while it has no session. It takes no input.
/// Returns whether the loading movie is on screen.
fn draw_loading(s: &mut RenderState, dt: f32) -> bool {
    let Some(vm) = s.loading_ui.as_ref().or(s.ui_booting.as_ref().filter(|vm| vm.is_loading())) else { return false };
    let _span = rts_core_engine::prof_span!("loading dialog");
    lay_out_interface(s, vm);
    if let Err(e) = vm.frame(dt) {
        tracing::warn!("loading dialog frame: {e}");
    }
    let size = [s.surface_config.width as f32, s.surface_config.height as f32];
    let items = over_black(vm.draw_list(), size, s.ui_scale());
    let movie = items.iter().any(|i| matches!(i, rts_core_engine::ui::controls::DrawItem::Movie { .. }));
    let head_scale = s.head_scale(1);
    if let Some(h) = s.second.as_mut() {
        let size = [h.size.0 as f32, h.size.1 as f32];
        h.ui_items = std::sync::Arc::new(over_black(vm.head_draw_list(1), size, head_scale));
    }
    s.ui_cursor = vm.cursor();
    s.ui_items = items;
    movie
}

fn update_ui(s: &mut RenderState, dt: f32) {
    let _span = rts_core_engine::prof_span!("interface");
    if s.ui.is_none() {
        if s.ui_failed {
            // No interface to read Secondary Adapter from: `--second-head`
            // alone decides.
            s.decide_second_head(None);
            // (The loading dialog hid the cursor and drew on both heads.)
            s.loading_ui = None;
            s.ui_items.clear();
            s.ui_cursor = rts_core_engine::ui::cursor::Wanted::System;
            if let Some(h) = s.second.as_mut() {
                h.ui_items = Default::default();
            }
            return;
        }
        // While the game's interface boots, the loading dialog. The boot
        // waits until a frame with the movie has been shown.
        let held = s.loading_wait.is_some_and(|until| std::time::Instant::now() < until);
        if draw_loading(s, dt) {
            s.loading_wait = None;
        }
        if held {
            return;
        }
        let Some(vfs) = s.world.models_vfs() else { return };
        // Stage 1, as soon as the file system arrives (the engine sends it
        // before the game starts up): the interface's own blueprint load and
        // `userInit.lua`, while the sim starts up on its thread.
        // A game's interface runs the session's mods: it waits for the sim
        // to say which (it does so before its blueprints load).
        let session_mods = if s.front_end || s.ui_booting.is_some() {
            None
        } else {
            let Some(m) = rts_core_engine::engine::mods::session() else { return };
            Some(m)
        };
        if s.ui_booting.is_none() {
            s.command_heads(|| crate::render::present::Command::UiVfs(vfs.clone()));
            let _s = rts_core_engine::prof_span!("interface init (blueprints, userInit)");
            let vm = match s.world.script_cache.clone() {
                Some(cache) => rts_core_engine::ui::UserVm::with_cache(vfs, cache),
                None => rts_core_engine::ui::UserVm::new(vfs),
            };
            // The player's Game.prefs (options, key bindings) first, or the
            // front end's when a lobby launched this game.
            let carried = s.carried_prefs.take();
            let vm = vm.inspect(|vm| {
                if let Some(prefs) = &carried {
                    if let Err(e) = vm.set_prefs(prefs) {
                        tracing::warn!("front end preferences: {e}");
                    }
                } else if let Some(p) = &s.prefs.load {
                    match vm.load_prefs(p) {
                        Ok(()) => tracing::info!("preferences from {}", p.display()),
                        Err(e) => tracing::warn!("preferences {}: {e}", p.display()),
                    }
                }
            });
            let vm = vm.and_then(|vm| match &session_mods {
                Some(m) => vm.activate_session_mods(m).map(|_| vm),
                None => Ok(vm),
            });
            match vm.and_then(|vm| vm.init().map(|_| vm)) {
                Ok(vm) => {
                    s.world.set_mod_icons(vm.mod_icons().unwrap_or_else(|e| {
                        tracing::warn!("icon mods: {e}");
                        Default::default()
                    }));
                    // The second head, decided by the first interface's
                    // profile (Secondary Adapter takes a restart in FAF),
                    // and every interface told of it before it starts.
                    let option = vm.lua().load("local v = GetOptions('secondary_adapter') return v ~= nil and tostring(v) or nil").eval::<Option<String>>().unwrap_or_else(|e| {
                        tracing::warn!("Secondary Adapter: {e}");
                        None
                    });
                    s.ui_booting = Some(vm);
                    crate::render::console::apply_displays(s);
                    crate::render::console::apply_texture_detail(s);
                    let Some(vm) = s.ui_booting.take() else { return };
                    s.decide_second_head(option.as_deref());
                    let head1 = match (&s.second, &s.second_wanted) {
                        (Some(h), _) => Some((h.size.0, h.size.1, h.scale_factor)),
                        (None, Some((_, w, h, scale))) => Some((*w, *h, *scale)),
                        _ => None,
                    };
                    if let Some((w, h, scale)) = head1 {
                        vm.set_heads(2);
                        let _ = vm.set_head_screen(1, w as f32 / scale, h as f32 / scale);
                    }
                    // `--session` and a command-line replay have no earlier
                    // interface: the game's own shows the loading dialog
                    // while the session starts, from the next frame on (held
                    // as a launch's is, however soon the session is up).
                    if !s.front_end && s.command_line_start {
                        if let Err(e) = vm.start_loading_dialog() {
                            tracing::warn!("loading dialog: {e}");
                        }
                        s.ui_booting = Some(vm);
                        s.loading_wait = Some(std::time::Instant::now() + LOADING_WAIT);
                        return;
                    }
                    s.ui_booting = Some(vm);
                }
                Err(e) => {
                    tracing::error!("user layer failed to start: {e}");
                    s.ui_failed = true;
                    return;
                }
            }
        }
        // The front end: no session to wait for, the main menu starts now.
        if s.front_end {
            let Some(vm) = s.ui_booting.take() else { return };
            let _s = rts_core_engine::prof_span!("interface start (front end)");
            // The startup movies play once, before the first main menu.
            let started = if std::mem::take(&mut s.splash) { vm.start_splash_screens() } else { vm.start_front_end() };
            match started {
                Ok(()) => {
                    tracing::info!("front end started");
                    s.ui = Some(vm);
                    crate::render::console::apply_profile(s);
                }
                Err(e) => {
                    tracing::error!("front end failed to start: {e}");
                    s.ui_failed = true;
                }
            }
            return;
        }
        // Stage 2, once the session is up: the game's armies before the
        // interface is built (FAF's CreateUI reads GetArmiesTable: score
        // panel, unit view), then the panels.
        let (Some(armies), Some(scenario)) = (s.world.armies.clone(), s.world.scenario.clone()) else { return };
        // And once the armies' units are in the frame (or a second in, for
        // a game without any): FAF's first update zooms to the ACU.
        if s.world.tick < 10 && !s.world.latest_entities().iter().any(|e| e.army != 0) {
            return;
        }
        let Some(vm) = s.ui_booting.take() else { return };
        let _s = rts_core_engine::prof_span!("interface start (CreateUI)");
        // FAF builds the interface by the flag (`UserVm::start_hud_with`);
        // the Sync tables themselves go to `OnSync` below as always.
        let campaign_mode = s.world.campaign_mode;
        // A lobby's game: the player commands the army the sim gave them
        // (a replay's recorder's army isn't the viewer's).
        s.player.adopt_army(s.world.local_army, s.replay);
        match Ok(vm)
            .and_then(|vm: rts_core_engine::ui::UserVm| vm.set_armies(&armies).map(|_| vm))
            .and_then(|vm| vm.set_army_display(s.world.army_display.as_deref().map_or(&[], |c| c.as_slice())).map(|_| vm))
            .and_then(|vm| vm.set_alliances(s.world.alliances.as_deref().map_or(&[], |a| a.as_slice())).map(|_| vm))
            .and_then(|vm| vm.set_scenario(&scenario).map(|_| vm))
            .and_then(|vm| vm.set_replay_timeline(s.timeline.clone()).map(|_| vm))
            .and_then(|vm| vm.set_session_flags(s.replay, s.replay || s.player.player.or(s.world.local_army).is_none()).map(|_| vm))
            // Before the interface starts: FAF's gamemain keeps it as
            // `OriginalFocusArmy` (pings, ally checks).
            .and_then(|vm| vm.set_focus_army(s.player.player.map_or(-1, |a| a as i64)).map(|_| vm))
            .and_then(|vm| vm.start_hud_with(campaign_mode).map(|_| vm))
        {
            Ok(vm) => {
                tracing::info!("user layer started");
                s.ui_alliances = s.world.alliances.clone();
                s.ui_army_display = s.world.army_display.clone();
                s.ui = Some(vm);
                s.loading_ui = None;
                crate::render::console::apply_profile(s);
                // Its first beat (the units) before its first frame: FAF's
                // OnFirstUpdate zooms to the ACU (GetArmyAvatars).
                s.ui_tick = u64::MAX;
            }
            Err(e) => {
                tracing::error!("user layer failed to start: {e}");
                s.ui_failed = true;
                return;
            }
        }
    }
    let Some(vm) = &s.ui else {
        // No interface: the strategic icons alone.
        s.ui_items.clear();
        return;
    };
    // The interface's screen is logical pixels (as the base game's at this
    // window size); its draw list is scaled back up below.
    let screen = [s.surface_config.width as f32, s.surface_config.height as f32];
    let ui_scale = s.ui_scale();
    lay_out_interface(s, vm);
    // FAF's camera API: it reads our cameras and asks for moves / zooms,
    // each for the camera it names (the main one when it names none). The
    // requests wait for the world to show, and a request for a camera not
    // made yet (its view opened this frame) waits a few frames for it.
    if let Some(Ok(requests)) = s.world.camera().is_some().then(|| vm.take_camera_requests()) {
        use crate::render::camera::MAIN;
        // (A scripted camera holds it the whole run.)
        let start_up = !s.camera_path.is_empty() || (s.camera_override.is_some() && s.world.tick < CAMERA_OVERRIDE_TICKS);
        let requests: Vec<(u32, rts_core_engine::ui::CameraRequest)> = std::mem::take(&mut s.camera_waiting).into_iter().chain(requests.into_iter().map(|r| (0, r))).collect();
        for (_, r) in &requests {
            if let (Some(m), Some(cam)) = (r.max_zoom_mult, s.world.cameras.get_mut(r.camera.as_deref().unwrap_or(MAIN))) {
                cam.set_max_zoom_mult(m);
            }
        }
        for (age, mut r) in requests.into_iter().filter(|_| !start_up) {
            // A wheel the interface passed on (`ZoomScale`): zoom as the
            // wheel over the world does, toward the cursor.
            if let Some(w) = r.wheel.take() {
                s.input.wheel += w;
            }
            // The minimap's camera: `Reset` (FAF's `CameraReset` a frame
            // in, and on `CAMERA_SYNC_PLAYABLE_RECT`), `SetMaxZoomMult`,
            // `SnapTo` / `MoveTo` (at once; their seconds aren't eased).
            if r.camera.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(MINIMAP)) {
                // (Before the minimap first shows, the zoom limit and the
                // reset wait for its size; a move waits a few frames.)
                let shown = s.world.map_size.zip(s.world.minimap.as_ref().map(|m| [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]]));
                let cam = &mut s.minimap.camera;
                match shown {
                    Some((map, size)) => {
                        if let Some(mult) = r.max_zoom_mult {
                            cam.set_max_zoom_mult(mult, size, map);
                        }
                        if r.reset {
                            cam.reset(size, map);
                        }
                        if r.focus.is_some() || r.zoom.is_some() {
                            cam.snap(r.focus.map(|f| [f[0], f[2]]), r.zoom, size, map);
                        }
                    }
                    None => {
                        if let Some(mult) = r.max_zoom_mult {
                            cam.max_zoom_mult = mult.max(0.1);
                        }
                        if r.reset {
                            cam.reset_when_shown();
                        }
                        if (r.focus.is_some() || r.zoom.is_some()) && age < CAMERA_WAIT_FRAMES {
                            s.camera_waiting.push((age + 1, r));
                        }
                    }
                }
                continue;
            }
            if s.world.cameras.get(r.camera.as_deref().unwrap_or(MAIN)).is_none() {
                if age < CAMERA_WAIT_FRAMES {
                    s.camera_waiting.push((age + 1, r));
                }
                continue;
            }
            let name = r.camera.unwrap_or_else(|| MAIN.to_owned());
            // `TrackEntities`: heads for the entities' middle and follows
            // them; another place to look at ends the following.
            let follow = r.track.and_then(|mut ids| middle(|id| s.world.drawn_position(id), &mut ids).map(|at| (ids, at)));
            let Some(cam) = s.world.cameras.get_mut(&name) else { continue };
            // Where the request leaves the camera (a timed move starts
            // from where the camera is now).
            let (mut x, mut y, mut z, mut zoom) = (cam.target.x, cam.target.y, cam.target.z, cam.zoom);
            if let Some(game) = r.game_clock {
                cam.game_clock = game;
            }
            if let Some(ease) = r.ease {
                cam.ease = ease;
            }
            if r.hold_rotation {
                cam.hold_rotation();
            }
            if r.revert_rotation {
                cam.revert_rotation();
            }
            if r.reset {
                // The default view faces north over the map's middle from
                // this camera's farthest zoom (its `SetMaxZoomMult` applied,
                // so straight down), as moho's (`probe_ui_controls` cam:
                // zoom = `GetMaxZoom()`, pitch 1.57).
                cam.clear_rotation();
                if let Some((w, h)) = s.world.map_size {
                    let fresh = crate::render::camera::Camera::new(w, h);
                    (x, z, zoom) = (fresh.target.x, fresh.target.z, cam.max_zoom);
                }
            }
            // The asked point's height too (moho keeps the whole point,
            // 0x7b02d0, and rests it on the surface along the view line).
            if let Some(f) = r.focus {
                (x, y, z) = (f[0], f[1], f[2]);
            }
            if let Some(asked) = r.zoom {
                zoom = asked.clamp(cam.min_zoom, cam.max_zoom);
            }
            if let Some((_, [mx, my, mz])) = follow {
                (x, y, z) = (mx, my, mz);
            }
            if r.reset || r.focus.is_some() || r.zoom.is_some() || follow.is_some() || r.rotation.is_some() {
                // A move or a new view ends a spin (it leaves moho's spin mode).
                cam.spin = None;
                let timed = (r.seconds > 0.0).then(|| {
                    let m = crate::render::camera::CameraMove::new(cam, glam::Vec3::new(x, y, z), zoom, r.seconds);
                    let m = match r.rotation {
                        Some((heading, pitch)) => m.with_rotation(cam, heading, pitch),
                        None => m,
                    };
                    m.keep_tangents(cam);
                    m
                });
                if timed.is_none() {
                    (cam.target, cam.zoom) = (glam::Vec3::new(x, y, z), zoom);
                    // `SnapTo`: the orientation at once, held.
                    if let Some((heading, pitch)) = r.rotation {
                        cam.set_rotation(heading, pitch);
                    }
                }
                s.camera_moves.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
                s.camera_moves.extend(timed.map(|m| (name.clone(), m)));
            }
            if let (Some((heading_rate, zoom_rate)), Some(cam)) = (r.spin, s.world.cameras.get_mut(&name)) {
                cam.start_spin(heading_rate, zoom_rate);
            }
            match follow {
                Some((ids, _)) => {
                    s.tracks.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
                    s.projectile_follows.retain(|f| !f.camera.eq_ignore_ascii_case(&name));
                    s.tracks.push((name, ids));
                }
                None if r.reset || r.focus.is_some() => {
                    s.tracks.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
                    s.projectile_follows.retain(|f| !f.camera.eq_ignore_ascii_case(&name));
                }
                None => {}
            }
        }
    }
    let states: Vec<rts_core_engine::ui::CameraState> = s
        .world
        .cameras
        .iter()
        .map(|(name, c)| {
            // A timed move under way, or one waiting for its camera's view.
            let moving = s.camera_moves.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
                || s.camera_waiting.iter().any(|(_, r)| r.seconds > 0.0 && r.camera.as_deref().unwrap_or(crate::render::camera::MAIN).eq_ignore_ascii_case(name));
            rts_core_engine::ui::CameraState { name: name.to_owned(), focus: c.target.into(), zoom: c.zoom, min: c.min_zoom, max: c.max_zoom, pitch: c.pitch(), heading: c.heading, moving }
        })
        .chain(minimap_camera_state(s))
        .collect();
    let _ = vm.set_camera_states(&states);
    // Each view's camera, on every head, for the interface's projections
    // and picks: a view's controls (FAF's pings) are placed through its own
    // camera while the mouse is on another head.
    let picks = [0, 1]
        .into_iter()
        .flat_map(|head| s.world.head_views(head).iter().map(move |v| (head, v)))
        .filter_map(|(head, v)| {
            let cam = s.world.cameras.get(&v.camera)?;
            Some(rts_core_engine::ui::world_pick::PickView {
                camera: v.camera.clone(),
                head,
                origin: [v.rect[0], v.rect[1]],
                view_proj: cam.view_proj(),
                inv_view_proj: cam.view_proj().inverse(),
                screen: v.size(),
                ui_scale: s.head_scale(head),
                target_y: cam.target.y,
                distance: cam.eye_distance(),
                terrain: s.world.terrain_view.clone(),
            })
        })
        .chain(minimap_pick_view(s))
        .collect();
    vm.set_pick_views(picks);
    // The lobby launched a game: the engine starts it, and the game gets a
    // fresh interface (moho switches Lua states), built once it is up.
    let launched = if s.front_end {
        let game = vm.take_launch_request().unwrap_or_else(|e| {
            tracing::error!("lobby launch: {e}");
            None
        });
        let profile = || vm.profile_name().inspect_err(|e| tracing::warn!("profile name: {e}")).ok().flatten();
        match game {
            Some(config) => Some(rts_core_engine::engine::session::Launch::Game { config, profile: profile() }),
            None => match vm.take_viewer_request().unwrap_or_else(|e| {
                tracing::error!("model viewer launch: {e}");
                None
            }) {
                Some(mods) => Some(rts_core_engine::engine::session::Launch::Viewer { mods }),
                None => match vm.take_replay_request().ok().flatten() {
                    Some(path) => Some(rts_core_engine::engine::session::Launch::Replay(path)),
                    None => vm.take_load_request().ok().flatten().map(rts_core_engine::engine::session::Launch::Save),
                },
            },
        }
    } else {
        None
    };
    if let Some(launched) = launched {
        // Dev / scripted tests: `RTS_GAME_UI_LUA=file` runs in the game's
        // interface once it is up (as `--ui-lua` does in the front end).
        if let Some(code) = std::env::var("RTS_GAME_UI_LUA").ok().and_then(|p| std::fs::read_to_string(p).ok()) {
            s.pending_ui_lua = Some(code);
        }
        // `--player-bot` plays every game launched (not a replay: `s.replay`).
        s.player_bot_pending = s.player_bot.is_some();
        // The model viewer's panel, once its game's interface is up.
        if matches!(launched, rts_core_engine::engine::session::Launch::Viewer { .. }) {
            s.startup_ui_lua = Some("import('/lua/ui/game/modelviewer.lua').Create()".into());
        }
        launch_game(s, launched);
        return;
    }
    // Pause both ways: the interface's pause button reaches the engine, and
    // any pause (the debug panel, the button) reaches the interface.
    // The interface's ground decals (range rings under the cursor).
    // The economy overlay: its look to the presenter, and the units' net
    // economy asked of the sim while it is on.
    let econ = vm.econ_overlay();
    if s.frame_input.econ_overlay.as_deref() != econ.as_ref() {
        s.frame_input.econ_overlay = econ.map(std::sync::Arc::new);
    }
    if let Ok(mut r) = s.request.lock() {
        r.econ_overlay = s.frame_input.econ_overlay.is_some();
    }
    if let Ok(Some(decals)) = vm.user_decals() {
        s.frame_input.user_decals = Some(std::sync::Arc::new(decals));
    }
    // Game speed both ways, in moho's steps.
    if let Ok(Some(step)) = vm.take_speed_request() {
        s.control.set_speed(rts_core_engine::engine::snapshot::SimControl::percent_of(step));
    }
    // In a networked game the speed everyone applied, not a request on its way.
    // `GetGameSpeed` is the speed asked for; `GetSimRate` the speed the game
    // really runs at (capped by the slowest machine, or measured flat out),
    // both as moho steps (FAF's clock shows "+asked / +actual", and its
    // `OnBeat` reads `GetSimRate() > 0` as sped up).
    let (asked, actual) = s.control.interface_steps();
    let _ = vm.set_game_speed(asked, actual as f32, s.control.changed_by());
    if let Ok(Some(p)) = vm.take_pause_request() {
        s.control.set_paused(p);
    }
    if let Err(e) = vm.set_paused(s.control.paused()) {
        tracing::warn!("UI pause: {e}");
    }
    // `--hold-shift` reads as Shift held to the interface too (`IsKeyDown`:
    // ReUI.Ranges and RFA draw their rings only while it's down).
    let _ = vm.set_modifiers(s.input.mods.shift || s.hold_shift, s.input.mods.ctrl, s.input.mods.alt);
    let mouse_order = s.input.cursor.and_then(|at| s.player.right_click_order(&s.world, at));
    // The unit under the cursor (not over a panel), for `GetRolloverInfo`.
    let rollover = s.input.cursor.filter(|&(x, y)| {
        let (ux, uy) = s.ui_point(x, y);
        !vm.over_interface(ux, uy).unwrap_or(true)
    });
    s.rollover = rollover.and_then(|(x, y)| s.world.pick(x as f32, y as f32));
    let _ = vm.set_rollover(s.rollover);
    if let Ok(mut r) = s.request.lock() {
        r.hovered = s.rollover;
    }
    // The selection's order waypoint nearest the cursor, within 12 pixels
    // (while one is dragged, that one); none while the graph is hidden.
    let shown = orders_shown(s);
    // (With those just given or moved, which the sim may not have run.)
    let latest = s.world.latest.as_ref().map(|l| l.debug.orders.as_slice()).unwrap_or(&[]);
    let ahead = (shown && !s.pending_orders.is_empty()).then(|| s.pending_orders.apply(latest));
    let orders = ahead.as_deref().unwrap_or(latest);
    s.hover_command = match &s.command_drag {
        Some(d) => Some((d.owner, d.to.as_ref().map_or_else(|| d.marker.clone(), |(_, p)| crate::render::player::moved_marker(&d.marker, p.to_array())))),
        None => rollover.filter(|_| shown).and_then(|(x, y)| {
            let (view, cam) = s.world.view_at(x as f32, y as f32)?;
            let mut best: Option<(f32, u32, &rts_core_engine::engine::snapshot::OrderMarker)> = None;
            for (unit, marks) in orders {
                for m in marks {
                    let Some(p) = view.project(cam, glam::Vec3::from_array(m.node)) else { continue };
                    let d2 = (p[0] - x as f32).powi(2) + (p[1] - y as f32).powi(2);
                    if d2 <= 144.0 && best.is_none_or(|(b, ..)| d2 < b) {
                        best = Some((d2, *unit, m));
                    }
                }
            }
            best.map(|(_, unit, m)| (unit, m.clone()))
        }),
    };
    let highlight = s.hover_command.as_ref().map(|(_, m)| (m.node, m.kind, m.command, m.blueprint.clone()));
    // Moho's move-to-patrol conversion (`CUIWorldView`'s flag at +0x25c,
    // MohoEngine.dll 0x10434ee3 / 0x103e6d70): hovering a Move (or
    // FormMove) waypoint while a right click would move, with every selected
    // unit holding 2+ orders, all of that kind, the hovered one not its last.
    s.patrol_convert = highlight
        .as_ref()
        .filter(|_| s.command_drag.is_none() && s.player.mode == crate::render::player::Mode::Normal && mouse_order == Some(rts_core_engine::engine::sim::command::CommandKind::Move))
        .and_then(|&(_, kind, command, _)| crate::render::player::patrol_routes(&s.player.selection, orders, kind, command));
    let _ = vm.set_convert_to_patrol(s.patrol_convert.is_some());
    let _ = vm.set_highlight_command(highlight);
    let _ = vm.set_mouse_order(mouse_order);
    {
        let shift = shift_held(s);
        if shift != s.ui_shift {
            s.ui_shift = shift;
            // The command graph is the game's (FAF's reclaim labels index the
            // world view, which the menus and lobby don't have).
            if !s.front_end
                && let Err(e) = vm.command_graph_show(shift)
            {
                tracing::warn!("UI OnCommandGraphShow: {e}");
            }
            // And the engine's half: the whole army's queued orders (not
            // only the selection's) draw while Shift is held.
            if let Ok(mut r) = s.request.lock() {
                r.all_orders = shift && !s.front_end;
            }
        }
    }
    if std::mem::take(&mut s.ui_resized)
        && let Err(e) = vm.application_resized(screen[0], screen[1]) {
        tracing::warn!("UI OnApplicationResize: {e}");
    }
    // The sim moved this client to another army (`SetFocusArmy`: common
    // army control merging it into a teammate's).
    if let Some(f) = s.world.focus_army_changed.take() {
        s.player.player = u32::try_from(f).ok().filter(|&a| a > 0);
        if let Err(e) = vm.set_focus_army(f.into()) {
            tracing::warn!("UI focus army: {e}");
        }
    }
    // An observer seeing the game as one army (the score board's
    // `SetFocusArmy`) commands nothing.
    s.player.view_only = s.player.player.is_none() && vm.focus_army().is_some();
    // Alliances changed in the sim (FAF's SetAlliance: teams, sharing).
    if let Some(a) = &s.world.alliances
        && !s.ui_alliances.as_ref().is_some_and(|u| std::sync::Arc::ptr_eq(u, a)) {
        if let Err(e) = vm.set_alliances(a) {
            tracing::warn!("UI alliances: {e}");
        }
        s.ui_alliances = Some(a.clone());
    }
    // How armies are shown changed in the sim (`SetArmyColor`,
    // `SetArmyShowScore`: campaign scripts).
    if let Some(c) = &s.world.army_display
        && !s.ui_army_display.as_ref().is_some_and(|u| std::sync::Arc::ptr_eq(u, c)) {
        if let Err(e) = vm.set_army_display(c) {
            tracing::warn!("UI army display: {e}");
        }
        s.ui_army_display = Some(c.clone());
    }
    // Units named by the sim (`SetCustomName`: AI and campaign commanders).
    if let Some(n) = &s.world.custom_names
        && !s.ui_custom_names.as_ref().is_some_and(|u| std::sync::Arc::ptr_eq(u, n)) {
        if let Err(e) = vm.set_custom_names(n) {
            tracing::warn!("UI custom names: {e}");
        }
        s.ui_custom_names = Some(n.clone());
    }
    // The player's team colours (`TeamColorMode`: FAF's team colour button).
    let (version, team) = vm.team_colors();
    if version != s.ui_team_colors {
        s.world.set_team_colors(team);
        s.ui_team_colors = version;
    }
    // The sim's Sync tables, in order (FAF's OnSync).
    let sync_span = rts_core_engine::prof_span!("interface sync");
    for v in std::mem::take(&mut s.world.pending_sync) {
        if let Err(e) = vm.sync(&v) {
            tracing::warn!("UI sync: {e}");
        }
    }
    drop(sync_span);
    // The game ended: after the beat's Sync, as moho's DoBeat.
    if s.world.game_over
        && let Err(e) = vm.set_game_over() {
        tracing::warn!("UI game over: {e}");
    }
    // The player left the session (FAF's score screen, quitting): this
    // client's sim stops, and a networked game's players are told.
    if vm.take_session_left().unwrap_or(false) {
        tracing::info!("the player left the session");
        s.control.leave();
        rts_core_engine::net::core::close_current();
    }
    // The interface asked to return to the main menu (FAF's `ExitGame`, the
    // score screen's Continue): the game's interface makes way for the
    // front end's, as moho switches Lua states back. Game only: the front
    // end's VM has `ExitGame` too, and must not tear itself down.
    if vm.take_save_request().unwrap_or(false) {
        save_prefs(s.prefs.save.as_deref(), vm);
        s.profile = crate::render::console::read_profile_options(vm);
        s.player.switch_right_click = s.profile.switch_right_click;
        s.displays_saved = true;
    }
    if !s.front_end && vm.take_menu_request().unwrap_or(false) {
        let carried = vm.prefs().inspect_err(|e| tracing::warn!("game preferences: {e}")).ok();
        return_to_front_end(s, carried);
        return;
    }
    // A save game loaded from the game's Load dialog: this session makes way
    // for it, as for a restart.
    if !s.front_end && let Some(path) = vm.take_load_request().ok().flatten() {
        tracing::info!(path = %path.display(), "loading a save game");
        s.seek = None;
        close_session(s, crate::render::player::SessionEnd::FrontEnd);
        launch_game(s, rts_core_engine::engine::session::Launch::Save(path));
        return;
    }
    if !s.front_end && vm.take_restart_request().unwrap_or(false) {
        s.seek = None;
        restart_session(s);
        return;
    }
    vm.set_seeking(s.seek.as_ref().map(|k| k.target));
    if let Some(k) = s.keyframes.as_mut().filter(|_| s.replay)
        && k.refresh() {
        let settings = rts_core_engine::engine::keyframe::recorder::settings();
        vm.set_replay_keyframes(rts_core_engine::ui::replay::ReplayKeyframes { ticks: k.ticks.clone(), every: settings.every, precompute: settings.precompute });
    }
    if let Some(request) = vm.take_seek_request().filter(|_| !s.front_end && s.replay) {
        start_seek(s, request);
        return;
    }
    // What this frame's `UISelectionByCategory` calls see of the view.
    vm.set_select_scope(rts_core_engine::ui::SelectScope {
        in_view: {
            let test = s.world.in_view_test();
            Box::new(move |p| test(p.into()))
        },
        from: s
            .input
            .cursor
            .and_then(|(x, y)| s.world.ground_at(x as f32, y as f32))
            .or_else(|| s.world.camera().map(|c| c.target))
            .map(Into::into),
    });
    // (The interface may have selected since the events.)
    if let Ok(Some(ids)) = vm.take_selection_request() {
        s.player.selection = ids;
    }
    // The selection the interface shows: units' data, then FAF's
    // OnSelectionChanged when it changed. Selected units lost (killed, gone
    // from sight) leave `GetSelectedUnits` at once, but the callback for
    // them is paced ([`SelectionPacing`]).
    if s.player.selection != s.ui_selection || s.ui_selection_pacing.due() {
        let _s = rts_core_engine::prof_span!("interface selection");
        let lost_only = s.player.selection != s.ui_selection && lost_only(&s.ui_selection, &s.player.selection, |id| selectable_unit(&s.world, id));
        if lost_only && !s.ui_selection_pacing.ready() {
            if let Err(e) = vm.trim_selection(&s.player.selection) {
                tracing::warn!("UI selection: {e}");
            }
            s.ui_selection_pacing.lost = true;
        } else {
            let started = std::time::Instant::now();
            vm.set_orders_acked(s.world.orders_acked());
            let _ = vm.update_units(&s.world.interface_units(&s.player.selection));
            let told = if s.player.selection == s.ui_selection && !s.ui_selection_pacing.lost {
                vm.refresh_selection()
            } else {
                vm.set_selection(&s.player.selection)
            };
            if let Err(e) = told {
                tracing::warn!("UI selection: {e}");
            }
            s.ui_selection_pacing.ran(started.elapsed());
        }
        s.ui_selection = s.player.selection.clone();
    }
    // Selections the interface made (FAF's SelectUnits: idle engineers,
    // selection hotkeys, ...), OnSelectionChanged's own included.
    if let Ok(Some(ids)) = vm.take_selection_request() {
        s.player.selection = ids;
    }
    if !s.front_end
        && let Some(code) = s.startup_ui_lua.take()
        && let Err(e) = rts_core_engine::ui::run_source(vm.lua(), &code, "=[engine startup interface lua]")
    {
        tracing::warn!(target: "lua", "startup interface Lua failed: {e}");
    }
    if vm.time() > 6.0 {
        if !s.pending_select.is_empty() {
            s.player.selection = std::mem::take(&mut s.pending_select);
        }
        if let Some(code) = s.pending_ui_lua.take()
            && let Err(e) = rts_core_engine::ui::run_source(vm.lua(), &code, "=--ui-lua") {
            tracing::warn!(target: "lua", "--ui-lua failed: {e}");
        }
        if !s.front_end && !s.replay && s.player_bot_pending {
            s.player_bot_pending = false;
            if let Some(bot) = &s.player_bot
                && let Err(e) = bot.start(vm.lua())
            {
                tracing::warn!(target: "lua", "--player-bot failed: {e}");
            }
        }
    }
    // Orders given from the panels.
    match vm.take_orders() {
        Ok(orders) => {
            for o in orders {
                if let Some(spawn) = o.spawn {
                    s.player.spawn_ui(spawn);
                    continue;
                }
                if let Some(callback) = o.callback {
                    s.player.sim_callback_ui(o.units.unwrap_or_default(), callback);
                    continue;
                }
                if let Some(t) = o.toggle {
                    s.player.toggle_ui(&s.world, o.units.as_deref(), t);
                    continue;
                }
                if let Some(script) = o.script {
                    // `clear`: replace the queue; else it goes on the end.
                    s.player.script_ui(&s.world, o.units.as_deref(), script, crate::engine::sim::command::CommandTarget::None, !o.clear);
                    continue;
                }
                // `IssueDockCommand`: the interface picks the platform.
                if o.command == "UNITCOMMAND_Dock" {
                    s.player.issue_dock(&s.world, o.units.as_deref(), !o.clear);
                    continue;
                }
                // The player bot's build click (`__engine_build_click`):
                // build mode's left click at that ground point.
                if o.command == rts_core_engine::ui::BUILD_CLICK {
                    if let (Some(bp), Some(at)) = (o.blueprint.as_deref(), o.position)
                        && let Some(spot) = build_click_spot(&s.world, vm, bp, glam::Vec3::from_array(at))
                    {
                        s.player.issue_builds_for(&s.world, o.units.as_deref().unwrap_or(&[]), &[(bp.to_lowercase(), spot)], !o.clear);
                    }
                    continue;
                }
                match rts_core_engine::ui::command_kind(&o.command) {
                    Some(kind) => {
                        // Blueprint orders (`IssueBlueprintCommand`: factory
                        // builds, upgrades) queue unless told to clear, so an
                        // upgrade clicked on an upgrading structure goes after
                        // the one in progress; other orders replace.
                        use crate::engine::sim::command::CommandKind as K;
                        let queue = if matches!(kind, K::BuildFactory | K::Upgrade) { !o.clear } else { false };
                        s.player.issue_ui(&s.world, o.units.as_deref(), kind, o.blueprint.as_deref(), o.count, queue, o.position);
                    }
                    None => tracing::debug!(command = o.command, "interface order not supported yet"),
                }
            }
        }
        Err(e) => tracing::warn!("UI orders: {e}"),
    }
    // A new sim tick: the UI's beat. A paused sim offers its tick again
    // when asked for more of it (a unit just selected, its queue): the units
    // are read again, but no time passed, so Lua gets no beat.
    let beat = s.world.tick != s.ui_tick;
    if beat || s.world.snapshots != s.ui_snapshots {
        s.ui_snapshots = s.world.snapshots;
        let _s = rts_core_engine::prof_span!("interface beat");
        // The snapshots, for GetUnitById and the selection queries (a
        // unit's data is made when Lua asks); units the interface holds
        // beyond the selection that are gone are dropped.
        let world_span = rts_core_engine::prof_span!("beat: world units");
        vm.set_world(s.world.ui_world());
        if let Some(l) = &s.world.latest
            && let Err(e) = vm.set_engine_counts(&l.engine_counts)
        {
            tracing::warn!("UI engine stats: {e}");
        }
        if let Some(d) = &s.world.deposits {
            vm.set_deposits(d.clone());
        }
        drop(world_span);
        let known_span = rts_core_engine::prof_span!("beat: held units refresh");
        let _ = vm.refresh_held_units(&s.ui_selection);
        drop(known_span);
        // (Asked of the sim with the cursor's ghost: `update_build_ghost`.)
        let _ = s.ghost_checks.beat(&s.world, vm, vm.focus_army().map_or(-1, i64::from), |bp, at| queued_in_way(&s.world, &s.pending_orders, bp, at, None));

        {
            let _s = rts_core_engine::prof_span!("beat: selection refresh");
            // Their command data changed: OnSelectionChanged again, paced
            // as lost units are.
            if vm.update_units(&s.world.interface_units(&s.ui_selection)).unwrap_or(false) {
                if s.ui_selection_pacing.ready() {
                    let started = std::time::Instant::now();
                    if let Err(e) = vm.refresh_selection() {
                        tracing::warn!("UI selection refresh: {e}");
                    }
                    s.ui_selection_pacing.ran(started.elapsed());
                } else {
                    s.ui_selection_pacing.refresh = true;
                }
            }
        }
        // The construction panel's factory when it isn't selected (a mobile
        // factory's external factory): the engine sends its queue too.
        let queue_factory = vm.queue_factory();
        if let Ok(mut r) = s.request.lock() {
            r.queue_factory = queue_factory;
        }
        s.ui_tick = s.world.tick;
        let _s = rts_core_engine::prof_span!("beat: Lua (OnBeat)");
        if beat && let Err(e) = vm.beat(s.world.sim_tick, &s.world.economy) {
            tracing::warn!("UI beat: {e}");
        }
    }
    {
        let _s = rts_core_engine::prof_span!("interface frame (Lua)");
        if let Err(e) = vm.frame(dt) {
            tracing::warn!("UI frame: {e}");
        }
    }
    // Selected in this beat or frame (a user thread): the player's at once,
    // so the next frame's clicks order these units.
    if let Ok(Some(ids)) = vm.take_selection_request() {
        s.player.selection = ids;
    }
    // The interface (its minimap expanded into the map image and the
    // markers for what the GPU draws on it); the strategic icons go under
    // it from the entity table (`frame_compute.rs`).
    let mut items = Vec::new();
    let Some(vm) = &s.ui else { return };
    let draw_list_span = rts_core_engine::prof_span!("interface draw list");
    let ui = {
        let _l = rts_core_engine::prof_span!("draw list (Lua)");
        match vm.draw_list() {
            Ok(ui) => ui,
            Err(e) => {
                tracing::warn!("UI draw list: {e}");
                Vec::new()
            }
        }
    };
    s.minimap_rect = None;
    s.minimap_map_rect = None;
    s.world.minimap = None;
    s.minimap_view = None;
    // The world views the interface shows (back to front), drawn under it.
    let mut views = Vec::new();
    for item in ui {
        match to_physical(item, ui_scale) {
            rts_core_engine::ui::controls::DrawItem::Minimap { rect, cartographic, resources } => {
                s.minimap_rect = Some(rect);
                let _m = rts_core_engine::prof_span!("minimap items");
                items.extend(minimap_items(s, rect, cartographic, resources));
            }
            rts_core_engine::ui::controls::DrawItem::World { rect, camera, shapes } => views.push(crate::render::camera::View { camera, rect, shapes }),
            other => items.push(other),
        }
    }
    s.world.set_views(views);
    // The second head's: root frame 1's world views and draw list (no
    // minimap: it draws on the main window only).
    if let (Some(vm), Some(scale)) = (&s.ui, s.second.as_ref().map(|h| h.scale_factor.max(0.25))) {
        let ui = vm.head_draw_list(1).unwrap_or_else(|e| {
            tracing::warn!("UI draw list (head 2): {e}");
            Vec::new()
        });
        let (mut views, mut items) = (Vec::new(), Vec::new());
        for item in ui {
            match to_physical(item, scale) {
                rts_core_engine::ui::controls::DrawItem::World { rect, camera, shapes } => views.push(crate::render::camera::View { camera, rect, shapes }),
                rts_core_engine::ui::controls::DrawItem::Minimap { .. } => {}
                other => items.push(other),
            }
        }
        s.world.set_head_views(1, views);
        if let Some(h) = s.second.as_mut() {
            h.ui_items = std::sync::Arc::new(items);
        }
    }
    // The range overlays the interface has on, and each kind's own style.
    if let (Some(vm), true) = (&s.ui, s.frame_input.range_styles.is_empty()) {
        match vm.range_styles() {
            Ok(styles) => s.frame_input.range_styles = std::sync::Arc::new(styles),
            Err(e) => {
                tracing::warn!("UI range styles: {e}");
                s.frame_input.range_styles = std::sync::Arc::new(vec![None; rts_core_engine::engine::snapshot::RANGE_KINDS.len()]);
            }
        }
    }
    if let (Some(vm), Some(bps)) = (&s.ui, s.world.blueprints.clone()) {
        match vm.take_overlay_filters(&bps) {
            Ok(Some(filters)) => s.frame_input.range_filters = std::sync::Arc::new(filters),
            Ok(None) => {}
            Err(e) => tracing::warn!("UI range overlays: {e}"),
        }
    }
    // FAF's cursor, made the window's cursor after the frame (`app.rs`).
    if let Some(vm) = &s.ui {
        s.ui_cursor = vm.cursor();
    }
    drop(draw_list_span);
    s.ui_items = items;
}

/// The interface's pending selection (FAF's `SelectUnits`, which is
/// synchronous for its Lua) becomes the player's, so a click or key after it
/// acts on it, not on the one before (#279: a group key then a right click
/// in one frame ordered the previous selection).
fn adopt_interface_selection(s: &mut RenderState) {
    if let Some(vm) = &s.ui {
        adopt_selection(vm, &mut s.player.selection);
    }
}

/// [`adopt_interface_selection`]'s step: `selection` becomes the
/// interface's pending one, if it has one.
fn adopt_selection(vm: &rts_core_engine::ui::UserVm, selection: &mut Vec<u32>) {
    if let Ok(Some(ids)) = vm.take_selection_request() {
        *selection = ids;
    }
}

/// The player's own selection change (a click, a box) told to the
/// interface at once: FAF's `OnSelectionChanged`, and `GetSelectedUnits()`
/// for a hotkey's order later in the same frame (#279). As in
/// [`update_ui`], never held back ([`SelectionPacing`] is for the engine's
/// own re-runs), but its cost counts towards their pacing.
fn tell_interface_selection(s: &mut RenderState) {
    let Some(vm) = &s.ui else { return };
    if s.player.selection == s.ui_selection {
        return;
    }
    let _s = rts_core_engine::prof_span!("interface selection");
    let started = std::time::Instant::now();
    vm.set_orders_acked(s.world.orders_acked());
    let _ = vm.update_units(&s.world.interface_units(&s.player.selection));
    if let Err(e) = vm.set_selection(&s.player.selection) {
        tracing::warn!("UI selection: {e}");
    }
    s.ui_selection_pacing.ran(started.elapsed());
    s.ui_selection = s.player.selection.clone();
    // (`OnSelectionChanged` may itself select.)
    adopt_interface_selection(s);
}

/// Pacing of the selection callbacks the engine makes on its own: FAF's
/// `OnSelectionChanged` re-run when selected units are lost or their
/// command data changes (FAF expects the former: gamemain restores the
/// command mode when only removals come). It costs time in the selection's
/// size (FAF's panels filter the whole selection several times: about
/// 50 ms for 9000 aircraft). In a big battle selected units die
/// every beat, so a large selection kept the render thread in the callback
/// (a frozen window). A run waits until [`Self::FACTOR`] times the last
/// run's cost has passed since it, so these take at most about a fifth of
/// the frame time; a small selection's are as prompt as before. The
/// player's own selection changes are never held back.
#[derive(Default)]
pub struct SelectionPacing {
    /// When the last callback ran, and what it cost.
    last: Option<(std::time::Instant, std::time::Duration)>,
    /// Selected units were lost since the callback last ran.
    pub lost: bool,
    /// The selection's command data changed since it last ran.
    pub refresh: bool,
}

impl SelectionPacing {
    const FACTOR: u32 = 4;

    /// May a paced callback run now?
    pub fn ready(&self) -> bool {
        self.last.is_none_or(|(at, cost)| at.elapsed() >= cost * Self::FACTOR)
    }

    /// A held-back callback is waiting and may run now.
    pub fn due(&self) -> bool {
        (self.lost || self.refresh) && self.ready()
    }

    /// The callback ran (for any reason), taking `cost`.
    pub fn ran(&mut self, cost: std::time::Duration) {
        self.last = Some((std::time::Instant::now(), cost));
        self.lost = false;
        self.refresh = false;
    }
}

/// Whether `new` is `old` (both sorted) less units that aren't `live`
/// (selectable, as [`super::player::PlayerControl::prune`] keeps): killed
/// or gone, not deselected by the player.
fn lost_only(old: &[u32], new: &[u32], live: impl Fn(u32) -> bool) -> bool {
    new.iter().all(|id| old.binary_search(id).is_ok()) && old.iter().filter(|id| new.binary_search(id).is_err()).all(|&id| !live(id))
}

/// Is `id` a selectable unit in the scene (see [`lost_only`])?
fn selectable_unit(scene: &crate::render::world::World, id: u32) -> bool {
    scene.entity(id).is_some_and(|e| e.kind.is_unit() && !e.in_builder)
}

/// The minimap's pictures of the map, made once a session: the
/// cartographic one ([`crate::render::minimap::Cartographic`], drawn at the
/// minimap's size as `#minimap`) and the map's preview image (`#minimap-preview`,
/// drawn when the interface turns cartographic off: moho then draws the world
/// itself from above, which ours doesn't yet).
#[derive(Default)]
pub struct MinimapPreview {
    tried: bool,
    pub cartographic: Option<crate::render::minimap::Cartographic>,
    /// The cartographic image's pixel rectangle and the world rectangle it
    /// shows, once drawn.
    pub drawn: Option<([f32; 4], [f32; 4])>,
    /// The minimap's camera (`GetCamera('MiniMap')`).
    pub camera: crate::render::minimap::MinimapCamera,
    /// A left drag that started on the minimap moves the main camera.
    pub drag: bool,
    /// A middle drag that started on the minimap: the pixel it was pressed
    /// at (it pans the minimap's camera).
    pub pan: Option<[f32; 2]>,
    /// The deposit icons' texture sizes, by deposit type.
    resource_sizes: std::collections::BTreeMap<u8, (u32, u32)>,
}

impl MinimapPreview {
    /// The presenter that had the minimap's images is gone (its device was
    /// lost): they are made and sent again.
    pub fn resend(&mut self) {
        self.tried = false;
        self.drawn = None;
    }

    /// The session closed (`close_session`): the next session's map is
    /// looked for afresh (its upload replaces the last one's image).
    pub fn end_session(&mut self) {
        *self = Self::default();
    }

    /// The world's map preview when it is still to upload this session
    /// (`None` once looked for, found or not); the cartographic view's data
    /// is made at the same time.
    pub fn take_new(&mut self, world: &super::world::World) -> Option<rts_core_engine::engine::assets::dds::Texture> {
        if self.tried {
            return None;
        }
        self.tried = true;
        let view = world.terrain_view.clone();
        let map = view.as_ref().and_then(|t| t.map.clone());
        let vfs = world.models_vfs();
        let bytes = map.zip(vfs.clone()).and_then(|(path, vfs)| vfs.read().ok()?.read(&path).ok());
        if let (Some(bytes), Some(view)) = (&bytes, &view) {
            match rts_core_engine::engine::assets::scmap::read_minimap(bytes) {
                Ok((water, colors)) => {
                    // FAF's shader has its own tints for maps without colours.
                    let fallback = vfs
                        .as_ref()
                        .and_then(|v| v.read().ok()?.read("/effects/cartographic.fx").ok())
                        .is_some_and(|fx| fx.windows(10).any(|w| w == b"chunkiness"));
                    let _s = rts_core_engine::prof_span!("minimap cartographic data");
                    self.cartographic = Some(crate::render::minimap::Cartographic::new(view.width, view.height, &view.heights, water.map(|w| (w.surface, w.deep)), &colors, fallback));
                }
                Err(e) => tracing::warn!("minimap: {e}"),
            }
        }
        let image = bytes.and_then(|bytes| {
            let dds = rts_core_engine::engine::assets::scmap::read_preview(&bytes).ok()?.to_vec();
            rts_core_engine::engine::assets::dds::read(&dds, false).ok()
        });
        match image {
            Some(t) if !t.levels.is_empty() => Some(t),
            _ => {
                tracing::warn!("minimap: no map preview image");
                None
            }
        }
    }
}

/// The minimap camera's name (`GetCamera('MiniMap')`).
const MINIMAP: &str = "MiniMap";

/// The minimap's camera as the interface reads it (`GetCamera('MiniMap')`:
/// straight down, north up), while a minimap shows.
fn minimap_camera_state(s: &RenderState) -> Option<rts_core_engine::ui::CameraState> {
    let (m, map) = (s.world.minimap.as_ref()?, s.world.map_size?);
    let cam = &s.minimap.camera;
    let [x, z] = cam.focus;
    let size = [m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]];
    Some(rts_core_engine::ui::CameraState {
        name: MINIMAP.to_owned(),
        focus: [x, s.world.surface_at(x, z), z],
        zoom: cam.zoom,
        min: crate::render::minimap::MinimapCamera::MIN_ZOOM,
        max: cam.max_zoom(size, map),
        pitch: std::f32::consts::FRAC_PI_2,
        heading: crate::render::camera::DEFAULT_HEADING,
        moving: false,
    })
}

/// The minimap's view for the interface's projections (`Project` on the
/// minimap: FAF's pings on it) and picks: straight down through its
/// camera, on top of the world views.
fn minimap_pick_view(s: &RenderState) -> Option<rts_core_engine::ui::world_pick::PickView> {
    let m = s.world.minimap.as_ref()?;
    let (size, [fx, fz]) = ([m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]], m.camera.focus);
    let view_proj = m.camera.view_proj(size);
    Some(rts_core_engine::ui::world_pick::PickView {
        camera: MINIMAP.to_owned(),
        // (The minimap is on the main window only.)
        head: 0,
        origin: [m.rect[0], m.rect[1]],
        view_proj,
        inv_view_proj: view_proj.inverse(),
        screen: size,
        ui_scale: s.head_scale(0),
        target_y: s.world.surface_at(fx, fz),
        distance: crate::render::minimap::MinimapCamera::EYE_HEIGHT,
        terrain: s.world.terrain_view.clone(),
    })
}

/// The minimap in `rect` (the control), through its camera
/// ([`crate::render::minimap::MinimapCamera`]: the whole map fitted with
/// black bars beside it until the wheel zooms it): the cartographic view's
/// tints and contour lines (or the map's preview image with cartographic
/// off), each unit and structure as its strategic icon in its army's
/// colour, and the ground the main camera sees outlined in yellow.
fn minimap_items(s: &mut RenderState, rect: [f32; 4], cartographic: bool, resources: bool) -> Vec<rts_core_engine::ui::controls::DrawItem> {
    use rts_core_engine::ui::controls::DrawItem;
    let mut out = Vec::new();
    let Some((mw, mh)) = s.world.map_size else { return out };
    if let Some(t) = s.minimap.take_new(&s.world) {
        s.presenter.command(crate::render::present::Command::Image { name: "#minimap-preview".into(), w: t.width, h: t.height, rgba: t.levels[0].clone(), replace: true });
        s.ui_images.insert("#minimap-preview".into());
    }
    let quad = |rect: [f32; 4], texture: Option<String>, uv: [f32; 4], color: [f32; 4]| DrawItem::Quad { rect, texture, uv, color, tiled: false };
    let size = [rect[2] - rect[0], rect[3] - rect[1]];
    s.minimap.camera.fit(size, (mw, mh));
    let cam = s.minimap.camera;
    out.push(quad(rect, None, [0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 1.0]));
    let Some(map) = cam.map_rect(rect, (mw, mh)) else {
        s.minimap_map_rect = None;
        s.world.minimap = Some(crate::render::minimap::MinimapPointer { rect, camera: cam, map: (mw, mh) });
        return out;
    };
    s.minimap_map_rect = Some(map);
    // The world the map's pixels show, and an image of `world` drawn where
    // the camera puts it now (an older image stretches while the wheel
    // zooms: each is redrawn at the minimap's pixels once it settles).
    let world = {
        let [x0, z0] = cam.to_world(rect, [map[0], map[1]]);
        let [x1, z1] = cam.to_world(rect, [map[2], map[3]]);
        [x0, z0, x1, z1]
    };
    let placed = |image_world: [f32; 4]| {
        let [x0, y0] = cam.to_screen(rect, [image_world[0], image_world[1]]);
        let [x1, y1] = cam.to_screen(rect, [image_world[2], image_world[3]]);
        crate::render::overlays::clip_quad([x0, y0, x1, y1], map)
    };
    let (w, h) = (((map[2] - map[0]) as u32).max(1), ((map[3] - map[1]) as u32).max(1));
    let settled = !cam.moving();
    match (&s.minimap.cartographic, cartographic) {
        (Some(c), true) => {
            if s.minimap.drawn.is_none_or(|(px, wd)| (px != map || wd != world) && settled) {
                let _d = rts_core_engine::prof_span!("minimap cartographic image");
                let rgba = c.region_image(world, w, h);
                s.presenter.command(crate::render::present::Command::Image { name: "#minimap".into(), w, h, rgba, replace: true });
                s.ui_images.insert("#minimap".into());
                s.minimap.drawn = Some((map, world));
            }
            if let Some((r, uv)) = s.minimap.drawn.and_then(|(_, wd)| placed(wd)) {
                out.push(quad(r, Some("#minimap".into()), uv, [1.0; 4]));
            }
        }
        _ => {
            // The preview image covers the whole map.
            if let Some((r, uv)) = placed([0.0, 0.0, mw, mh]) {
                out.push(quad(r, Some("#minimap-preview".into()), uv, [1.0; 4]));
            }
        }
    }
    // Over the terrain, drawn by the GPU from its own data
    // (`minimap_gpu.rs`): fog of war (moho's vision pass darkens what no
    // vision circle of the view army's side reaches: black at alpha 0.33, a
    // hard edge per pixel, on the minimap as on the main view; FAF probe
    // `probe_gfx_minimapfog`), then the range rings (`ren_MinimapRanges`:
    // what the main view draws, through the minimap's camera, under the
    // icons; FAF probe `probe_gfx_minimap` `mm_select`).
    out.push(DrawItem::MinimapLayers { over: false });
    let to_mini = |x: f32, z: f32| cam.to_screen(rect, [x, z]);
    // `EnableResourceRendering`: each deposit as the zoomed-out view's
    // icon (`mass_strategic` / `hydrocarbon_strategic` at half the
    // texture's size, centred on a whole pixel), under the units (FAF probe
    // `probe_gfx_minimap` `mm_res`; their glow is not drawn).
    if resources && let Some(deposits) = s.world.deposits.clone() {
        let vfs = s.world.models_vfs();
        let scale = s.ui_scale();
        for &(kind, x, z, _) in deposits.iter() {
            let Some(path) = crate::render::resource_icons::TEXTURES.get((kind as usize).wrapping_sub(1)) else { continue };
            let (iw, ih) = *s.minimap.resource_sizes.entry(kind).or_insert_with(|| crate::render::overlays::dds_size(vfs.as_ref(), path).unwrap_or((0, 0)));
            if iw == 0 {
                continue;
            }
            let [px, py] = to_mini(x as f32, z as f32);
            let (hw, hh) = ((iw / 2) as f32 * 0.5 * scale, (ih / 2) as f32 * 0.5 * scale);
            if let Some((r, uv)) = crate::render::overlays::clip_quad(crate::render::overlays::pixel_rect(px, py, hw, hh), map) {
                out.push(quad(r, Some((*path).to_owned()), uv, [1.0; 4]));
            }
        }
    }
    // The units as their strategic icons (the main view's: the texture at its
    // own size, its grey fill in the army's colour, `_selected` when selected;
    // contacts as their grey generic shape), in the icon layers' order, over
    // the weapon fire (projectiles with a strategic icon as the zoomed-out
    // view draws them, while the minimap's zoom is past
    // `UI_StrategicProjectileLOD`: moho's `UI_forceWeaponsToYellow`, "Force
    // all minimap weapon fire to yellow"): drawn here from the entity
    // table's minimap view (`frame_compute.rs`).
    out.push(DrawItem::MinimapLayers { over: true });
    // What the main view sees: its corners' rays met with the level plane
    // through the camera's focus, outlined in yellow a pixel wide (a
    // trapezoid when the camera is tilted; the real game's top and bottom
    // edges are level whatever the ground, so not the terrain): four thin
    // quads the GPU makes from the corners (`minimap.wesl`).
    let main = s.world.head_views(0).iter().find(|v| v.camera.eq_ignore_ascii_case(crate::render::camera::MAIN));
    let corners: Vec<glam::Vec3> = match main.and_then(|v| Some((v, s.world.cameras.get(&v.camera)?))) {
        Some((v, cam)) => {
            let [l, t, r, b] = v.rect;
            [(l, t), (r, t), (r, b), (l, b)].iter().filter_map(|&(x, y)| crate::render::world::World::plane_through(v, cam, x, y, cam.target.y)).collect()
        }
        None => Vec::new(),
    };
    let outline = (corners.len() == 4).then(|| std::array::from_fn(|k| to_mini(corners[k].x, corners[k].z)));
    s.world.minimap = Some(crate::render::minimap::MinimapPointer { rect, camera: cam, map: (mw, mh) });
    s.minimap_view = Some(crate::render::minimap::MinimapView { rect, map, camera: cam, fog: s.world.fog_on, ranges: s.settings.minimap_ranges, outline, line: s.ui_scale().round().max(1.0) });
    out
}

/// The placement ghost and the interface's own meshes (order feedback),
/// from the interface's state this frame.
fn update_ghosts(s: &mut RenderState) {
    let _s = rts_core_engine::prof_span!("build ghost");
    update_build_ghost(s);
    // The formation preview: the units' ghosts (and icons, zoomed out) at
    // their slots, as this frame's cameras see them.
    (s.frame_input.formation_ghosts, s.frame_input.formation_icons) = match s.formation_preview.facing() {
        Some(facing) => s.world.formation_marks(&s.formation_preview.slots, facing),
        None => Default::default(),
    };
    s.frame_input.interface_meshes = s.ui.as_ref().map(|vm| vm.interface_meshes()).unwrap_or_default();
}

/// This frame's input for the GPU side: the world's cameras, views and
/// tables, the cursor, the unit under it, the selection, the settings (and
/// the ghosts and overlays the interface set).
/// Shift held (or `--hold-shift`).
fn shift_held(s: &RenderState) -> bool {
    use winit::keyboard::KeyCode as K;
    s.hold_shift || s.input.keys.contains(&K::ShiftLeft) || s.input.keys.contains(&K::ShiftRight)
}

/// Whether the command graph (order lines, waypoints, ETAs, build sites)
/// shows: only while Shift is held, as in the base game (real game,
/// `probe_rf_visual2` `move-far-live` / `eng-sel-live`: selected units with
/// orders show none of it without Shift), or while a waypoint is dragged.
/// Queued builds' ghosts and selection brackets show regardless.
fn orders_shown(s: &RenderState) -> bool {
    shift_held(s) || s.command_drag.is_some()
}

fn fill_input(s: &mut RenderState) {
    let show_orders = orders_shown(s);
    s.pending_orders.resolve(s.world.latest.as_deref());
    s.frame_input.pending_orders.clone_from(&s.pending_orders);
    let input = &mut s.frame_input;
    s.world.fill_input(0, input);
    // (The cursor on the second head's window isn't over this one.)
    let cursor = s.input.cursor.filter(|_| s.cursor_head == 0);
    input.cursor = cursor.map(|(x, y)| [x as f32, y as f32]);
    input.hovered = s.rollover;
    // What decides the strategic icons the views show, for the picks; the
    // icon under the cursor draws its `_over` state.
    let rules = &mut s.world.icon_rules;
    rules.selection.clone_from(&s.player.selection);
    rules.selection.sort_unstable();
    (rules.icon_scale, rules.ui_scale, rules.always, rules.force_lod) = (s.settings.icon_scale, s.scale_factor.max(0.25), s.settings.always_icons, s.settings.force_lod.is_some());
    input.icon_hover = input.cursor.and_then(|[x, y]| s.world.icon_over(x, y));
    input.minimap.clone_from(&s.minimap_view);
    input.ui_scale = s.scale_factor.max(0.25);
    input.selection.clone_from(&s.player.selection);
    input.show_orders = show_orders;
    // (Less memory after the graphics ran out: over the player's own.)
    input.settings = s.low_memory.apply(s.settings);
    let o = &mut input.overlays;
    o.rules = crate::render::overlays::BarRules { render: s.settings.render_bars, force_enemy: s.settings.force_enemy_bars, show_attached: s.profile.show_attached_bars, viewer: s.player.player, hovered: s.rollover };
    o.display_eta = s.profile.display_eta;
    o.cursor = cursor;
    (o.left_press, o.right_press) = if s.cursor_head == 0 { (s.player.left_press, s.player.right_press) } else { (None, None) };
    o.markers.clone_from(&s.player.markers);
}

/// A frame for the second head, when its present thread asks: the
/// snapshots taken since its last, the main frame's latest input with its
/// own views (and the cursor, while it's on its window), root frame 1's
/// draw list (the interface runs with the main window's frames).
pub fn second_frame(s: &mut RenderState) {
    let _frame = rts_core_engine::prof_span!("frame (head 2)");
    // Its cameras at its own rate (the main window's frames step the rest).
    let Some(h) = s.second.as_mut() else { return };
    let frame_start = std::time::Instant::now();
    let real = h.last_frame.elapsed().as_secs_f32();
    let dt = real.min(0.1);
    h.last_frame = frame_start;
    // Its FPS readout: the interval eased, as the main window's.
    h.frame_interval += (real.min(5.0) - h.frame_interval) * 0.1;
    s.world.set_active_head(s.cursor_head);
    {
        let _s = rts_core_engine::prof_span!("camera (head 2)");
        update_camera(s, 1, dt);
    }
    let RenderState { second, world, frame_input, cursor_head, input, player, show_status, .. } = s;
    let Some(h) = second.as_mut() else { return };
    if let Some(out) = h.presenter.take_out() {
        world.add_mesh_bounds(&out.mesh_bounds);
        h.cpu_ms = out.cpu_ms;
        h.gpu_ms = out.gpu_last_ms;
        h.gpu_wait_ms = out.gpu_wait_ms;
        h.captured |= out.captured;
    }
    let mut frame = frame_input.clone();
    // (The minimap draws on the main window only.)
    frame.minimap = None;
    world.fill_input(1, &mut frame);
    frame.ui_scale = h.scale_factor.max(0.25);
    // The main frame's cursor and drags are its window's: on this one only
    // while the cursor is here.
    let here = *cursor_head == 1;
    frame.cursor = input.cursor.filter(|_| here).map(|(x, y)| [x as f32, y as f32]);
    frame.overlays.cursor = input.cursor.filter(|_| here);
    (frame.overlays.left_press, frame.overlays.right_press) = if here { (player.left_press, player.right_press) } else { (None, None) };
    // `--screenshot`: this head's frame first (the main window's exits).
    let capture = match &h.capture {
        Some(path) if h.capture_requested && !h.capture_sent => {
            h.capture_sent = true;
            Some(crate::render::present::Capture::Run { path: path.clone(), exit: false })
        }
        _ => None,
    };
    let (egui, egui_textures) = fps_readout(h, *show_status);
    h.presenter.frame(crate::render::present::Frame {
        at: frame_start,
        input: Some(frame),
        ui_items: h.ui_items.clone(),
        ui_scale: h.scale_factor.max(0.25),
        egui: std::sync::Arc::new(egui),
        egui_textures,
        pixels_per_point: h.scale_factor.max(0.25),
        capture,
    });
    h.main_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
    crate::render::bench::record_second(h, world.tick, real);
    crate::engine::tracy::head2_frame_mark();
}

/// The second head's FPS and CPU time, small in its lower left corner
/// (shown with the main window's stats bar).
fn fps_readout(h: &crate::render::state::SecondHead, show: bool) -> (Vec<egui::ClippedPrimitive>, egui::TexturesDelta) {
    let ppp = h.scale_factor.max(0.25);
    if h.egui_ctx.pixels_per_point() != ppp {
        h.egui_ctx.set_pixels_per_point(ppp);
    }
    let points = egui::vec2(h.size.0 as f32 / ppp, h.size.1 as f32 / ppp);
    let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)), ..Default::default() };
    let (ms, cpu, render) = (h.frame_interval.max(1e-4), h.main_ms, h.cpu_ms);
    let output = h.egui_ctx.run_ui(raw, |ui| {
        if !show {
            return;
        }
        egui::Area::new(egui::Id::new("head 2 fps")).anchor(egui::Align2::LEFT_BOTTOM, [4.0, -4.0]).interactable(false).show(ui.ctx(), |ui| {
            egui::Frame::new().fill(egui::Color32::from_black_alpha(160)).inner_margin(egui::Margin::symmetric(6, 2)).corner_radius(3.0).show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(format!("{:.0} FPS  cpu {cpu:.1}ms + render {render:.1}ms", 1.0 / ms)).weak()).wrap_mode(egui::TextWrapMode::Extend));
            });
        });
    });
    (h.egui_ctx.tessellate(output.shapes, output.pixels_per_point), output.textures_delta)
}

/// Ticks `--camera` holds the view against the interface's start-up moves.
const CAMERA_OVERRIDE_TICKS: u64 = 10;

/// Makes one frame on the main thread, when the present thread asks for it:
/// snapshots, input and the camera, the interface's Lua and egui, then the
/// whole frame to the present thread.
pub fn render_frame(s: &mut RenderState) {
    // Keep up with the sim even when nothing can be drawn (window hidden).
    let _frame = rts_core_engine::prof_span!("frame");
    // The frame's CPU time: all of this function but its waits on the
    // swapchain (acquire, present), where vsync paces it.
    let frame_start = std::time::Instant::now();
    // A lost graphics device is made again from here, a step a frame.
    super::recovery::step(s);
    // What the present thread's last frame worked out.
    if let Some(out) = s.presenter.take_out() {
        take_present_out(s, out);
    }
    let aspect = s.surface_config.width as f32 / s.surface_config.height.max(1) as f32;
    let deltas = {
        let _s = rts_core_engine::prof_span!("receive snapshots");
        s.world.receive(&s.snapshots, aspect)
    };
    // To the scene every head draws: the next frame of any takes them in.
    // (Not to a lost device's scene: nothing takes them in.)
    if let Some(gpu) = s.gpu.as_ref().filter(|_| !deltas.is_empty() && s.recovery.drawing()) {
        gpu.scene.snapshots.lock().extend(deltas);
    }
    // (When the world's blend was taken: the scene draws as of then.)
    let received = std::time::Instant::now();
    update_seek(s);
    // `--camera`, held through start-up, so the interface's opening camera
    // move (FAF restores its saved view) doesn't replace it; or the bench's
    // scripted camera, at the tick this frame draws, all the way through.
    // The drawn tick: between the last two snapshots, as the units are.
    let drawn = (s.world.tick as f64 - 1.0 + f64::from(s.world.blend())).max(0.0);
    let view = super::camera_path::at(&s.camera_path, drawn).or(s.camera_override.filter(|_| s.world.tick < CAMERA_OVERRIDE_TICKS));
    if let Some((x, z, d)) = view {
        let y = s.world.look_at_height(x, z);
        if let Some(cam) = s.world.camera_mut() {
            cam.target = glam::Vec3::new(x, y, z);
            cam.zoom = d.clamp(cam.min_zoom, cam.max_zoom);
        }
    }
    s.world.update_listener();

    // Selection and orders (physical pixels throughout, on the cursor's
    // head's window).
    s.world.set_active_head(s.cursor_head);
    if let Some(vm) = &s.ui {
        vm.set_mouse_head(s.cursor_head);
    }
    {
        for (from, to) in std::mem::take(&mut s.world.upgraded) {
            s.player.upgraded(from, to);
        }
        s.player.prune(&s.world);
        for (ev, mods) in std::mem::take(&mut s.input.events) {
            // One selection, in the order things happen (#279): what the
            // interface selected (a control group or idle-engineer key just
            // before, a user thread) is the selection this event acts on.
            adopt_interface_selection(s);
            // The interface sees mouse input first; what it takes doesn't
            // reach the scene. Releases reach both (a drag that began in the
            // world ends there too).
            // Right click on a waypoint that converts moves into a patrol:
            // the routes go out as patrols on release.
            // A left click while the right button is held switches the
            // formation being placed (moho's world view takes it before
            // anything else).
            if matches!(ev, crate::render::player::Event::LeftDown(..)) && s.player.right_held() {
                s.player.handle(&mut s.world, ev, mods, s.input.cursor);
                continue;
            }
            // Shift+Ctrl+right click on a waypoint cancels that order, in any
            // mode (moho's world view, on the button coming up:
            // MohoEngine.dll 0x104358e7; the press does nothing else).
            if mods.shift && mods.ctrl && s.command_drag.is_none() && s.hover_command.is_some() {
                match ev {
                    crate::render::player::Event::RightDown(..) => continue,
                    crate::render::player::Event::RightUp(..) if cancel_hovered_order(s) => {
                        s.hover_command = None;
                        s.patrol_converting = false;
                        s.player.drop_right_press();
                        continue;
                    }
                    _ => {}
                }
            }
            match ev {
                crate::render::player::Event::RightDown(..) if s.patrol_convert.is_some() => {
                    s.patrol_converting = true;
                    continue;
                }
                crate::render::player::Event::RightUp(..) if s.patrol_converting => {
                    s.patrol_converting = false;
                    if let Some(routes) = s.patrol_convert.clone() {
                        s.player.convert_to_patrol(&s.world, &routes);
                    }
                    continue;
                }
                _ => {}
            }
            // A drag build let go: its line, in order, without the spots the
            // sim refused (red).
            if matches!(ev, crate::render::player::Event::LeftUp(..)) && s.build_drag.is_some() {
                let builds = placeable(s, template_builds(s));
                s.build_drag = None;
                if builds.is_empty() {
                    build_refused(s, mods.shift);
                } else {
                    s.player.issue_builds(&s.world, &builds, mods.shift);
                }
                continue;
            }
            // An order armed in the interface (FAF's command mode): a world
            // click gives it, a right click cancels it.
            if let Some(vm) = &s.ui {
                let mode = match ev {
                    crate::render::player::Event::LeftDown(..) | crate::render::player::Event::RightDown(..) => vm.command_mode().unwrap_or(None),
                    _ => None,
                };
                if let Some((mode, name)) = mode {
                    let (x, y) = match ev {
                        crate::render::player::Event::LeftDown(x, y) | crate::render::player::Event::RightDown(x, y) => (x, y),
                        _ => (0.0, 0.0),
                    };
                    let (ux, uy) = s.ui_point(x, y);
                    let over_ui = vm.hit_interface(ux, uy).unwrap_or(false);
                    if !over_ui {
                        if matches!(ev, crate::render::player::Event::RightDown(..)) {
                            s.build_drag = None;
                            let _ = vm.end_command_mode(false);
                            continue;
                        }
                        let (kind, bp) = if mode == "build" { (Some(crate::engine::sim::command::CommandKind::BuildMobile), Some(name.as_str())) } else { (rts_core_engine::ui::command_kind(&name), None) };
                        let footprint = bp.and_then(|b| vm.footprint(b).ok());
                        // A drag-buildable structure: the order waits for the
                        // button to come up (the line laid by then; it may
                        // start on a spot the sim refuses).
                        if mode == "build" && matches!(ev, crate::render::player::Event::LeftDown(..)) && vm.build_template().ok().flatten().is_none() && vm.drag_buildable(&name).unwrap_or(false) {
                            let fp = vm.footprint(&name).unwrap_or((1.0, 1.0));
                            s.build_drag = s.world.ground_at(x as f32, y as f32).map(|g| deposit_spot(&s.world, vm, &name, g).unwrap_or_else(|| crate::render::player::snap_to_footprint(&s.world, g, fp)));
                            if s.build_drag.is_some() {
                                continue;
                            }
                        }
                        // A build template: every structure that fits.
                        let builds = if mode == "build" { template_builds(s) } else { Vec::new() };
                        if !builds.is_empty() {
                            let builds = placeable(s, builds);
                            if builds.is_empty() {
                                build_refused(s, mods.shift);
                            } else {
                                s.player.issue_builds(&s.world, &builds, mods.shift);
                            }
                            continue;
                        }
                        // A spot the sim refused (the ghost is red): no order.
                        // (Or the last click's plan, given since the ghost
                        // was coloured, is in the way.)
                        if mode == "build" && s.frame_input.ghost.is_some_and(|g| g.color == GHOST_BLOCKED || queued_in_way(&s.world, &s.pending_orders, &name, g.position, None)) {
                            build_refused(s, mods.shift);
                            continue;
                        }
                        // An extractor goes on the deposit its ghost snapped
                        // to; off every deposit it isn't ordered at all.
                        if mode == "build" && vm.deposit_restriction(&name).ok().flatten().is_some() {
                            if let Some(at) = s.world.ground_at(x as f32, y as f32).and_then(|g| deposit_spot(&s.world, vm, &name, g)) {
                                s.player.issue_builds(&s.world, &[(name.to_lowercase(), at)], mods.shift);
                            }
                            continue;
                        }
                        // A unit ability aimed at a spot: FAF says whether
                        // the click is an order, to which units, and what
                        // the order holds (`VerifyScriptCommand`).
                        if kind == Some(crate::engine::sim::command::CommandKind::Script) {
                            if let Some(g) = s.world.ground_at(x as f32, y as f32) {
                                let at = crate::engine::sim::math::FxVec3::from_f64(g.x as f64, g.y as f64, g.z as f64);
                                match vm.verify_script_command(at, mods.shift, &s.player.selection) {
                                    Ok(Some((units, script))) => s.player.script_ui(&s.world, Some(&units), script, crate::engine::sim::command::CommandTarget::Ground(at), mods.shift),
                                    Ok(None) => {}
                                    Err(e) => tracing::warn!("UI VerifyScriptCommand: {e}"),
                                }
                            }
                            continue;
                        }
                        if let Some(kind) = kind {
                            // (OnCommandIssued below ends the mode.) An unload
                            // with cargo picked in the construction panel lets
                            // off just those (#251).
                            let listed = if kind == crate::engine::sim::command::CommandKind::TransportUnloadUnits { vm.session_extra_selection() } else { Vec::new() };
                            if listed.is_empty() {
                                s.player.issue_mode(&s.world, (x, y), kind, bp, footprint, mods.shift);
                            } else {
                                s.player.issue_unload_specific(&s.world, (x, y), &listed, mods.shift);
                            }
                            continue;
                        }
                    }
                }
            }
            // A left press on a waypoint drags it (moho's `UICommandDragger`)
            // instead of selecting; letting go moves the order there.
            match ev {
                crate::render::player::Event::LeftDown(x, y) if s.command_drag.is_none() && s.player.mode == crate::render::player::Mode::Normal => {
                    if let Some((owner, marker)) = s.hover_command.clone().filter(|(owner, m)| m.movable && s.player.commands(&s.world, *owner)) {
                        s.command_drag = Some(crate::render::player::CommandDrag::new(owner, marker, (x, y)));
                        if let Some(vm) = &s.ui
                            && let Err(e) = vm.command_drag_begin() {
                            tracing::warn!("UI OnCommandDragBegin: {e}");
                        }
                        continue;
                    }
                }
                crate::render::player::Event::LeftUp(x, y) if s.command_drag.is_some() => {
                    end_command_drag(s, (x, y));
                    continue;
                }
                _ => {}
            }
            // Keys go to FAF's key map first (control groups: FAF's
            // selection sets; Esc: its EscapeHandler). A key the interface
            // used doesn't pan the camera.
            // Typing into an interface edit (chat, filter boxes).
            if let Some(vm) = &s.ui {
                match ev {
                    crate::render::player::Event::Char(ch) => {
                        let _ = vm.text(ch.encode_utf8(&mut [0; 4]));
                        continue;
                    }
                    crate::render::player::Event::KeyRepeat(code) => {
                        if let Some(name) = faf_key_name(code) {
                            let _ = vm.key_repeat(name, mods.ctrl, mods.alt, mods.shift);
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if let (Some(vm), crate::render::player::Event::Key(code)) = (&s.ui, ev)
                && let Some(name) = faf_key_name(code)
                && vm.key(name, mods.ctrl, mods.alt, mods.shift).unwrap_or(false) {
                s.input.keys.remove(&code);
                continue;
            }
            // A left click on the minimap moves the main camera there, and
            // dragging on from it keeps moving it (FAF probe
            // `probe_gfx_minimapinput`: the focus followed the press and the
            // drag; the selection stays), unless a window over it (the cheat
            // menu) has the click. Through the minimap's camera, so a zoomed
            // minimap's middle is its focus.
            {
                use crate::render::player::Event as E;
                let on_minimap = |s: &RenderState, px: f64, py: f64| {
                    s.world.minimap_under(px as f32, py as f32).is_some()
                        && s.ui.as_ref().is_none_or(|vm| {
                            let (ux, uy) = s.ui_point(px, py);
                            vm.hit_minimap(ux, uy).unwrap_or(true)
                        })
                };
                let to = match ev {
                    E::LeftDown(px, py) if on_minimap(s, px, py) => {
                        s.minimap.drag = true;
                        Some((px, py))
                    }
                    E::Move(px, py) if s.minimap.drag => Some((px, py)),
                    E::LeftUp(..) if s.minimap.drag => {
                        s.minimap.drag = false;
                        continue;
                    }
                    _ => None,
                };
                if let Some((px, py)) = to {
                    if let Some([x, z]) = s.world.minimap.as_ref().map(|m| m.ground(px as f32, py as f32)) {
                        forget(s, crate::render::camera::MAIN);
                        let y = s.world.look_at_height(x, z);
                        if let Some(cam) = s.world.camera_mut() {
                            cam.target = glam::Vec3::new(x, y, z);
                        }
                    }
                    if !matches!(ev, E::Move(..)) {
                        continue;
                    }
                }
            }
            if let (Some(vm), Some((ui_ev, x, y))) = (&s.ui, ui_mouse(ev)) {
                use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
                if let MouseEvent::Press(b) = ui_ev {
                    s.ui_buttons |= 1 << b;
                }
                let m = Modifiers { left: s.ui_buttons & 2 != 0, right: s.ui_buttons & 4 != 0, middle: false, shift: mods.shift, ctrl: mods.ctrl, alt: mods.alt };
                if let MouseEvent::Release(b) = ui_ev {
                    s.ui_buttons &= !(1 << b);
                }
                let (ux, uy) = s.ui_point(x, y);
                let taken = vm.mouse(ui_ev, ux, uy, m).unwrap_or_else(|e| {
                    tracing::warn!("UI mouse: {e}");
                    false
                });
                if taken && !matches!(ui_ev, MouseEvent::Release(_)) {
                    continue;
                }
            }
            // (Moves and the wheel never select: no copy for them.)
            let before = (!matches!(ev, crate::render::player::Event::Move(..) | crate::render::player::Event::Wheel(..))).then(|| s.player.selection.clone());
            s.player.handle(&mut s.world, ev, mods, s.input.cursor);
            if before.is_some_and(|b| b != s.player.selection) {
                tell_interface_selection(s);
            }
        }
        adopt_interface_selection(s);
        // The held right button's formation preview: laid out by the
        // interface's own `formations.lua` (none without the interface).
        {
            // (Turned by where the cursor is, whoever had its moves.)
            if let Some(at) = s.input.cursor {
                s.player.aim_drag(&s.world, at);
            }
            let request = s.player.formation_preview();
            let ui = &s.ui;
            s.formation_preview.update(request, |name, units| match ui.as_ref().map(|vm| vm.formation_layout(name, units)) {
                Some(Ok(groups)) => groups,
                Some(Err(e)) => {
                    tracing::warn!("formation preview: {e}");
                    None
                }
                None => None,
            });
        }
        // Console commands the interface's key map handed the engine.
        let console = s.ui.as_ref().and_then(|vm| vm.take_console().ok()).unwrap_or_default();
        for line in console {
            crate::render::console::run(s, &line);
        }
        // Screenshots written since the last frame: a line each in the chat
        // feed. The front end has none: a note in the corner instead.
        for written in s.screenshot_rx.try_iter() {
            if s.front_end {
                s.screenshot_note = Some(super::screenshot_note::Note::new(&written));
            } else if let Some(vm) = s.ui.as_ref()
                && let Err(e) = vm.screenshot_done(&written) {
                tracing::warn!("screenshot message: {e}");
            }
        }
        // The interface hears every order given (moho's OnCommandIssued);
        // FAF ends command mode there unless the order was shift-queued.
        let issued = std::mem::take(&mut s.player.issued);
        // Drawn at once, ahead of the sim (`pending_orders`).
        for o in &issued {
            s.pending_orders.add(o.kind, o.target, o.queue, o.blueprint.as_deref(), &o.units, o.sent, o.commands, s.world.blueprints.as_deref().map(|b| b.as_slice()), s.world.blueprint_skirts.as_deref().map(|b| b.as_slice()), |id| Some((s.world.drawn_position(id)?, s.world.entity(id).is_some_and(|e| e.kind.is_unit()))));
        }
        if let Some(vm) = &s.ui {
            s.ui_selection_pacing.refresh |= crate::render::player::tell_issued(vm, &issued);
        }
        if let Some((x, z)) = s.player.focus.take() {
            let y = s.world.look_at_height(x, z);
            if let Some(cam) = s.world.camera_mut() {
                cam.target = glam::Vec3::new(x, y, z);
            }
        }
        if let Ok(mut r) = s.request.lock()
            && r.selection != s.player.selection {
            r.selection = s.player.selection.clone();
            r.selected = s.player.selection.first().copied();
        }
    }
    // Camera input first: the interface below projects strategic icons,
    // labels and picks with this frame's camera (updated after it, they
    // trailed the terrain by a frame, which shows when frames are slow).
    let real = s.last_frame.elapsed().as_secs_f32();
    let dt = real.min(0.1);
    s.last_frame = std::time::Instant::now();
    // The FPS readout: the measured interval, eased (egui's `stable_dt`
    // falls back to its 1/60 s guess for slow frames, so it read 60 FPS at 5).
    s.frame_interval += (real.min(5.0) - s.frame_interval) * 0.1;
    s.frame_times.push(real * 1000.0);
    s.slow_frames.note(real as f64 * 1000.0, 100.0, s.world.sim_tick);
    if s.world.sim_tick != s.timed_tick {
        s.timed_tick = s.world.sim_tick;
        s.tick_times.push(s.world.tick_ms);
    }
    advance_game_clock(s, dt);
    {
        let _s = rts_core_engine::prof_span!("camera");
        update_camera(s, 0, dt);
    }
    // (The interface reads this frame's cameras from the input.)
    fill_input(s);
    // The user layer: boot it once the game's files arrive, then lay out and
    // draw its controls this frame.
    update_ui(s, dt);
    // The options dialog's OK: its displays (the window may move).
    if std::mem::take(&mut s.displays_saved) {
        crate::render::console::apply_displays(s);
    }
    update_command_drag(s);
    update_ghosts(s);
    // The interface's output this frame (views, ghosts, its meshes).
    fill_input(s);
    // egui: the debug windows, overlays and status bar, then the encoders.
    let ui_span = rts_core_engine::prof_span!("egui + encode");

    let raw_input = s.egui_state.take_egui_input(&s.window);
    let collector = s.collector.clone();
    let debug = s.debug_ui.lock().unwrap();
    if let Some(gpu) = &s.gpu {
        s.memory.refresh(&gpu.device);
    }
    s.bar.net.refresh();
    let bar_stats = super::status_bar::Stats {
        frame_interval: s.frame_interval,
        cpu_ms: s.cpu_frame_ms,
        cpu_p99: s.cpu_times.get(0.99),
        render_ms: s.present_out.cpu_ms,
        gpu_ms: s.gpu_frame_ms,
        gpu_wait_ms: s.gpu_wait_ms,
        ram: s.memory.ram,
        vram: s.memory.vram,
        model_draws: s.world.frame().model_draws,
        particle_draws: s.world.frame().particle_draws,
        ui_draws: s.present_out.ui_draws,
        tick_ms: s.world.tick_ms,
        tick_p50: s.tick_times.get(0.5),
        tick_p99: s.tick_times.get(0.99),
        tick_rate: s.world.tick_rate(),
        tick: s.world.tick,
        entity_counts: s.world.frame().entity_counts,
        effects: s.world.effect_count(),
        particles: s.world.frame().particles,
        particle_pressure: s.world.frame().particle_pressure,
        log_lines: s.collector.len(),
        frame_history: s.frame_times.samples().collect(),
        // The last 10 game seconds, about the span of the frame graph (all 300
        // ticks barely scrolled and held a spawn spike for 30 s or more). The
        // p50 / p99 readouts still use the whole window.
        tick_history: s.tick_times.recent(100).collect(),
    };
    let mut bar = std::mem::take(&mut s.bar);
    let cursor_hint = s.player.cursor_hint();
    let control = s.control.clone();
    let scene = &s.world;
    let request = s.request.clone();
    let mut smaa = s.settings.smaa;
    let show_debug = s.show_debug;
    let mut show_status = s.show_status;
    let mut bar_points = 0.0;
    s.screenshot_note = s.screenshot_note.take().filter(|n| s.front_end && !n.done());
    let note = s.screenshot_note.as_ref();
    let egui_span = rts_core_engine::prof_span!("egui run");
    let full_output = s.egui_ctx.run_ui(raw_input, |ui| {
        // The stats bar (its button at the right hides it; the same button
        // alone in the corner brings it back).
        bar_points = super::status_bar::show(ui, &bar_stats, &control, &mut bar, &mut show_status);
        if let (Some(hint), Some(at)) = (&cursor_hint, ui.ctx().pointer_hover_pos()) {
            egui::Area::new(egui::Id::new("cursor hint")).fixed_pos(at + egui::vec2(18.0, 18.0)).interactable(false).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(hint));
            });
        }
        if let Some(note) = note {
            note.show(ui.ctx());
        }
        // The debug windows (Ctrl+` shows them).
        if show_debug {
            debug_windows(ui.ctx(), scene, &request, &mut smaa);
            egui::Window::new("Logs").default_open(false).default_size([700.0, 300.0]).show(ui.ctx(), |ui| {
                ui.add(egui_tracing::Logs::new(collector.clone()));
            });
            if let Some(tree) = &debug.vfs_tree {
                egui::Window::new("VFS").default_open(false).default_size([280.0, 500.0]).show(ui.ctx(), |ui| {
                    egui::ScrollArea::both().show(ui, |ui| {
                        egui_ltreeview::TreeView::new(egui::Id::new("vfs_tree")).show(ui, |builder| {
                            for (dname, child) in &tree.dirs {
                                render_dir(builder, dname, child, dname);
                            }
                            for fname in &tree.files {
                                builder.leaf(path_hash(fname), fname.as_str());
                            }
                        });
                    });
                });
            }
        }
    });
    drop(debug);
    drop(egui_span);

    // egui-winit sets the window's cursor (and shows it) whenever its icon
    // changes or the pointer comes back into the window: FAF's cursor is
    // then set again after the frame (`app.rs`), unless the pointer is over
    // an egui window.
    if s.egui_cursor.sets(s.pointer_in_main, full_output.platform_output.cursor_icon) {
        s.os_cursor = None;
    }
    s.egui_owns_cursor = s.egui_ctx.egui_wants_pointer_input();
    s.egui_state
        .handle_platform_output(&s.window, full_output.platform_output);

    let tessellate_span = rts_core_engine::prof_span!("egui tessellate");
    let primitives = s
        .egui_ctx
        .tessellate(full_output.shapes, full_output.pixels_per_point);
    drop(tessellate_span);

    s.settings.smaa = smaa;
    s.show_status = show_status;
    // (`--screenshot` captures leave the bar out: the interface keeps the
    // whole window, as the real game's would.)
    let bar_pixels = if s.screenshot.is_some() { 0.0 } else { bar_points * full_output.pixels_per_point };
    bar.reserve.update(bar_pixels);
    s.bar = bar;
    drop(ui_span);
    // `--screenshot`: save this frame once the sim is far enough along (the
    // main menu: at --screenshot-tick in interface time, once its opening
    // animations are done).
    let capture = match &s.screenshot {
        // Also past the interface's loading screen and opening animations.
        Some((path, tick)) if s.front_end && s.ui.as_ref().is_some_and(|vm| vm.time() > (*tick as f64 / 10.0).max(6.0)) => Some(path.clone()),
        Some((path, tick)) if !s.front_end && s.world.tick >= *tick && s.world.camera().is_some() && (s.ui_failed || s.ui.as_ref().is_some_and(|vm| vm.time() > 6.0)) => Some(path.clone()),
        // Scripted UI tests: the interface asks for this frame
        // (`__engine_screenshot_now = true`), e.g. while a dialog is up and
        // the sim isn't advancing.
        Some((path, _)) if s.ui.as_ref().is_some_and(|vm| vm.lua().globals().raw_get::<bool>("__engine_screenshot_now").unwrap_or(false)) => Some(path.clone()),
        _ => None,
    };
    // (No picture to save while the graphics device is made again.)
    let capture = capture.filter(|_| s.recovery.drawing());
    // With a second head, its frame is saved first; this one once it is.
    let capture = capture.filter(|_| match s.second.as_mut().filter(|h| h.capture.is_some()) {
        Some(h) => {
            h.capture_requested = true;
            h.captured
        }
        None => true,
    });
    if capture.is_some() {
        tracing::info!(effects = s.world.effect_count(), cpu_ms = s.cpu_frame_ms, "screenshot frame (main thread)");
    }
    use crate::render::present::Capture;
    // Else `Dump_Frame` (Ctrl-F): this frame, written in the background.
    let capture = capture.map(|path| Capture::Run { path, exit: true }).or_else(|| s.screenshot_request.take());
    // egui's renderer started over (a device made again): its font
    // texture whole, before what this frame changed of it.
    let mut egui_textures = full_output.textures_delta;
    if std::mem::take(&mut s.egui_resend) {
        let font = s.egui_ctx.fonts(|f| egui::epaint::ImageDelta::full(f.image(), egui::epaint::TextureAtlas::texture_options()));
        egui_textures.set.insert(0, (egui::TextureId::default(), font));
    }
    // The frame to the presenter: the snapshots, the input, the
    // interface's draw list, egui's output.
    let frame = crate::render::present::Frame {
        at: received,
        input: Some(s.frame_input.clone()),
        ui_items: std::sync::Arc::new(std::mem::take(&mut s.ui_items)),
        ui_scale: s.ui_scale(),
        egui: std::sync::Arc::new(primitives),
        egui_textures,
        pixels_per_point: full_output.pixels_per_point,
        capture,
    };
    s.presenter.frame(frame);
    let cpu = frame_start.elapsed().as_secs_f32() * 1000.0;
    s.cpu_frame_ms += (cpu - s.cpu_frame_ms) * 0.1;
    s.cpu_times.push(cpu);
    crate::render::bench::record_main(s, real, cpu);
    crate::engine::tracy::frame_mark();
}

/// What a frame worked out, for the main thread: its entities and their
/// cell grid (picking, selection, the interface's units), its timings.
fn take_present_out(s: &mut RenderState, mut out: crate::render::present::PresentOut) {
    if let Some(r) = out.results.take() {
        s.world.set_frame(r);
        super::recovery::drew(s);
    }
    s.world.add_mesh_bounds(&std::mem::take(&mut out.mesh_bounds));
    s.gpu_frame_ms = out.gpu_ms;
    s.gpu_wait_ms += (out.gpu_wait_ms - s.gpu_wait_ms) * 0.1;
    s.present_out = out;
}

#[cfg(test)]
mod follow_middle_tests {
    /// A followed group's middle (its height too: moho's camera looks at
    /// a tracked entity's whole position) counts the entities still there
    /// and forgets the rest; none left, nothing to follow.
    #[test]
    fn middle_follows_the_entities_left() {
        use rts_core_engine::engine::snapshot::{EntityView, Sighting, ViewKind};
        let at = |id, x, z| EntityView { id, kind: ViewKind::Unit, army: 1, position: [x, z / 4.0, z], rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [1.0; 3], health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, work: 0.0, shield: -1.0, fuel: -1.0, blueprint: 0, mesh: 0, scale: [1.0; 3], pose_start: 0, pose_len: 0, sighting: Sighting::Seen, in_builder: false, attached: false, scroll: [0.0; 4], order_flags: 0 };
        let entities = [at(2, 10.0, 20.0), at(5, 30.0, 40.0)];
        let mut ids = vec![2, 4, 5];
        let place = |id: u32| entities.iter().find(|e| e.id == id).map(|e| e.position);
        assert_eq!(super::middle(place, &mut ids), Some([20.0, 7.5, 30.0]));
        assert_eq!(ids, [2, 5]);
        let mut gone = vec![1, 3];
        assert_eq!(super::middle(place, &mut gone), None);
        assert!(gone.is_empty());
    }

}

#[cfg(test)]
mod interface_height_tests {
    /// FAF's interface ends where the stats bar starts (#302): a 768 px
    /// window with a 50 px bar lays it out 718 tall, at 2x 359 logical;
    /// no bar, the whole window.
    #[test]
    fn the_interface_stops_above_the_bar() {
        assert_eq!(super::interface_height(768.0, 50.0, 1.0), 718.0);
        assert_eq!(super::interface_height(1536.0, 100.0, 2.0), 718.0);
        assert_eq!(super::interface_height(768.0, 0.0, 1.0), 768.0);
        assert_eq!(super::interface_height(100.0, 80.0, 1.0), 50.0, "never under half the window");
    }
}

#[cfg(test)]
mod key_name_tests {
    use super::{faf_key_name, vk_key_name};
    use winit::keyboard::KeyCode as K;

    /// The keys FAF's key map names that had no name (#276): the key left
    /// of 1, the backslash, ISO's extra key, ;, ' and the numpad, by
    /// `keyNames.lua`.
    #[cfg(not(windows))]
    #[test]
    fn every_faf_key_has_its_name() {
        let names: Vec<_> = [K::Backquote, K::Backslash, K::IntlBackslash, K::Semicolon, K::Quote, K::Numpad0, K::Numpad9, K::NumpadDecimal, K::NumpadEnter].into_iter().map(faf_key_name).collect();
        let want = ["Tilde", "Backslash", "Chevron", "Semicolon", "Quote", "Num0", "Num9", "NumPeriod", "Enter"];
        assert_eq!(names, want.map(Some));
    }

    /// Windows names keys by the layout's virtual keys, as FAF's
    /// `Game.prefs` holds them: a Swedish `§` (VK_OEM_5) is `Backslash`.
    #[test]
    fn virtual_keys_have_faf_names() {
        assert_eq!(vk_key_name(0xDC), Some("Backslash"), "VK_OEM_5: Nordic §");
        assert_eq!(vk_key_name(0xC0), Some("Tilde"), "VK_OEM_3");
        assert_eq!(vk_key_name(0xE2), Some("Chevron"), "VK_OEM_102");
        assert_eq!(vk_key_name(0x41), Some("A"));
        assert_eq!(vk_key_name(0x39), Some("9"));
        assert_eq!(vk_key_name(0x70), None, "F1: not a writing key");
        assert_eq!(faf_key_name(K::F1), Some("F1"), "named the same on every layout");
    }
}

#[cfg(test)]
mod selection_order_tests {
    use crate::render::player::{Event, Mods, PlayerControl};
    use crate::render::world::World;
    use rts_core_engine::engine::snapshot::{EntityView, Sighting, ViewKind};
    use rts_core_engine::ui::{UiWorld, UnitInfo, UserVm};

    /// A selected transport's cargo changing (a unit boarding or leaving)
    /// refreshes the selection, so FAF's construction panel lists the new
    /// cargo while it stays selected (it only filled once the load order
    /// ended, when the queue changed).
    #[test]
    fn cargo_boarding_a_selected_transport_refreshes_the_panel() {
        let Some(data) = rts_core_engine::test_data::require_game("cargo refresh test") else { return };
        let engine = data.engine();
        let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
        vm.init().expect("userInit.lua");
        let info = |cargo: Vec<u32>| UnitInfo { id: 1, blueprint: "uea0104".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [10.0, 0.0, 10.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(crate::engine::snapshot::UnitDetail { cargo, ..Default::default() }) };
        vm.update_units(&[info(vec![])]).unwrap();
        assert!(!vm.update_units(&[info(vec![])]).unwrap(), "nothing changed");
        assert!(vm.update_units(&[info(vec![5])]).unwrap(), "a unit boarded");
        assert!(!vm.update_units(&[info(vec![5])]).unwrap(), "still the same cargo");
        assert!(vm.update_units(&[info(vec![])]).unwrap(), "it got off");
    }

    /// #279: one selection in event order. A group key selects tank 2 from
    /// the interface (`SelectUnits`) and a right click follows in the same
    /// frame: the frame's loop takes the interface's selection before the
    /// click, so the move goes to tank 2, not to tank 1 selected before.
    /// Then the player selects by clicking while a request is pending: the
    /// request is stale and dropped, and `GetSelectedUnits()` (a hotkey's
    /// order) sees the click's selection at once.
    #[test]
    fn a_right_click_orders_the_selection_the_interface_just_made() {
        let Some(data) = rts_core_engine::test_data::require_game("selection order test") else { return };
        let engine = data.engine();
        let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
        vm.init().expect("userInit.lua");
        // The game interface (FAF's `OnSelectionChanged` reads its state):
        // a map and an army, as a session has.
        use rts_core_engine::engine::sync::SyncValue as V;
        let s = |x: &str| V::Str(x.into());
        let size = V::Table(vec![(V::Num(1.0), V::Num(1024.0)), (V::Num(2.0), V::Num(1024.0))]);
        vm.set_scenario(&V::Table(vec![(s("name"), s("Test Map")), (s("type"), s("skirmish")), (s("size"), size), (s("Options"), V::Table(vec![(s("Victory"), s("sandbox"))]))])).unwrap();
        vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
        vm.set_focus_army(1).unwrap();
        vm.start_hud().expect("game interface");
        let info = |id| UnitInfo { id, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [10.0, 0.0, 10.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
        let units = [info(1), info(2)];
        vm.update_units(&units).unwrap();
        vm.set_world(UiWorld::from_units(units.to_vec()));
        // The world: both tanks, and a minimap to right click on (an
        // order at the ground it shows, with no terrain to pick).
        let tank = |id, x| EntityView { id, kind: ViewKind::Unit, army: 1, position: [x, 0.0, 10.0], rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [0.5; 3], health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, work: 0.0, shield: -1.0, fuel: -1.0, blueprint: 0, mesh: 0, scale: [1.0; 3], pose_start: 0, pose_len: 0, sighting: Sighting::Seen, in_builder: false, attached: false, scroll: [0.0; 4], order_flags: 0 };
        let mut w = World::new(640, 480);
        let map = (1024.0, 1024.0);
        w.map_size = Some(map);
        w.blueprint_caps = Some(std::sync::Arc::new(vec![crate::engine::snapshot::caps::MOVE]));
        w.blueprint_order_categories = Some(std::sync::Arc::new(vec![0]));
        w.set_entities(vec![tank(1, 10.0), tank(2, 20.0)]);
        let mut camera = crate::render::minimap::MinimapCamera::default();
        camera.fit([200.0, 200.0], map);
        w.minimap = Some(crate::render::minimap::MinimapPointer { rect: [400.0, 0.0, 600.0, 200.0], camera, map });
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = PlayerControl::new(Some(1), vec![1], Some(tx.into()));
        vm.set_selection(&[1]).unwrap();

        vm.lua().load("SelectUnits({ GetUnitById(2) })").exec().unwrap();
        for ev in [Event::RightDown(450.0, 150.0), Event::RightUp(450.0, 150.0)] {
            super::adopt_selection(&vm, &mut p.selection);
            p.handle(&mut w, ev, Mods::default(), None);
        }
        let sent: Vec<_> = rx.try_iter().collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].units, vec![2], "the move goes to the unit the interface selected");

        // A request pending, then the player's click selects tank 1.
        vm.lua().load("SelectUnits({ GetUnitById(2) })").exec().unwrap();
        vm.set_selection(&[1]).unwrap();
        assert_eq!(vm.take_selection_request().unwrap(), None, "the stale request is dropped");
        let seen: u32 = vm.lua().load("return GetSelectedUnits()[1]:GetEntityId()").eval().unwrap();
        assert_eq!(seen, 1, "the interface sees the click's selection at once");
    }
}

#[cfg(test)]
mod selection_pacing_tests {
    use super::{lost_only, SelectionPacing};
    use std::time::Duration;

    /// Only units no longer live leaving the selection count as lost; a
    /// unit the player deselected, or one added, doesn't.
    #[test]
    fn only_dead_units_leaving_count_as_lost() {
        let live = |id: u32| id != 3;
        assert!(lost_only(&[1, 2, 3], &[1, 2], live));
        assert!(!lost_only(&[1, 2, 3], &[1, 3], live), "2 deselected");
        assert!(!lost_only(&[1, 3], &[1, 2], live), "2 added");
    }

    /// A paced callback waits FACTOR times the last one's cost; a cheap
    /// one is ready again at once.
    #[test]
    fn a_costly_callback_holds_the_next_back() {
        let mut p = SelectionPacing::default();
        assert!(p.ready() && !p.due());
        p.ran(Duration::from_secs(60));
        p.lost = true;
        assert!(!p.ready() && !p.due());
        p.ran(Duration::ZERO);
        assert!(!p.lost && p.ready());
        p.refresh = true;
        assert!(p.due());
    }
}

#[cfg(test)]
mod projectile_follow_tests {
    use super::{start_follows, FollowStep};
    use rts_core_engine::engine::sim::presentation::CameraFollow;

    /// A camera following a launcher switches to its projectile, follows
    /// it, holds `CameraFollowTimeout` seconds where it ended, then goes
    /// back; one following something else is left alone.
    #[test]
    fn a_tracked_launcher_hands_the_camera_to_its_projectile_and_back() {
        let mut tracks = vec![("WorldCamera".to_owned(), vec![7]), ("Other".to_owned(), vec![9])];
        let mut follows = Vec::new();
        start_follows(&mut tracks, &mut follows, &[CameraFollow { launcher: 7, projectile: 40, timeout: 2.0 }]);
        assert_eq!(tracks[0].1, vec![40]);
        assert_eq!(tracks[1].1, vec![9], "not following the launcher");
        assert_eq!(follows.len(), 1);
        let f = &mut follows[0];
        let ids = &mut tracks[0].1;
        // Not in the frame yet: wait.
        assert_eq!(f.step(ids, false, 0.1), FollowStep::Waiting);
        assert_eq!(f.step(ids, true, 0.5), FollowStep::Following);
        // Gone: hold 2 s (frames of 0.5 s), then back to the launcher.
        assert_eq!(f.step(ids, false, 0.5), FollowStep::Holding);
        assert_eq!(f.step(ids, false, 0.5), FollowStep::Holding);
        assert_eq!(f.step(ids, false, 0.5), FollowStep::Holding);
        assert_eq!(f.step(ids, false, 0.5), FollowStep::Back);
        assert_eq!(*ids, vec![7]);
        // Not following its launcher: nothing changes.
        let mut tracks = vec![("WorldCamera".to_owned(), vec![3])];
        let mut follows = Vec::new();
        start_follows(&mut tracks, &mut follows, &[CameraFollow { launcher: 7, projectile: 40, timeout: 2.0 }]);
        assert_eq!((tracks[0].1.clone(), follows.len()), (vec![3], 0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build ghost keeps its outline wherever it moves, with no answer
    /// from the sim for its spot (a paused game gives none by itself); only
    /// red or green waits for one, the slot's last standing until then.
    #[test]
    fn a_build_ghost_has_its_outline_without_the_sims_answer() {
        let skirts = [None, Some([-3.0, -3.0, 3.0, 5.0])];
        let at = glam::Vec3::new(40.0, 20.0, 50.0);
        assert_eq!(ghost_outline(Some(&skirts), 1, at), Some([37.0, 47.0, 43.0, 55.0]));
        assert_eq!(ghost_outline(Some(&skirts), 0, at), None, "a mobile unit has no skirt");
        assert!(placement_allows(&[], 0, "ueb1101", at), "not answered: allowed");
        let answers = [("ueb1101".to_owned(), [10.0, 20.0, 10.0], None, false), ("ueb1101".to_owned(), [40.0, 20.0, 50.0], None, true)];
        assert!(placement_allows(&answers, 0, "ueb1101", at), "that spot's own answer");
        assert!(!placement_allows(&answers, 0, "ueb1101", at + glam::Vec3::X), "else the slot's last");
        assert!(placement_allows(&answers, 0, "ueb0101", at), "never another structure's");
    }

    /// Queued builds block where their skirts overlap, not where they only
    /// touch (real game, `probe_queuecancel` O2, O3, O4).
    #[test]
    fn skirts_that_touch_do_not_overlap() {
        let skirt = [9.0, 9.0, 11.0, 11.0];
        assert!(rects_overlap(skirt, skirt));
        assert!(rects_overlap(skirt, [10.0, 9.0, 12.0, 11.0]));
        assert!(!rects_overlap(skirt, [11.0, 9.0, 13.0, 11.0]) && !rects_overlap(skirt, [9.0, 7.0, 11.0, 9.0]));
        assert!(rects_overlap([0.0, 0.0, 20.0, 20.0], skirt), "one round another");
    }
}
