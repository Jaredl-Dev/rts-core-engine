//! Console commands the interface hands the engine (key map actions that
//! aren't `UI_Lua`): expanding the selection, camera tracking, sim rate.
//! The interface's own commands run in the user layer (`UserVm::console`).

use rts_core_engine::engine::snapshot::ViewKind;

use crate::render::camera::SCALE_LOD;
use crate::render::pointer::{EdgePan, LockWhen};
use crate::render::world::World;
use crate::render::state::RenderState;

/// Runs one console command line.
pub fn run(s: &mut RenderState, line: &str) {
    let (cmd, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(c, r)| (c, r.trim()));
    match cmd.to_ascii_lowercase().as_str() {
        "ui_expandcurrentselection" => expand_selection(s),
        // Ours, for scripted runs (`--ui-lua`): the mouse moved to a window
        // point (physical pixels, as `--cursor`), a button pressed, released
        // or clicked there, or the wheel turned there (`dev_wheel x y
        // notches`, positive away from the user). Probes run the same
        // script in the real game through the runner's `PROBE mouse` lines.
        "dev_mouse" | "dev_move" | "dev_click" | "dev_lclick" | "dev_rclick" | "dev_ldown" | "dev_lup" | "dev_rdown" | "dev_rup" | "dev_mdown" | "dev_mup" | "dev_wheel" => {
            let at: Vec<f64> = rest.split_whitespace().filter_map(|v| v.parse().ok()).collect();
            let [x, y, ..] = at[..] else { return };
            use crate::render::player::Event;
            if let (Some((cx, cy)), true) = (s.input.cursor, s.input.middle_down) {
                s.input.drag.0 += x - cx;
                s.input.drag.1 += y - cy;
            }
            s.input.cursor = Some((x, y));
            let mods = s.input.mods;
            s.input.events.push((Event::Move(x, y), mods));
            let mut events = Vec::new();
            let mut push = |e: Event| events.push((e, mods));
            match cmd.to_ascii_lowercase().as_str() {
                "dev_click" | "dev_lclick" => {
                    push(Event::LeftDown(x, y));
                    push(Event::LeftUp(x, y));
                }
                "dev_rclick" => {
                    push(Event::RightDown(x, y));
                    push(Event::RightUp(x, y));
                }
                "dev_ldown" => push(Event::LeftDown(x, y)),
                "dev_lup" => push(Event::LeftUp(x, y)),
                "dev_rdown" => push(Event::RightDown(x, y)),
                "dev_rup" => push(Event::RightUp(x, y)),
                "dev_mdown" => s.input.middle_down = true,
                "dev_mup" => s.input.middle_down = false,
                "dev_wheel" => {
                    let notches = at.get(2).copied().unwrap_or(1.0) as f32;
                    // As the window's wheel: over a panel the interface's.
                    let (ux, uy) = s.ui_point(x, y);
                    match s.ui.as_ref().is_some_and(|vm| vm.hit_interface(ux, uy).unwrap_or(false)) {
                        true => push(Event::Wheel(x, y, notches)),
                        false => s.input.wheel += notches,
                    }
                }
                _ => {}
            }
            s.input.events.extend(events);
        }
        // The modifiers held for the `dev_` clicks after it (`dev_mods shift
        // ctrl`; none: let go). Shift shows the command graph as the key does.
        "dev_mods" => {
            use winit::keyboard::KeyCode as K;
            let held = |name: &str| rest.split_whitespace().any(|m| m.eq_ignore_ascii_case(name));
            s.input.mods = crate::render::player::Mods { shift: held("shift"), ctrl: held("ctrl"), alt: held("alt") };
            for (key, down) in [(K::ShiftLeft, held("shift")), (K::ControlLeft, held("ctrl"))] {
                if down {
                    s.input.keys.insert(key);
                } else {
                    s.input.keys.remove(&key);
                }
            }
        }
        // Ctrl-F (FAF's `cap_frame`): moho's `dump_Frame [folder]`, "Dump a
        // single video frame" (ForgedAlliance.exe's help text). Moho wrote a
        // .bmp and asked for a folder when given none; ours writes a .png in
        // the background, into `install::screenshots_dir` by default.
        "dump_frame" => dump_frame(s, rest),
        // Follow the (first) selected unit until the camera is moved.
        "ui_trackunit" => {
            if let Some(&id) = s.player.selection.first() {
                crate::render::frame::track(s, crate::render::camera::MAIN, vec![id]);
            }
        }
        // Moho's steps (rate 10^(step/10); no upper limit, unlike moho).
        "wld_resetsimrate" => s.control.set_speed(100),
        "wld_increasesimrate" => s.control.step_moho(true),
        "wld_decreasesimrate" => s.control.step_moho(false),
        "wld_gamespeed" => {
            use rts_core_engine::engine::snapshot::SimControl;
            if let Ok(step) = rest.parse::<i32>() {
                s.control.set_speed(SimControl::percent_of(step));
            }
        }
        // Camera settings (FAF's options set the zoom speed this way), for
        // every world camera (new ones copy the main one's).
        "cam_zoomamount" | "cam_nearpitch" | "cam_farpitch" | "cam_nearzoom" => {
            let Ok(v) = rest.parse::<f32>() else { return };
            let cmd = cmd.to_ascii_lowercase();
            for (_, cam) in s.world.cameras.iter_mut() {
                match cmd.as_str() {
                    "cam_zoomamount" => cam.zoom_amount = v,
                    "cam_nearpitch" => cam.near_pitch = v,
                    "cam_farpitch" => cam.far_pitch = v,
                    _ => cam.min_zoom = v.max(1.0),
                }
            }
        }
        "cam_setlod" | "cam_defaultlod" | "sc_camerascalelod" => lod(&mut s.world, &cmd.to_ascii_lowercase(), rest),
        // The Video options' Anti-Aliasing (MSAA sample counts in FA): 0
        // off, 1 SMAA. MSAA isn't drawn yet, so a profile's 2 / 4 / 8 (from
        // FA) means SMAA too.
        "sc_antialiasingsamples" => {
            if let Ok(n) = rest.parse::<f32>() {
                s.settings.smaa = n >= 1.0 && !s.no_aa;
            }
        }
        // The Video options' Vertical Sync.
        "sc_verticalsync" => {
            if let Some(on) = console_bool(rest) {
                s.set_vsync(on);
            }
        }
        // The Video options' Frametime: milliseconds a frame takes at least.
        "sc_frametimeclamp" => {
            if let Ok(ms) = rest.parse::<f64>() {
                s.min_frame = std::time::Duration::from_secs_f64(ms.clamp(0.0, 1000.0) / 1000.0);
                let min = s.min_frame;
                s.command_heads(|| crate::render::present::Command::MinFrame(min));
                tracing::info!(ms, "frame time clamp");
            }
        }
        // `cam_Free` ("Allow the camera to remain rotated"; FAF's Ctrl-V
        // sends it bare: a toggle): a Space spin stays when Space is let go,
        // and works at any zoom.
        "cam_free" => {
            s.cam_free = set_or_toggle(s.cam_free, rest);
            tracing::info!(on = s.cam_free, "cam_Free");
        }
        // The Video options' Bloom Render.
        "ren_bloom" => {
            if let Some(on) = console_bool(rest) {
                s.settings.bloom = on;
            }
        }
        // The Video options' Bloom Intensity (its slider / 10).
        "ren_bloomblurkernelscale" => {
            if let Some(v) = rest.parse::<f32>().ok().filter(|v| v.is_finite()) {
                s.settings.bloom_blur = v.clamp(0.0, 10.0);
            }
        }
        // The engine's own: the two Lock ... Cursor To Window rows.
        "eng_lockfullscreencursor" => {
            if let Some(when) = LockWhen::from_console(rest) {
                s.pointer.lock_fullscreen = when;
            }
        }
        "eng_lockwindowedcursor" => {
            if let Some(when) = LockWhen::from_console(rest) {
                s.pointer.lock_windowed = when;
            }
        }
        // The original's Lock Fullscreen Cursor To Window: on holds it in the menus too.
        "sc_togglecursorclip" => {
            if let Some(on) = console_bool(rest) {
                s.pointer.lock_fullscreen = if on { LockWhen::Always } else { LockWhen::Off };
            }
        }
        // The Gameplay options' camera controls.
        "ui_screenedgescrollview" => {
            if let Some(edge_pan) = EdgePan::from_console(rest) {
                s.pointer.edge_pan = edge_pan;
            }
        }
        "ui_keyboardpanspeed" => {
            if let Some(v) = rest.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0) {
                s.pan_speed = v;
            }
        }
        "ui_keyboardpanacceleratemultiplier" => {
            if let Some(v) = rest.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0) {
                s.pan_accelerate = v;
            }
        }
        // The Video options' Shadow Resolution.
        "ren_shadowsize" => {
            if let Ok(size) = rest.parse::<f32>() {
                s.settings.shadow_size = size.max(0.0) as u32;
            }
        }
        // The Video options' Shadow render distance.
        "ren_shadowlod" => {
            if let Some(v) = rest.parse::<f32>().ok().filter(|v| *v > 0.0) {
                s.settings.shadow_lod = shadow_lod(v);
            }
        }
        // The Video options' Shadow Fidelity (0 off .. 3 high; moho clamps
        // to `shadow_FidelitySupported`, 3).
        "shadow_fidelity" => {
            if let Ok(level) = rest.parse::<f32>() {
                s.settings.shadow_fidelity = level.clamp(0.0, 3.0) as u8;
            }
        }
        // The Video options' Texture Detail (mips skipped: 2 low .. 0 high).
        "ren_mipskiplevels" => {
            if let Ok(n) = rest.parse::<f32>() {
                s.settings.mip_skip = n.clamp(0.0, 4.0) as u32;
            }
        }
        // The engine's own: the Video options' Texture Cache Disk Space (MB)
        // and Texture Cache: Keep Unused (days), for generated mip levels.
        "eng_texturecachemb" => {
            if let Some(mb) = rest.parse::<f32>().ok().filter(|v| *v >= 0.0) {
                super::texture_load::set_mip_cache_budget(mb as u64);
            }
        }
        "eng_texturecachedays" => {
            if let Some(days) = rest.parse::<f32>().ok().filter(|v| *v >= 0.0) {
                super::texture_load::set_mip_cache_max_age(days as u64);
            }
        }
        // The Video options' Primary Adapter (window or fullscreen mode).
        "sc_primaryadapter" => s.set_display_mode(rest),
        // The engine's own: the Primary Display option's choice by number
        // (as its "Display n" labels; 0 or `default`: the system's main
        // display) or key, for scripts and `--ui-lua` (a `--screenshot` run
        // doesn't apply the profile's).
        "eng_primarydisplay" => {
            let arg = rest.trim();
            let key = match arg.parse::<usize>() {
                Ok(0) => crate::render::state::DEFAULT_DISPLAY.to_owned(),
                Ok(n) => match crate::render::state::monitors(&s.window).into_iter().nth(n - 1) {
                    Some((k, _)) => k,
                    None => {
                        tracing::warn!(n, "eng_PrimaryDisplay: no such display");
                        return;
                    }
                },
                Err(_) => arg.to_owned(),
            };
            s.set_primary_display(&key);
        }
        // Its Secondary Adapter (a second world view on another monitor):
        // not supported, so its only choice is Disabled
        // (`list_display_modes`); FAF sends this to refill that list.
        "sc_secondaryadapter" => {}
        // The second head closed as by its window's close button (a
        // `--ui-lua` test of the game running on with one head).
        "dev_close_second_head" => s.close_second_head(),
        // The graphics device lost, as a driver reset loses it
        // (`render::recovery` makes it again).
        // (`dev_lose_device oom`: as one that ran out of memory.)
        "dev_lose_device" => {
            if let Some(gpu) = &s.gpu {
                crate::render::lose_device(&gpu.device, rest.trim() == "oom");
            }
        }
        // Lifebars: the `Render_Unit_Bars` key action (bare: a toggle), and
        // Interface > Always Show Enemy Lifebars (`0` / `1`; FAF also sends
        // it at game start, `launchconsolecommands.lua`).
        "ui_renderunitbars" => s.settings.render_bars = set_or_toggle(s.settings.render_bars, rest),
        "ui_forcelifbarsonenemy" => s.settings.force_enemy_bars = set_or_toggle(s.settings.force_enemy_bars, rest),
        // Interface > Always Show Strategic Icons (`0` / `1`); the key
        // action `Always_Render_Strategic_Icons` sends it bare, a toggle.
        "ui_alwaysrenderstrategicicons" => {
            s.settings.always_icons = set_or_toggle(s.settings.always_icons, rest);
        }
        // Interface > Scale strategic icons (a FAF binary patch's variable).
        "ui_strategiciconscale" => {
            if let Some(v) = rest.parse::<f32>().ok().filter(|v| v.is_finite()) {
                s.settings.icon_scale = v.clamp(0.25, 4.0);
            }
        }
        // The Video options' Render Sky.
        "ren_skydome" => {
            if let Some(on) = console_bool(rest) {
                s.settings.sky = on;
            }
        }
        // The Video options' Fidelity (FAF's shader tiers).
        "graphics_fidelity" => {
            if let Ok(level) = rest.parse::<f32>() {
                s.settings.fidelity = level.clamp(0.0, 2.0) as u8;
            }
        }
        // Ours: whose unit shading is drawn (`render/look.rs`): `auto`
        // (follow the mounted data), `classic`, `faf` or `loud`.
        "eng_graphicslook" => match crate::render::look::Look::parse(rest) {
            Some(look) => s.settings.look = look,
            None => tracing::warn!(value = rest, "eng_GraphicsLook: auto, classic, faf or loud"),
        },
        // Ours: the most particles drawn at once (the Particle Limit
        // option; `render/particles.rs`).
        "eng_maxparticles" => match rest.trim().parse::<u32>() {
            Ok(n) => s.settings.max_particles = n,
            Err(_) => tracing::warn!(value = rest, "eng_MaxParticles: a number of particles"),
        },
        // Ours: every mesh at one level of detail (`auto`: by distance).
        "eng_forcelod" => {
            s.settings.force_lod = rest.trim().parse::<u8>().ok();
        }
        // Ours: whether a camera following a launcher goes with what it
        // fires (moho's `CameraFollowsProjectile`).
        "eng_camerafollowsprojectiles" => {
            if let Some(on) = console_bool(rest) {
                s.settings.follow_projectiles = on;
            }
        }
        // FAF's binary patch's toggle for the minimap's range rings.
        "ren_minimapranges" => {
            if let Some(on) = console_bool(rest) {
                s.settings.minimap_ranges = on;
            }
        }
        // FAF's overlay menu (Rollover / Selection): rings of selected and
        // hovered units with no overlay on.
        "range_renderselected" | "range_renderhighlighted" => {
            let Some(on) = console_bool(rest) else { return };
            if cmd.eq_ignore_ascii_case("range_renderselected") {
                s.settings.range_selected = on;
            } else {
                s.settings.range_highlighted = on;
            }
        }
        _ => tracing::debug!(command = line, "console command not supported yet"),
    }
}

