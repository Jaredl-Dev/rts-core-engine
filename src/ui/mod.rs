//! The user layer: moho's second Lua state, which runs FAF's UI scripts
//! (`/lua/userInit.lua`, `/lua/maui/*`, `/lua/ui/**`). It lives on the
//! render thread beside the renderer, reads the sim only through snapshots,
//! and gives orders only as player commands (`sim::input`), so it can never
//! touch sim state.
//!
//! Stage 1: the VM boots FAF's user init, and the core `maui` controls
//! (frame, group, bitmap, text) are native objects whose layout comes from
//! the LazyVars FAF's layout code sets ([`controls`]); each frame the visible
//! controls become a draw list the renderer batches into one draw call,
//! as SupCom does (one texture atlas for the whole interface).

pub mod armies;
pub mod build_template;
pub mod callbacks;
pub mod clipboard;
pub mod controls;
pub mod cursor;
pub mod decals;
mod engine_stats;
pub mod icon_mods;
pub mod fonts;
pub mod gc_handle;
pub mod input;
pub mod keymap;
pub mod movie;
pub mod net_lobby;
pub mod orders;
pub mod overlays;
pub mod player_bot;
mod predicted;
pub mod prefs;
pub mod replay;
pub mod selection;
pub mod session;
pub mod shapes;
pub mod signatures;
pub mod sound;
pub mod team_color;
pub mod user_api;
pub mod world_draw;
pub mod world_mesh;
pub mod world_pick;
mod world_units;

pub use world_units::UiWorld;

use std::sync::{Arc, RwLock};

use mlua::prelude::*;

use crate::engine::api;
use crate::lua_api::lua_fn;
use crate::engine::lua::script_cache::ScriptCache;
use crate::engine::sim::scheduler::Scheduler;
use crate::engine::vfs::Vfs;
use predicted::PredictedOrders;

/// User-layer moho classes and their bases (FAF's `/engine/User/*.lua`).
pub const USER_CLASSES: &[(&str, &[&str])] = &[
    ("control_methods", &[]),
    ("group_methods", &["control_methods"]),
    ("bitmap_methods", &["control_methods"]),
    ("text_methods", &["control_methods"]),
    ("frame_methods", &["control_methods"]),
    ("border_methods", &["control_methods"]),
    ("edit_methods", &["control_methods"]),
    ("item_list_methods", &["control_methods"]),
    ("histogram_methods", &["control_methods"]),
    ("scrollbar_methods", &["control_methods"]),
    ("dragger_methods", &[]),
    ("movie_methods", &["control_methods"]),
    ("mesh_methods", &["control_methods"]),
    ("cursor_methods", &[]),
    ("discovery_service_methods", &[]),
    ("lobby_methods", &[]),
    ("UIWorldView", &["control_methods"]),
    ("world_mesh_methods", &[]),
    ("WldUIProvider_methods", &[]),
    ("userunit_methods", &[]),
    ("ui_map_preview_methods", &["control_methods"]),
    ("PathDebugger_methods", &["control_methods"]),
    ("userDecal_methods", &[]),
    ("CameraImpl_methods", &[]),
    // core (shared with the sim state)
    ("sound_methods", &[]),
    ("EntityCategory", &[]),
    ("CPrefetchSet", &[]),
];

/// A unit as the interface sees it (from a snapshot).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitInfo {
    pub id: u32,
    /// Shared with the renderer's table of names: a beat hands over every
    /// unit on screen (48k in a big battle), which must not copy a string
    /// each.
    pub blueprint: std::sync::Arc<str>,
    pub army: u32,
    /// 0..1.
    pub health: f32,
    /// Its maximum health now (the blueprint's unless changed).
    pub max_health: f32,
    /// Its build rate now (`GetBuildRate`).
    pub build_rate: f32,
    /// 0..1 (1 = finished).
    pub build: f32,
    pub position: [f32; 3],
    /// Its job's progress, 0..1 (an enhancement, upgrade, build, ...):
    /// `GetWorkProgress`. Every unit's, as moho replicates it per unit
    /// (FAF's ACU upgrade ETA watches an unselected commander).
    pub work: f32,
    /// Its shield's health, 0..1 (0: none): `GetShieldRatio`.
    pub shield: f32,
    /// Its economy a second (`GetEconData`, the snapshot's
    /// `DebugData::econ`): zeros for none, or for a unit whose economy the
    /// player doesn't see.
    pub econ: [f32; 6],
    /// What it works on (`GetFocus`) and whether it's paused
    /// (`GetIsPaused`), from the snapshot's `DebugData::jobs`: selected or
    /// not, as moho replicates them. FAF's assist-to-upgrade reads an
    /// unselected extractor's focus to leave one already upgrading alone.
    pub focus: Option<u32>,
    pub paused: bool,
    /// Selected units' details (`None`: not known).
    pub detail: Option<crate::engine::snapshot::UnitDetail>,
}

impl UnitInfo {
    /// A unit of a snapshot as the interface sees it (no details).
    pub fn from_view(e: &crate::engine::snapshot::EntityView, blueprint: std::sync::Arc<str>) -> Self {
        UnitInfo {
            id: e.id,
            blueprint,
            army: e.army,
            health: e.health,
            max_health: e.max_health,
            build_rate: e.build_rate,
            build: e.build,
            position: e.position,
            work: e.work,
            // (The view's -1 for none: the getter's 0.)
            shield: e.shield.max(0.0),
            econ: [0.0; 6],
            focus: None,
            paused: false,
            detail: None,
        }
    }
}

/// An order given from the interface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiOrder {
    /// `UNITCOMMAND_<name>` (or a bare name such as `Stop`).
    pub command: String,
    /// Its units, else the selection.
    pub units: Option<Vec<u32>>,
    pub blueprint: Option<String>,
    pub count: u32,
    /// Replace the units' orders rather than queue.
    pub clear: bool,
    /// A setting rather than an order.
    pub toggle: Option<crate::engine::sim::input::Toggle>,
    /// Script orders: the order table.
    pub script: Option<crate::engine::sim::lua_data::LuaData>,
    /// A `SimCallback` (and the selection it carries in `units`).
    pub callback: Option<crate::engine::sim::input::SimCallback>,
    /// The `CreateUnit` console command: a unit to make.
    pub spawn: Option<UiSpawn>,
    /// A ground order's point (`IssueCommand`'s position): its target.
    pub position: Option<[f32; 3]>,
}

/// [`UiOrder::command`] of a build mode click at a ground point
/// (`__engine_build_click`, the player bot's): its `blueprint` at
/// `position`, snapped as build mode's ghost is, for `units`.
pub const BUILD_CLICK: &str = "BuildClick";

/// A unit the `CreateUnit` console command asks the sim to make (with
/// cheats on).
#[derive(Clone, Debug, PartialEq)]
pub struct UiSpawn {
    pub blueprint: String,
    /// The army, 1-based.
    pub army: u32,
    /// The ground point.
    pub position: [f32; 3],
}

/// The command kind of a `UNITCOMMAND_*` / `RULEUCC_*` / bare order name.
pub fn command_kind(name: &str) -> Option<crate::engine::sim::command::CommandKind> {
    use crate::engine::sim::command::CommandKind as K;
    let n = name.trim_start_matches("UNITCOMMAND_").trim_start_matches("RULEUCC_");
    Some(match n {
        "Stop" => K::Stop,
        "Move" => K::Move,
        "Attack" => K::Attack,
        "AggressiveMove" => K::AggressiveMove,
        "Patrol" => K::Patrol,
        "Guard" | "AssistCommander" => K::Guard,
        "Reclaim" => K::Reclaim,
        "Repair" => K::Repair,
        "Capture" => K::Capture,
        "Nuke" => K::Nuke,
        "Tactical" => K::Tactical,
        "Teleport" => K::Teleport,
        "Ferry" => K::Ferry,
        "Dive" => K::Dive,
        "Overcharge" | "OverCharge" => K::OverCharge,
        "BuildFactory" => K::BuildFactory,
        "BuildMobile" => K::BuildMobile,
        "Upgrade" => K::Upgrade,
        // The Unload button (`RULEUCC_Transport`, no `UNITCOMMAND_` twin: FAF
        // only ever starts a command mode with it) arms a mode whose ground
        // click unloads — so the bare cap resolves to the unload. A load
        // needs an entity target anyway, which `issue_mode` never produces
        // for this path.
        "Transport" => K::TransportUnloadUnits,
        "TransportLoadUnits" => K::TransportLoadUnits,
        "TransportReverseLoadUnits" => K::TransportReverseLoadUnits,
        "TransportUnloadUnits" => K::TransportUnloadUnits,
        "TransportUnloadSpecificUnits" => K::TransportUnloadSpecificUnits,
        "DetachFromTransport" => K::DetachFromTransport,
        "SiloBuildTactical" | "BuildSiloTactical" => K::BuildSiloTactical,
        "SiloBuildNuke" | "BuildSiloNuke" => K::BuildSiloNuke,
        "Script" => K::Script,
        "SpecialAction" => K::SpecialAction,
        _ => return None,
    })
}

/// The map's deposits, for `GetDepositsAroundPoint`.
struct UiDeposits(Arc<Vec<(u8, f64, f64, f64)>>);

/// The player bot's build ghosts (`__engine_placement`), by the focus army
/// that asked (each seat of `--player-bot-seats all` has its own): the
/// spots it asked about since the driver last took them, and the sim's
/// answers to the last spots taken (blueprint, the spot as asked, allowed).
#[derive(Default)]
struct GhostChecks(std::collections::BTreeMap<i64, ArmyGhostChecks>);

#[derive(Default)]
struct ArmyGhostChecks {
    asked: Vec<(String, [f32; 3])>,
    answers: Vec<(String, [f32; 3], bool)>,
}

/// `--player-bot-seats all`: each seat army's view of the other armies'
/// units, from the sim (`Snapshot::sightings`), for `__engine_sightings`
/// while the interface acts as that army. Present only in that mode: the
/// interface is then an observer, and its world shows every unit.
#[derive(Default)]
struct SeatSightings(std::collections::BTreeMap<u32, Arc<Vec<crate::engine::snapshot::SeatSighting>>>);

/// Spots `__engine_placement` asks about at once (the sim checks each one
/// with each snapshot until asked others).
const GHOST_CHECKS_MAX: usize = 16;

/// The units the interface holds a data table for (`__engine_unit_data`:
/// selected, or looked up), and the beat their basics were last written
/// for. A held unit's basics are written again when Lua next reads them
/// in a later beat (`units.lua`'s `d`), not every beat for every unit.
#[derive(Default)]
struct HeldUnits {
    ids: std::collections::BTreeSet<u32>,
    beat: u64,
}

/// What `UISelectionByCategory` needs of the renderer's view this frame
/// ([`UserVm::set_select_scope`]): whether a point is on screen
/// (`inViewFrustum`), and the point `nearestToMouse` measures from (the
/// ground under the cursor, else the camera's focus).
pub struct SelectScope {
    pub in_view: Box<dyn Fn([f32; 3]) -> bool>,
    pub from: Option<[f32; 3]>,
}

/// Focus-army units hurt since the last beat (`OnFocusArmyUnitDamaged`).
#[derive(Default)]
struct DamagedUnits(Vec<u32>);

/// `OnFocusArmyUnitDamaged` calls per beat at most (FAF only counts them).
const MAX_DAMAGE_NOTICES: usize = 32;

/// Each blueprint's `General.QuickSelectPriority` (`None`: not an avatar),
/// read once.
#[derive(Default)]
struct AvatarPriorities(std::collections::BTreeMap<String, Option<i64>>);

fn avatar_priority(lua: &Lua, blueprint: &str) -> LuaResult<Option<i64>> {
    if let Some(p) = lua.app_data_ref::<AvatarPriorities>().and_then(|a| a.0.get(blueprint).copied()) {
        return Ok(p);
    }
    let priority = lua
        .globals()
        .raw_get::<Option<LuaTable>>("__blueprints")?
        .and_then(|b| b.raw_get::<Option<LuaTable>>(blueprint).ok().flatten())
        .and_then(|bp| bp.raw_get::<Option<LuaTable>>("General").ok().flatten())
        .and_then(|g| g.raw_get::<Option<i64>>("QuickSelectPriority").ok().flatten())
        // 0 is the reflected default every blueprint carries: not an avatar.
        .filter(|&p| p != 0);
    if let Some(mut a) = lua.app_data_mut::<AvatarPriorities>() {
        a.0.insert(blueprint.to_string(), priority);
    }
    Ok(priority)
}

/// A unit's basic data for the interface, `__engine_unit_data[id]` (read by
/// `units.lua`'s `UserUnit` methods).
#[derive(crate::lua_api::LuaTable)]
#[lua(name = "EngineUnitData", write_only)]
struct UnitBasics<'a> {
    /// The beat these were written for ([`HeldUnits`]).
    stamp: u64,
    bp: &'a str,
    army: u32,
    /// 0..1.
    health: f32,
    /// Its maximum health now.
    max_health: f32,
    /// Its build rate now.
    build_rate: f32,
    /// 0..1 (1 = finished).
    build: f32,
    x: f32,
    y: f32,
    z: f32,
    /// Its job's progress, 0..1 (`GetWorkProgress`).
    work: f32,
    /// Its shield's health, 0..1 (`GetShieldRatio`).
    shield: f32,
}

/// Writes a unit's basic data (blueprint, army, health, build, position,
/// work progress, shield) into `__engine_unit_data[id]`; and whether its
/// table was made now.
fn write_unit_basics(lua: &Lua, data: &LuaTable, u: &UnitInfo) -> LuaResult<(LuaTable, bool)> {
    let (t, fresh) = match data.raw_get::<Option<LuaTable>>(u.id)? {
        Some(t) => (t, false),
        None => {
            let t = lua.create_table_with_capacity(0, 12)?;
            data.raw_set(u.id, t.clone())?;
            (t, true)
        }
    };
    let stamp = {
        let mut held = lua.app_data_mut::<HeldUnits>();
        let held = held.as_mut().ok_or_else(|| LuaError::runtime("no held units"))?;
        held.ids.insert(u.id);
        held.beat
    };
    let [x, y, z] = u.position;
    UnitBasics { stamp, bp: &u.blueprint, army: u.army, health: u.health, max_health: u.max_health, build_rate: u.build_rate, build: u.build, x, y, z, work: u.work, shield: u.shield }.write_into(lua, &t)?;
    t.raw_set("focus", u.focus)?;
    t.raw_set("paused", u.paused)?;
    write_unit_econ(lua, &t, u.econ)?;
    Ok((t, fresh))
}

/// `GetEconData`'s names, in [`UnitInfo::econ`]'s order.
const ECON_KEYS: [&str; 6] = ["massConsumed", "energyConsumed", "massProduced", "energyProduced", "massRequested", "energyRequested"];

/// A unit's economy into its data table's `econ` (units.lua's
/// `GetEconData`): none for zeros (the getter's default), a new table only
/// when it changed (Lua may hold the old one), so most units cost one read.
fn write_unit_econ(lua: &Lua, t: &LuaTable, econ: [f32; 6]) -> LuaResult<()> {
    let old = t.raw_get::<Option<LuaTable>>("econ")?;
    if econ == [0.0; 6] {
        if old.is_some() {
            t.raw_set("econ", LuaNil)?;
        }
        return Ok(());
    }
    if let Some(old) = old {
        let mut same = true;
        for (k, v) in ECON_KEYS.iter().zip(econ) {
            if old.raw_get::<Option<f32>>(*k)? != Some(v) {
                same = false;
                break;
            }
        }
        if same {
            return Ok(());
        }
    }
    let e = lua.create_table_with_capacity(0, 6)?;
    for (k, v) in ECON_KEYS.iter().zip(econ) {
        e.raw_set(*k, v)?;
    }
    t.raw_set("econ", e)
}

/// The details last written into each unit's data table
/// ([`UserVm::update_units`]): a part's Lua tables (its queue, economy,
/// stats, ...) are only made again when that part changed. A big selection
/// is thousands of units whose details mostly stay put from beat to beat.
/// A selection announced before the sim's details of its units came (they
/// come a snapshot after the selection; moho has them at once): the
/// selection it replaced, and which of its units' details have come since.
/// Once all have, a change they bring to the command data is announced as
/// the new selection again, not as a refresh of it, so FAF picks the
/// construction panel's tab from the real data (an upgrading extractor:
/// its selection tab, `probe_rf_visual2` `mex-sel-m2-live`) rather than
/// keeping the tab the guess opened.
struct AwaitingDetails {
    old: Vec<u32>,
    ids: Vec<u32>,
    seen: std::collections::BTreeSet<u32>,
}

#[derive(Default)]
struct WrittenDetails(std::collections::BTreeMap<u32, crate::engine::snapshot::UnitDetail>);

/// The frames counted towards `__EngineStats`' next `FPS` value
/// ([`UserVm::frame`]). Interface only: never sim state.
#[derive(Default)]
struct FrameRate {
    frames: u32,
    elapsed: f32,
}

/// Writes `queue` as unit data `t`'s command queue; whether its upgrades
/// changed.
fn write_queue(lua: &Lua, t: &LuaTable, queue: &[predicted::Order]) -> LuaResult<bool> {
    let q = lua.create_table_with_capacity(queue.len(), 0)?;
    for (i, (kind, bp, count, at)) in queue.iter().enumerate() {
        let c = lua.create_table_with_capacity(0, 6)?;
        let name = crate::engine::sim::command::CommandKind::from_u8(*kind).map_or("None".to_string(), |k| format!("{k:?}"));
        c.raw_set("type", name)?;
        c.raw_set("ID", i + 1)?;
        if let Some(bp) = bp {
            c.raw_set("blueprintId", bp.as_str())?;
        }
        c.raw_set("count", *count)?;
        c.raw_set("x", at[0])?;
        c.raw_set("y", at[1])?;
        c.raw_set("z", at[2])?;
        q.raw_set(i + 1, c)?;
    }
    t.raw_set("queue", q)?;
    let upgrade = crate::engine::sim::command::CommandKind::Upgrade as u8;
    let upgrades: Vec<String> = queue.iter().filter(|(k, ..)| *k == upgrade).filter_map(|(_, bp, ..)| bp.clone()).collect();
    let old: Option<Vec<String>> = t.raw_get("upgrades")?;
    let changed = old.unwrap_or_default() != upgrades;
    if changed {
        t.raw_set("upgrades", upgrades)?;
    }
    Ok(changed)
}

/// The local commands the sim has run as of the snapshot the units' data
/// comes from (`Snapshot::local_acked`).
#[derive(Default)]
struct OrdersAcked(u64);

/// How the economy overlay looks (the game's `EconOverlayParams`).
#[derive(Clone, Debug, PartialEq)]
pub struct EconOverlay {
    /// Text colours for a gain and a drain.
    pub positive: [f32; 4],
    pub negative: [f32; 4],
    /// The backing's left, middle (stretched) and right pieces.
    pub textures: [Option<String>; 3],
    pub font: String,
    /// Interface pixels.
    pub font_size: f32,
    /// The mass and energy lines' tops, from the backing's top.
    pub mass_top: f32,
    pub energy_top: f32,
}