/// Options applied at start as the command their setter sends on a change:
/// the Video ones FAF's setters skip at start (moho reads them from the
/// profile when it makes the device), and Interface and Gameplay ones moho's
/// start-up `optionslogic.Apply(true)` sends (strategic icons, the camera
/// controls); the profile key and the command.
const PROFILE_AT_START: &[(&str, &str)] = &[
    ("antialiasing", "SC_AntiAliasingSamples"),
    ("vsync", "SC_VerticalSync"),
    ("frametime", "sc_FrameTimeClamp"),
    ("strat_icons_always_on", "ui_AlwaysRenderStrategicIcons"),
    ("strat_icon_scale", "ui_StrategicIconScale"),
    ("screen_edge_pans_main_view", "ui_ScreenEdgeScrollView"),
    ("keyboard_pan_speed", "ui_KeyboardPanSpeed"),
    ("keyboard_pan_accelerate_multiplier", "ui_KeyboardPanAccelerateMultiplier"),
];

/// Interface options moho reads from the profile itself: their FAF setters
/// send no command (SupremeCommander.exe has the key names as strings), so
/// they are read when an interface starts and whenever it saves its
/// preferences (the options dialog's OK).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileOptions {
    /// Show Waypoint ETAs (`display_eta`, default on).
    pub display_eta: bool,
    /// Show Lifebars of Attached Units (`show_attached_unit_lifebars`,
    /// default on; moho reads it as it draws: MohoEngine.dll 0x1042006a).
    pub show_attached_bars: bool,
    /// `switch_right_click_behavior` (default off; moho reads it as it
    /// picks the right-click order: MohoEngine.dll 0x103e8072): a damaged
    /// friendly unit is repaired before it's guarded.
    pub switch_right_click: bool,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        Self { display_eta: true, show_attached_bars: true, switch_right_click: false }
    }
}