/// A camera move the interface asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraRequest {
    /// The camera it is for (`None`: the main one, `WorldCamera`).
    pub camera: Option<String>,
    /// Point to look at (world).
    pub focus: Option<[f32; 3]>,
    /// Zoom: the ground across the view's longer side.
    pub zoom: Option<f32>,
    /// Back to the default view.
    pub reset: bool,
    /// Wheel notches to zoom by, toward the cursor (`ZoomScale`).
    pub wheel: Option<f32>,
    /// Seconds the move takes (0: at once), e.g. `UIZoomTo(units, 1)`.
    pub seconds: f32,
    /// `SetMaxZoomMult`: how far past the whole-map view it may zoom out.
    pub max_zoom_mult: Option<f32>,
    /// `TrackEntities`: the entities to follow (their middle).
    pub track: Option<Vec<u32>>,
    /// `HoldRotation`: the camera keeps its heading and pitch as it zooms.
    pub hold_rotation: bool,
    /// `RevertRotation`: a held rotation eases back to the usual view.
    pub revert_rotation: bool,
    /// `SnapTo` / `MoveTo` / `RestoreSettings`' orientation: heading and
    /// pitch, radians (moho's camera holds them from then on).
    pub rotation: Option<(f32, f32)>,
    /// `UseGameClock` (true) / `UseSystemClock` (false): the clock the
    /// camera times its moves and spin on.
    pub game_clock: Option<bool>,
    /// `EnableEaseInOut` (true) / `DisableEaseInOut` (false).
    pub ease: Option<bool>,
    /// `Spin(headingRate, zoomRate)`: turns a second, zoom a second.
    pub spin: Option<(f32, f32)>,
}

/// A world camera as the interface reads it (`GetCamera(name)`'s zoom,
/// focus, `SaveSettings`).
#[derive(Clone, Debug, PartialEq)]
pub struct CameraState {
    pub name: String,
    pub focus: [f32; 3],
    pub zoom: f32,
    pub min: f32,
    pub max: f32,
    /// Radians down from level (moho's `Pitch`).
    pub pitch: f32,
    /// Radians about the vertical: pi faces north (moho's `Heading`).
    pub heading: f32,
    /// A timed move is under way or waiting to start (`WaitFor(camera)`
    /// waits for it to end).
    pub moving: bool,
}

/// An active range overlay filter (`SetOverlayFilter` / `SetOverlayFilters`,
/// FAF's `rangeoverlayparams.lua`).
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayFilter {
    pub name: String,
    /// Normal, selected and rollover colours: RGB and glow (`AARRGGBB`, AA
    /// the glow).
    pub colors: [[f32; 4]; 3],
    /// Line thickness of the minimum / maximum range rings, zoomed in and
    /// zoomed out.
    pub inner: [f32; 2],
    pub outer: [f32; 2],
    /// Range kinds it draws (bits: `snapshot::RANGE_KINDS`).
    pub kinds: u16,
    /// Which blueprints (by the renderer's index) it covers.
    pub members: Vec<bool>,
}

/// How one range kind draws on its own (the placement ghost's rings, and
/// selected or hovered units' with no overlay on): its overlay's normal,
/// selected and rollover colours (RGB, glow) and line widths, zoomed in and
/// out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeStyle {
    pub colors: [[f32; 4]; 3],
    pub inner: [f32; 2],
    pub outer: [f32; 2],
}

/// `AARRGGBB` (AA the glow) or `RRGGBB` -> RGB and glow.
fn overlay_color(s: &str) -> [f32; 4] {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0xffffff);
    let c = |shift: u32| ((n >> shift) & 0xff) as f32 / 255.0;
    if s.len() >= 8 { [c(16), c(8), c(0), c(24)] } else { [c(16), c(8), c(0), 0.0] }
}

/// The mods the player selected (the `active_mods` preference): a set of
/// uids (FAF's `uidSet`), or a list of them. In no order.
fn selected_mods(lua: &Lua) -> LuaResult<Vec<String>> {
    let selected: Option<LuaTable> = lua.load("return GetPreference('active_mods')").set_name("=[engine active mods]").eval()?;
    let mut uids = Vec::new();
    for pair in selected.iter().flat_map(|s| s.pairs::<LuaValue, LuaValue>()) {
        match pair? {
            (LuaValue::String(uid), v) if v.as_boolean() != Some(false) && !v.is_nil() => uids.push(uid.to_str()?.to_owned()),
            (LuaValue::Integer(_) | LuaValue::Number(_), LuaValue::String(uid)) => uids.push(uid.to_str()?.to_owned()),
            _ => {}
        }
    }
    Ok(uids)
}

/// App data: this interface is a game's (its session's mods are active).
struct GameSession;

/// App data: the game's `SessionInit.lua` ran (it runs `UserSync.lua`).
struct SessionInitRan;

/// App data: the threads the interface had when its loading dialog started.
struct WaitingThreads(Scheduler);

/// The user-layer VM.
pub struct UserVm {
    lua: Lua,
}

impl UserVm {
    /// A user VM over the game's file system (the same VFS the sim uses),
    /// with its own script cache.
    pub fn new(vfs: Arc<RwLock<Vfs>>) -> LuaResult<Self> {
        let cache = Arc::new(ScriptCache::new(vfs.clone()));
        Self::with_cache(vfs, cache)
    }

    /// A user VM sharing an existing compiled-script cache (the sim's,
    /// prewarmed): bytecode isn't tied to a VM, so the interface's scripts
    /// load without compiling again.
    pub fn with_cache(vfs: Arc<RwLock<Vfs>>, cache: Arc<ScriptCache>) -> LuaResult<Self> {
        let lua = Lua::new();
        crate::engine::lua::fast_builtins::enable(&lua);
        lua.set_compiler(crate::engine::lua::script_cache::compiler());
        lua.set_app_data(fonts::Fonts::new(vfs.clone()));
        // The process's audio (windowed runs install one), else silence.
        let audio = crate::audio::Audio::installed().unwrap_or_else(crate::audio::Audio::disabled);
        audio.use_vfs(vfs.clone());
        lua.set_app_data(audio);
        lua.set_app_data(vfs);
        lua.set_app_data(cache);
        crate::engine::lua::debugger::attach(&lua, "UI");
        api::pending::register_core(&lua)?;
        user_api::register_stubs(&lua)?;
        api::globals::register(&lua)?;
        api::log::register(&lua)?;
        api::dofile_or_script::register(&lua)?;
        api::repr::register_safe(&lua)?;
        api::shims::register(&lua)?;
        api::thread_metatable::register(&lua)?;
        api::math::register(&lua)?;
        api::colors::register(&lua)?;
        api::disk_find_files::register(&lua)?;
        api::debug::register(&lua)?;
        api::loader::register(&lua)?;
        api::disk_to_local::register(&lua)?;
        api::sound::register(&lua)?;
        api::nil_metatable::register(&lua)?;
        api::nil_metatable::register_numbers(&lua)?;
        api::nil_metatable::register_booleans(&lua)?;
        api::nil_metatable::register_functions(&lua)?;
        api::disk_get_file_info::register(&lua)?;
        api::threads::register(&lua)?;
        api::random::register(&lua)?;
        api::remove_disk_access(&lua)?;
        api::file_collapse_path::register(&lua)?;
        api::audio::register(&lua)?;
        api::exists::register(&lua)?;
        api::path_utils::register(&lua)?;
        api::moho::register_classes(&lua, USER_CLASSES)?;
        api::blueprints::register(&lua)?;
        api::spec_footprints::register_safe(&lua)?;
        api::categories::register(&lua)?;
        user_api::register(&lua)?;
        session::register(&lua)?;
        orders::register(&lua)?;
        overlays::register(&lua)?;
        decals::register(&lua)?;
        keymap::register(&lua)?;
        build_template::register(&lua)?;
        selection::register(&lua)?;
        armies::register(&lua)?;
        input::register(&lua)?;
        engine_stats::register(&lua)?;
        api::core::register(&lua)?;
        world_pick::register(&lua)?;
        world_draw::register(&lua)?;
        world_pick::register_view_methods(&lua)?;
        sound::register(&lua)?;
        team_color::register(&lua)?;
        prefs::register(&lua)?;
        controls::register(&lua)?;
        cursor::register(&lua)?;
        world_mesh::register(&lua)?;
        crate::lua_api::script::exec(&lua, include_str!("units.lua"), "=[engine user units]")?;
        crate::lua_api::script::exec(&lua, include_str!("camera.lua"), "=[engine user camera]")?;
        net_lobby::register(&lua)?;
        crate::lua_api::script::exec(&lua, include_str!("lobby.lua"), "=[engine user lobby]")?;
        lua.load(include_str!("ping_grid.lua")).set_name("=[engine ping grid]").exec()?;
        movie::register(&lua)?;
        replay::register(&lua)?;
        user_api::register_method_stubs(&lua)?;
        lua.set_app_data(UiWorld::default());
        lua.set_app_data(HeldUnits::default());
        lua.set_app_data(DamagedUnits::default());
        lua.set_app_data(GhostChecks::default());
        lua_fn!(&lua, global_raw,
            /// `GetUnitById`'s fallback (units.lua): a unit of the latest
            /// snapshot the interface has no data for yet, its data made now.
            #[lua(internal)]
            __engine_find_unit = |lua, id: u32| {
                let found = lua.app_data_ref::<UiWorld>().and_then(|w| w.unit(id));
                let Some(u) = found else { return Ok(false) };
                let data: LuaTable = lua.globals().raw_get("__engine_unit_data")?;
                write_unit_basics(lua, &data, &u)?;
                Ok(true)
            })?;
        lua_fn!(&lua, global_raw,
            /// A held unit's basics, written in an earlier beat, are read
            /// (units.lua's `d`): written again from this beat's snapshot
            /// while it is still an interface unit. A selected unit that is
            /// gone keeps its last (the beat drops held units once they're
            /// neither selected nor interface units).
            #[lua(internal)]
            __engine_refresh_unit = |lua, id: u32| {
                let data: LuaTable = lua.globals().raw_get("__engine_unit_data")?;
                let found = lua.app_data_ref::<UiWorld>().and_then(|w| w.held(id));
                match found {
                    Some(u) => drop(write_unit_basics(lua, &data, &u)?),
                    None => {
                        let beat = lua.app_data_ref::<HeldUnits>().map_or(0, |h| h.beat);
                        if let Some(t) = data.raw_get::<Option<LuaTable>>(id)? {
                            t.raw_set("stamp", beat)?;
                        }
                    }
                }
                Ok(())
            })?;
        lua.set_app_data(AvatarPriorities::default());
        lua_fn!(&lua, global_raw,
            /// `GetArmyAvatars`' units (units.lua): the focus army's units whose
            /// blueprint has `General.QuickSelectPriority` (FAF's ACUs), by that
            /// priority, then id.
            #[lua(internal)]
            __engine_avatars = |lua, ()| {
                let focus = lua.named_registry_value::<Option<i64>>("user.focus_army")?.unwrap_or(-1);
                let units: Vec<(u32, std::sync::Arc<str>)> = match lua.app_data_ref::<UiWorld>() {
                    Some(w) if focus >= 1 => w.units().filter(|u| i64::from(u.army) == focus).map(|u| (u.id, w.name(u.blueprint))).collect(),
                    _ => Vec::new(),
                };
                let mut avatars = Vec::new();
                for (id, blueprint) in units {
                    if let Some(priority) = avatar_priority(lua, &blueprint)? {
                        avatars.push((priority, id));
                    }
                }
                avatars.sort();
                Ok(avatars.into_iter().map(|(_, id)| id).collect::<Vec<u32>>())
            })?;
        lua_fn!(&lua, global_raw,
            /// Build mode's ghost for `bp` at `position`, snapped as a build
            /// click snaps it: whether it shows green (the sim allows the
            /// structure there) or red (engine extension for the player bot,
            /// `ui/player_bot/core.lua`; a player sees the ghost's colour
            /// before clicking). The answer arrives with a later snapshot:
            /// nil until then, true / false once the sim has checked the
            /// spot (until other spots are asked about).
            #[lua(internal)]
            __engine_placement = |lua, (bp, position): (String, LuaValue)| {
                let Some(at) = orders::point(&position) else { return Err(LuaError::runtime("__engine_placement: expected a position {x, y, z}")) };
                let bp = bp.to_lowercase();
                let same = |b: &str, p: &[f32; 3]| b == bp && (p[0] - at[0]).abs() < 1e-3 && (p[2] - at[2]).abs() < 1e-3;
                let focus = lua.named_registry_value::<Option<i64>>("user.focus_army")?.unwrap_or(-1);
                let mut all = lua.app_data_mut::<GhostChecks>().ok_or_else(|| LuaError::runtime("no ghost checks"))?;
                let checks = all.0.entry(focus).or_default();
                if let Some(a) = checks.answers.iter().find(|a| same(&a.0, &a.1)) {
                    return Ok(Some(a.2));
                }
                if checks.asked.len() < GHOST_CHECKS_MAX && !checks.asked.iter().any(|a| same(&a.0, &a.1)) {
                    checks.asked.push((bp, at));
                }
                Ok(None)
            })?;
        lua_fn!(&lua, global_raw,
            /// Other armies' units as the focus army's player sees them on the
            /// map and the minimap, fog of war and all (engine extension for the
            /// player bot, `ui/player_bot/core.lua`; moho's interface shows them
            /// only as pictures): `{id, army, bp, x, z, sighting}` for a unit
            /// seen now (`'seen'`), one seen before and on radar now
            /// (`'identified'`) and a structure as last seen (`'remembered'`);
            /// a radar contact or a jammer's fake is `{x, z, sighting = 'blip'}`
            /// only. In id order, then the fakes; empty for an observer.
            #[lua(internal)]
            __engine_sightings = |lua, ()| {
                use crate::engine::snapshot::Sighting;
                let focus = lua.named_registry_value::<Option<i64>>("user.focus_army")?.unwrap_or(-1);
                let world = lua.app_data_ref::<UiWorld>().map(|w| w.clone()).unwrap_or_default();
                let out = lua.create_table()?;
                if focus < 1 {
                    return Ok(out);
                }
                let name = |s: Sighting| match s {
                    Sighting::Blip => "blip",
                    Sighting::Seen => "seen",
                    Sighting::Remembered => "remembered",
                    Sighting::Identified => "identified",
                };
                // All seats: the army's own view from the sim (none yet:
                // nothing), never the observer's world.
                let seat = lua.app_data_ref::<SeatSightings>().map(|s| s.0.get(&(focus as u32)).cloned().unwrap_or_default());
                if let Some(seen) = seat {
                    for v in seen.iter() {
                        let t = lua.create_table_with_capacity(0, 6)?;
                        t.raw_set("x", v.position[0])?;
                        t.raw_set("z", v.position[2])?;
                        t.raw_set("sighting", name(v.sighting))?;
                        if v.sighting != Sighting::Blip {
                            t.raw_set("id", v.id.to_string())?;
                            t.raw_set("army", v.army)?;
                            t.raw_set("bp", &*world.name(v.blueprint))?;
                        }
                        out.raw_push(t)?;
                    }
                    return Ok(out);
                }
                for e in world.entities().iter().filter(|e| e.kind.is_unit() && e.army != 0 && i64::from(e.army) != focus) {
                    let p = world.position(e);
                    let t = lua.create_table_with_capacity(0, 6)?;
                    t.raw_set("x", p[0])?;
                    t.raw_set("z", p[2])?;
                    t.raw_set("sighting", name(e.sighting))?;
                    if e.sighting != Sighting::Blip {
                        t.raw_set("id", e.id.to_string())?;
                        t.raw_set("army", e.army)?;
                        t.raw_set("bp", &*world.name(e.blueprint))?;
                    }
                    out.raw_push(t)?;
                }
                for f in world.latest.as_ref().map_or(&[][..], |s| s.fake_blips.as_slice()) {
                    let t = lua.create_table_with_capacity(0, 3)?;
                    t.raw_set("x", f.position[0])?;
                    t.raw_set("z", f.position[2])?;
                    t.raw_set("sighting", "blip")?;
                    out.raw_push(t)?;
                }
                Ok(out)
            })?;
        lua_fn!(&lua, global,
            /// As the sim's (`api::deposits::around`), over the deposits the
            /// engine handed over.
            GetDepositsAroundPoint = |lua, (x, z, radius, kind): (f64, f64, f64, Option<u8>)| {
                let all = lua.app_data_ref::<UiDeposits>().map(|d| d.0.clone()).unwrap_or_default();
                crate::engine::api::deposits::around(lua, &all, x, z, radius, kind.unwrap_or(0))
            })?;
        lua_fn!(&lua, global_raw,
            /// Whether unit `id` has orders in the latest snapshot, nil before
            /// the first (`UserUnit:IsIdle`, units.lua: any unit, selected or
            /// not).
            #[lua(internal)]
            __engine_unit_busy = |lua, id: u32| Ok(lua.app_data_ref::<UiWorld>().and_then(|w| w.latest.is_some().then(|| w.busy().binary_search(&id).is_ok()))))?;
        lua_fn!(&lua, global_raw,
            /// The focus army's idle, finished units (no orders) whose blueprint
            /// is in `category` (`GetIdleEngineers` / `GetIdleFactories`, user_api.rs).
            #[lua(internal)]
            __engine_idle_units = |lua, category: String| {
                let focus = lua.named_registry_value::<Option<i64>>("user.focus_army")?.unwrap_or(-1);
                let units: Vec<(u32, std::sync::Arc<str>)> = match lua.app_data_ref::<UiWorld>() {
                    Some(w) if focus >= 1 => {
                        let busy = w.busy();
                        w.units()
                            .filter(|u| i64::from(u.army) == focus && u.build >= 1.0)
                            .filter(|u| busy.binary_search(&u.id).is_err())
                            .map(|u| (u.id, w.name(u.blueprint)))
                            .collect()
                    }
                    _ => Vec::new(),
                };
                let list = lua.create_table_with_capacity(units.len() * 2, 0)?;
                for (id, bp) in units {
                    list.push(id)?;
                    list.push(&*bp)?;
                }
                let f: LuaFunction = lua.globals().get("__engine_filter_category")?;
                f.call::<Vec<u32>>((list, category))
            })?;
        lua_fn!(&lua, global_raw,
            /// `UISelectionByCategory`'s units (user_api.rs), worked out at once
            /// as moho does, so `GetSelectedUnits()` on the next line sees them:
            /// the focus army's units in the category expression (an observer,
            /// focus -1, gets none, as in the real game: `probe_selcat_focus`), idle / on screen / the one nearest the cursor when
            /// asked, without engineers when `no_engineers` (the console's
            /// `+excludeengineers`), plus the selection when adding. Structures still being
            /// built count; cargo, units inside their factory and upgrades'
            /// unfinished structures don't (as the real game's
            /// `UISelectionByCategory`: `probe_ui_units`, `probe_rf_visual3`). Nil when none,
            /// leaving the selection as it is.
            #[lua(internal)]
            __engine_select_by_category = |lua, (expr, add, in_view, nearest, idle, no_engineers): (String, bool, bool, bool, bool, Option<bool>)| {
                let focus = lua.named_registry_value::<Option<i64>>("user.focus_army")?.unwrap_or(-1);
                // (The world's handles, so no app data is borrowed while
                // the category filter's Lua runs.)
                let world = lua.app_data_ref::<UiWorld>().map(|w| w.clone()).unwrap_or_default();
                let units: Vec<(u32, std::sync::Arc<str>)> = if focus >= 1 {
                    world.units().filter(|u| i64::from(u.army) == focus && !world.unselectable(u)).map(|u| (u.id, world.name(u.blueprint))).collect()
                } else {
                    Vec::new()
                };
                let list = lua.create_table_with_capacity(units.len() * 2, 0)?;
                for (id, bp) in &units {
                    list.push(*id)?;
                    list.push(&**bp)?;
                }
                let f: LuaFunction = lua.globals().get("__engine_filter_category")?;
                let mut ids: Vec<u32> = f.call((&list, expr))?;
                // (`UI_SelectByCategory +excludeengineers`.)
                if no_engineers == Some(true) {
                    let mut engineers: Vec<u32> = f.call((&list, "ENGINEER"))?;
                    engineers.sort_unstable();
                    ids.retain(|id| engineers.binary_search(id).is_err());
                }
                let position = |id: u32| {
                    let e = world.entities();
                    e.binary_search_by_key(&id, |e| e.id).ok().map(|i| world.position(&e[i]))
                };
                if idle {
                    let busy = world.busy();
                    ids.retain(|id| busy.binary_search(id).is_err());
                }
                let scope = lua.app_data_ref::<SelectScope>();
                if in_view && let Some(scope) = scope.as_ref() {
                    ids.retain(|&id| position(id).is_some_and(|p| (scope.in_view)(p)));
                }
                if nearest && let Some(from) = scope.as_ref().and_then(|s| s.from) {
                    let d2 = |id: u32| position(id).map_or(f32::MAX, |p| (p[0] - from[0]).powi(2) + (p[2] - from[2]).powi(2));
                    ids = ids.into_iter().min_by(|a, b| d2(*a).total_cmp(&d2(*b)).then(a.cmp(b))).into_iter().collect();
                }
                drop(scope);
                if add {
                    ids.extend(lua.globals().raw_get::<Option<LuaTable>>("__engine_selection")?.into_iter().flat_map(|t| {
                        t.sequence_values::<LuaTable>().filter_map(|u| u.ok()?.raw_get::<Option<u32>>("_id").ok().flatten()).collect::<Vec<_>>()
                    }));
                }
                ids.sort_unstable();
                ids.dedup();
                Ok(if ids.is_empty() { None } else { Some(ids) })
            })?;
        Ok(Self { lua })
    }

    /// A game's interface starts as moho's user state: `__active_mods` is
    /// the session's sim mods (and UI-only `--mod`s, the engine's own), and
    /// [`Self::init`] runs the game's `/lua/SessionInit.lua`, which adds the
    /// player's UI mods (its `mods.lua` `GetUiMods`: FAF's leaves out
    /// `Hotstats`, LOUD's sorts by name). They hook the scripts loaded
    /// after that (`mods::sync_hooks`). Before [`Self::init`]; the front
    /// end starts with none.
    pub fn activate_session_mods(&self, session: &crate::engine::mods::SessionMods) -> LuaResult<()> {
        use crate::engine::mods;
        let uids: Vec<String> = session.ui.iter().filter(|u| session.all.get(*u).is_some_and(|m| m.ui_only)).cloned().collect();
        let ui = mods::resolve(&session.all, &uids);
        mods::log_active("user", &ui);
        let all: Vec<_> = session.sim.iter().cloned().chain(ui).collect();
        let vfs = self.lua.app_data_ref::<Arc<RwLock<Vfs>>>().map(|v| v.clone()).ok_or_else(|| LuaError::runtime("no VFS"))?;
        let vfs = vfs.read().map_err(|_| LuaError::runtime("VFS poisoned"))?;
        mods::activate(&self.lua, &vfs, &all)?;
        icon_mods::choose(&self.lua, &vfs, session)?;
        self.lua.set_app_data(GameSession);
        Ok(())
    }

    /// Runs `/lua/userInit.lua` (FAF's user-layer init), after loading the
    /// blueprints and categories the interface reads, as moho's user state
    /// has them. A game's interface ([`Self::activate_session_mods`]) runs
    /// the game's `/lua/SessionInit.lua` instead, as moho's session does:
    /// it runs `userInit.lua`, adds the UI mods, then `UserSync.lua`.
    pub fn init(&self) -> LuaResult<()> {
        let started = std::time::Instant::now();
        let (code, session_init) = {
            let vfs = self.lua.app_data_ref::<Arc<RwLock<Vfs>>>().map(|v| v.clone()).ok_or_else(|| LuaError::runtime("no VFS"))?;
            let vfs = vfs.read().map_err(|_| LuaError::runtime("VFS poisoned"))?;
            let session_init = self.lua.app_data_ref::<GameSession>().is_some() && vfs.contains("/lua/SessionInit.lua");
            (crate::engine::mods::script_source(&self.lua, &vfs, "lua/RuleInit.lua").map_err(LuaError::external)?, session_init)
        };
        icon_mods::with_pre_game_data(&self.lua, || crate::engine::lua::execute::exec_lua_string(&self.lua, &String::from_utf8_lossy(&code), "lua/RuleInit.lua"))?;
        api::blueprints::apply_defaults(&self.lua, true)?;
        api::categories::build(&self.lua)?;
        tracing::info!(ms = started.elapsed().as_millis() as u64, "user layer blueprints loaded");
        let doscript: LuaFunction = self.lua.globals().get("doscript")?;
        if session_init {
            doscript.call::<()>("/lua/SessionInit.lua")?;
            self.lua.set_app_data(SessionInitRan);
            self.log_ui_mods()?;
        } else {
            doscript.call::<()>("/lua/userInit.lua")?;
        }
        // The front end (profile creation, the options dialog) fills the
        // profile's options with their defaults, which the game reads
        // unguarded (worldview's selection thresholds); we start without it.
        let import: LuaFunction = self.lua.globals().get("import")?;
        let options: LuaTable = import.call(callbacks::Optionslogic::PATH)?;
        callbacks::Optionslogic::get_current(&options)?;
        self.apply_startup_options()
    }

    /// The profile's options, as moho's start-up `optionslogic.Apply(true)`
    /// sets them: every setter, or on FAF's code only the sound and video
    /// sections' (`GameCode::runs_every_option_setter`; the video ones send
    /// console commands, `render/console.rs`; those that skip themselves at
    /// start are sent from the profile there).
    pub fn apply_startup_options(&self) -> LuaResult<()> {
        use crate::engine::game_code::GameCode;
        let all = self.lua.app_data_ref::<Arc<RwLock<Vfs>>>().and_then(|v| v.read().ok().map(|v| GameCode::detect(&v).runs_every_option_setter())).unwrap_or(false);
        self.lua.globals().raw_set("__engine_apply_all_options", all)?;
        self.lua
            .load(
                r#"
                local logic = import('/lua/options/optionslogic.lua')
                local current = logic.GetCurrent()
                local function apply(item)
                    if item.set and current[item.key] ~= nil then
                        local ok, e = pcall(item.set, item.key, current[item.key], true)
                        if not ok then WARN('option ', item.key, ': ', e) end
                    end
                end
                for name, section in logic.GetOptionsData() do
                    for _, item in section.items or {} do
                        if __engine_apply_all_options or name == 'sound' or name == 'video' then apply(item) end
                    end
                end
                rawset(_G, '__engine_apply_all_options', nil)
                "#,
            )
            .set_name("=[engine startup options]")
            .exec()
    }

    /// The UI-only mods in `__active_mods` once `SessionInit.lua` has run
    /// (the game's choice), logged as the sim's are.
    fn log_ui_mods(&self) -> LuaResult<()> {
        let Some(list) = self.lua.globals().raw_get::<Option<LuaTable>>("__active_mods")? else { return Ok(()) };
        for m in list.sequence_values::<LuaValue>() {
            let LuaValue::Table(m) = m? else { continue };
            if !m.raw_get::<Option<bool>>("ui_only").ok().flatten().unwrap_or(false) {
                continue;
            }
            let text = |k: &str| m.raw_get::<LuaValue>(k).ok().and_then(|v| v.to_string().ok()).unwrap_or_default();
            tracing::info!(vm = "user", uid = %text("uid"), name = %text("name"), version = %text("version"), ui_only = true, "active mod");
        }
        Ok(())
    }

    /// Builds the in-game interface: FAF's own panels, unchanged (stage 1:
    /// the economy bar). The session's sync handling first, unless
    /// `SessionInit.lua` ran it.
    pub fn start_hud(&self) -> LuaResult<()> {
        self.start_hud_with(false)
    }

    /// [`start_hud`](Self::start_hud) for a game whose sim has set
    /// `Sync.CampaignMode` by now (FAF's `ScenarioUtilities.lua` for
    /// missions; co-op and survival maps in their `OnPopulate`). FAF builds
    /// the interface by the flag, so it has to be known first: in
    /// `gamemain.CreateUI` it decides whether the objectives panel is made,
    /// and in `CreateGameInterface` whether the panels start hidden for the
    /// opening animation, which a campaign never runs. Set by the first
    /// `OnSync` afterwards, it left such a game's panels hidden for good.
    pub fn start_hud_with(&self, campaign_mode: bool) -> LuaResult<()> {
        // moho's switch to the game's state: new root frames, so a loading
        // dialog this VM showed goes, with its threads. The interface's clock
        // starts here too: the engine waits on it for the opening animations.
        if std::mem::take(&mut session::state(&self.lua).loading) {
            controls::clear_frames(&self.lua, None)?;
            self.lua.set_named_registry_value("user.time", 0.0)?;
            if let Some(WaitingThreads(threads)) = self.lua.remove_app_data::<WaitingThreads>() {
                self.lua.set_app_data(threads);
            }
        }
        if self.lua.app_data_ref::<SessionInitRan>().is_none() {
            self.lua.globals().get::<LuaFunction>("doscript")?.call::<()>("/lua/UserSync.lua")?;
        }
        self.lua.load(include_str!("hud.lua")).set_name("=[engine hud]").call::<()>(campaign_mode)
    }

    /// Starts the main menu, as moho's front end does: `uimain.SetupUI()`
    /// (skin, layout, cursor), then `uimain.StartFrontEndUI()` (FAF's
    /// `menus/main.lua`).
    pub fn start_front_end(&self) -> LuaResult<()> {
        self.run_front_end(false)
    }

    /// Starts the front end with the startup movies first, as moho does when
    /// the command line names no session (exe 0x8ced67):
    /// `uimain.StartSplashScreen()`. FAF's `splash.lua` goes on to the main
    /// menu with `EngineStartFrontEndUI`.
    pub fn start_splash_screens(&self) -> LuaResult<()> {
        self.run_front_end(true)
    }

    fn run_front_end(&self, splash: bool) -> LuaResult<()> {
        session::state(&self.lua).ui_state = session::UiState::Frontend;
        self.lua.load(include_str!("front_end.lua")).set_name("=[engine front end]").call::<()>(splash)?;
        // (`movie.nologo`: the splash asked for the menu at once.)
        self.take_front_end_request()
    }

    /// `EngineStartFrontEndUI`, if asked: the root frames are cleared, then
    /// the main menu starts.
    fn take_front_end_request(&self) -> LuaResult<()> {
        if std::mem::take(&mut session::state(&self.lua).front_end_request) {
            controls::clear_frames(&self.lua, None)?;
            self.lua.load("import('/lua/ui/uimain.lua').StartFrontEndUI()").set_name("=[engine front end]").exec()?;
        }
        Ok(())
    }

    /// moho's session preload (exe 0x88bf1a..0x88bf41): every sound stops
    /// (the menu's music too), new root frames, then the world provider's
    /// loading dialog, and `WorldIsLoading` is true. The threads the interface
    /// had wait for [`Self::start_hud_with`], which takes the dialog down (an
    /// interface that launched a match never gets there, so they don't run on
    /// over its destroyed controls).
    pub fn start_loading_dialog(&self) -> LuaResult<()> {
        // (Before the frames go: the menu's `OnDestroy` only fades its music.)
        self.lua.globals().get::<LuaFunction>("StopAllSounds")?.call::<()>(())?;
        controls::clear_frames(&self.lua, None)?;
        if let Some(threads) = self.lua.remove_app_data::<Scheduler>() {
            self.lua.set_app_data(WaitingThreads(threads));
        }
        self.lua.set_app_data(Scheduler::default());
        session::state(&self.lua).loading = true;
        self.lua.load(include_str!("loading.lua")).set_name("=[engine loading]").exec()
    }

    /// This interface is showing [`Self::start_loading_dialog`]'s dialog.
    pub fn is_loading(&self) -> bool {
        session::state(&self.lua).loading
    }

    /// A sim beat: the UI's clock moves to `tick`, its economy view is
    /// `economy` (for the focus army), then FAF's beat functions run
    /// (`gamemain.OnBeat`, which updates the economy bar and other panels).
    pub fn beat(&self, tick: u64, economy: &[crate::engine::snapshot::ArmyEconomy]) -> LuaResult<()> {
        let g = self.lua.globals();
        session::state(&self.lua).tick = tick;
        let focus: i64 = self.lua.named_registry_value("user.focus_army")?;
        let shown = if focus >= 1 { focus as u32 } else { 1 };
        // Each army's synced overflow flag, for `GetResourceSharing` (which
        // reads the focus army's when called).
        let sharing = match g.raw_get::<Option<LuaTable>>("__engine_resource_sharing")? {
            Some(t) => t,
            None => {
                let t = self.lua.create_table_with_capacity(economy.len(), 0)?;
                g.raw_set("__engine_resource_sharing", &t)?;
                t
            }
        };
        for e in economy {
            sharing.raw_set(e.army, e.resource_sharing)?;
        }
        if let Some(e) = economy.iter().find(|e| e.army == shown) {
            g.raw_set("__engine_economy", self.economy_table(e)?)?;
        }
        let import: LuaFunction = g.get("import")?;
        let gamemain: LuaTable = import.call(callbacks::Gamemain::PATH)?;
        callbacks::Gamemain::on_beat(&gamemain)?;
        let damaged = self.lua.app_data_mut::<DamagedUnits>().map(|mut d| std::mem::take(&mut d.0)).unwrap_or_default();
        if !damaged.is_empty()
            && let Some(on_damaged) = gamemain.get::<Option<LuaFunction>>(callbacks::Gamemain::ON_FOCUS_ARMY_UNIT_DAMAGED)? {
            let get_unit: LuaFunction = g.get("GetUnitById")?;
            for id in damaged {
                let unit: LuaValue = get_unit.call(id.to_string())?;
                if let LuaValue::Table(unit) = unit {
                    callbacks::Gamemain::call_on_focus_army_unit_damaged(&on_damaged, crate::lua_api::Obj::new(unit))?;
                }
            }
        }
        Ok(())
    }

    /// The session's scenario (`SessionGetScenarioInfo`).
    pub fn set_scenario(&self, info: &crate::engine::sync::SyncValue) -> LuaResult<()> {
        self.lua.globals().raw_set("__engine_session", info.to_lua(&self.lua)?)
    }

    /// The session's armies (`GetArmiesTable`, `GetSessionClients`).
    pub fn set_armies(&self, armies: &[crate::engine::snapshot::ArmyInfo]) -> LuaResult<()> {
        let list = self.lua.create_table()?;
        // Each human army's player is a command source, in army order
        // (1-based here, as FAF's chat matches them against clients').
        let mut source = 0;
        for a in armies {
            let t = self.lua.create_table()?;
            let sources = self.lua.create_table()?;
            if a.human {
                source += 1;
                sources.raw_set(1, source)?;
            }
            t.raw_set("authorizedCommandSources", sources)?;
            t.raw_set("name", a.name.as_str())?;
            t.raw_set("nickname", a.nickname.as_str())?;
            t.raw_set("faction", a.faction as i64 - 1)?;
            t.raw_set("human", a.human)?;
            t.raw_set("civilian", a.civilian)?;
            t.raw_set("outOfGame", false)?;
            t.raw_set("showScore", !a.civilian)?;
            // Until the sim's colours arrive (`set_army_display`).
            let color = format!("{:08x}", crate::engine::api::colors::fallback_army_color(a.index));
            t.raw_set("color", color.as_str())?;
            t.raw_set("iconColor", color.as_str())?;
            t.raw_set("armyIndex", a.index)?;
            list.raw_set(a.index, t)?;
        }
        self.lua.globals().raw_set("__engine_armies", list)
    }

    /// How the sim shows each army: `GetArmiesTable`'s `iconColor` (army
    /// colour) and `color` (player colour; moho's user army keeps them in
    /// that order after the sim's, docs/research/verifying-against-the-binary.md) and
    /// `showScore`.
    /// The interface's `TeamColorMode` state: its version, and the army
    /// colours to draw instead of the session's while the mode is on.
    pub fn team_colors(&self) -> (u64, Option<Vec<u32>>) {
        team_color::current(&self.lua)
    }

    pub fn set_army_display(&self, armies: &[crate::engine::snapshot::ArmyDisplay]) -> LuaResult<()> {
        let Some(list) = self.lua.globals().raw_get::<Option<LuaTable>>("__engine_armies")? else { return Ok(()) };
        for d in armies {
            if let Some(t) = list.raw_get::<Option<LuaTable>>(d.army)? {
                t.raw_set("color", format!("{:08x}", d.player_color))?;
                t.raw_set("iconColor", format!("{:08x}", d.color))?;
                t.raw_set("showScore", d.show_score)?;
            }
        }
        Ok(())
    }

    /// Units' names given by the sim (`SetCustomName`), replacing the last
    /// set: `__engine_custom_names[id]`, read by `UserUnit:GetCustomName`.
    pub fn set_custom_names(&self, names: &[(u32, String)]) -> LuaResult<()> {
        let t = self.lua.create_table_with_capacity(0, names.len())?;
        for (id, name) in names {
            t.raw_set(*id, name.as_str())?;
        }
        self.lua.globals().raw_set("__engine_custom_names", t)
    }

    /// The sim's explicit one-way alliances (`IsAlly` / `IsEnemy` /
    /// `IsNeutral`; unset pairs are enemies, an army is its own ally).
    pub fn set_alliances(&self, alliances: &[(u32, u32, crate::engine::sim::army::Alliance)]) -> LuaResult<()> {
        use crate::engine::sim::army::Alliance;
        let all = self.lua.create_table()?;
        for &(from, to, a) in alliances {
            let row = match all.raw_get::<Option<LuaTable>>(from)? {
                Some(r) => r,
                None => {
                    let r = self.lua.create_table()?;
                    all.raw_set(from, r.clone())?;
                    r
                }
            };
            row.raw_set(to, match a {
                Alliance::Ally => "Ally",
                Alliance::Neutral => "Neutral",
                Alliance::Enemy => "Enemy",
            })?;
        }
        self.lua.globals().raw_set("__engine_alliances", all)
    }

    /// The local commands the sim has run as of the snapshot the next
    /// [`Self::update_units`] data comes from (`Snapshot::local_acked`):
    /// orders predicted at issue give way to the sim's queue by it.
    /// [`Self::set_world`] sets it too.
    pub fn set_orders_acked(&self, acked: u64) {
        self.lua.set_app_data(OrdersAcked(acked));
    }