/// Reads [`ProfileOptions`] from the interface's profile (unset ones keep
/// their defaults).
pub fn read_profile_options(vm: &rts_core_engine::ui::UserVm) -> ProfileOptions {
    let flag = |key: &str| vm.lua().load(format!("return GetOptions('{key}')")).eval::<Option<bool>>().ok().flatten();
    let d = ProfileOptions::default();
    ProfileOptions {
        display_eta: flag("display_eta").unwrap_or(d.display_eta),
        show_attached_bars: flag("show_attached_unit_lifebars").unwrap_or(d.show_attached_bars),
        switch_right_click: flag("switch_right_click_behavior").unwrap_or(d.switch_right_click),
    }
}

/// FAF's Primary Adapter default, which it writes into every new profile:
/// not a mode the player chose, so it doesn't make the window fullscreen
/// at start.
const DEFAULT_ADAPTER: &str = "1024,768,60";

/// Applies the profile's [`PROFILE_AT_START`] options, as the commands they
/// send, when an interface (the front end's or a game's) starts. Unset ones
/// keep the engine's defaults. Primary Adapter too, unless it's FAF's
/// default or this is a `--screenshot` run (always windowed). The window's
/// fullscreen modes become the option's choices first.
pub fn apply_profile(s: &mut RenderState) {
    apply_displays(s);
    let modes = s.display_modes();
    let second = s.second_display_modes();
    let monitors: Vec<(String, String)> = crate::render::state::monitors(&s.window)
        .into_iter()
        .enumerate()
        .map(|(i, (key, m))| {
            // (winit's names are model numbers on macOS: no help to a player.)
            let size = m.size();
            let main = s.window.primary_monitor().as_ref() == Some(&m);
            (key, format!("Display {} ({}x{}{})", i + 1, size.width, size.height, if main { ", main" } else { "" }))
        })
        .collect();
    let Some(vm) = &s.ui else { return };
    s.profile = read_profile_options(vm);
    s.player.switch_right_click = s.profile.switch_right_click;
    if let Err(e) = list_display_modes(vm.lua(), &modes, &second, &monitors) {
        tracing::warn!("display modes for the options: {e}");
    }
    let read = |key: &str| vm.lua().load(format!("local v = GetOptions('{key}') return v ~= nil and tostring(v) or nil")).eval::<Option<String>>().ok().flatten();
    let mut lines: Vec<String> = PROFILE_AT_START.iter().filter_map(|(key, cmd)| Some(format!("{cmd} {}", read(key)?))).collect();
    if let Some(mode) = read("primary_adapter").filter(|m| m != DEFAULT_ADAPTER && s.screenshot.is_none()) {
        lines.push(format!("SC_PrimaryAdapter {mode}"));
    }
    // `--bench-window`: the frame rate the machine makes, not its
    // display's or the Frametime option's (FAF's default is 8 ms a frame:
    // 125 a second at most, and every frame under it reads as waiting).
    if s.bench_uncapped {
        lines.push("sc_FrameTimeClamp 0".into());
    }
    // `--vsync on|off` wins; a bench window without --prefs is vsync off.
    match s.force_vsync {
        Some(on) => lines.push(format!("SC_VerticalSync {}", on as u8)),
        None if s.bench_uncapped => lines.push("SC_VerticalSync 0".into()),
        None => {}
    }
    for line in lines {
        run(s, &line);
    }
}

/// The profile's Primary Display (the main window moves to it) and
/// Secondary Display (the second head's monitor, read as it is made): the
/// engine's own options, beside FAF's adapters, since a Mac's (or any
/// desktop's) windows open where the system puts them.
pub fn apply_displays(s: &mut RenderState) {
    let Some(vm) = s.ui.as_ref().or(s.ui_booting.as_ref()) else { return };
    let read = |key: &str| vm.lua().load(format!("local v = GetOptions('{key}') return v ~= nil and tostring(v) or nil")).eval::<Option<String>>().ok().flatten();
    let (primary, secondary) = (read("primary_display"), read("secondary_display"));
    s.secondary_display = secondary.filter(|k| k != crate::render::state::DEFAULT_DISPLAY).unwrap_or_default();
    if s.screenshot.is_none() {
        s.set_primary_display(primary.as_deref().unwrap_or(crate::render::state::DEFAULT_DISPLAY));
    }
}

/// The profile's Texture Detail (`ren_MipSkipLevels`), read as the first
/// interface boots: textures load at that detail, so it's set before the
/// game's models are drawn (the rest of the profile waits for the
/// interface to start, by when they'd have loaded whole, to load again).
/// Unset, the engine's default stays.
pub fn apply_texture_detail(s: &mut RenderState) {
    let Some(vm) = s.ui.as_ref().or(s.ui_booting.as_ref()) else { return };
    let level = vm.lua().load("local v = GetOptions('texture_level') return v ~= nil and tostring(v) or nil").eval::<Option<String>>().ok().flatten();
    if let Some(level) = level {
        run(s, &format!("ren_MipSkipLevels {level}"));
    }
}