    /// The latest data of units the interface knows (selected ones). True
    /// when what a unit may build changed (its build restrictions arrived or
    /// changed, or an upgrade was queued or done): moho then re-runs the
    /// selection callbacks so the construction panel's tabs follow.
    pub fn update_units(&self, units: &[UnitInfo]) -> LuaResult<bool> {
        let data: LuaTable = self.lua.globals().raw_get("__engine_unit_data")?;
        let mut command_data_changed = false;
        let mut rally_changed = false;
        // (Taken out while Lua runs below; an error loses it, which only
        // means the next beat writes everything.)
        let mut written = self.lua.remove_app_data::<WrittenDetails>().unwrap_or_default();
        // The fields every selected unit writes each beat, as Lua strings
        // made once (a `&str` key is made into one per write).
        let key = |k: &str| self.lua.create_string(k);
        let (k_focus, k_fuel, k_fire_state, k_script_bits, k_paused, k_overcharge_paused, k_creator, k_auto_mode, k_auto_surface, k_submerged, k_stunned, k_guarding) = (key("focus")?, key("fuel")?, key("fireState")?, key("scriptBits")?, key("paused")?, key("overchargePaused")?, key("creator")?, key("autoMode")?, key("autoSurface")?, key("submerged")?, key("stunned")?, key("guarding")?);
        let acked = self.lua.app_data_ref::<OrdersAcked>().map_or(0, |a| a.0);
        // (Moved out and back, as no Lua runs in between: no allocation.)
        let mut predicted = self.lua.app_data_mut::<PredictedOrders>().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
        let mut awaiting = self.lua.remove_app_data::<AwaitingDetails>();
        for u in units {
            let (t, fresh) = write_unit_basics(&self.lua, &data, u)?;
            if let Some(d) = &u.detail {
                if let Some(a) = awaiting.as_mut().filter(|a| a.ids.binary_search(&u.id).is_ok()) {
                    a.seen.insert(u.id);
                }
                // What this table already holds (nothing if it was just made).
                let p = if fresh { None } else { written.0.get(&u.id) };
                let changed = |part: &dyn Fn(&crate::engine::snapshot::UnitDetail) -> bool| p.is_none_or(|p| !part(p));
                // Orders predicted at issue (`command_issued`) the sim has
                // run by now (or refused): its queue tells.
                let settled = predicted.settle(u.id, acked);
                if changed(&|p| p.commands == d.commands) || settled {
                    // Those still on their way after it; its queued
                    // upgrades: what it may build includes theirs.
                    let queue = if predicted.has(u.id) { std::borrow::Cow::Owned(predicted.queue(u.id, &d.commands)) } else { std::borrow::Cow::Borrowed(&d.commands[..]) };
                    command_data_changed |= write_queue(&self.lua, &t, &queue)?;
                }
                // A factory's command queue (its rally orders): what moho's
                // `UserUnit:GetCommandQueue` gives for a FACTORY (units.lua),
                // FAF's `rallypoint.lua` flagging its last order.
                if changed(&|p| p.factory_commands == d.factory_commands) {
                    let had = t.raw_get::<Option<LuaTable>>("factoryQueue")?.map_or(0, |q| q.raw_len());
                    if had > 0 || !d.factory_commands.is_empty() {
                        rally_changed = true;
                    }
                    let q = self.lua.create_table_with_capacity(d.factory_commands.len(), 0)?;
                    for (i, (kind, at)) in d.factory_commands.iter().enumerate() {
                        let c = self.lua.create_table_with_capacity(0, 5)?;
                        let name = crate::engine::sim::command::CommandKind::from_u8(*kind).map_or("None".to_string(), |k| format!("{k:?}"));
                        c.raw_set("type", name)?;
                        c.raw_set("ID", i + 1)?;
                        c.raw_set("x", at[0])?;
                        c.raw_set("y", at[1])?;
                        c.raw_set("z", at[2])?;
                        q.raw_set(i + 1, c)?;
                    }
                    t.raw_set("factoryQueue", q)?;
                }
                t.raw_set(&k_focus, d.focus)?;
                t.raw_set(&k_fuel, d.fuel)?;
                t.raw_set(&k_fire_state, d.fire_state)?;
                t.raw_set(&k_script_bits, d.script_bits)?;
                t.raw_set(&k_paused, d.paused)?;
                t.raw_set(&k_overcharge_paused, d.overcharge_paused)?;
                if changed(&|p| p.missiles == d.missiles) {
                    t.raw_set("missiles", d.missiles.to_vec())?;
                }
                t.raw_set(&k_creator, d.creator)?;
                t.raw_set(&k_auto_mode, d.auto_mode)?;
                t.raw_set(&k_auto_surface, d.auto_surface)?;
                t.raw_set(&k_submerged, d.submerged)?;
                if changed(&|p| p.cargo == d.cargo) {
                    // The construction panel's lower row lists a selected
                    // transport's cargo (`GetAttachedUnitsList`), built on
                    // the selection callback: a unit boarding or leaving
                    // refreshes it, as one does in the real game.
                    command_data_changed |= p.is_some();
                    t.raw_set("cargo", d.cargo.clone())?;
                }
                if changed(&|p| p.assisters == d.assisters) {
                    t.raw_set("assisters", d.assisters.clone())?;
                }
                t.raw_set(&k_stunned, d.stunned)?;
                t.raw_set(&k_guarding, d.guarding)?;
                // Unit statistics (veterancy level / experience, mass
                // reclaimed, ...): FAF's `UserUnit:GetStat(name, default)`.
                if changed(&|p| p.stats == d.stats) {
                    let s = self.lua.create_table_with_capacity(0, d.stats.len())?;
                    for (k, v) in &d.stats {
                        s.raw_set(k.as_str(), *v)?;
                    }
                    t.raw_set("stats", s)?;
                }
                if changed(&|p| p.restricted == d.restricted) {
                    let old: Option<Vec<String>> = t.raw_get("restricted")?;
                    if old.as_ref() != Some(&d.restricted) {
                        command_data_changed = true;
                        t.raw_set("restricted", d.restricted.clone())?;
                    }
                }
                // Caps a script changed: the orders panel offers these, not
                // the blueprint's.
                if changed(&|p| p.caps == d.caps) {
                    let old = t.raw_get::<Option<u32>>("commandCaps")?.zip(t.raw_get::<Option<u32>>("toggleCaps")?);
                    if old != d.caps {
                        command_data_changed = true;
                        t.raw_set("commandCaps", d.caps.map(|c| c.0))?;
                        t.raw_set("toggleCaps", d.caps.map(|c| c.1))?;
                    }
                }
                written.0.insert(u.id, d.clone());
            }
        }
        self.lua.set_app_data(written);
        // Still waiting, or every detail came and changed what the
        // selection may do: [`Self::refresh_selection`] announces it anew.
        if let Some(a) = awaiting.filter(|a| a.seen.len() < a.ids.len() || command_data_changed) {
            self.lua.set_app_data(a);
        }
        self.lua.set_app_data(predicted);
        // A selected factory's rally orders arrived (details come a snapshot
        // after the selection; moho has them at once) or moved: FAF shows
        // rally flags from the selection callback, so run that part again.
        if rally_changed {
            let refresh = self.lua.load("import('/lua/ui/game/rallypoint.lua').OnSelectionChanged(GetSelectedUnits() or {})").set_name("=[engine rally refresh]");
            if let Err(e) = refresh.exec() {
                tracing::warn!("UI rally points: {e}");
            }
        }
        self.check_queue()?;
        Ok(command_data_changed)
    }

    /// Tells the interface when the shown build queue changed (FAF's
    /// `OnQueueChanged`): after new unit data, and after the player's orders
    /// of a frame have all been told ([`Self::command_issued`]).
    pub fn check_queue(&self) -> LuaResult<()> {
        if let Some(f) = self.lua.globals().raw_get::<Option<LuaFunction>>("__engine_check_queue")?
            && let Err(e) = f.call::<()>(()) {
            tracing::warn!("UI OnQueueChanged: {e}");
        }
        Ok(())
    }

    /// Something just done to `units`' queues shows in them at once
    /// ([`predicted`]; `sent`: `OrderSender::sent` by then). True when what
    /// one may build changed (an upgrade queued), as [`Self::update_units`].
    fn predict(&self, units: &[u32], change: &predicted::Change, sent: u64) -> LuaResult<bool> {
        use crate::engine::sim::command::CommandKind as K;
        let shown = |k: u8| matches!(K::from_u8(k), Some(K::BuildMobile | K::BuildFactory | K::Upgrade | K::Script));
        let fresh: LuaFunction = self.lua.globals().raw_get("__engine_unit_fresh")?;
        if self.lua.app_data_ref::<PredictedOrders>().is_none() {
            self.lua.set_app_data(PredictedOrders::default());
        }
        let mut upgrades_changed = false;
        for &u in units {
            // Orders the panels don't show matter only where they replace
            // some that they do (a big army's moves cost next to nothing).
            if let predicted::Change::Order { order, .. } = change
                && !shown(order.0)
            {
                let queued = self.lua.app_data_ref::<WrittenDetails>().is_some_and(|w| w.0.get(&u).is_some_and(|d| d.commands.iter().any(|c| shown(c.0))));
                if !queued && !self.lua.app_data_ref::<PredictedOrders>().is_some_and(|p| p.has(u)) {
                    continue;
                }
                // A structure's ground move is a rally order: it leaves the
                // builds alone (`player_input`).
                let rally = matches!(K::from_u8(order.0), Some(K::Move | K::FormMove | K::AggressiveMove | K::FormAggressiveMove | K::Patrol));
                if rally && self.is_structure(u) {
                    continue;
                }
            }
            let Some(t) = fresh.call::<Option<LuaTable>>(u)? else { continue };
            let mut change = change.clone();
            // (An order with no place of its own is at its unit.)
            if let predicted::Change::Order { order, .. } = &mut change
                && order.3 == [0.0; 3]
            {
                order.3 = [t.raw_get("x")?, t.raw_get("y")?, t.raw_get("z")?];
            }
            let queue = {
                let mut p = self.lua.app_data_mut::<PredictedOrders>().expect("just set");
                p.add(u, change, sent);
                let written = self.lua.app_data_ref::<WrittenDetails>();
                p.queue(u, written.as_ref().and_then(|w| w.0.get(&u)).map_or(&[], |d| d.commands.as_slice()))
            };
            upgrades_changed |= write_queue(&self.lua, &t, &queue)?;
        }
        Ok(upgrades_changed)
    }

    fn is_structure(&self, unit: u32) -> bool {
        self.lua.app_data_ref::<UiWorld>().is_some_and(|w| {
            let entities = w.entities();
            entities.binary_search_by_key(&unit, |e| e.id).is_ok_and(|i| entities[i].kind == crate::engine::snapshot::ViewKind::Structure)
        })
    }

    /// An order to `units`, sent as `sent`, was cancelled before the sim had
    /// it: it leaves their queues.
    pub fn order_withdrawn(&self, units: &[u32], sent: u64) -> LuaResult<()> {
        let fresh: LuaFunction = self.lua.globals().raw_get("__engine_unit_fresh")?;
        for &u in units {
            let queue = {
                let Some(mut p) = self.lua.app_data_mut::<PredictedOrders>().filter(|p| p.has(u)) else { continue };
                p.withdraw(u, sent);
                let written = self.lua.app_data_ref::<WrittenDetails>();
                p.queue(u, written.as_ref().and_then(|w| w.0.get(&u)).map_or(&[], |d| d.commands.as_slice()))
            };
            if let Some(t) = fresh.call::<Option<LuaTable>>(u)? {
                write_queue(&self.lua, &t, &queue)?;
            }
        }
        self.check_queue()
    }

    /// The construction panel's edit of `units`' build queues, sent
    /// (`Toggle::BuildCount`; `sent` as [`Self::command_issued`]'s).
    pub fn build_count_changed(&self, units: &[u32], index: u16, delta: i32, sent: u64) -> LuaResult<bool> {
        self.predict(units, &predicted::Change::Count { index: usize::from(index), delta }, sent)
    }

    /// The unit whose build queue the construction panel shows
    /// (`SetCurrentFactoryForQueueDisplay`), if any. A mobile factory's is
    /// its external factory, which isn't selected: the engine sends its
    /// queue too ([`crate::engine::snapshot::DebugRequest::queue_factory`]).
    pub fn queue_factory(&self) -> Option<u32> {
        self.lua.globals().raw_get::<Option<u32>>("__engine_queue_factory").ok().flatten()
    }

    /// The world for this beat ([`UiWorld`]): what `GetUnitById`, the
    /// selection queries and held units' data are made from when Lua asks
    /// (moho answers `GetUnitById` for any unit the player knows). Held
    /// units' basics are written again on their next read.
    pub fn set_world(&self, world: UiWorld) {
        self.set_orders_acked(world.latest.as_ref().map_or(0, |s| s.local_acked));
        // The focus army's units that lost health since the last beat: the
        // next beat tells `gamemain.OnFocusArmyUnitDamaged` (FAF's battle
        // music counts them).
        let focus = self.lua.named_registry_value::<Option<i64>>("user.focus_army").ok().flatten().unwrap_or(-1);
        if focus >= 1
            && let Some(old) = self.lua.app_data_ref::<UiWorld>() {
            let mut damaged = self.lua.app_data_mut::<DamagedUnits>();
            // Both lists are in id order: one walk pairs them up.
            let mut before = old.units().peekable();
            for u in world.units().filter(|u| i64::from(u.army) == focus) {
                while before.next_if(|o| o.id < u.id).is_some() {}
                let hurt = before.peek().is_some_and(|o| o.id == u.id && u.health < o.health);
                if let (true, Some(d)) = (hurt, damaged.as_mut())
                    && d.0.len() < MAX_DAMAGE_NOTICES {
                    d.0.push(u.id);
                }
            }
        }
        self.lua.set_app_data(world);
        if let Err(e) = self.settle_undetailed() {
            tracing::warn!("UI unit queues: {e}");
        }
        let beat = match self.lua.app_data_mut::<HeldUnits>() {
            Some(mut h) => {
                h.beat += 1;
                h.beat
            }
            None => return,
        };
        if let Ok(f) = self.lua.globals().raw_get::<LuaFunction>("__engine_units_beat")
            && let Err(e) = f.call::<()>(beat) {
            tracing::warn!("UI units beat: {e}");
        }
    }

    /// Units with predicted orders the snapshot has no details of (not
    /// selected any more, or the player bot's other seats'): those the sim
    /// has run leave their queues here, as nothing else will bring them up
    /// to date ([`Self::update_units`] does the rest).
    fn settle_undetailed(&self) -> LuaResult<()> {
        let Some(mut predicted) = self.lua.app_data_mut::<PredictedOrders>().filter(|p| !p.is_empty()) else { return Ok(()) };
        let acked = self.lua.app_data_ref::<OrdersAcked>().map_or(0, |a| a.0);
        let detailed: std::collections::BTreeSet<u32> = self.lua.app_data_ref::<UiWorld>().map(|w| w.details().iter().map(|d| d.id).collect()).unwrap_or_default();
        let data: LuaTable = self.lua.globals().raw_get("__engine_unit_data")?;
        let written = self.lua.app_data_ref::<WrittenDetails>();
        for u in predicted.units() {
            if detailed.contains(&u) || !predicted.settle(u, acked) {
                continue;
            }
            if let Some(t) = data.raw_get::<Option<LuaTable>>(u)? {
                let sim = written.as_ref().and_then(|w| w.0.get(&u)).map_or(&[][..], |d| d.commands.as_slice());
                write_queue(&self.lua, &t, &predicted.queue(u, sim))?;
            }
        }
        Ok(())
    }

    /// The active build template's structures (blueprint, x / z offset from
    /// the cursor), if one is set (`SetActiveBuildTemplate`).
    pub fn build_template(&self) -> LuaResult<Option<Vec<(String, f32, f32)>>> {
        Ok(build_template::structures(&self.lua))
    }

    /// How this client takes part: watching a recording (`SessionIsReplay`),
    /// and having no army of its own (`IsObserver`).
    pub fn set_session_flags(&self, replay: bool, observer: bool) -> LuaResult<()> {
        let g = self.lua.globals();
        g.raw_set("__engine_replay", replay)?;
        g.raw_set("__engine_observer", observer)
    }

    /// The interface's ground decals when they changed since the last call
    /// (`None`: unchanged): map decals, corner-placed, on the water's surface
    /// where the ground is under it (the cursor's point is there too).
    pub fn user_decals(&self) -> LuaResult<Option<Vec<crate::engine::assets::scmap::Decal>>> {
        let Some(decals) = decals::take_changed(&self.lua) else { return Ok(None) };
        let mut out = Vec::new();
        for d in decals {
            let Some(tex) = d.texture else { continue };
            let ([x, y, z], [sx, sy, sz]) = (d.position, d.scale);
            out.push(crate::engine::assets::scmap::Decal {
                kind: crate::engine::assets::scmap::decal_kind::WATER_ALBEDO,
                textures: vec![tex.to_lowercase()],
                scale: [sx, sy, sz],
                position: [x - sx / 2.0, y, z - sz / 2.0],
                rotation: [0.0; 3],
                cutoff: 0.0,
                cutoff_min: 0.0,
                army: -1,
            });
        }
        Ok(Some(out))
    }

    /// The map's resource deposits (`GetDepositsAroundPoint`).
    /// The build ghosts the interface asked about since the last call
    /// (`__engine_placement`: blueprint, spot as asked), if any: the
    /// renderer has the sim check them, in place of the last ones.
    /// `army`'s (the focus army that asked; -1 an observer).
    pub fn take_ghost_checks(&self, army: i64) -> Vec<(String, [f32; 3])> {
        self.lua.app_data_mut::<GhostChecks>().and_then(|mut c| c.0.get_mut(&army).map(|c| std::mem::take(&mut c.asked))).unwrap_or_default()
    }

    /// The sim's answers to `army`'s build ghosts last taken
    /// ([`Self::take_ghost_checks`]): blueprint, spot as asked, allowed.
    pub fn set_ghost_answers(&self, army: i64, answers: Vec<(String, [f32; 3], bool)>) {
        if let Some(mut c) = self.lua.app_data_mut::<GhostChecks>() {
            c.0.entry(army).or_default().answers = answers;
        }
    }

    /// `--player-bot-seats all`: `__engine_sightings` reads each seat
    /// army's own view ([`Self::set_seat_sightings`]) from now on, never the
    /// interface's (an observer's) world.
    pub fn enable_seat_sightings(&self) {
        self.lua.set_app_data(SeatSightings::default());
    }

    /// `army`'s latest view of the other armies' units, from the sim.
    pub fn set_seat_sightings(&self, army: u32, seen: Arc<Vec<crate::engine::snapshot::SeatSighting>>) {
        if let Some(mut s) = self.lua.app_data_mut::<SeatSightings>() {
            s.0.insert(army, seen);
        }
    }