/// Puts `modes` (width, height, Hz) in FAF's Primary Adapter option as its
/// choices after Windowed (moho fills them from the device's caps; FAF's
/// list is an example), Windowed and `second` (another monitor's) in
/// Secondary Adapter after Disabled, and names Anti-Aliasing's choices (Off, SMAA). Adds the
/// engine's Primary / Secondary Display options after each adapter, with
/// `monitors` (key, label) after the default.
fn list_display_modes(lua: &mlua::Lua, modes: &[(u32, u32, u32)], second: &[(u32, u32, u32)], monitors: &[(String, String)]) -> mlua::Result<()> {
    let table = |modes: &[(u32, u32, u32)]| -> mlua::Result<mlua::Table> {
        let list = lua.create_table_with_capacity(modes.len(), 0)?;
        for &(w, h, hz) in modes {
            list.push([w, h, hz])?;
        }
        Ok(list)
    };
    lua.load(
        r#"
        local modes, second, monitors = ...
        local function states(first, list)
            local out = { first }
            for _, m in list do
                table.insert(out, { text = string.format('%dx%d(%d)', m[1], m[2], m[3]), key = string.format('%d,%d,%d', m[1], m[2], m[3]) })
            end
            return out
        end
        for _, item in import('/lua/options/options.lua').options.video.items do
            if item.key == 'primary_adapter' then
                item.custom.states = states({ text = "<LOC OPTIONS_0070>Windowed", key = 'windowed' }, modes)
            elseif item.key == 'secondary_adapter' then
                item.custom.states = states({ text = "<LOC _Disabled>", key = 'disabled' }, second)
                -- The engine's own: a second window on any display (moho's
                -- list is fullscreen modes only).
                table.insert(item.custom.states, 2, { text = "<LOC OPTIONS_0070>Windowed", key = 'windowed' })
            elseif item.key == 'antialiasing' then
                -- Keys as FA's sample counts: 0 off, 1 SMAA (render/smaa.rs).
                item.custom.states = { { text = "<LOC OPTIONS_0029>Off", key = 0 }, { text = "SMAA", key = 1 } }
            end
        end
        local function displays(default)
            local out = { { text = default, key = 'default' } }
            for _, m in monitors do
                table.insert(out, { text = m[2], key = m[1] })
            end
            return out
        end
        local items = import('/lua/options/options.lua').options.video.items
        local function place(after, item)
            for i, it in items do
                if it.key == item.key then
                    it.custom.states = item.custom.states
                    return
                end
            end
            for i, it in items do
                if it.key == after then
                    table.insert(items, i + 1, item)
                    return
                end
            end
        end
        place('primary_adapter', {
            title = "Primary Display",
            key = 'primary_display',
            type = 'toggle',
            default = 'default',
            custom = { states = displays("System main display") },
        })
        place('secondary_adapter', {
            title = "Secondary Display",
            key = 'secondary_display',
            type = 'toggle',
            default = 'default',
            restart = true,
            custom = { states = displays("Next display") },
        })
        "#,
    )
    .set_name("=[engine display modes]")
    .call::<()>((table(modes)?, table(second)?, monitors.iter().map(|(k, l)| [k.clone(), l.clone()]).collect::<Vec<_>>()))
}

/// FAF's Level Of Detail option (moho's LOD scale: every LOD cutoff is
/// compared with view depth times it). `cam_SetLOD <camera> <s>`
/// (MohoEngine.dll 0x10376b80: the named camera's `SetLODScale`; FAF's
/// options name `WorldCamera`, and a name with no world camera, such as the
/// minimap's, finds none); `cam_DefaultLOD <s>`,
/// what a new camera takes; and `SC_CameraScaleLOD n` (SupremeCommander.exe
/// 0x912500: Low / Medium / High by `n`, read as an integer, so FAF's
/// Extreme 2.1 is High; it runs the other two).
pub fn lod(scene: &mut World, cmd: &str, rest: &str) {
    tracing::debug!(cmd, rest, "LOD console command");
    let set = |scene: &mut World, camera: &str, scale: f32| {
        if let Some(cam) = scene.cameras.get_mut(camera) {
            cam.lod_scale = scale;
        }
    };
    let number = |v: &str| v.parse::<f32>().ok().filter(|v| v.is_finite());
    match cmd {
        "cam_setlod" => {
            let mut words = rest.split_whitespace();
            if let (Some(camera), Some(scale)) = (words.next(), words.next().and_then(number)) {
                set(scene, camera, scale);
            }
        }
        "cam_defaultlod" => {
            if let Some(scale) = number(rest) {
                scene.default_lod = scale;
            }
        }
        _ => {
            let level = rest.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse::<usize>().ok());
            if let Some(&scale) = level.and_then(|n| SCALE_LOD.get(n)) {
                scene.default_lod = scale;
                set(scene, "WorldCamera", scale);
            }
        }
    }
}