    /// `--player-bot-seats all`: the interface acts as `army` (-1: back to
    /// the observer) for one seat's step: the focus and own army, so
    /// `GetFocusArmy`, the selection, `GetArmyAvatars`, the ghost checks
    /// and `__engine_sightings` are that army's, and `GetEconomyTotals`
    /// its economy (from `economy`). Nothing of FAF's interface is told
    /// (no focus-change callbacks): only the seat's own script runs
    /// meanwhile.
    pub fn act_as(&self, army: i64, economy: &[crate::engine::snapshot::ArmyEconomy]) -> LuaResult<()> {
        self.set_focus_army(army)?;
        let shown = if army >= 1 { army as u32 } else { 1 };
        if let Some(e) = economy.iter().find(|e| e.army == shown) {
            self.lua.globals().raw_set("__engine_economy", self.economy_table(e)?)?;
        }
        Ok(())
    }

    /// `GetEconomyTotals`' table for one army's economy.
    fn economy_table(&self, e: &crate::engine::snapshot::ArmyEconomy) -> LuaResult<LuaTable> {
        let t = self.lua.create_table()?;
        // To four decimals: the sim's fixed-point numbers are a hair off
        // the decimals moho's floats hold (a commander's 0.1 mass a tick
        // is 0.100006), and FAF compares them with exact thresholds: its
        // economy panel warns of overflow when income x 10 x 100 is over
        // 100, which the real game's lone commander at full storage
        // doesn't reach (`probe_ui_blend`: no yellow bar at 650 / 650, +1).
        let clean = |v: f32| (f64::from(v) * 1e4).round() / 1e4;
        for (key, i) in [("stored", 0), ("maxStorage", 1), ("income", 2), ("lastUseRequested", 3), ("lastUseActual", 4)] {
            let v = self.lua.create_table()?;
            v.raw_set("MASS", clean(e.mass[i]))?;
            v.raw_set("ENERGY", clean(e.energy[i]))?;
            t.raw_set(key, v)?;
        }
        // Reclaim: FAF's panel shows the running total and its rate,
        // and takes the previous beat's rate back out of the income
        // ("generated" income): moho's income, like the sim's, includes
        // what was reclaimed, a tick late.
        let reclaimed = self.lua.create_table()?;
        reclaimed.raw_set("MASS", clean(e.mass[5]))?;
        reclaimed.raw_set("ENERGY", clean(e.energy[5]))?;
        t.raw_set("reclaimed", reclaimed)?;
        Ok(t)
    }

    pub fn set_deposits(&self, deposits: Arc<Vec<(u8, f64, f64, f64)>>) {
        self.lua.set_app_data(UiDeposits(deposits));
    }

    /// The order waypoint under the mouse this frame (`GetHighlightCommand`):
    /// where, its `commandType` number, its command id and a build's
    /// blueprint.
    pub fn set_highlight_command(&self, command: Option<([f32; 3], u8, u32, Option<String>)>) -> LuaResult<()> {
        let value = match command {
            Some((at, kind, id, blueprint)) => {
                let t = self.lua.create_table_with_capacity(0, 6)?;
                t.raw_set("x", at[0])?;
                t.raw_set("y", at[1])?;
                t.raw_set("z", at[2])?;
                t.raw_set("commandType", kind)?;
                t.raw_set("commandId", id)?;
                t.raw_set("blueprintId", blueprint)?;
                LuaValue::Table(t)
            }
            None => LuaNil,
        };
        self.lua.globals().raw_set("__engine_highlight_command", value)
    }

    /// The unit under the mouse this frame (`GetRolloverInfo`), if any.
    pub fn set_rollover(&self, unit: Option<u32>) -> LuaResult<()> {
        self.lua.globals().raw_set("__engine_rollover", unit)
    }

    /// Is interface point (x, y) over a control other than a world view?
    pub fn over_interface(&self, x: f32, y: f32) -> LuaResult<bool> {
        controls::over_interface(&self.lua, x, y)
    }


    /// The renderer's view for this frame's `UISelectionByCategory` calls.
    pub fn set_select_scope(&self, scope: SelectScope) {
        self.lua.set_app_data(scope);
    }

    /// Units the interface holds data for (selected, or looked up), sorted.
    pub fn known_units(&self) -> Vec<u32> {
        self.lua.app_data_ref::<HeldUnits>().map_or_else(Vec::new, |h| h.ids.iter().copied().collect())
    }

    /// The beat's refresh of units the interface holds beyond `selection`
    /// (sorted), from this beat's world ([`Self::set_world`]): the ones no
    /// longer interface units (see
    /// [`crate::engine::snapshot::EntityView::is_interface_unit`]:
    /// destroyed, killed and dying, out of sight) are dropped, so
    /// `UserUnit:IsDead()` is true for them; those the snapshot has details
    /// for (the construction panel's factory) are updated now; the rest's
    /// basics when Lua next reads them.
    pub fn refresh_held_units(&self, selection: &[u32]) -> LuaResult<()> {
        let world = self.lua.app_data_ref::<UiWorld>().map(|w| w.clone()).unwrap_or_default();
        let (mut gone, mut detailed) = (Vec::new(), Vec::new());
        if let Some(held) = self.lua.app_data_ref::<HeldUnits>() {
            // Both in id order: one walk over the held and the snapshot.
            let entities = world.entities();
            let mut j = 0;
            for &id in held.ids.iter().filter(|id| selection.binary_search(id).is_err()) {
                while j < entities.len() && entities[j].id < id {
                    j += 1;
                }
                if !entities.get(j).is_some_and(|e| e.id == id && e.is_interface_unit()) {
                    gone.push(id);
                }
            }
            detailed.extend(world.details().iter().map(|d| d.id).filter(|id| held.ids.contains(id) && selection.binary_search(id).is_err()));
            detailed.sort_unstable();
            detailed.dedup();
        }
        self.update_units(&world.interface_units(&detailed))?;
        self.remove_units(&gone)
    }

    pub fn remove_units(&self, ids: &[u32]) -> LuaResult<()> {
        let data: LuaTable = self.lua.globals().raw_get("__engine_unit_data")?;
        let mut written = self.lua.app_data_mut::<WrittenDetails>();
        let mut held = self.lua.app_data_mut::<HeldUnits>();
        for &id in ids {
            data.raw_set(id, LuaNil)?;
            if let Some(w) = written.as_mut() {
                w.0.remove(&id);
            }
            if let Some(h) = held.as_mut() {
                h.ids.remove(&id);
            }
        }
        drop((written, held));

        if let Some(mut p) = self.lua.app_data_mut::<PredictedOrders>() {
            for id in ids {
                p.remove(*id);
            }
        }
        Ok(())
    }

    /// The player's selection changed to `ids` (sorted): FAF's
    /// `gamemain.OnSelectionChanged(old, new, added, removed)` runs, and
    /// `GetSelectedUnits` returns them.
    pub fn set_selection(&self, ids: &[u32]) -> LuaResult<()> {
        self.selection_changed(ids)
    }

    /// Selected units were lost (killed, gone): the selection becomes `ids`
    /// (sorted, a subset of it) for `GetSelectedUnits` and the selection's
    /// orders, without running `OnSelectionChanged` yet (the engine paces
    /// it; the next [`Self::set_selection`] reports them removed).
    pub fn trim_selection(&self, ids: &[u32]) -> LuaResult<()> {
        let g = self.lua.globals();
        let Some(current) = g.raw_get::<Option<LuaTable>>("__engine_selection")? else { return Ok(()) };
        let kept = self.lua.create_table_with_capacity(ids.len(), 0)?;
        for u in current.sequence_values::<LuaTable>() {
            let u = u?;
            if u.raw_get::<Option<u32>>("_id")?.is_some_and(|id| ids.binary_search(&id).is_ok()) {
                kept.raw_push(u)?;
            }
        }
        g.raw_set("__engine_selection", if kept.raw_len() == 0 { LuaValue::Nil } else { LuaValue::Table(kept) })
    }

    /// The selection's command data changed (see [`Self::update_units`]):
    /// `OnSelectionChanged(sel, sel, {}, {})`, which FAF reads as the same
    /// selection refreshed. Unless the selection was announced before its
    /// units' details came and these are the first ([`AwaitingDetails`]):
    /// then it is announced again as new, `OnSelectionChanged(old, sel, {},
    /// {})`, nothing added or removed (no second selection sound).
    pub fn refresh_selection(&self) -> LuaResult<()> {
        let ids: Vec<u32> = self.lua.named_registry_value::<Option<Vec<u32>>>("user.selection")?.unwrap_or_default();
        if ids.is_empty() {
            return Ok(());
        }
        let first = self.lua.remove_app_data::<AwaitingDetails>();
        match first {
            Some(a) if a.ids == ids && a.seen.len() == a.ids.len() => self.announce_selection(&ids, Some(&a.old)),
            Some(a) => {
                self.lua.set_app_data(a);
                self.announce_selection(&ids, None)
            }
            None => self.announce_selection(&ids, None),
        }
    }

    fn selection_changed(&self, ids: &[u32]) -> LuaResult<()> {
        // The player's selection is newer than any the interface asked for
        // and the engine hasn't taken: that request is dropped (#279: it
        // replaced a click's selection a frame later). One made by
        // `OnSelectionChanged` below stands.
        self.lua.globals().raw_set("__engine_select_request", LuaNil)?;
        let old: Vec<u32> = self.lua.named_registry_value::<Option<Vec<u32>>>("user.selection")?.unwrap_or_default();
        // The interface may have selected since (`SelectUnits` is
        // synchronous): then the same ids are still a change for it.
        let current: Vec<u32> = self.lua.globals().raw_get::<Option<LuaTable>>("__engine_selection")?.map_or_else(Vec::new, |t| t.sequence_values::<LuaTable>().filter_map(|u| u.ok()?.raw_get::<Option<u32>>("_id").ok().flatten()).collect());
        if old == ids && current == ids {
            return Ok(());
        }
        self.lua.remove_app_data::<AwaitingDetails>();
        if !ids.is_empty() {
            self.lua.set_app_data(AwaitingDetails { old: old.clone(), ids: ids.to_vec(), seen: Default::default() });
        }
        self.announce_selection(ids, None)
    }

    /// `OnSelectionChanged` for the selection becoming `ids`: from the
    /// selection as it was, or (`again_from`) announced anew from the one
    /// it replaced, with nothing added or removed.
    fn announce_selection(&self, ids: &[u32], again_from: Option<&[u32]>) -> LuaResult<()> {
        let unit: LuaFunction = self.lua.globals().get("__engine_unit")?;
        let old: Vec<u32> = match again_from {
            Some(old) => old.to_vec(),
            None => self.lua.named_registry_value::<Option<Vec<u32>>>("user.selection")?.unwrap_or_default(),
        };
        let list = |ids: &mut dyn Iterator<Item = u32>| -> LuaResult<LuaTable> {
            let t = self.lua.create_table()?;
            for (i, id) in ids.enumerate() {
                t.raw_set(i + 1, unit.call::<LuaTable>(id)?)?;
            }
            Ok(t)
        };
        let new_t = list(&mut ids.iter().copied())?;
        let old_t = list(&mut old.iter().copied())?;
        let added = list(&mut ids.iter().copied().filter(|i| again_from.is_none() && old.binary_search(i).is_err()))?;
        let removed = list(&mut old.iter().copied().filter(|i| again_from.is_none() && ids.binary_search(i).is_err()))?;
        self.lua.set_named_registry_value("user.selection", ids.to_vec())?;
        self.lua.globals().raw_set("__engine_selection", if ids.is_empty() { LuaValue::Nil } else { LuaValue::Table(new_t.clone()) })?;
        let import: LuaFunction = self.lua.globals().get("import")?;
        let gamemain: LuaTable = import.call(callbacks::Gamemain::PATH)?;
        use crate::lua_api::shapes::List as L;
        callbacks::Gamemain::on_selection_changed(&gamemain, L::new(old_t), L::new(new_t), L::new(added), L::new(removed))?;
        Ok(())
    }

    /// Order feedback and world meshes (rally flags) to draw this frame.
    pub fn interface_meshes(&self) -> Vec<world_mesh::InterfaceMesh> {
        world_mesh::meshes(&self.lua)
    }

    /// Orders the interface gave since the last call (its buttons and
    /// panels: stop, factory builds, upgrades, ...), oldest first.
    pub fn take_orders(&self) -> LuaResult<Vec<UiOrder>> {
        Ok(orders::take(&self.lua))
    }