/// The Shadow render distance slider's top (FAF's `shadow_render_distance`
/// max): no limit, shadows at every zoom.
const SHADOW_LOD_UNLIMITED: f32 = 440.0;

/// `ren_ShadowLOD`'s LOD metric cut-off (unlimited at the slider's top).
fn shadow_lod(v: f32) -> f32 {
    if v >= SHADOW_LOD_UNLIMITED { f32::INFINITY } else { v }
}

/// A console variable's boolean value (`true` / `false`, `1` / `0`).
/// A boolean console variable's new value: the argument, or with none the
/// other value (moho's bare variable toggles; key actions send it so); an
/// unreadable argument changes nothing.
fn set_or_toggle(current: bool, rest: &str) -> bool {
    if rest.is_empty() {
        !current
    } else {
        console_bool(rest).unwrap_or(current)
    }
}

pub(super) fn console_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "on" => Some(true),
        "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

/// The longest screenshot name (before `.png`): the map's part is cut to fit.
const SCREENSHOT_NAME: usize = 64;

/// `Dump_Frame [folder]`: this frame is saved into `folder` (else the
/// screenshots folder), named now, as it's taken: `<UTC time>_<map>`.
fn dump_frame(s: &mut RenderState, folder: &str) {
    use rts_core_engine::engine::replay;
    let folder = folder.trim_matches('"');
    let dir = if folder.is_empty() { rts_core_engine::install::screenshots_dir() } else { Some(folder.into()) };
    let Some(dir) = dir else {
        tracing::warn!("Dump_Frame: no screenshots folder");
        if s.front_end {
            let _ = s.screenshot_tx.send(Err("no screenshots folder".into()));
        }
        return;
    };
    let map = s.world.terrain_view.as_ref().and_then(|t| t.map.as_deref()).map_or_else(|| "menu".to_owned(), replay::map_folder);
    let name = replay::stamped_name(std::time::SystemTime::now(), &map, SCREENSHOT_NAME);
    s.screenshot_request = Some(crate::render::present::Capture::Dump { dir, name, done: s.screenshot_tx.clone() });
}