    /// FAF's current command mode (`commandmode.GetCommandMode`): `("order",
    /// "RULEUCC_Attack")`, `("build", "ueb0101")`, ... or `None`.
    pub fn command_mode(&self) -> LuaResult<Option<(String, String)>> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let cm: LuaTable = import.call(callbacks::Commandmode::PATH)?;
        let (mode, data): (LuaValue, LuaValue) = match callbacks::Commandmode::get_command_mode(&cm)? {
            Some(t) => (t.raw_get(1)?, t.raw_get(2)?),
            None => return Ok(None),
        };
        let LuaValue::String(mode) = mode else { return Ok(None) };
        let name = match data {
            LuaValue::Table(d) => d.raw_get::<Option<String>>("name")?.unwrap_or_default(),
            _ => String::new(),
        };
        Ok(Some((mode.to_str()?.to_string(), name)))
    }

    /// A blueprint's footprint (`Footprint.SizeX`, `SizeZ`; 1 when absent).
    pub fn footprint(&self, bp: &str) -> LuaResult<(f32, f32)> {
        let bps: LuaTable = self.lua.globals().raw_get("__blueprints")?;
        let fp = bps.raw_get::<Option<LuaTable>>(bp.to_lowercase())?.and_then(|b| b.raw_get::<Option<LuaTable>>("Footprint").ok().flatten());
        let size = |k: &str| fp.as_ref().and_then(|f| f.raw_get::<Option<f64>>(k).ok().flatten()).unwrap_or(1.0) as f32;
        Ok((size("SizeX"), size("SizeZ")))
    }

    /// Formation `name` laid out for `units` (entity id, position, heading
    /// in radians: which way it faces, 0 = +z) by FAF's
    /// `formations.lua` in this state, for the held right button's preview
    /// (moho runs the script in the user state for it, MohoEngine.dll
    /// 0x10400200). The sim's own step (`api::formation::lay_out`) with this
    /// state's `UserUnit`s; place it with `api::formation::place`. Units the
    /// interface doesn't know, and structures, are left out, as the sim
    /// leaves out units that can't move. `None` without a formation (none,
    /// an unknown one, a failing script).
    pub fn formation_layout(&self, name: &str, units: &[(u32, [f32; 3], f32)]) -> LuaResult<Option<Vec<crate::engine::api::formation::RawGroup>>> {
        use crate::engine::api::formation::{footprint_size, lay_out, layout_function, LayoutUnit};
        use crate::engine::sim::formation::Member;
        use crate::engine::sim::movement::MotionKind;
        let lua = &self.lua;
        let Some(layout) = layout_function(lua, Some(name))? else { return Ok(None) };
        let get: LuaFunction = lua.globals().get("GetUnitById")?;
        let data: Option<LuaTable> = lua.globals().raw_get("__engine_unit_data")?;
        let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints")?;
        let domain = crate::engine::api::categories::domain(lua)?;
        let (mut surface, mut air) = (Vec::new(), Vec::new());
        for &(id, [x, y, z], facing) in units {
            let Some(bp) = data.as_ref().and_then(|d| d.raw_get::<Option<LuaTable>>(id).ok().flatten()).and_then(|u| u.raw_get::<Option<String>>("bp").ok().flatten()) else { continue };
            let object: LuaValue = get.call(id.to_string())?;
            if !crate::ui::shapes::truthy(&object) {
                continue;
            }
            let motion = bps
                .as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(bp.as_str()).ok().flatten())
                .and_then(|b| b.raw_get::<Option<LuaTable>>("Physics").ok().flatten())
                .and_then(|p| p.raw_get::<Option<String>>("MotionType").ok().flatten())
                .map_or(MotionKind::None, |m| MotionKind::parse(&m));
            let member = Member { id, position: crate::engine::sim::math::FxVec3::from_f64(x as f64, y as f64, z as f64), category: domain.index_of(&bp), max_speed: crate::engine::sim::math::Fx::ZERO, facing: crate::engine::sim::math::from_lua(f64::from(facing)) };
            // (FAF sets `SizeMax` on every unit blueprint.)
            let unit = LayoutUnit { member, footprint: footprint_size(lua, &bp)?.unwrap_or(crate::engine::sim::math::Fx::ONE), object };
            match motion {
                MotionKind::None => {}
                MotionKind::Air => air.push(unit),
                _ => surface.push(unit),
            }
        }
        lay_out(lua, &layout, name, surface, air)
    }

    /// How far apart drag building lays a blueprint's structures: its skirt
    /// (`Physics.SkirtSizeX/Z`: structures' skirts may not overlap), at least
    /// its footprint.
    pub fn drag_spacing(&self, bp: &str) -> LuaResult<(f32, f32)> {
        let (fx, fz) = self.footprint(bp)?;
        let bps: LuaTable = self.lua.globals().raw_get("__blueprints")?;
        let physics = bps.raw_get::<Option<LuaTable>>(bp.to_lowercase())?.and_then(|b| b.raw_get::<Option<LuaTable>>("Physics").ok().flatten());
        let skirt = |k: &str| physics.as_ref().and_then(|p| p.raw_get::<Option<f64>>(k).ok().flatten()).unwrap_or(0.0) as f32;
        Ok((skirt("SkirtSizeX").max(fx), skirt("SkirtSizeZ").max(fz)))
    }

    /// The units FAF's construction panel picked from a transport's cargo
    /// (`AddToSessionExtraSelectList`), id order: an unload given now lets
    /// off just those.
    pub fn session_extra_selection(&self) -> Vec<u32> {
        selection::session_extra_selection(&self.lua)
    }

    /// The deposit a blueprint must sit on (`Physics.BuildRestriction`): 1
    /// mass, 2 hydrocarbon (the snapshot's deposit types).
    pub fn deposit_restriction(&self, bp: &str) -> LuaResult<Option<u8>> {
        let bps: LuaTable = self.lua.globals().raw_get("__blueprints")?;
        let rule = bps
            .raw_get::<Option<LuaTable>>(bp.to_lowercase())?
            .and_then(|b| b.raw_get::<Option<LuaTable>>("Physics").ok().flatten())
            .and_then(|p| p.raw_get::<Option<String>>("BuildRestriction").ok().flatten());
        Ok(match rule.as_deref() {
            Some("RULEUBR_OnMassDeposit") => Some(1),
            Some("RULEUBR_OnHydrocarbonDeposit") => Some(2),
            _ => None,
        })
    }

    /// Whether a blueprint can be drag-built (its `DRAGBUILD` category).
    pub fn drag_buildable(&self, bp: &str) -> LuaResult<bool> {
        let bps: LuaTable = self.lua.globals().raw_get("__blueprints")?;
        let Some(categories) = bps.raw_get::<Option<LuaTable>>(bp.to_lowercase())?.and_then(|b| b.raw_get::<Option<LuaTable>>("Categories").ok().flatten()) else { return Ok(false) };
        for c in categories.sequence_values::<LuaValue>() {
            if matches!(c?, LuaValue::String(s) if s.to_str().is_ok_and(|s| s == "DRAGBUILD")) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Loads a FAF `Game.prefs` file (options, key bindings) over the
    /// defaults; call before the interface starts.
    pub fn load_prefs(&self, path: &std::path::Path) -> LuaResult<()> {
        let text = std::fs::read_to_string(path).map_err(|e| LuaError::runtime(format!("{}: {e}", path.display())))?;
        prefs::load_file(&self.lua, &text)
    }

    /// The renderer's world views this frame (their cameras and where they
    /// are), for the views' `Project` and for `UnProject` /
    /// `GetMouseWorldPos`.
    pub fn set_pick_views(&self, views: Vec<world_pick::PickView>) {
        self.lua.set_app_data(world_pick::PickViews(views));
    }

    /// The renderer's cameras this frame, by name, for FAF's camera API
    /// (`GetCamera(name)`: zoom, focus, `SaveSettings`).
    pub fn set_camera_states(&self, cameras: &[CameraState]) -> LuaResult<()> {
        let all = self.lua.create_table_with_capacity(0, cameras.len())?;
        for c in cameras {
            let t = self.lua.create_table_with_capacity(0, 6)?;
            t.raw_set("focus", self.lua.create_sequence_from(c.focus)?)?;
            t.raw_set("zoom", c.zoom)?;
            t.raw_set("min", c.min)?;
            t.raw_set("max", c.max)?;
            t.raw_set("pitch", c.pitch)?;
            t.raw_set("heading", c.heading)?;
            t.raw_set("moving", c.moving)?;
            all.raw_set(c.name.as_str(), t)?;
        }
        self.lua.globals().raw_set("__engine_cameras", all)
    }

    /// Camera moves the interface asked for since the last call (FAF's
    /// `SetZoom`, `MoveTo`, `RestoreSettings`, `UIZoomTo`, ...), in order.
    pub fn take_camera_requests(&self) -> LuaResult<Vec<CameraRequest>> {
        let g = self.lua.globals();
        let Some(q) = g.raw_get::<Option<LuaTable>>("__engine_camera_requests")? else { return Ok(Vec::new()) };
        g.raw_set("__engine_camera_requests", LuaNil)?;
        let mut out = Vec::new();
        for r in q.sequence_values::<LuaTable>() {
            let r = r?;
            let focus = match r.raw_get::<Option<LuaTable>>("focus")? {
                Some(f) => Some([f.raw_get::<Option<f32>>(1)?.unwrap_or(0.0), f.raw_get::<Option<f32>>(2)?.unwrap_or(0.0), f.raw_get::<Option<f32>>(3)?.unwrap_or(0.0)]),
                None => None,
            };
            out.push(CameraRequest {
                camera: r.raw_get("camera")?,
                focus,
                zoom: r.raw_get("zoom")?,
                reset: r.raw_get::<Option<bool>>("reset")?.unwrap_or(false),
                wheel: r.raw_get("wheel")?,
                seconds: r.raw_get::<Option<f32>>("seconds")?.unwrap_or(0.0).max(0.0),
                max_zoom_mult: r.raw_get("max_zoom_mult")?,
                track: r.raw_get::<Option<Vec<u32>>>("track")?,
                hold_rotation: r.raw_get::<Option<bool>>("hold_rotation")?.unwrap_or(false),
                revert_rotation: r.raw_get::<Option<bool>>("revert_rotation")?.unwrap_or(false),
                rotation: match (r.raw_get::<Option<f32>>("heading")?, r.raw_get::<Option<f32>>("pitch")?) {
                    (Some(h), Some(p)) => Some((h, p)),
                    _ => None,
                },
                game_clock: r.raw_get("game_clock")?,
                ease: r.raw_get("ease")?,
                spin: r.raw_get::<Option<f32>>("spin_heading")?.map(|h| Ok::<_, LuaError>((h, r.raw_get::<Option<f32>>("spin_zoom")?.unwrap_or(0.0)))).transpose()?,
            });
        }
        Ok(out)
    }

    /// A game the lobby launched (`CLobby:LaunchGame`): `{Config =
    /// gameConfig, LocalID = peer id}` as it crosses to the sim, taken once.
    pub fn take_launch_request(&self) -> LuaResult<Option<crate::engine::sim::lua_data::LuaData>> {
        let g = self.lua.globals();
        let request: LuaValue = g.raw_get("__engine_launch_request")?;
        if request.is_nil() {
            return Ok(None);
        }
        g.raw_set("__engine_launch_request", LuaNil)?;
        Ok(Some(crate::engine::sim::lua_data::LuaData::from_lua(&request)))
    }

    /// A recording the Replay dialog launched (`LaunchReplaySession`): its
    /// file, taken once.
    pub fn take_replay_request(&self) -> LuaResult<Option<std::path::PathBuf>> {
        let g = self.lua.globals();
        let request: Option<String> = g.raw_get("__engine_launch_replay")?;
        g.raw_set("__engine_launch_replay", LuaNil)?;
        Ok(request.map(std::path::PathBuf::from))
    }

    /// A save game the Load dialog picked (`LoadSavedGame`): its file,
    /// taken once.
    pub fn take_load_request(&self) -> LuaResult<Option<std::path::PathBuf>> {
        let g = self.lua.globals();
        let request: Option<String> = g.raw_get("__engine_load_save")?;
        if request.is_some() {
            g.raw_set("__engine_load_save", LuaNil)?;
        }
        Ok(request.map(std::path::PathBuf::from))
    }

    /// The main menu asked for the model viewer (`LaunchModelViewer`),
    /// taken once: the profile's selected sim mods then, which its session
    /// runs (as a lobby game with them would).
    pub fn take_viewer_request(&self) -> LuaResult<Option<Vec<String>>> {
        let g = self.lua.globals();
        let request: Option<bool> = g.raw_get("__engine_launch_viewer")?;
        g.raw_set("__engine_launch_viewer", LuaNil)?;
        if request != Some(true) {
            return Ok(None);
        }
        Ok(Some(self.selected_sim_mods().unwrap_or_else(|e| {
            tracing::warn!("selected mods: {e}");
            Vec::new()
        })))
    }

    /// The strategic icons the player's icon mods gave units, by blueprint
    /// id (`<mod>/<icon>`), once [`Self::init`] has loaded the blueprints.
    pub fn mod_icons(&self) -> LuaResult<std::collections::BTreeMap<String, String>> {
        icon_mods::chosen(&self.lua)
    }

    /// The sim mods the player selected (the `active_mods` preference, as
    /// FAF's Mods Manager sets it; `mods.lua` `GetSelectedSimMods`): the
    /// installed ones, UI-only ones left out (the game's interface adds
    /// those itself, `SessionInit.lua`). Read afresh at each call, so a
    /// change of selection counts from the next session.
    pub fn selected_sim_mods(&self) -> LuaResult<Vec<String>> {
        let uids = selected_mods(&self.lua)?;
        if uids.is_empty() {
            return Ok(uids);
        }
        let vfs = self.lua.app_data_ref::<Arc<RwLock<Vfs>>>().map(|v| v.clone()).ok_or_else(|| LuaError::runtime("no VFS"))?;
        let all = crate::engine::mods::discover(&*vfs.read().map_err(|_| LuaError::runtime("VFS poisoned"))?);
        let mut sim: Vec<String> = uids
            .into_iter()
            .filter(|uid| match all.get(uid) {
                Some(m) => !m.ui_only,
                None => {
                    tracing::warn!(uid, "selected mod not installed, left out");
                    false
                }
            })
            .collect();
        sim.sort_unstable();
        sim.dedup();
        Ok(sim)
    }

    /// The current profile's name (FAF's `Prefs.GetCurrentProfile().Name`),
    /// if there is one.
    pub fn profile_name(&self) -> LuaResult<Option<String>> {
        self.lua
            .load("local current = GetPreference('profile.current') return current and GetPreference('profile.profiles.' .. current .. '.Name')")
            .set_name("=[engine profile name]")
            .eval()
    }

    /// The player's preferences (moho keeps them across its Lua states: the
    /// front end's go on to the game's interface).
    pub fn prefs(&self) -> LuaResult<crate::engine::sim::lua_data::LuaData> {
        Ok(crate::engine::sim::lua_data::LuaData::from_lua(&LuaValue::Table(self.lua.named_registry_value("user.prefs")?)))
    }

    /// Sets the preferences [`Self::prefs`] took, key by key.
    pub fn set_prefs(&self, prefs: &crate::engine::sim::lua_data::LuaData) -> LuaResult<()> {
        let LuaValue::Table(t) = prefs.to_lua(&self.lua)? else { return Ok(()) };
        let set: LuaFunction = self.lua.globals().get("SetPreference")?;
        for pair in t.pairs::<String, LuaValue>() {
            let (k, v) = pair?;
            set.call::<()>((k, v))?;
        }
        Ok(())
    }

    /// The interface asked to quit (FAF's `ExitApplication`: the main
    /// menu's Exit).
    pub fn exit_requested(&self) -> LuaResult<bool> {
        Ok(session::state(&self.lua).exit_request)
    }

    /// A pause / resume the interface asked for (FAF's pause button:
    /// `SessionRequestPause` / `SessionResume`), taken once.
    /// The game speed asked for and the actual one (`GetSimRate`), both moho
    /// steps: a changed step
    /// tells FAF (`uimain.NoteGameSpeedChanged(client, step)`, `by`: the
    /// session client who changed it, 1-based).
    pub fn set_game_speed(&self, step: i32, rate: f32, by: u32) -> LuaResult<()> {
        let g = self.lua.globals();
        let old = {
            let mut s = session::state(&self.lua);
            s.sim_rate = rate;
            s.game_speed.replace(step)
        };
        // A change, or a game that starts away from normal speed (FAF's
        // clock starts at +0 and only hears changes).
        if old.map_or(step != 0, |o| o != step) {
            let import: LuaFunction = g.get("import")?;
            let uimain: LuaTable = import.call(callbacks::Uimain::PATH)?;
            if let Some(f) = uimain.get::<Option<LuaFunction>>(callbacks::Uimain::NOTE_GAME_SPEED_CHANGED)?
                && let Err(e) = callbacks::Uimain::call_note_game_speed_changed(&f, by, step) {
                tracing::warn!(target: "lua", "NoteGameSpeedChanged failed: {e}");
            }
        }
        Ok(())
    }

    /// A game speed the interface asked for (`SetGameSpeed`), as a step.
    pub fn take_speed_request(&self) -> LuaResult<Option<i32>> {
        Ok(session::state(&self.lua).speed_request.take())
    }

    pub fn take_pause_request(&self) -> LuaResult<Option<bool>> {
        Ok(session::state(&self.lua).pause_request.take())
    }

    /// The sim ended the game (`EndGame`): `SessionIsGameOver` turns true
    /// and FAF's `uimain.NoteGameOver` runs, once (MohoEngine.dll
    /// `CWldSession::DoBeat` 0x10457bda, after the beat's Sync).
    pub fn set_game_over(&self) -> LuaResult<()> {
        let g = self.lua.globals();
        {
            let mut s = session::state(&self.lua);
            if std::mem::replace(&mut s.game_over_noted, true) {
                return Ok(());
            }
            s.game_over = true;
        }
        let import: LuaFunction = g.get("import")?;
        let uimain: LuaTable = import.call(callbacks::Uimain::PATH)?;
        if let Some(f) = uimain.get::<Option<LuaFunction>>(callbacks::Uimain::NOTE_GAME_OVER)?
            && let Err(e) = callbacks::Uimain::call_note_game_over(&f) {
            tracing::error!(target: "lua", "Error running '/lua/ui/uimain.lua:NoteGameOver': {e}");
        }
        Ok(())
    }

    /// The player left the session (`SessionEndGame`), taken once.
    pub fn take_session_left(&self) -> LuaResult<bool> {
        Ok(std::mem::take(&mut session::state(&self.lua).session_left))
    }

    /// The interface asked for its preferences to be written
    /// (`SavePreferences`: the options dialog's OK, a key binding change),
    /// taken once.
    pub fn take_save_request(&self) -> LuaResult<bool> {
        let g = self.lua.globals();
        let asked = g.raw_get::<Option<bool>>("__engine_save_prefs")?.unwrap_or(false);
        if asked {
            g.raw_set("__engine_save_prefs", LuaNil)?;
        }
        Ok(asked)
    }

    /// The recording being watched, for the replay timeline
    /// (`Replay.GetEvents`); `None`: not a replay.
    pub fn set_replay_timeline(&self, timeline: Option<std::sync::Arc<crate::engine::replay::Timeline>>) -> LuaResult<()> {
        self.lua.set_app_data(replay::ReplayTimeline(timeline));
        Ok(())
    }

    /// The watched replay's keyframes (`Replay.GetKeyframes`,
    /// `GetBuffered`, `GetPrecompute`).
    pub fn set_replay_keyframes(&self, keyframes: replay::ReplayKeyframes) {
        self.lua.set_app_data(keyframes);
    }

    /// The player's keyframe options (the Options screen's Interface tab:
    /// `replay_play_ahead`, `replay_keyframe_every` seconds,
    /// `replay_keyframe_budget` MB), defaults for any not set.
    pub fn keyframe_settings(&self) -> LuaResult<crate::engine::keyframe::recorder::Settings> {
        let (ahead, every, budget): (Option<LuaValue>, Option<f64>, Option<f64>) = self
            .lua
            .load("local ok, prefs = pcall(import, '/lua/user/prefs.lua') local o = ok and prefs.GetFromCurrentProfile('options') or {} return o.replay_play_ahead, o.replay_keyframe_every, o.replay_keyframe_budget")
            .set_name("=[keyframe options]")
            .eval()?;
        let d = crate::engine::keyframe::recorder::Settings::default();
        Ok(crate::engine::keyframe::recorder::Settings {
            precompute: match ahead {
                Some(LuaValue::Integer(0)) | Some(LuaValue::Boolean(false)) => false,
                Some(LuaValue::Number(0.0)) => false,
                _ => d.precompute,
            },
            every: every.map_or(d.every, |s| (s * 10.0) as u64),
            budget_mb: budget.map_or(d.budget_mb, |m| m as u64),
        })
    }

    /// A seek the interface asked for (`Replay.Seek`), taken once.
    pub fn take_seek_request(&self) -> Option<replay::SeekRequest> {
        self.lua.remove_app_data::<replay::SeekRequest>()
    }

    /// The tick a seek under way goes to (`Replay.GetSeekTarget`).
    pub fn set_seeking(&self, target: Option<u64>) {
        self.lua.set_app_data(replay::Seeking(target));
    }

    /// The interface asked to start the session again (`RestartSession`),
    /// taken once.
    pub fn take_restart_request(&self) -> LuaResult<bool> {
        let g = self.lua.globals();
        let asked = g.raw_get::<Option<bool>>("__engine_restart_request")?.unwrap_or(false);
        if asked {
            g.raw_set("__engine_restart_request", LuaNil)?;
        }
        Ok(asked)
    }

    /// The interface asked to return to the main menu (FAF's `ExitGame`:
    /// the score screen's Continue), taken once.
    pub fn take_menu_request(&self) -> LuaResult<bool> {
        Ok(std::mem::take(&mut session::state(&self.lua).menu_request))
    }

    /// The engine paused or resumed (whoever asked): FAF's `OnPause(by,
    /// timeoutsRemaining)` / `OnResume()` (pause overlay, sounds) and
    /// `OnUserPause(pause)` (`/lua/ui/game/gamemain.lua`).
    pub fn set_paused(&self, paused: bool) -> LuaResult<()> {
        let g = self.lua.globals();
        if std::mem::replace(&mut session::state(&self.lua).paused, paused) == paused {
            return Ok(());
        }
        let import: LuaFunction = g.get("import")?;
        let main: LuaTable = import.call(callbacks::Gamemain::PATH)?;
        if paused {
            callbacks::Gamemain::on_pause(&main, 0, 3)?;
        } else {
            callbacks::Gamemain::on_resume(&main)?;
        }
        callbacks::Gamemain::on_user_pause(&main, paused)?;
        Ok(())
    }

    /// Shift went down / up: FAF's command graph shows queued orders,
    /// reclaim labels and pings while it's held (`OnCommandGraphShow`).
    pub fn command_graph_show(&self, show: bool) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let graph: LuaTable = import.call(callbacks::Commandgraph::PATH)?;
        callbacks::Commandgraph::on_command_graph_show(&graph, show)?;
        Ok(())
    }

    /// A waypoint drag began in the world view: FAF's
    /// `commandgraph.OnCommandDragBegin()`.
    pub fn command_drag_begin(&self) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let graph: LuaTable = import.call(callbacks::Commandgraph::PATH)?;
        callbacks::Commandgraph::on_command_drag_begin(&graph)?;
        Ok(())
    }

    /// The drag ended with the button let go at interface point `(x, y)`:
    /// `commandgraph.OnCommandDragEnd(event, cmdId)` (the event's
    /// `MouseX` / `MouseY`, which its disabled trash button reads).
    pub fn command_drag_end(&self, x: f32, y: f32, command: u32) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let graph: LuaTable = import.call(callbacks::Commandgraph::PATH)?;
        if let Some(f) = graph.get::<Option<LuaFunction>>(callbacks::Commandgraph::ON_COMMAND_DRAG_END)? {
            let event = self.lua.create_table_with_capacity(0, 3)?;
            event.raw_set("Type", "ButtonRelease")?;
            event.raw_set("MouseX", x)?;
            event.raw_set("MouseY", y)?;
            callbacks::Commandgraph::call_on_command_drag_end(&f, event, command)?;
        }
        Ok(())
    }

    /// The window changed size: FAF's `OnApplicationResize(head, width,
    /// height)` (`/lua/ui/uimain.lua`: deselects, for the construction
    /// panel's sake).
    pub fn application_resized(&self, width: f32, height: f32) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let main: LuaTable = import.call(callbacks::Uimain::PATH)?;
        callbacks::Uimain::on_application_resize(&main, 1, width, height)?;
        Ok(())
    }

    /// FAF's `CommandType` name for an order kind (`UserCommand`).
    pub fn command_type_name(kind: crate::engine::sim::command::CommandKind) -> &'static str {
        use crate::engine::sim::command::CommandKind as K;
        match kind {
            K::Stop => "Stop",
            K::Move => "Move",
            K::FormMove => "FormMove",
            K::Attack => "Attack",
            K::FormAttack => "FormAttack",
            K::AggressiveMove => "AggressiveMove",
            K::FormAggressiveMove => "FormAggressiveMove",
            K::Patrol => "Patrol",
            K::FormPatrol => "FormPatrol",
            K::Guard => "Guard",
            K::Reclaim => "Reclaim",
            K::Repair => "Repair",
            K::Capture => "Capture",
            K::Nuke => "Nuke",
            K::Tactical => "Tactical",
            K::Teleport => "Teleport",
            K::Ferry => "Ferry",
            K::Dive => "Dive",
            K::OverCharge => "OverCharge",
            K::BuildFactory => "BuildFactory",
            K::BuildMobile => "BuildMobile",
            K::Upgrade => "Upgrade",
            K::TransportLoadUnits => "TransportLoadUnits",
            K::TransportReverseLoadUnits => "TransportReverseLoadUnits",
            K::TransportUnloadUnits => "TransportUnloadUnits",
            K::TransportUnloadSpecificUnits => "TransportUnloadSpecificUnits",
            K::DetachFromTransport => "DetachFromTransport",
            K::BuildSiloTactical => "BuildSiloTactical",
            K::BuildSiloNuke => "BuildSiloNuke",
            K::Script => "Script",
            K::SpecialAction => "SpecialAction",
            _ => "None",
        }
    }

    /// Tells the interface about an order the player gave (moho's
    /// `OnCommandIssued(command)`, FAF's `commandmode.lua`: ends command
    /// mode unless shift-queued, per-type follow-ups, command feedback).
    /// `sent`: commands sent by then, this one's included
    /// (`OrderSender::sent`). True when what a unit may build changed, as
    /// [`Self::update_units`].
    #[allow(clippy::too_many_arguments)]
    pub fn command_issued(&self, kind: crate::engine::sim::command::CommandKind, target: crate::engine::sim::command::CommandTarget, queue: bool, blueprint: Option<&str>, count: u32, units: &[u32], script: Option<&crate::engine::sim::lua_data::LuaData>, sent: u64) -> LuaResult<bool> {
        let cmd = self.user_command(kind, target, queue, blueprint, units, script)?;
        // It is in its units' queues before FAF hears of it, as moho's are:
        // an enhancement order's `IntegrateEnhancements` counts the queue's
        // Script commands against its enhancement queue and drops the ones
        // it can't find.
        let at = match target {
            crate::engine::sim::command::CommandTarget::Ground(p) => {
                let (x, y, z) = p.to_f64();
                [x as f32, y as f32, z as f32]
            }
            _ => [0.0; 3],
        };
        let order = (kind as u8, blueprint.map(str::to_lowercase), count, at);
        let clear = !queue || kind == crate::engine::sim::command::CommandKind::Stop;
        let upgrades_changed = self.predict(units, &predicted::Change::Order { order, clear }, sent)?;
        let import: LuaFunction = self.lua.globals().get("import")?;
        let cm: LuaTable = import.call(callbacks::Commandmode::PATH)?;
        callbacks::Commandmode::on_command_issued(&cm, cmd)?;
        Ok(upgrades_changed)
    }

    /// A build mode click that placed nothing (every spot refused): the
    /// interface hears of a command of type `None`, as from moho, so FAF ends
    /// the mode unless Shift is held (real game: `probe_queuecancel` O2, O11).
    pub fn build_refused(&self, queue: bool) -> LuaResult<()> {
        use crate::engine::sim::command::{CommandKind, CommandTarget};
        let cmd = self.user_command(CommandKind::Stop, CommandTarget::None, queue, None, &[], None)?;
        cmd.set("CommandType", "None")?;
        let import: LuaFunction = self.lua.globals().get("import")?;
        let cm: LuaTable = import.call(callbacks::Commandmode::PATH)?;
        callbacks::Commandmode::on_command_issued(&cm, cmd)?;
        Ok(())
    }

    /// A click on the world at `at` in the script command mode
    /// (`RULEUCC_Script`: a unit ability aimed at a spot). FAF's
    /// `VerifyScriptCommand` (`/lua/user/UserScriptCommand.lua`) is asked
    /// about it, as moho asks: its table is the order's (the task's
    /// `commandData`), but for `AuthorizedUnits`, the units the order goes
    /// to. `None` when it leaves `UserValidated` unset: no order.
    pub fn verify_script_command(&self, at: crate::engine::sim::math::FxVec3, queue: bool, selection: &[u32]) -> LuaResult<Option<(Vec<u32>, crate::engine::sim::lua_data::LuaData)>> {
        use crate::engine::sim::command::{CommandKind, CommandTarget};
        let cmd = self.user_command(CommandKind::Script, CommandTarget::Ground(at), queue, None, selection, None)?;
        let import: LuaFunction = self.lua.globals().get("import")?;
        let module: LuaTable = import.call(callbacks::UserScriptCommand::PATH)?;
        let Some(LuaValue::Table(result)) = callbacks::UserScriptCommand::verify_script_command(&module, cmd)? else { return Ok(None) };
        if !matches!(result.raw_get::<LuaValue>("UserValidated")?, LuaValue::Boolean(true)) {
            return Ok(None);
        }
        let units = result.raw_get::<Option<LuaTable>>("AuthorizedUnits")?.map(|t| orders::ids(&t)).unwrap_or_default();
        result.raw_set("AuthorizedUnits", LuaNil)?;
        Ok(Some((units, crate::engine::sim::lua_data::LuaData::from_lua(&LuaValue::Table(result)))))
    }

    /// An order as FAF's interface is handed it (moho's `UserCommand`).
    fn user_command(&self, kind: crate::engine::sim::command::CommandKind, target: crate::engine::sim::command::CommandTarget, queue: bool, blueprint: Option<&str>, units: &[u32], script: Option<&crate::engine::sim::lua_data::LuaData>) -> LuaResult<LuaTable> {
        use crate::engine::sim::command::CommandTarget as T;
        let cmd = self.lua.create_table()?;
        cmd.set("CommandType", Self::command_type_name(kind))?;
        cmd.set("Clear", !queue)?;
        let get: Option<LuaFunction> = self.lua.globals().get("GetUnitById")?;
        let target_unit = match (target, &get) {
            (T::Entity(id), Some(get)) => get.call::<Option<LuaTable>>(id.to_string())?,
            _ => None,
        };
        // "" when the order has none, as moho sends it (0x10404850). A
        // guard names the guarded unit's blueprint (FAF probe
        // probe_guardcmd): FAF's OnGuardIssued reads it to find factories
        // (ValidateAssist) and structures to cap (hotkeys/capping.lua:
        // engineers assisting a T2/T3 extractor ring it with storages).
        match (blueprint, kind, &target_unit) {
            (Some(bp), _, _) => cmd.set("Blueprint", bp)?,
            (None, crate::engine::sim::command::CommandKind::Guard, Some(unit)) => {
                let bp: LuaTable = unit.call_method("GetBlueprint", ())?;
                cmd.set("Blueprint", bp.get::<LuaValue>("BlueprintId")?)?;
            }
            _ => cmd.set("Blueprint", "")?,
        }
        if let Some(script) = script {
            cmd.set("LuaParams", script.to_lua(&self.lua)?)?;
        }
        let t = self.lua.create_table()?;
        match target {
            T::Ground(p) => {
                let (x, y, z) = p.to_f64();
                t.set("Type", "Position")?;
                t.set("Position", self.lua.create_sequence_from([x, y, z])?)?;
            }
            T::Entity(id) => {
                t.set("Type", "Entity")?;
                t.set("EntityId", id.to_string())?;
                // With the entity's position, as moho gives it.
                if let Some(unit) = &target_unit {
                    t.set("Position", unit.call_method::<LuaValue>("GetPosition", ())?)?;
                }
            }
            T::None => t.set("Type", "None")?,
        }
        cmd.set("Target", t)?;
        let list = self.lua.create_table_with_capacity(units.len(), 0)?;
        for &u in units {
            if let Some(get) = &get
                && let Some(obj) = get.call::<Option<LuaTable>>(u.to_string())? {
                list.push(obj)?;
            }
        }
        cmd.set("Units", list)?;
        Ok(cmd)
    }

    /// Ends FAF's command mode (`isCancel`: the player cancelled it).
    pub fn end_command_mode(&self, cancel: bool) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let cm: LuaTable = import.call(callbacks::Commandmode::PATH)?;
        callbacks::Commandmode::end_command_mode(&cm, cancel)?;
        Ok(())
    }

    /// One beat's `Sync` from the sim: `PreviousSync` becomes the old one,
    /// `Sync` this copy, then FAF's `OnSync` (`/lua/UserSync.lua`) runs.
    pub fn sync(&self, value: &crate::engine::sync::SyncValue) -> LuaResult<()> {
        let g = self.lua.globals();
        let old: LuaValue = g.raw_get("Sync")?;
        g.raw_set("PreviousSync", old)?;
        let sync = value.to_lua(&self.lua)?;
        // The interface's own focus change (`SetFocusArmy`) since the last
        // Sync: moho's sim driver would note it in this one.
        if let Some(changed) = self.lua.named_registry_value::<Option<LuaTable>>("user.focus_changed")? {
            self.lua.set_named_registry_value("user.focus_changed", LuaNil)?;
            if let LuaValue::Table(t) = &sync
                && changed.raw_get::<i64>("new")? != changed.raw_get::<i64>("old")?
                && t.raw_get::<LuaValue>("FocusArmyChanged")?.is_nil() {
                t.raw_set("FocusArmyChanged", changed)?;
            }
        }
        g.raw_set("Sync", sync)?;
        if let Some(f) = g.raw_get::<Option<LuaFunction>>(callbacks::UserGlobals::ON_SYNC)? {
            callbacks::UserGlobals::call_on_sync(&f)?;
        }
        Ok(())
    }

    /// The army this client commands, and so first shows as (`--player`,
    /// or the sim moved it; observers: -1). The interface's `SetFocusArmy`
    /// then changes only what it shows, as far as that army's player may
    /// (`user_api::request_focus_army`).
    pub fn set_focus_army(&self, army: i64) -> LuaResult<()> {
        self.lua.set_named_registry_value("user.own_army", army)?;
        self.lua.set_named_registry_value("user.focus_army", army)
    }

    /// `SetFocusArmy(index)` from the engine (0-based, -1 every army), as
    /// the interface asks it: true if the focus is now `index`.
    pub fn request_focus_army(&self, index: i64) -> LuaResult<bool> {
        user_api::request_focus_army(&self.lua, index)
    }

    /// The economy overlay's look while it is on (`RenderOverlayEconomy`),
    /// from the game's `EconOverlayParams`; `None` while it is off.
    pub fn econ_overlay(&self) -> Option<EconOverlay> {
        if !self.lua.named_registry_value::<Option<bool>>("user.econ_overlay").ok().flatten().unwrap_or(false) {
            return None;
        }
        let p = self.lua.named_registry_value::<Option<LuaTable>>("user.econ_params").ok().flatten();
        let text = |k: &str| p.as_ref().and_then(|p| p.get::<Option<String>>(k).ok().flatten());
        let num = |k: &str, d: f32| p.as_ref().and_then(|p| p.get::<Option<f32>>(k).ok().flatten()).unwrap_or(d);
        let color = |k: &str, d: [f32; 4]| text(k).as_deref().and_then(controls::parse_color).unwrap_or(d);
        Some(EconOverlay {
            positive: color("positiveColor", [0.0, 0.816, 0.0, 1.0]),
            negative: color("negativeColor", [1.0, 0.0, 0.0, 1.0]),
            textures: [text("leftTexture"), text("midTexture"), text("rightTexture")],
            font: text("fontName").unwrap_or_else(|| "Arial".into()),
            font_size: num("fontSize", 9.0),
            mass_top: num("massTopOffset", 1.0),
            energy_top: num("energyTopOffset", 13.0),
        })
    }

    /// The playable area the sim last synced (`SyncPlayableRect`) as
    /// `[x0, z0, x1, z1]`, if any: the cameras keep over it.
    pub fn playable_rect(&self) -> Option<[f32; 4]> {
        let t = self.lua.named_registry_value::<Option<LuaTable>>("user.playable_rect").ok().flatten()?;
        let v: Vec<f32> = t.sequence_values::<f32>().collect::<LuaResult<_>>().ok()?;
        let [x0, z0, x1, z1] = v[..] else { return None };
        Some([x0.min(x1), z0.min(z1), x0.max(x1), z0.max(z1)])
    }

    /// The army the UI shows as, if any (observers: `None`): moho's sound
    /// listener army.
    pub fn focus_army(&self) -> Option<u32> {
        let army = self.lua.named_registry_value::<Option<i64>>("user.focus_army").ok().flatten()?;
        u32::try_from(army).ok().filter(|&a| a > 0)
    }

    /// What the sim's snapshots should show this interface
    /// ([`crate::engine::snapshot::DebugRequest::view`]): its focus army's
    /// side under fog of war, everything for an observer. Every interface
    /// driver hands it over each frame (a window, `--headless-with-ui`).
    pub fn view(&self) -> crate::engine::snapshot::View {
        crate::engine::snapshot::View::of_focus_army(self.focus_army())
    }

    /// Head 0's screen size in pixels (its root frame spans it).
    pub fn set_screen(&self, w: f32, h: f32) -> LuaResult<()> {
        controls::set_screen(&self.lua, 0, w, h)
    }

    /// Head `head`'s screen size in pixels.
    pub fn set_head_screen(&self, head: usize, w: f32, h: f32) -> LuaResult<()> {
        controls::set_screen(&self.lua, head, w, h)
    }

    /// The number of heads (`GetNumRootFrames`), set before the interface
    /// starts (FAF builds the second head's view as it starts).
    pub fn set_heads(&self, n: usize) {
        controls::set_heads(&self.lua, n);
    }

    /// The head the mouse is on: mouse events and hit tests from here on
    /// are in its screen's pixels, over its root frame's controls.
    pub fn set_mouse_head(&self, head: usize) {
        controls::set_mouse_head(&self.lua, head);
    }

    /// One UI frame: user threads, then `OnFrame` of controls that want it.
    pub fn frame(&self, dt: f32) -> LuaResult<()> {
        let t: f64 = self.lua.named_registry_value::<Option<f64>>("user.time")?.unwrap_or(0.0);
        self.lua.set_named_registry_value("user.time", t + dt as f64)?;
        crate::engine::disk_watch::deliver(&self.lua, |lua| {
            api::blueprints::apply_defaults(lua, true)?;
            api::categories::build(lua)
        })?;
        api::threads::run_tick(&self.lua)?;
        self.lua.set_app_data(world_draw::FrameDelta(dt));
        controls::on_frame(&self.lua, dt)?;
        movie::tick(&self.lua, dt)?;
        // A splash movie that ended, or was skipped, asks for the main menu.
        self.take_front_end_request()?;
        user_api::deliver_save_results(&self.lua)?;
        self.update_frame_rate(dt)?;
        engine_stats::update_cursor(&self.lua)?;
        engine_stats::update_lua_tasks(&self.lua)?;
        cursor::update(&self.lua)
    }

    /// `__EngineStats`' `Frame` / `FPS`: the frames shown over the last
    /// second or so, written once that much time has gone by; the `Heap`
    /// figures then too (and on the first frame).
    fn update_frame_rate(&self, dt: f32) -> LuaResult<()> {
        let fps = {
            let mut c = match self.lua.app_data_mut::<FrameRate>() {
                Some(c) => c,
                None => {
                    self.lua.set_app_data(FrameRate::default());
                    engine_stats::update_heap(&self.lua)?;
                    self.lua.app_data_mut::<FrameRate>().expect("just set")
                }
            };
            c.frames += 1;
            c.elapsed += dt.max(0.0);
            if c.elapsed < 1.0 {
                return Ok(());
            }
            let fps = c.frames as f32 / c.elapsed;
            *c = FrameRate::default();
            fps
        };
        engine_stats::set(&self.lua, engine_stats::Stat::Fps, fps.round().into())?;
        engine_stats::update_heap(&self.lua)
    }

    /// The sim's counts in `__EngineStats` (`EntityCount`, `Instance
    /// Counts`), from the latest snapshot.
    pub fn set_engine_counts(&self, counts: &crate::engine::snapshot::EngineCounts) -> LuaResult<()> {
        engine_stats::set_counts(&self.lua, counts)
    }

    /// The cursor FAF wants (the renderer makes it the window's cursor).
    pub fn cursor(&self) -> cursor::Wanted {
        cursor::wanted(&self.lua)
    }

    /// The order a right click would give at the mouse (`RULEUCC_Attack`,
    /// ...; `None` over nothing to act on), for FAF's cursor.
    /// Whether a right click on the hovered waypoint would turn the
    /// selection's moves into a patrol (`ShowConvertToPatrolCursor`).
    pub fn set_convert_to_patrol(&self, on: bool) -> LuaResult<()> {
        self.lua.globals().raw_set("__engine_convert_to_patrol", on)
    }

    pub fn set_mouse_order(&self, kind: Option<crate::engine::sim::command::CommandKind>) -> LuaResult<()> {
        self.lua.globals().raw_set("__engine_mouse_order", Self::mouse_order_name(kind))
    }

    /// The `__engine_mouse_order` for a right-click order: FAF's cursor
    /// follows moho's `GetRightMouseButtonOrder`, which answers the caps,
    /// not the orders (`engine/User/CUIWorldView.lua`: only the 8 contract
    /// names plus nil, e.g. `RULEUCC_CallTransport` hovering a transport
    /// with loadable units selected, `RULEUCC_Transport` hovering a drop
    /// target or a loadable unit with transports selected: probed, a
    /// transport over its own tank reads `RULEUCC_Transport`). Only the
    /// cursor name changes: the click still issues the reverse load.
    /// Anything outside the contract
    /// reads as nil, so the cursor falls back to default. Pure, so the
    /// contract is unit-tested.
    pub fn mouse_order_name(kind: Option<crate::engine::sim::command::CommandKind>) -> Option<String> {
        use crate::engine::sim::command::CommandKind as K;
        match kind {
            Some(K::TransportLoadUnits) => Some("RULEUCC_CallTransport".to_string()),
            Some(K::TransportReverseLoadUnits | K::TransportUnloadUnits | K::TransportUnloadSpecificUnits) => Some("RULEUCC_Transport".to_string()),
            Some(K::Move) => Some("RULEUCC_Move".to_string()),
            Some(K::Attack) => Some("RULEUCC_Attack".to_string()),
            Some(K::Guard) => Some("RULEUCC_Guard".to_string()),
            Some(K::Reclaim) => Some("RULEUCC_Reclaim".to_string()),
            Some(K::Repair) => Some("RULEUCC_Repair".to_string()),
            Some(K::Capture) => Some("RULEUCC_Capture".to_string()),
            _ => None,
        }
    }

    /// The active range overlay filters when they've changed since the last
    /// call (`None`: unchanged), for the renderer's `blueprints` order.
    pub fn take_overlay_filters(&self, blueprints: &[String]) -> LuaResult<Option<Vec<OverlayFilter>>> {
        overlays::take_changed(&self.lua, blueprints)
    }

    /// Each range kind's style (by `snapshot::RANGE_KINDS`), from FAF's
    /// `rangeoverlayparams.lua`: the overlay that shows that kind.
    pub fn range_styles(&self) -> LuaResult<Vec<Option<RangeStyle>>> {
        // Kind -> FAF's overlay for it.
        const OVERLAYS: [&str; 11] = ["AntiAir", "AntiNavy", "DirectFire", "IndirectFire", "Defense", "Defense", "Miscellaneous", "Radar", "Sonar", "Omni", "CounterIntel"];
        let import: LuaFunction = self.lua.globals().get("import")?;
        let params: LuaTable = import.call::<LuaTable>("/lua/ui/game/rangeoverlayparams.lua")?.get("RangeOverlayParams")?;
        let pair = |t: Option<LuaTable>| -> [f32; 2] { t.map_or([0.0; 2], |t| [t.raw_get::<Option<f32>>(1).ok().flatten().unwrap_or(0.0), t.raw_get::<Option<f32>>(2).ok().flatten().unwrap_or(0.0)]) };
        OVERLAYS
            .iter()
            .map(|name| {
                let Some(p) = params.get::<Option<LuaTable>>(*name)? else { return Ok(None) };
                let color = |k: &str| -> LuaResult<[f32; 4]> { Ok(overlay_color(&p.get::<Option<String>>(k)?.unwrap_or_default())) };
                Ok(Some(RangeStyle { colors: [color("NormalColor")?, color("SelectColor")?, color("RolloverColor")?], inner: pair(p.get("Inner")?), outer: pair(p.get("Outer")?) }))
            })
            .collect()
    }

    /// Modifier keys held (FAF's `IsKeyDown('Shift')`, its Alt / Ctrl
    /// cursor and order variants).
    pub fn set_modifiers(&self, shift: bool, ctrl: bool, alt: bool) -> LuaResult<()> {
        let g = self.lua.globals();
        g.raw_set("__engine_shift", shift)?;
        g.raw_set("__engine_ctrl", ctrl)?;
        g.raw_set("__engine_alt", alt)
    }

    /// A mouse event; true if the interface took it (else it's the world's).
    pub fn mouse(&self, ev: controls::MouseEvent, x: f32, y: f32, mods: controls::Modifiers) -> LuaResult<bool> {
        controls::mouse(&self.lua, ev, x, y, mods)
    }

    /// A key press named FAF's way (`"S"`, `"F1"`, `"Esc"`, `"UpArrow"`,
    /// ...) with its modifiers: a `KeyDown` for the control with the
    /// keyboard focus, then (unless that blocks) the action FAF's key map binds to it
    /// (`UI_Lua <code>` runs in this VM; console commands are logged, not
    /// run). True if something was bound.
    pub fn key(&self, key: &str, ctrl: bool, alt: bool, shift: bool) -> LuaResult<bool> {
        // Engine hotkeys come before everything (an edit with the focus
        // included): Ctrl+Shift+P (Cmd on the Mac) toggles the ping grid.
        if ctrl && shift && !alt && key.eq_ignore_ascii_case("p") {
            let toggle: LuaFunction = self.lua.globals().get("__engine_toggle_ping_grid")?;
            if let Err(e) = toggle.call::<()>(()) {
                tracing::warn!(target: "lua", "ping grid: {e}");
            }
            return Ok(true);
        }
        // So does the screenshot key (`Dump_Frame`, whatever it's bound
        // to) where a modal dialog or a text box would keep it: FAF blocks
        // key bindings there. Only for chords that type nothing. (Elsewhere
        // the focus still sees it: the key bindings dialog's "press a key".)
        let function_key = key.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
        if (ctrl || alt || function_key)
            && controls::keeps_keys(&self.lua)?
            && let Some(action) = self.bound_action(key, ctrl, alt, shift)?
            && action.split_whitespace().next().is_some_and(|c| c.eq_ignore_ascii_case("Dump_Frame"))
        {
            self.run_key_action(key, &action);
            return Ok(true);
        }
        // The control with the keyboard focus sees it first (the key
        // bindings dialog's "press a key"); one that blocks keeps it.
        let held = controls::Modifiers { ctrl, alt, shift, ..Default::default() };
        if controls::key_down(&self.lua, key, held, false)? == Some(true) {
            return Ok(true);
        }
        // Enter opens the chat (moho handles it specially, not through the
        // key map: FAF's `keynames.lua` says so, and nothing in its Lua
        // calls `ActivateChat`), once the game interface has built it.
        if key == "Enter" && !ctrl && !alt {
            let opened: bool = self
                .lua
                .load("local chat = import('/lua/ui/game/chat.lua') if chat.GUI and chat.GUI.bg then chat.ActivateChat({ Shift = ... }) return true end return false")
                .set_name("=[engine chat key]")
                .call(shift)?;
            if opened {
                return Ok(true);
            }
        }
        let Some(action) = self.bound_action(key, ctrl, alt, shift)? else { return Ok(false) };
        self.run_key_action(key, &action);
        Ok(true)
    }

    /// The action FAF's key map binds to this chord.
    fn bound_action(&self, key: &str, ctrl: bool, alt: bool, shift: bool) -> LuaResult<Option<String>> {
        let mods: Vec<&str> = [("Ctrl", ctrl), ("Alt", alt), ("Shift", shift)].iter().filter(|m| m.1).map(|m| m.0).collect();
        // FAF's maps aren't consistent about modifier order: try them all.
        let mut names = Vec::new();
        let mut perm = mods.clone();
        let mut push = |p: &[&str]| names.push(p.iter().map(|m| format!("{m}-")).collect::<String>() + key);
        match perm.len() {
            0 | 1 => push(&perm),
            2 => {
                push(&perm);
                perm.swap(0, 1);
                push(&perm);
            }
            _ => {
                for p in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
                    push(&[perm[p[0]], perm[p[1]], perm[p[2]]]);
                }
            }
        }
        keymap::action(&self.lua, &names)
    }

    fn run_key_action(&self, key: &str, action: &str) {
        if let Err(e) = self.console(action) {
            tracing::warn!(target: "lua", key, action, "key action failed: {e}");
        }
    }

    /// Does an edit have the keyboard focus (keys type instead of
    /// panning the camera or changing game speed)?
    pub fn typing(&self) -> bool {
        controls::typing(&self.lua)
    }

    /// A held key repeating: only an edit with the focus takes it (held
    /// Backspace, arrows). True if one did.
    pub fn key_repeat(&self, key: &str, ctrl: bool, alt: bool, shift: bool) -> LuaResult<bool> {
        let held = controls::Modifiers { ctrl, alt, shift, ..Default::default() };
        Ok(controls::key_down(&self.lua, key, held, true)?.is_some())
    }

    /// Characters typed (the window's text for a key press), for the edit
    /// with the focus. True if one took them.
    pub fn text(&self, text: &str) -> LuaResult<bool> {
        let mut took = false;
        for ch in text.chars() {
            took |= controls::edit_char(&self.lua, ch)?;
        }
        Ok(took)
    }

    /// Runs a console command (a key map action, `ConExecute`): the
    /// interface's own here (`UI_SelectByCategory` too); the engine's
    /// (`UI_TrackUnit`, sim rate, ...) are queued for the renderer
    /// ([`UserVm::take_console`]).
    pub fn console(&self, line: &str) -> LuaResult<()> {
        console(&self.lua, line)
    }

    /// A `Dump_Frame` (Ctrl-F) finished (`Ok`: the file written): a local
    /// line in the chat feed (`/lua/ui/game/screenshot.lua`).
    pub fn screenshot_done(&self, written: &Result<std::path::PathBuf, String>) -> LuaResult<()> {
        let import: LuaFunction = self.lua.globals().get("import")?;
        let module: LuaTable = import.call(callbacks::Screenshot::PATH)?;
        match written {
            Ok(path) => callbacks::Screenshot::saved(&module, &path.file_name().unwrap_or_default().to_string_lossy()),
            Err(reason) => callbacks::Screenshot::failed(&module, reason),
        }
    }

    /// Console commands for the engine (renderer) since the last call.
    pub fn take_console(&self) -> LuaResult<Vec<String>> {
        let g = self.lua.globals();
        let Some(q) = g.raw_get::<Option<LuaTable>>("__engine_console")? else { return Ok(Vec::new()) };
        g.raw_set("__engine_console", LuaNil)?;
        q.sequence_values::<String>().collect()
    }

    /// Units the interface selected (`SelectUnits`) since the last call.
    pub fn take_selection_request(&self) -> LuaResult<Option<Vec<u32>>> {
        let g = self.lua.globals();
        let Some(t) = g.raw_get::<Option<LuaTable>>("__engine_select_request")? else { return Ok(None) };
        g.raw_set("__engine_select_request", LuaNil)?;
        let mut ids: Vec<u32> = t.sequence_values::<LuaTable>().filter_map(|u| u.ok()?.raw_get::<Option<u32>>("_id").ok().flatten()).collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(Some(ids))
    }

    /// Whether a pop-up takes all input.
    pub fn modal_open(&self) -> bool {
        controls::modal_open(&self.lua)
    }

    /// Whether the world view showing `camera` has its input locked.
    pub fn camera_input_locked(&self, camera: &str) -> bool {
        controls::camera_input_locked(&self.lua, camera)
    }

    /// Is (x, y) over the interface (a control other than a world view)?
    pub fn hit_interface(&self, x: f32, y: f32) -> LuaResult<bool> {
        controls::over_interface(&self.lua, x, y)
    }

    /// Whether the minimap is the topmost control at (x, y).
    pub fn hit_minimap(&self, x: f32, y: f32) -> LuaResult<bool> {
        controls::over_minimap(&self.lua, x, y)
    }

    /// Seconds of UI frames run so far (the user layer's clock).
    pub fn time(&self) -> f64 {
        self.lua.named_registry_value::<Option<f64>>("user.time").ok().flatten().unwrap_or(0.0)
    }

    /// What to draw this frame, back to front.
    pub fn draw_list(&self) -> LuaResult<Vec<controls::DrawItem>> {
        controls::draw_list(&self.lua, 0)
    }

    /// What head `head` draws this frame, back to front.
    pub fn head_draw_list(&self, head: usize) -> LuaResult<Vec<controls::DrawItem>> {
        controls::draw_list(&self.lua, head)
    }

    /// Controls in the tree, and how many of them are hidden (tests,
    /// profiling).
    pub fn control_count(&self) -> (usize, usize) {
        let c = controls::controls(&self.lua);
        (c.map.len(), c.map.values().filter(|c| c.hidden).count())
    }

    pub fn lua(&self) -> &Lua {
        &self.lua
    }
}

/// Runs interface Lua that isn't in the VFS (the console's `ui_lua`,
/// `--ui-lua`): translated from SupCom Lua first, as every game script is
/// (docs/architecture/lua-bridge.md), so it sees the same dialect as FAF's.
pub fn run_source(lua: &Lua, code: &str, name: &str) -> LuaResult<()> {
    load_source(lua, code, name)?.call(())
}

/// [`run_source`]'s chunk, translated and loaded but not run, to be called
/// with arguments (its `...`): the player bot's mode gets its core.
pub fn load_source(lua: &Lua, code: &str, name: &str) -> LuaResult<LuaFunction> {
    let code = crate::engine::lua_translation::translate(code);
    lua.load(code).set_name(name).into_function()
}

/// The `CreateUnit` console command (see [`console`]).
fn create_unit(lua: &Lua, args: &str) -> LuaResult<()> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let Some(&blueprint) = words.first() else {
        tracing::warn!(target: "lua", "CreateUnit: no blueprint id");
        return Ok(());
    };
    // Moho reads the numbers as whole ones (`atoi`): LOUD's dialog passes
    // the mouse position as it got it.
    let whole = |s: &str| s.parse::<f64>().ok().map(|v| v.trunc());
    let army = match words.get(1).and_then(|s| whole(s)) {
        Some(a) if a >= 0.0 => a as u32 + 1,
        // An observer's dialog sends -2 (its focus army -1, less one).
        Some(a) => {
            tracing::warn!(target: "lua", "CreateUnit: invalid army index ({a})");
            return Ok(());
        }
        None => match lua.named_registry_value::<i64>("user.focus_army") {
            Ok(a) if a >= 1 => a as u32,
            _ => return Ok(()),
        },
    };
    let at = match (words.get(2).and_then(|s| whole(s)), words.get(3).and_then(|s| whole(s))) {
        (Some(x), Some(y)) => Some((x as f32, y as f32)),
        _ => None,
    };
    let ground = match world_pick::ground_at(lua, "WorldCamera", at)? {
        None if at.is_some() => world_pick::ground_at(lua, "WorldCamera", None)?,
        p => p,
    };
    let Some(p) = ground else { return Ok(()) };
    let known = lua.globals().raw_get::<Option<LuaTable>>("__blueprints")?.and_then(|b| b.raw_get::<Option<LuaTable>>(blueprint.to_lowercase()).ok().flatten()).is_some();
    if !known {
        tracing::warn!(target: "lua", blueprint, "CreateUnit: no such unit");
        return Ok(());
    }
    orders::push(lua, UiOrder { spawn: Some(UiSpawn { blueprint: blueprint.to_string(), army, position: [p.x, p.y, p.z] }), ..Default::default() });
    Ok(())
}