/// Army `army`'s units (`None`: any army's), with their blueprints. As the
/// real game's `UISelectionByCategory('ALLUNITS')` (`probe_ui_units`):
/// structures still being built count, cargo in a transport, units still
/// inside their factory and upgrades' unfinished structures don't.
fn own_units(s: &RenderState, army: Option<u32>) -> Vec<(u32, String, [f32; 3])> {
    let Some(blueprints) = s.world.blueprints.as_ref() else { return Vec::new() };
    s.world
        .drawn()
        .filter(|e| matches!(e.kind, ViewKind::Unit | ViewKind::Structure) && !e.attached && !e.in_builder)
        .filter(|e| army.is_none_or(|a| a == e.army))
        .filter_map(|e| Some((e.id, blueprints.get(e.blueprint as usize)?.clone(), e.position)))
        .collect()
}

/// `UI_ExpandCurrentSelection`: every unit of the player's of the
/// selected units' blueprints (on screen or not).
fn expand_selection(s: &mut RenderState) {
    let units = own_units(s, s.player.player);
    let kinds: Vec<&str> = units.iter().filter(|u| s.player.selection.binary_search(&u.0).is_ok()).map(|u| u.1.as_str()).collect();
    if kinds.is_empty() {
        return;
    }
    let mut ids: Vec<u32> = units.iter().filter(|u| kinds.contains(&u.1.as_str())).map(|u| u.0).collect();
    ids.sort_unstable();
    s.player.selection = ids;
}

#[cfg(test)]
mod tests {
    #[test]
    fn boolean_variables_set_or_toggle() {
        assert!(super::set_or_toggle(false, "1"));
        assert!(!super::set_or_toggle(true, "0"));
        assert!(super::set_or_toggle(false, ""), "bare: toggles on");
        assert!(!super::set_or_toggle(true, ""), "bare: toggles off");
        assert!(super::set_or_toggle(true, "maybe"), "unreadable: unchanged");
    }

    /// Shadow render distance: the slider's values cut shadows off there,
    /// its top (and beyond) leaves them unlimited.
    #[test]
    fn shadow_lod_top_is_unlimited() {
        assert_eq!(super::shadow_lod(260.0), 260.0);
        assert_eq!(super::shadow_lod(420.0), 420.0);
        assert!(super::shadow_lod(440.0).is_infinite());
        assert!(super::shadow_lod(1000.0).is_infinite());
    }
}