/// Runs a console command line in the user layer (see [`UserVm::console`]);
/// FAF's `ConExecute` comes here too.
pub fn console(lua: &Lua, line: &str) -> LuaResult<()> {
    let line = line.trim();
    let (cmd, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(c, r)| (c, r.trim()));
    let import = || -> LuaResult<LuaFunction> { lua.globals().get("import") };
    match cmd.to_ascii_lowercase().as_str() {
        "ui_lua" => run_source(lua, rest, "=[console]")?,
        // Alt-F2 (`debug_create_unit`): the spawn menu, opened or closed.
        // MohoEngine.dll (0x1037e4d0) imports `/lua/ui/dialogs/createunit.lua`
        // and calls `CreateDialog(x, y)` with the mouse's screen position:
        // the base game's and LOUD's dialog opens there (and spawns there
        // through `CreateUnit`), FAF's takes no arguments. The sim checks
        // cheats when a spawn arrives.
        "popupcreateunitmenu" => {
            let dialog: LuaTable = import()?.call(callbacks::CreateUnitDialog::PATH)?;
            let g = lua.globals();
            let (x, y) = (g.raw_get::<Option<f32>>("__engine_mouse_x")?.unwrap_or(0.0), g.raw_get::<Option<f32>>("__engine_mouse_y")?.unwrap_or(0.0));
            callbacks::CreateUnitDialog::create_dialog(&dialog, x, y)?;
        }
        // `CreateUnit <id> [army] [x y]` ("spawn a unit by id at the mouse
        // cursor or specified location"; the base game's and LOUD's spawn
        // menu): MohoEngine.dll 0x103fb040. The army is 0-based (else the
        // focus army); x, y are whole screen pixels, put on the ground
        // through `WorldCamera` (else, or when that misses, the ground under
        // the mouse). An unknown blueprint sends nothing.
        "createunit" => create_unit(lua, rest)?,
        // `StartCommandMode order RULEUCC_Attack` / `build ueb0101`.
        "startcommandmode" => {
            let mut words = rest.split_whitespace();
            let (mode, name) = (words.next().unwrap_or("order"), words.next().unwrap_or(""));
            let cm: LuaTable = import()?.call(callbacks::Commandmode::PATH)?;
            let data = lua.create_table()?;
            data.set("name", name)?;
            callbacks::Commandmode::start_command_mode(&cm, mode, data)?;
        }
        // FAF's score board: an army's line, or the Observer line (-1).
        "setfocusarmy" => match rest.parse::<i64>() {
            Ok(index) => {
                user_api::request_focus_army(lua, index)?;
            }
            Err(_) => tracing::warn!(target: "lua", line, "SetFocusArmy: expected an army index"),
        },
        // Control groups live in FAF's selection.lua.
        "ui_makeselectionset" => {
            let sel: LuaTable = import()?.call("/lua/ui/game/selection.lua")?;
            callbacks::SelectionSets::add_current_selection_set(&sel, rest)?;
        }
        "ui_applyselectionset" => {
            let sel: LuaTable = import()?.call("/lua/ui/game/selection.lua")?;
            callbacks::SelectionSets::apply_selection_set(&sel, rest)?;
        }
        // Selected at once, as `UISelectionByCategory`: FAF's smart select
        // reads `GetSelectedUnits()` on the next line.
        "ui_selectbycategory" => selection::select_by_category_command(lua, rest)?,
        _ => {
            let queue: LuaTable = match lua.globals().raw_get::<Option<LuaTable>>("__engine_console")? {
                Some(q) => q,
                None => {
                    let q = lua.create_table()?;
                    lua.globals().raw_set("__engine_console", q.clone())?;
                    q
                }
            };
            queue.push(line)?;
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::sim::command::CommandKind as K;

    /// `--ui-lua` and the console's `ui_lua` take SupCom Lua (`!=`, `#`
    /// comments, bit operators), like any game script.
    #[test]
    fn run_source_translates_supcom_lua() {
        let lua = Lua::new();
        crate::engine::api::shims::register(&lua).unwrap();
        run_source(&lua, "# comment\nr = (1 != 2) and (6 & 3)", "=test").unwrap();
        assert_eq!(lua.globals().get::<i64>("r").unwrap(), 2);
    }

    #[test]
    fn transport_order_names_round_trip() {
        for (name, kind) in [
            ("UNITCOMMAND_TransportLoadUnits", K::TransportLoadUnits),
            ("UNITCOMMAND_TransportReverseLoadUnits", K::TransportReverseLoadUnits),
            ("UNITCOMMAND_TransportUnloadUnits", K::TransportUnloadUnits),
            ("UNITCOMMAND_TransportUnloadSpecificUnits", K::TransportUnloadSpecificUnits),
            ("UNITCOMMAND_DetachFromTransport", K::DetachFromTransport),
            ("RULEUCC_Ferry", K::Ferry),
            // The Unload button arms `RULEUCC_Transport`; its click unloads.
            ("RULEUCC_Transport", K::TransportUnloadUnits),
            ("UNITCOMMAND_Transport", K::TransportUnloadUnits),
        ] {
            assert_eq!(command_kind(name), Some(kind), "{name}");
        }
        assert_eq!(command_kind("UNITCOMMAND_Ferry"), Some(K::Ferry));
        assert!(command_kind("UNITCOMMAND_Dock").is_none());
    }

    /// The hover cursor only ever names caps moho answers with
    /// (`engine/User/CUIWorldView.lua` `GetRightMouseButtonOrder`, 8 names
    /// plus nil): units loading onto a transport read as
    /// `RULEUCC_CallTransport`; a transport picking units up (reverse load)
    /// or unloading reads as `RULEUCC_Transport`; anything else is nil.
    #[test]
    fn mouse_order_names_stay_inside_the_cursor_contract() {
        use std::collections::BTreeSet;
        let contract: BTreeSet<&str> = [
            "RULEUCC_Reclaim", "RULEUCC_Attack", "RULEUCC_Move", "RULEUCC_Guard", "RULEUCC_Repair", "RULEUCC_Capture", "RULEUCC_CallTransport",
            "RULEUCC_Transport",
        ]
        .into_iter()
        .collect();
        for kind in [K::Move, K::Attack, K::Guard, K::Reclaim, K::Repair, K::Capture, K::TransportLoadUnits, K::TransportReverseLoadUnits, K::TransportUnloadUnits, K::TransportUnloadSpecificUnits] {
            let name = UserVm::mouse_order_name(Some(kind)).expect("a cursor");
            assert!(contract.contains(name.as_str()), "{kind:?} -> {name}");
        }
        assert_eq!(UserVm::mouse_order_name(Some(K::TransportLoadUnits)).as_deref(), Some("RULEUCC_CallTransport"));
        assert_eq!(UserVm::mouse_order_name(Some(K::TransportReverseLoadUnits)).as_deref(), Some("RULEUCC_Transport"));
        assert_eq!(UserVm::mouse_order_name(Some(K::TransportUnloadUnits)), UserVm::mouse_order_name(Some(K::TransportUnloadSpecificUnits)));
        for kind in K::ALL {
            if !matches!(kind, K::Move | K::Attack | K::Guard | K::Reclaim | K::Repair | K::Capture | K::TransportLoadUnits | K::TransportReverseLoadUnits | K::TransportUnloadUnits | K::TransportUnloadSpecificUnits) {
                assert_eq!(UserVm::mouse_order_name(Some(kind)), None, "{kind:?} leaves the contract");
            }
        }
        assert_eq!(UserVm::mouse_order_name(None), None);
    }
}
