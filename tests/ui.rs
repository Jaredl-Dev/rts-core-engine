//! The user layer (moho's UI Lua state) with FAF's real scripts: it boots
//! `/lua/userInit.lua`, and FAF's `maui` classes build controls whose
//! layout comes out of the draw list. Needs FAF's Lua and game data.

use std::sync::Arc;

use mlua::prelude::*;
use rts_core_engine::engine;
use rts_core_engine::test_data::GameData;
use rts_core_engine::ui::controls::DrawItem;
use rts_core_engine::ui::UserVm;

fn vm() -> Option<UserVm> {
    // Fails without the game data (`RTS_SKIP_DATA_TESTS=1` skips instead).
    Some(vm_on(&rts_core_engine::test_data::require_game("UI tests")?))
}

/// The retail game's own Lua (its `bin/SupComDataPath.lua`, as the
/// campaign runs), or `None` without the retail install.
fn retail_vm() -> Option<UserVm> {
    Some(vm_on(&rts_core_engine::test_data::require_retail("retail UI tests")?))
}

fn vm_on(data: &rts_core_engine::test_data::GameData) -> UserVm {
    let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_max_level(tracing::Level::WARN).try_init();
    let engine = data.engine();
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    // A session always has a map and an army: FAF's game start
    // (`gamemain.lua` OnFirstUpdate, the score panel) reads both and errors
    // out half way without them. Tests that care set their own.
    use rts_core_engine::engine::sync::SyncValue as V;
    let s = |x: &str| V::Str(x.into());
    vm.set_scenario(&V::Table(vec![
        (s("name"), s("Test Map")),
        (s("type"), s("skirmish")),
        (s("size"), V::Table(vec![(V::Num(1.0), V::Num(1024.0)), (V::Num(2.0), V::Num(1024.0))])),
        (s("PlayableAreaWidth"), V::Num(1024.0)),
        (s("PlayableAreaHeight"), V::Num(1024.0)),
        (s("Options"), V::Table(vec![(s("Share"), s("ShareUntilDeath")), (s("Victory"), s("sandbox"))])),
    ]))
    .expect("scenario");
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).expect("armies");
    vm
}

#[test]
fn user_init_runs() {
    let Some(_vm) = vm() else { return };
}

/// `__EngineStats` has moho's `Frame` / `FPS` node, kept up by the frame
/// loop: AI-Uveso's interface hook formats it as a number (`%02d`).
#[test]
fn engine_stats_has_the_frame_rate() {
    let Some(vm) = vm() else { return };
    let read = r#"
        for _, a in __EngineStats.Children do
            if a.Name == 'Frame' then
                for _, b in a.Children do
                    if b.Name == 'FPS' then return b.Value end
                end
            end
        end
    "#;
    let before: Option<f64> = vm.lua().load(read).eval().unwrap();
    assert_eq!(before, Some(0.0));
    for _ in 0..70 {
        vm.frame(1.0 / 50.0).expect("frame");
    }
    let after: f64 = vm.lua().load(read).eval().unwrap();
    assert_eq!(after, 50.0);
    let s: String = vm.lua().load(format!("return string.format('FPS: %02d', (function() {read} end)())")).eval().unwrap();
    assert_eq!(s, "FPS: 50");
}

/// The node `group` / `name` of `__EngineStats` as `(Type, Value)`,
/// found as FAF's readers find it (by name, any order).
fn engine_stat(vm: &UserVm, path: &[&str]) -> (Option<String>, LuaValue) {
    let names = path.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ");
    vm.lua()
        .load(format!(
            "local node = __EngineStats
            for _, name in {{ {names} }} do
                local found
                for _, c in node.Children or {{}} do
                    if c.Name == name then found = c break end
                end
                if not found then return nil, nil end
                node = found
            end
            return node.Type, node.Value"
        ))
        .eval()
        .unwrap()
}

/// `__EngineStats`' `EntityCount` holds the sim's counts, carried in the
/// snapshot: FAF's performance tracking (`/lua/system/performance.lua`)
/// samples `Unit` once a second, as read here with its own loop.
#[test]
fn engine_stats_count_the_sims_entities() {
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else {
        return;
    };
    let mut engine = data.engine();
    let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    let (sink, rx, _request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    engine
        .sim_lua()
        .load("for i = 1, 3 do CreateUnitHPR('uel0201', 'ARMY_1', 400 + 5 * i, GetTerrainHeight(400, 640), 640, 0, 0, 0) end")
        .exec()
        .unwrap();
    let mut counts = None;
    for _ in 0..3 {
        engine.tick().expect("tick");
        while let Ok(mut snap) = rx.try_recv() {
            drop(snap.ticket.take());
            counts = Some(snap.engine_counts);
        }
    }
    let counts = counts.expect("a snapshot");
    assert_eq!(counts.units, 3);
    assert!(counts.props > 0, "the map's props: {counts:?}");

    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    for name in ["Unit", "Projectile", "Prop", "Shield", "Other"] {
        assert_eq!(engine_stat(&vm, &["EntityCount", name]), (Some("Integer".into()), LuaValue::Number(0.0)), "{name}");
    }
    vm.set_engine_counts(&counts).unwrap();
    let unit_count: f64 = vm
        .lua()
        .load(
            r#"
            local engineStats = __EngineStats
            local unitCount = 0
            for k, stat in engineStats.Children do
                if stat.Name == 'EntityCount' then
                    for _, entry in stat.Children do
                        if entry.Name == 'Unit' then
                            unitCount = entry.Value
                        end
                    end
                end
            end
            return unitCount
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(unit_count, 3.0);
    assert_eq!(engine_stat(&vm, &["EntityCount", "Prop"]).1, LuaValue::Number(counts.props.into()));
}

/// `__EngineStats`' `Camera` / `Cursor`: over water `Position` is on the
/// surface and `Elevation` the sea floor under it, as in the real game
/// (FAF probe `probe_engine_stats` on Seton's: surface 17.5, elevation
/// 4.75). FAF's `GetMouseTerrainElevation` (userInit.lua) and the water
/// depth indicator's read (`/lua/ui/game/cursor/depth.lua`) get numbers.
#[test]
fn engine_stats_cursor_is_over_the_sea_floor() {
    use glam::Vec3;
    use rts_core_engine::engine::snapshot::TerrainView;
    use rts_core_engine::ui::world_pick::PickView;
    let Some(vm) = vm() else { return };
    let elevation = "return GetMouseTerrainElevation()";
    assert_eq!(vm.lua().load(elevation).eval::<f64>().unwrap(), 0.0, "a number before the mouse is over the world");
    // A camera 50 above (10, 3, 20) looking straight down at a sea floor
    // at 3 under water at 10; the mouse in the middle of the view.
    let eye = Vec3::new(10.0, 53.0, 20.0);
    let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(10.0, 3.0, 20.0), Vec3::NEG_Z);
    let proj = glam::camera::rh::proj::directx::perspective(1.0, 1.0, 1.0, 1000.0);
    let terrain = TerrainView { width: 64, height: 64, heights: vec![3.0; 65 * 65], water: Some(10.0), map: None };
    vm.set_pick_views(vec![PickView { camera: "WorldCamera".into(), head: 0, origin: [0.0, 0.0], view_proj: proj * view, inv_view_proj: (proj * view).inverse(), screen: [200.0, 200.0], ui_scale: 2.0, target_y: 3.0, distance: 50.0, terrain: Some(Arc::new(terrain)) }]);
    vm.lua().load("rawset(_G, '__engine_mouse_x', 50) rawset(_G, '__engine_mouse_y', 50)").exec().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    let got: f64 = vm.lua().load(elevation).eval().unwrap();
    assert!((got - 3.0).abs() < 1e-4, "{got}");
    assert_eq!(engine_stat(&vm, &["Camera", "Cursor", "Elevation"]).0.as_deref(), Some("Float"));
    let (kind, position) = engine_stat(&vm, &["Camera", "Cursor", "Position"]);
    assert_eq!(kind.as_deref(), Some("String"));
    assert_eq!(position.as_string().map(|s| s.to_string_lossy()).as_deref(), Some("x=10.00,y=10.00,z=20.00"));
    // depth.lua's read: every entry of the cursor node by name.
    let depth: f64 = vm
        .lua()
        .load(
            r#"
            local cursor = { }
            for _, a in __EngineStats.Children do
                if a.Name == 'Camera' then
                    for _, b in a.Children do
                        if b.Name == 'Cursor' then
                            for _, c in b.Children do
                                cursor[c.Name] = c.Value
                            end
                            break
                        end
                    end
                end
            end
            return cursor.Elevation
            "#,
        )
        .eval()
        .unwrap();
    assert!((depth - 3.0).abs() < 1e-4, "{depth}");
}

/// `__EngineStats`' `Heap` / `Committed`, `Total` and `InUse` are moho's strings
/// (`315.3M`), here the process's memory, from the first frame: FAF's
/// session logger (`/lua/system/logger.lua`) formats them with `%s`.
#[test]
fn engine_stats_heap_is_the_process_memory() {
    let Some(vm) = vm() else { return };
    vm.frame(1.0 / 60.0).unwrap();
    for name in ["Committed", "Total", "InUse"] {
        let (kind, value) = engine_stat(&vm, &["Heap", name]);
        assert_eq!(kind.as_deref(), Some("String"));
        let value = value.as_string().map(|s| s.to_string_lossy()).unwrap_or_default();
        let mb: f64 = value.strip_suffix('M').and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name}: {value}"));
        assert!(mb > 1.0, "{name}: {value}");
    }
    let line: String = vm
        .lua()
        .load(
            r#"
            local heapCommitted, heapTotal = 0, 0
            for _, a in pairs(__EngineStats.Children) do
                if a.Name == 'Heap' then
                    for _, b in pairs(a.Children) do
                        if b.Name == 'Committed' then heapCommitted = b.Value end
                        if b.Name == 'Total' then heapTotal = b.Value end
                    end
                end
            end
            return string.format("Heap: %s / %s", heapTotal, heapCommitted)
            "#,
        )
        .eval()
        .unwrap();
    assert!(line.starts_with("Heap: ") && line.ends_with('M') && !line.contains("0.000M"), "{line}");
}

/// AI-Uveso's interface hook (`hook/lua/ui/game/gamemain.lua`) reads
/// `Instance Counts`, `Heap` and `Frame` and formats them once a game
/// minute; its own code, cut from the mod, runs once here and gets
/// numbers for every `%d` (missing classes stay its 0).
#[test]
fn engine_stats_feed_ai_uvesos_report() {
    use rts_core_engine::test_data::{AI_UVESO, require_game, require_vault};
    let Some(data) = require_game("UI tests") else {
        return;
    };
    let Some(vault) = require_vault("AI-Uveso's report", &[AI_UVESO]) else {
        return;
    };
    let hook = std::fs::read_to_string(vault.join(AI_UVESO).join("hook/lua/ui/game/gamemain.lua")).expect("AI-Uveso's interface hook");
    let mut engine = data.engine();
    let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    let (sink, rx, _request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    engine
        .sim_lua()
        .load("CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0) ForkThread(function() WaitSeconds(100) end)")
        .exec()
        .unwrap();
    let mut counts = None;
    for _ in 0..3 {
        engine.tick().expect("tick");
        while let Ok(mut snap) = rx.try_recv() {
            drop(snap.ticket.take());
            counts = Some(snap.engine_counts);
        }
    }
    let counts = counts.expect("a snapshot");
    assert!(counts.lua_threads >= 1 && counts.platoons >= 1, "{counts:?}");
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    vm.set_engine_counts(&counts).unwrap();
    for _ in 0..70 {
        vm.frame(1.0 / 50.0).unwrap();
    }
    // The thread's body from its counters to its report, run once, an
    // hour and two minutes in.
    let start = hook.find("local CTask, CTaskThread").expect("the hook's counters");
    let end = hook.find(",Entity, Prop, CScriptObject, CTask, CTaskThread, CLuaTask, CDecalHandle, ReconBlip))").expect("the hook's report") + ",Entity, Prop, CScriptObject, CTask, CTaskThread, CLuaTask, CDecalHandle, ReconBlip))".len();
    let body = hook[start..end].replacen("while true do", "do", 1);
    let chunk = format!(
        "local out = {{}}
        local function SPEW(s) table.insert(out, s) end
        local function GetGameTimeSeconds() return 3725.5 end
        {body}
        end end
        return out[1], out[2]"
    );
    let (first, second): (String, String) = vm.lua().load(chunk).eval().expect("AI-Uveso's report");
    eprintln!("{first}\n{second}");
    assert!(first.contains("Unit: 01") && first.contains("FPS: 50") && !first.contains("Memory: 0.000M"), "{first}");
    let entities = counts.units + counts.projectiles + counts.props + counts.shields + counts.other;
    assert!(second.contains(&format!("Entity: {entities:05}")) && second.contains(&format!("Prop: {:05}", counts.props)), "{second}");
    assert!(second.contains("CTask: 00000") && second.contains("ReconBlip: 00000"), "{second}");
}

/// FAF's in-game tabs label their exit `_Exit_to_Windows`: Windows
/// keeps that; elsewhere it reads like the main menu's `_Exit`.
#[test]
fn in_game_exit_label_matches_the_platform() {
    let Some(vm) = vm() else { return };
    let loc = |key: &str| -> String {
        vm.lua().load(format!("return LOC('{key}')")).eval().expect("LOC")
    };
    #[cfg(windows)]
    assert_eq!(loc("<LOC _Exit_to_Windows>"), "Exit to Windows");
    #[cfg(not(windows))]
    {
        assert_eq!(loc("<LOC _Exit_to_Windows>"), loc("<LOC _Exit>Exit"));
        assert_eq!(loc("<LOC _Exit_to_Windows>Exit to FAF"), loc("<LOC _Exit>Exit"));
    }
}

/// A fresh profile has FAF's option defaults, as the front end leaves it:
/// worldview reads the selection thresholds unguarded.
#[test]
fn fresh_profile_has_option_defaults() {
    let Some(vm) = vm() else { return };
    let tolerance: i64 = vm
        .lua()
        .load("return import('/lua/user/prefs.lua').GetFieldFromCurrentProfile('options').selection_threshold_regular")
        .eval()
        .expect("options");
    assert_eq!(tolerance, 10);
}

/// `GetOptions` reads the current profile's options, where FAF's options
/// dialog writes them (`Prefs.SetOption` -> `SetToCurrentProfile`).
#[test]
fn get_options_reads_the_profile() {
    let Some(vm) = vm() else { return };
    let eta: Option<bool> = vm
        .lua()
        .load("import('/lua/user/prefs.lua').SetOption('display_eta', false) return GetOptions('display_eta')")
        .eval()
        .expect("options");
    assert_eq!(eta, Some(false));
}

/// `Prefs.SetOption` runs the option's setter: `GetPreference` hands out
/// copies, so optionslogic sees the new value differ from the stored one.
#[test]
fn set_option_applies_the_option() {
    let Some(vm) = vm() else { return };
    vm.take_console().unwrap(); // (FAF's start-up settings)
    vm.lua().load("import('/lua/user/prefs.lua').SetOption('strat_icon_scale', 2)").exec().unwrap();
    assert_eq!(vm.take_console().unwrap(), vec!["ui_StrategicIconScale 2".to_string()]);
    let scale: f64 = vm.lua().load("return GetOptions('strat_icon_scale')").eval().unwrap();
    assert_eq!(scale, 2.0);
}

/// FAF's Bitmap / Text / LayoutHelpers place controls where FAF's layout
/// says: a bitmap at its texture's size, docked to the frame's corner, and a
/// text right of it sized by its font.
#[test]
fn maui_layout_comes_out_in_the_draw_list() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Bitmap = import('/lua/maui/bitmap.lua').Bitmap
            local Text = import('/lua/maui/text.lua').Text
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local frame = GetFrame(0)
            local bg = Bitmap(frame, '/textures/ui/common/game/economic-overlay/econ_bmp_m.dds')
            LayoutHelpers.AtLeftTopIn(bg, frame, 10, 20)
            local label = Text(bg)
            label:SetFont('Arial', 14)
            label:SetText('Mass 123')
            label:SetColor('ffb7e75f')
            LayoutHelpers.RightOf(label, bg, 4)
            "#,
        )
        .exec()
        .expect("build UI");
    let items = vm.draw_list().unwrap();
    eprintln!("{items:#?}");
    let quad = items.iter().find_map(|i| match i {
        DrawItem::Quad { rect, texture: Some(t), .. } => Some((rect, t)),
        _ => None,
    });
    let (rect, tex) = quad.expect("the bitmap draws");
    assert!(tex.contains("econ_bmp_m"));
    assert_eq!(rect[0], 10.0);
    assert_eq!(rect[1], 20.0);
    assert!(rect[2] > rect[0] && rect[3] > rect[1], "sized by its texture: {rect:?}");
    let text = items.iter().find_map(|i| match i {
        DrawItem::Text { rect, text, .. } => Some((rect, text)),
        _ => None,
    });
    let (trect, s) = text.expect("the text draws");
    assert_eq!(s, "Mass 123");
    assert!(trect[0] >= rect[2], "right of the bitmap: {trect:?} vs {rect:?}");
    assert!(trect[2] - trect[0] > 30.0, "width from the font: {trect:?}");
}

/// `GetResourceSharing` reads the focus army's overflow flag from the beat;
/// an observer gets false, as in moho.
#[test]
fn resource_sharing_is_the_focus_armys() {
    let Some(vm) = vm() else { return };
    vm.set_armies(&two_armies(false)).unwrap();
    let econ = |army, resource_sharing| rts_core_engine::engine::snapshot::ArmyEconomy { army, mass: [0.0; 6], energy: [0.0; 6], resource_sharing };
    vm.beat(1, &[econ(1, true), econ(2, false)]).expect("beat");
    let ask = |focus: i64| -> bool {
        vm.lua().load(format!("SetFocusArmy({focus}) return GetResourceSharing()")).eval().unwrap()
    };
    assert!(ask(1), "army 1 shares");
    assert!(!ask(2), "army 2 turned it off");
    assert!(!ask(-1), "observer");
}

/// FAF's own economy bar (`/lua/ui/game/economy.lua`, built as part of the
/// game interface) shows the economy after a beat.
#[test]
fn faf_economy_bar_builds() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("FAF economy bar");
    // Past the loading screen and the opening animations.
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).expect("frame");
    }
    let items = vm.draw_list().unwrap();
    eprintln!("economy bar: {} draw items", items.len());
    assert!(items.len() > 5);
    // A beat with an economy: FAF's beat function writes the numbers.
    let econ = rts_core_engine::engine::snapshot::ArmyEconomy { army: 1, mass: [500.0, 650.0, 1.3, 2.0, 0.8, 120.0], energy: [3000.0, 4000.0, 20.0, 5.0, 5.0, 0.0], resource_sharing: true };
    vm.beat(50, &[econ]).expect("beat");
    vm.frame(0.1).expect("frame");
    let texts = |vm: &rts_core_engine::ui::UserVm| -> Vec<String> {
        vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
            DrawItem::Text { text, .. } => Some(text),
            _ => None,
        }).collect()
    };
    let shown = texts(&vm);
    eprintln!("economy texts: {shown:?}");
    assert!(shown.iter().any(|t| t.contains("500")), "stored mass shown: {shown:?}");
    assert!(shown.iter().any(|t| t == "120"), "reclaimed mass total shown: {shown:?}");
    // 3 more mass reclaimed each tick: +30/s in the reclaim column, and
    // the income column still shows the 13/s generated: the sim's income
    // includes the last tick's reclaim (4.3 a tick), which FAF's panel
    // takes back out (its first beat counts the whole starting total as one
    // tick's reclaim, so look at the third).
    for (tick, total) in [(51, 123.0), (52, 126.0)] {
        let econ = rts_core_engine::engine::snapshot::ArmyEconomy { mass: [500.0, 650.0, 4.3, 2.0, 0.8, total], ..econ };
        vm.beat(tick, &[econ]).expect("beat");
        vm.frame(0.1).expect("frame");
    }
    let shown = texts(&vm);
    eprintln!("economy texts: {shown:?}");
    assert!(shown.iter().any(|t| t == "+30"), "reclaim rate: {shown:?}");
    assert!(shown.iter().any(|t| t == "+13"), "generated income unchanged by reclaim: {shown:?}");
}

#[test]
#[ignore]
fn debug_doscript() {
    let Some(vm) = vm() else { return };
    let path = std::env::var("UI_DOSCRIPT").unwrap_or_default();
    let r: String = vm.lua().load(format!("local ok, e = pcall(import, '{path}') return tostring(ok) .. ' ' .. tostring(e)")).eval().unwrap();
    eprintln!("DOSCRIPT {r}");
}

/// FAF's whole in-game interface (`gamemain.CreateUI`), unchanged.
#[test]
fn faf_game_ui_builds() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("the game interface");
    // Seven seconds of frames: the loading screen fades (1.5 s + 2 s), then
    // the interface's opening animations run.
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).expect("frame");
    }
    let items = vm.draw_list().unwrap();
    eprintln!("game UI: {} draw items", items.len());
    assert!(items.len() > 50);
}

/// A game whose sim set `Sync.CampaignMode` before the interface started
/// (co-op missions, survival maps such as Survival Horde EE): FAF's
/// `CreateGameInterface` leaves the panels showing (a campaign never runs
/// the opening animation that un-hides them) and `CreateUI` makes the
/// objectives panel. A skirmish starts hidden and animates in.
#[test]
fn campaign_mode_is_known_when_the_game_ui_is_built() {
    let hidden_at_start = |campaign: bool| -> Option<(bool, bool)> {
        let vm = vm()?;
        vm.set_screen(1280.0, 720.0).unwrap();
        vm.start_hud_with(campaign).expect("the game interface");
        let hidden: bool = vm.lua().load("return import('/lua/ui/game/gamemain.lua').gameUIHidden").eval().unwrap();
        let objectives: bool = vm.lua().load("return import('/lua/ui/game/objectives2.lua').controls.bg ~= nil and import('/lua/ui/game/objectives2.lua').controls.bg ~= false").eval().unwrap();
        Some((hidden, objectives))
    };
    let Some(skirmish) = hidden_at_start(false) else { return };
    let campaign = hidden_at_start(true).unwrap();
    assert_eq!(skirmish, (true, false), "a skirmish's panels start hidden for the opening animation, with no objectives panel");
    assert_eq!(campaign, (false, true), "a campaign's panels show from the start, with the objectives panel");
}

/// Mouse input: a FAF `Button` gets its click (press posts a dragger,
/// release over it fires `OnClick`), clicks over the world view are the
/// world's, clicks on panels are the interface's.
#[test]
fn clicks_reach_faf_buttons_and_the_world_gets_the_rest() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.lua()
        .load(
            r#"
            local Button = import('/lua/maui/button.lua').Button
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local tex = '/textures/ui/common/game/economic-overlay/econ_bmp_m.dds'
            local b = Button(GetFrame(0), tex, tex, tex, tex)
            LayoutHelpers.AtLeftTopIn(b, GetFrame(0), 600, 300)
            b.Width:Set(40) b.Height:Set(20)
            b.Depth:Set(100000)
            rawset(_G, 'Clicked', 0)
            b.OnClick = function(self) rawset(_G, 'Clicked', rawget(_G, 'Clicked') + 1) end
            "#,
        )
        .exec()
        .unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    assert!(vm.mouse(MouseEvent::Move, 610.0, 305.0, Modifiers::default()).unwrap(), "over the button");
    assert!(vm.mouse(MouseEvent::Press(1), 610.0, 305.0, left).unwrap());
    assert!(vm.mouse(MouseEvent::Release(1), 610.0, 305.0, Modifiers::default()).unwrap());
    let clicked: i64 = vm.lua().globals().raw_get("Clicked").unwrap();
    assert_eq!(clicked, 1, "OnClick ran once");
    // Mid-screen, away from panels: the world view, so not the interface's.
    assert!(!vm.mouse(MouseEvent::Press(1), 640.0, 500.0, left).unwrap(), "clicks on the world go to the world");
    vm.mouse(MouseEvent::Release(1), 640.0, 500.0, Modifiers::default()).unwrap();
    // The economy bar (top left) is the interface's.
    assert!(vm.mouse(MouseEvent::Press(1), 60.0, 20.0, left).unwrap(), "clicks on a panel stay in the interface");
}

/// Selecting units runs FAF's `OnSelectionChanged`: the unit panels (orders,
/// construction, unit view) appear for a selected engineer.
#[test]
fn selecting_an_engineer_shows_faf_unit_panels() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let before = vm.draw_list().unwrap().len();
    vm.update_units(&[UnitInfo { id: 7, blueprint: "uel0105".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[7]).expect("OnSelectionChanged");
    for _ in 0..60 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let after = vm.draw_list().unwrap().len();
    eprintln!("draw items: {before} without a selection, {after} with an engineer selected");
    assert!(after > before + 20, "the unit panels appeared ({before} -> {after})");
    vm.set_selection(&[]).expect("deselect");
}

/// Orders from the interface come out for the engine: a factory build
/// (`IssueBlueprintCommand`), a stop, and FAF's command mode for a targeted
/// order.
#[test]
fn interface_orders_reach_the_engine() {
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    vm.lua()
        .load(
            r#"
            IssueBlueprintCommand('UNITCOMMAND_BuildFactory', 'uel0201', 3, false)
            IssueCommand(GetUnitCommandFromCommandCap('RULEUCC_Stop'))
            import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Attack' })
            "#,
        )
        .exec()
        .unwrap();
    let orders = vm.take_orders().unwrap();
    assert_eq!(orders.len(), 2, "{orders:?}");
    assert_eq!((orders[0].command.as_str(), orders[0].blueprint.as_deref(), orders[0].count), ("UNITCOMMAND_BuildFactory", Some("uel0201"), 3));
    assert_eq!(rts_core_engine::ui::command_kind(&orders[1].command), Some(rts_core_engine::engine::sim::command::CommandKind::Stop));
    assert!(vm.take_orders().unwrap().is_empty(), "taken once");
    assert_eq!(vm.command_mode().unwrap(), Some(("order".to_string(), "RULEUCC_Attack".to_string())));
    vm.end_command_mode(true).unwrap();
    assert_eq!(vm.command_mode().unwrap(), None);
}

/// An order given in FAF's command mode is reported back
/// (`OnCommandIssued`): FAF ends the mode, unless the order was shift-queued.
#[test]
fn issued_orders_end_command_mode() {
    use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
    use rts_core_engine::engine::sim::math::FxVec3;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    // (The interface fades in over its first seconds.)
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    // The mouse over the world (FAF's area-attack dragger hit-tests views).
    vm.mouse(rts_core_engine::ui::controls::MouseEvent::Move, 640.0, 500.0, Default::default()).unwrap();
    let start = "import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Attack' })";
    vm.lua().load(start).exec().unwrap();
    let at = CommandTarget::Ground(FxVec3::from_f64(100.0, 10.0, 100.0));
    vm.command_issued(CommandKind::Attack, at, true, None, 1, &[], None, 1).unwrap();
    assert!(vm.command_mode().unwrap().is_some(), "a queued order keeps the mode");
    vm.command_issued(CommandKind::Attack, at, false, None, 1, &[], None, 1).unwrap();
    assert_eq!(vm.command_mode().unwrap(), None, "an order ends it");
    // A build mode click on a spot that is refused.
    vm.lua().load("import('/lua/ui/game/commandmode.lua').StartCommandMode('build', { name = 'ueb1101' })").exec().unwrap();
    vm.build_refused(true).unwrap();
    assert!(vm.command_mode().unwrap().is_some(), "kept with Shift held");
    vm.build_refused(false).unwrap();
    assert_eq!(vm.command_mode().unwrap(), None, "ended without");
}

/// Pause both ways: FAF's pause button asks the engine
/// (`SessionRequestPause`), and an engine pause runs FAF's OnPause /
/// OnUserPause (`SessionIsPaused` follows).
#[test]
fn pause_reaches_both_sides() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    vm.lua().load("SessionRequestPause()").exec().unwrap();
    assert!(vm.lua().load("return SessionIsPaused()").eval::<bool>().unwrap(), "the request shows at once");
    assert_eq!(vm.take_pause_request().unwrap(), Some(true));
    assert_eq!(vm.take_pause_request().unwrap(), None, "taken once");
    vm.set_paused(true).expect("FAF's OnPause / OnUserPause run");
    assert!(vm.lua().load("return SessionIsPaused()").eval::<bool>().unwrap());
    vm.set_paused(false).expect("FAF's OnResume runs");
    assert!(!vm.lua().load("return SessionIsPaused()").eval::<bool>().unwrap());
}

/// Shift's command graph and a window resize reach FAF without errors
/// (`OnCommandGraphShow`, `OnApplicationResize`).
#[test]
fn command_graph_and_resize_run() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    vm.command_graph_show(true).expect("FAF's OnCommandGraphShow(true)");
    vm.command_graph_show(false).expect("FAF's OnCommandGraphShow(false)");
    vm.application_resized(1600.0, 900.0).expect("FAF's OnApplicationResize");
}

/// Keys run FAF's key map: S on a selected tank is FAF's stop (an order
/// for the engine); unbound keys are nobody's.
#[test]
fn keys_run_faf_key_actions() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    // The first frame unlocks input (FAF's OnFirstUpdate ends the start-up input lock).
    vm.frame(1.0 / 60.0).unwrap();
    vm.update_units(&[UnitInfo { id: 3, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[3]).unwrap();
    vm.take_orders().unwrap();
    assert!(vm.key("S", false, false, false).unwrap(), "S is bound");
    let orders = vm.take_orders().unwrap();
    assert!(orders.iter().any(|o| rts_core_engine::ui::command_kind(&o.command) == Some(rts_core_engine::engine::sim::command::CommandKind::Stop)), "{orders:?}");
    assert!(!vm.key("Pause", true, true, true).unwrap_or(false), "Ctrl-Alt-Shift-Pause isn't bound");
    // Ctrl-1 / 1: FAF's control group 1 holds and restores the selection.
    assert!(vm.key("1", true, false, false).unwrap(), "Ctrl-1 sets group 1");
    vm.set_selection(&[]).unwrap();
    vm.take_selection_request().unwrap();
    assert!(vm.key("1", false, false, false).unwrap(), "1 recalls group 1");
    assert_eq!(vm.take_selection_request().unwrap(), Some(vec![3]), "group 1 reselected");
}

/// A player's Game.prefs key bindings apply (FAF's keymapper merges the
/// profile's UserKeyMap over the preset): K bound to stop stops; console
/// actions (control groups) run through FAF's selection sets.
#[test]
fn game_prefs_key_bindings_apply() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let path = std::env::temp_dir().join(format!("rts-core-engine-test-{}.prefs", std::process::id()));
    std::fs::write(&path, "profile = {\n    current = 'player',\n    profiles = {\n        player = { Name = 'Player', UserKeyMap = { ['K'] = 'stop' } },\n    },\n}\n").unwrap();
    vm.load_prefs(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    // The first frame unlocks input (FAF's OnFirstUpdate ends the start-up input lock).
    vm.frame(1.0 / 60.0).unwrap();
    vm.update_units(&[UnitInfo { id: 3, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[3]).unwrap();
    vm.take_orders().unwrap();
    assert!(vm.key("K", false, false, false).unwrap(), "K is bound by the prefs");
    let orders = vm.take_orders().unwrap();
    assert!(orders.iter().any(|o| rts_core_engine::ui::command_kind(&o.command) == Some(rts_core_engine::engine::sim::command::CommandKind::Stop)), "{orders:?}");
    // (A profile's UserKeyMap is the whole map, as in FAF: S isn't bound.)
    assert!(!vm.key("S", false, false, false).unwrap());
    // Engine console commands are handed to the renderer.
    vm.take_console().unwrap(); // (FAF's start-up settings)
    vm.console("UI_TrackUnit").unwrap();
    assert_eq!(vm.take_console().unwrap(), vec!["UI_TrackUnit".to_string()]);
}

/// FAF's camera API reads the renderer's camera and asks it to move: zoom
/// slider keys (W zooms out), SetZoom, UIZoomTo (control group double tap),
/// and ConExecute reaches the console (FAF's zoom speed option).
#[test]
fn camera_api_drives_the_camera() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    // The first frame unlocks input (FAF's OnFirstUpdate ends the start-up input lock).
    vm.frame(1.0 / 60.0).unwrap();
    vm.set_camera_states(&[rts_core_engine::ui::CameraState { name: "WorldCamera".into(), focus: [500.0, 20.0, 500.0], zoom: 200.0, min: 8.0, max: 1100.0, pitch: 60f32.to_radians(), heading: std::f32::consts::PI, moving: false }]).unwrap();
    // FAF's world view asks for its zoom-out room (gamemain.defaultZoom);
    // the minimap's requests are its own camera's (it registers with 1.4
    // too, then sets 1.0 a frame in), never the main camera's.
    let start = vm.take_camera_requests().unwrap();
    let mults = |camera: &str| start.iter().filter(|r| r.camera.as_deref().unwrap_or("WorldCamera") == camera).filter_map(|r| r.max_zoom_mult).collect::<Vec<_>>();
    assert_eq!(mults("WorldCamera"), [1.4]);
    assert!(mults("MiniMap").iter().all(|&m| m == 1.4 || m == 1.0), "{:?}", mults("MiniMap"));
    let zoom: f64 = vm.lua().load("return GetCamera('WorldCamera'):GetZoom()").eval().unwrap();
    assert_eq!(zoom, 200.0);
    // A live camera (FAF's reclaim labels only update while it is).
    let destroyed: bool = vm.lua().load("return IsDestroyed(GetCamera('WorldCamera'))").eval().unwrap();
    assert!(!destroyed, "the world camera reads as destroyed");
    vm.lua().load("GetCamera('WorldCamera'):SetZoom(80, 0)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].zoom, r[0].camera.as_deref()), (Some(80.0), Some("WorldCamera")));
    assert!(vm.key("W", false, false, false).unwrap(), "W is FAF's zoom out");
    let r = vm.take_camera_requests().unwrap();
    assert!(r.iter().any(|r| r.zoom.is_some_and(|z| z > 200.0)), "zoomed out: {r:?}");
    let tank = |id, position| UnitInfo { id, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position, work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.update_units(&[tank(3, [300.0, 20.0, 700.0]), tank(4, [340.0, 44.0, 700.0])]).unwrap();
    vm.lua().load("UIZoomTo({ GetUnitById('3') }, 0)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    // At the unit's own height, or the view comes to rest beside it on high ground.
    assert_eq!(r.last().and_then(|r| r.focus), Some([300.0, 20.0, 700.0]));
    // The units' box widened 20 each way (the real game's, probe_select_zoom).
    assert_eq!(r.last().and_then(|r| r.zoom), Some(40.0));
    // UISelectAndZoomTo (the avatars): selects the unit and frames it as UIZoomTo does.
    let zoom_to = r.last().and_then(|r| r.zoom);
    vm.lua().load("UIZoomTo({ GetUnitById('3'), GetUnitById('4') }, 0)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!(r.last().map(|r| (r.focus, r.zoom)), Some((Some([320.0, 32.0, 700.0]), Some(80.0))), "two units: the middle of their box");
    vm.lua().load("SelectUnits(nil); UISelectAndZoomTo(GetUnitById('3'), 1)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!(r.last().map(|r| (r.focus.map(|f| (f[0], f[2])), r.zoom, r.seconds)), Some((Some((300.0, 700.0)), zoom_to, 1.0)));
    let selected: String = vm.lua().load("local s = GetSelectedUnits(); return s and s[1]:GetEntityId() or 'none'").eval().unwrap();
    assert_eq!(selected, "3");
    // TrackEntities takes user units or the sim's entity ids
    // (`usercamera.lua`'s CAMERA_TRACK_ENTITIES), for any named camera.
    // (A world view makes its camera, as moho's do.)
    vm.lua().load("local Control = import('/lua/maui/control.lua').Control; local V = ClassUI(moho.UIWorldView, Control) {}; V(GetFrame(0), 'PiP1', 1, false)").exec().unwrap();
    vm.lua().load("GetCamera('PiP1'):TrackEntities({ GetUnitById('3'), '7', 9 }, 40, 2)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].camera.as_deref(), r[0].track.as_deref(), r[0].zoom, r[0].seconds), (Some("PiP1"), Some(&[3, 7, 9][..]), Some(40.0), 2.0));
    vm.lua().load("GetCamera('PiP1'):TrackEntities({})").exec().unwrap();
    assert!(vm.take_camera_requests().unwrap().is_empty(), "nothing to follow asks for nothing");
    vm.take_console().unwrap(); // (FAF's start-up settings)
    vm.lua().load("ConExecute('cam_ZoomAmount 0.5')").exec().unwrap();
    assert_eq!(vm.take_console().unwrap(), vec!["cam_ZoomAmount 0.5".to_string()]);
}

/// `WaitFor(camera)` waits for the camera's timed move (UserCamera.lua's
/// `WaitForCamera`, whose end tells the sim's cinematic to go on): while the
/// move waits for the renderer and while the renderer has it under way, not
/// at once.
#[test]
fn wait_for_a_camera_waits_for_its_move() {
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let state = |moving| rts_core_engine::ui::CameraState { name: "WorldCamera".into(), focus: [500.0, 20.0, 500.0], zoom: 200.0, min: 8.0, max: 1100.0, pitch: 1.2, heading: std::f32::consts::PI, moving };
    vm.set_camera_states(&[state(false)]).unwrap();
    vm.take_camera_requests().unwrap();
    vm.lua()
        .load("__wait_test = 'waiting'; ForkThread(function() local c = GetCamera('WorldCamera'); c:MoveTo({ 300, 0, 300 }, { 0, 1, 0 }, 50, 2); WaitFor(c); __wait_test = 'done' end)")
        .exec()
        .unwrap();
    let progress = || vm.lua().load("return __wait_test").eval::<String>().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_eq!(progress(), "waiting", "the move hasn't reached the renderer");
    assert!(vm.take_camera_requests().unwrap().iter().any(|r| r.seconds == 2.0), "the move reaches the renderer");
    vm.set_camera_states(&[state(true)]).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_eq!(progress(), "waiting", "the move is under way");
    vm.set_camera_states(&[state(false)]).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_eq!(progress(), "done", "the move ended");
    // A snap has nothing to wait for.
    vm.lua().load("__wait_test = 'waiting'; ForkThread(function() local c = GetCamera('WorldCamera'); c:SnapTo({ 1, 0, 1 }, { 0, 1, 0 }, 50); WaitFor(c); __wait_test = 'done' end)").exec().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_eq!(progress(), "done");
}

/// `SnapTo` / `MoveTo` hand the camera their orientation (heading, pitch,
/// radians; the roll is unused), as FAF's camera markers, zoom pop and
/// `RestoreCameraPosition` give it, and `SaveSettings` reads the pitch back
/// in radians for `RestoreSettings` / `MoveTo` (moho 0x7b02d0, 0x7b44f0,
/// 0x7b46e0).
#[test]
fn camera_orientation_reaches_the_camera() {
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    vm.set_camera_states(&[rts_core_engine::ui::CameraState { name: "WorldCamera".into(), focus: [500.0, 20.0, 500.0], zoom: 200.0, min: 8.0, max: 1100.0, pitch: 1.2, heading: std::f32::consts::PI, moving: false }]).unwrap();
    vm.take_camera_requests().unwrap();
    // A table (a marker's orientation) or a Vector (FAF's zoom pop).
    vm.lua().load("GetCamera('WorldCamera'):SnapTo({ 386, 21, 700 }, { 1.5, 0.2, 0 }, 18)").exec().unwrap();
    vm.lua().load("GetCamera('WorldCamera'):SnapTo(Vector(10, 0, 20), Vector(3.1, 1.22, 0), 80)").exec().unwrap();
    vm.lua().load("GetCamera('WorldCamera'):MoveTo({ 300, 0, 300 }, { -1.5, 0.6, 0 }, 50, 2)").exec().unwrap();
    // `MoveTo(rect, seconds)` (FAF's SimSync) has no orientation.
    vm.lua().load("GetCamera('WorldCamera'):MoveTo({ 300, 0, 300 }, 5.0)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!(r.len(), 4);
    assert_eq!((r[0].focus, r[0].zoom, r[0].seconds, r[0].rotation), (Some([386.0, 21.0, 700.0]), Some(18.0), 0.0, Some((1.5, 0.2))));
    assert_eq!((r[1].focus, r[1].rotation), (Some([10.0, 0.0, 20.0]), Some((3.1, 1.22))));
    assert_eq!((r[2].zoom, r[2].seconds, r[2].rotation), (Some(50.0), 2.0, Some((-1.5, 0.6))));
    assert_eq!(r[3].rotation, None);
    // SaveSettings -> RestoreSettings round-trips the heading and pitch.
    let pitch: f64 = vm.lua().load("return GetCamera('WorldCamera'):SaveSettings().Pitch").eval().unwrap();
    assert!((pitch - 1.2).abs() < 1e-6, "radians: {pitch}");
    vm.lua().load("local c = GetCamera('WorldCamera'); c:RestoreSettings(c:SaveSettings())").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert_eq!((r[0].focus, r[0].zoom, r[0].rotation), (Some([500.0, 20.0, 500.0]), Some(200.0), Some((std::f32::consts::PI, 1.2))));
}

/// FAF's minimap window shows its world view as a minimap draw item.
#[test]
fn faf_minimap_is_drawn() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let state: String = vm
        .lua()
        .load(
            r#"
            local mm = import('/lua/ui/game/minimap.lua')
            local c = mm.controls
            local out = {}
            local m = c.miniMap
            if not m then return 'no minimap control' end
            local p = m
            while p do
                table.insert(out, string.format('%s hidden=%s %s,%s %sx%s', tostring(p:GetName()), tostring(p:IsHidden()), tostring(p.Left()), tostring(p.Top()), tostring(p.Width()), tostring(p.Height())))
                p = p:GetParent()
            end
            return table.concat(out, ' | ')
            "#,
        )
        .eval()
        .unwrap();
    eprintln!("minimap: {state}");
    let items = vm.draw_list().unwrap();
    assert!(items.iter().any(|i| matches!(i, DrawItem::Minimap { .. })), "no minimap item: {state}");
}

/// FAF's split view (`borders.SplitMapGroup(true)`, its key action and the
/// map dialog's button): two world views side by side, `WorldCamera` on the
/// left and `WorldCamera2` on the right, each a draw item the renderer draws
/// its camera into; each camera object asks for its own moves, and the
/// topmost view under a point is the one there. Back to one view after.
#[test]
fn split_view_shows_two_world_cameras() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1600.0, 900.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..60 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let worlds = |vm: &UserVm| -> Vec<(String, [f32; 4])> {
        vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
            DrawItem::World { rect, camera, .. } => Some((camera, rect)),
            _ => None,
        }).collect()
    };
    let one = worlds(&vm);
    assert_eq!(one.len(), 1, "one main view: {one:?}");
    assert_eq!((one[0].0.as_str(), one[0].1), ("WorldCamera", [0.0, 0.0, 1600.0, 900.0]), "the main view fills the screen");
    vm.lua().load("import('/lua/ui/game/borders.lua').SplitMapGroup(true, true)").exec().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    let two = worlds(&vm);
    assert_eq!(two.iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), ["WorldCamera", "WorldCamera2"], "{two:?}");
    let (left, right) = (two[0].1, two[1].1);
    assert!(left[0] == 0.0 && right[2] == 1600.0 && left[2] < 800.0 && right[0] > 800.0, "side by side: {two:?}");
    vm.lua().load("GetCamera('WorldCamera2'):SetZoom(90, 0)").exec().unwrap();
    let r = vm.take_camera_requests().unwrap();
    assert!(r.iter().any(|r| r.zoom == Some(90.0) && r.camera.as_deref() == Some("WorldCamera2")), "{r:?}");
    let cameras: (String, String) = vm.lua().load("local at = import('/lua/ui/game/worldview.lua').GetTopmostWorldViewAt local l, r = at(100, 450), at(1500, 450) return l._cameraName, r._cameraName").eval().unwrap();
    assert_eq!(cameras, ("WorldCamera".to_string(), "WorldCamera2".to_string()), "the view under each point");
    vm.lua().load("import('/lua/ui/game/borders.lua').SplitMapGroup(false, true)").exec().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_eq!(worlds(&vm).len(), 1, "back to one view");
}

/// A second head (FAF's Secondary Adapter): `GetNumRootFrames` is 2, and
/// as the game interface starts FAF's `multihead.CreateSecondView` clears
/// head 1 and fills it with a `CameraHead2` world view: head 1's own draw
/// list, at head 1's size, while head 0 keeps the main view. Mouse input
/// from head 1 hits only its controls; `ClearFrame(1)` empties it.
#[test]
fn second_head_shows_camera_head2() {
    let Some(vm) = vm() else { return };
    vm.set_heads(2);
    vm.set_screen(1600.0, 900.0).unwrap();
    vm.set_head_screen(1, 1280.0, 720.0).unwrap();
    assert_eq!(vm.lua().load("return GetNumRootFrames()").eval::<i64>().unwrap(), 2);
    vm.start_hud().expect("game interface");
    for _ in 0..60 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let worlds = |items: Vec<DrawItem>| -> Vec<(String, [f32; 4])> {
        items.into_iter().filter_map(|i| match i {
            DrawItem::World { rect, camera, .. } => Some((camera, rect)),
            _ => None,
        }).collect()
    };
    assert_eq!(worlds(vm.draw_list().unwrap()), [("WorldCamera".to_string(), [0.0, 0.0, 1600.0, 900.0])], "head 0: the main view");
    assert_eq!(worlds(vm.head_draw_list(1).unwrap()), [("CameraHead2".to_string(), [0.0, 0.0, 1280.0, 720.0])], "head 1: the second view, filling it");
    let head: i64 = vm.lua().load("local v = import('/lua/ui/game/multihead.lua').view return v:GetRootFrame() == GetFrame(1) and 1 or 0").eval().unwrap();
    assert_eq!(head, 1, "the view's root frame is head 1's");
    // Which view FAF's `GetTopmostWorldViewAt` finds under head 1's mouse:
    // (both heads' views pass `HitTest` there).
    vm.lua().load("ClearFrame(1)").exec().unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert!(vm.head_draw_list(1).unwrap().is_empty(), "ClearFrame(1) empties head 1");
    assert_eq!(worlds(vm.draw_list().unwrap()).len(), 1, "and leaves head 0");
}

/// Each head's world view projects through its own camera whichever head the
/// mouse is on (FAF places a nuke launch's marker with `Project` in every
/// view, each frame); what's under the mouse is its head's.
#[test]
fn each_head_projects_through_its_own_camera() {
    use rts_core_engine::ui::world_pick::PickView;
    let Some(vm) = vm() else { return };
    vm.set_heads(2);
    vm.set_screen(1600.0, 900.0).unwrap();
    vm.set_head_screen(1, 1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    // Straight down on (400, 600) on head 0, on (100, 200) on head 1.
    let pick = |camera: &str, head: usize, screen: [f32; 2], [x, z]: [f32; 2]| {
        let at = glam::Vec3::new(x, 0.0, z);
        let view = glam::camera::rh::view::look_at_mat4(at + glam::Vec3::Y * 80.0, at, glam::Vec3::NEG_Z);
        let proj = glam::camera::rh::proj::directx::perspective(1.0, screen[0] / screen[1], 1.0, 2000.0);
        PickView { camera: camera.into(), head, origin: [0.0, 0.0], view_proj: proj * view, inv_view_proj: (proj * view).inverse(), screen, ui_scale: 1.0, target_y: 0.0, distance: 80.0, terrain: None }
    };
    vm.set_pick_views(vec![pick("WorldCamera", 0, [1600.0, 900.0], [400.0, 600.0]), pick("CameraHead2", 1, [1280.0, 720.0], [100.0, 200.0])]);
    let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5;
    for head in [0, 1] {
        vm.set_mouse_head(head);
        let project = |view: &str, x: f32, z: f32| -> (f32, f32) { vm.lua().load(format!("local p = import('{view}'):Project(Vector({x}, 0, {z})) return p[1], p[2]").replace("import('left')", "import('/lua/ui/game/worldview.lua').viewLeft").replace("import('second')", "import('/lua/ui/game/multihead.lua').view")).eval().unwrap() };
        let (left, second) = (project("left", 400.0, 600.0), project("second", 100.0, 200.0));
        assert!(near(left, (800.0, 450.0)), "mouse on head {head}: the main view's centre, got {left:?}");
        assert!(near(second, (640.0, 360.0)), "mouse on head {head}: the second view's centre, got {second:?}");
        // The middle of the mouse's own window.
        let (mx, my, want) = if head == 0 { (800, 450, (400.0, 600.0)) } else { (640, 360, (100.0, 200.0)) };
        let ground: (f32, f32) = vm.lua().load(format!("rawset(_G, '__engine_mouse_x', {mx}) rawset(_G, '__engine_mouse_y', {my}) local p = GetMouseWorldPos() return p[1], p[3]")).eval().unwrap();
        assert!(near(ground, want), "under the mouse on head {head}: {ground:?}");
    }
}

/// An order's rings on the ground follow the mouse from head to head: each
/// head's world view makes its own, and the one the mouse left must not
/// leave its rings behind (both heads show the same ground).
#[test]
fn cursor_rings_leave_with_the_mouse() {
    use rts_core_engine::ui::controls::MouseEvent;
    let Some(vm) = vm() else { return };
    vm.set_heads(2);
    vm.set_screen(1600.0, 900.0).unwrap();
    vm.set_head_screen(1, 1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    let frames = |n: usize| (0..n).for_each(|_| vm.frame(1.0 / 60.0).unwrap());
    // (Past the opening, which locks the views' input.)
    frames(420);
    // The nuke order's rings, without a launcher to read their sizes from.
    vm.lua()
        .load(
            r#"
            local left = import('/lua/ui/game/worldview.lua').viewLeft
            local second = import('/lua/ui/game/multihead.lua').view
            local ring = function() return { { texture = '/textures/ui/common/game/AreaTargetDecal/nuke_icon_outer.dds', scale = 80 } } end
            for _, v in { left, second } do
                v.OnCursorNuke = function(self, id, enabled, changed) self:OnCursorDecals(id, enabled, changed, ring) end
            end
            import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Nuke' })
            "#,
        )
        .exec()
        .unwrap();
    let mut shown = 0;
    let mut on = |head: usize| {
        vm.set_mouse_head(head);
        vm.mouse(MouseEvent::Move, 700.0, 400.0, Default::default()).unwrap();
        frames(3);
        if let Some(d) = vm.user_decals().unwrap() {
            shown = d.len();
        }
        shown
    };
    assert_eq!(on(0), 1, "the main view's ring");
    assert_eq!(on(1), 1, "the second head's ring alone");
    assert_eq!(on(0), 1, "and back");
    vm.lua().load("import('/lua/ui/game/commandmode.lua').EndCommandMode(true)").exec().unwrap();
    assert_eq!(on(0), 0, "the order ended");
}

/// A selected ACU's overcharge pause reaches `UserUnit:IsOverchargePaused`
/// (FAF's orders panel greys the overcharge button with it).
#[test]
fn overcharge_pause_reaches_the_interface() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let acu = |overcharge_paused| UnitInfo { id: 7, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id: 7, overcharge_paused, ..Default::default() }) };
    let read = || vm.lua().load("return __engine_unit(7):IsOverchargePaused()").eval::<bool>().unwrap();
    vm.update_units(&[acu(true)]).unwrap();
    assert!(read());
    vm.update_units(&[acu(false)]).unwrap();
    assert!(!read());
}

/// A factory's `UserUnit:GetCommandQueue()` is its factory command queue
/// (its rally orders), as moho's for a FACTORY: FAF's `rallypoint.lua`
/// flags the last of them. Its builds stay out of it (they still feed
/// the construction panel and `IsIdle`); another unit's is its own queue.
#[test]
fn a_factorys_command_queue_is_its_rally_orders() {
    use rts_core_engine::engine::sim::command::CommandKind;
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let build = (CommandKind::BuildFactory as u8, Some("uel0201".to_string()), 2, [0.0; 3]);
    let rally = vec![(CommandKind::Move as u8, [410.0, 20.0, 600.0]), (CommandKind::Patrol as u8, [430.0, 20.0, 600.0]), (CommandKind::Patrol as u8, [430.0, 20.0, 620.0])];
    let factory = UnitInfo { id: 7, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id: 7, commands: vec![build.clone()], factory_commands: rally, ..Default::default() }) };
    let tank = UnitInfo { id: 8, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 610.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id: 8, commands: vec![(CommandKind::Move as u8, None, 0, [500.0, 20.0, 500.0])], ..Default::default() }) };
    vm.update_units(&[factory, tank]).unwrap();
    let queue = |id: u32| -> Vec<String> {
        vm.lua()
            .load("local out = {} for _, c in __engine_unit(...):GetCommandQueue() do table.insert(out, c.type .. ' ' .. c.position[1] .. ' ' .. c.position[3]) end return out")
            .call(id)
            .unwrap()
    };
    assert_eq!(queue(7), vec!["Move 410 600", "Patrol 430 600", "Patrol 430 620"]);
    assert_eq!(queue(8), vec!["Move 500 500"]);
    let idle: bool = vm.lua().load("return __engine_unit(7):IsIdle()").eval().unwrap();
    assert!(!idle, "building: busy");
}

/// A unit killed but still falling or sinking (`Dying`) leaves the
/// interface on the next beat: `UserUnit:IsDead()` turns true, while a live
/// unit held beside it stays.
#[test]
fn dying_units_are_dead_to_the_interface() {
    use rts_core_engine::engine::snapshot::{EntityView, Sighting, ViewKind};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let view = |id, kind| EntityView { id, kind, army: 1, position: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [1.0; 3], health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, work: 0.0, shield: -1.0, fuel: -1.0, blueprint: 0, mesh: 0, scale: [1.0; 3], pose_start: 0, pose_len: 0, sighting: Sighting::Seen, in_builder: false, attached: false, scroll: [0.0; 4], order_flags: 0 };
    let info = |e: &EntityView| UnitInfo { id: e.id, blueprint: "uea0102".into(), army: e.army, health: e.health, max_health: e.max_health, build_rate: e.build_rate, build: e.build, position: e.position, work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    let dead = |id: u32| vm.lua().load(format!("return __engine_unit({id}):IsDead()")).eval::<bool>().unwrap();
    let frame = [view(7, ViewKind::Unit), view(8, ViewKind::Unit)];
    vm.update_units(&frame.iter().map(info).collect::<Vec<_>>()).unwrap();
    assert!(!dead(7) && !dead(8));
    // Unit 8 is shot down: the next snapshot draws it falling.
    let frame = [view(7, ViewKind::Unit), view(8, ViewKind::Dying)];
    vm.set_world(rts_core_engine::ui::UiWorld::from_views(frame.to_vec(), vec!["uea0102".into()]));
    vm.refresh_held_units(&[]).unwrap();
    assert!(!dead(7));
    assert!(dead(8));
}

/// Category tests on UserUnits read the unit's blueprint (the engine's
/// direct path through its unit data): FAF's panels filter whole
/// selections, and a dead unit is in no category.
#[test]
fn user_units_answer_category_tests() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, bp: &str| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.update_units(&[info(3, "uel0201"), info(4, "uea0102")]).unwrap();
    let eval = |code: &str| vm.lua().load(code).eval::<String>().unwrap();
    let units = "local u = { __engine_unit(3), __engine_unit(4) }";
    assert_eq!(eval(&format!("{units} local out = '' for _, x in EntityCategoryFilterDown(categories.AIR, u) do out = out .. x:GetEntityId() end return out")), "4");
    assert_eq!(eval(&format!("{units} return tostring(EntityCategoryContains(categories.LAND, u[1])) .. tostring(EntityCategoryContains(categories.LAND, u[2]))")), "truefalse");
    assert_eq!(eval("return tostring(__engine_unit(3):IsInCategory('TECH1'))"), "true");
    vm.remove_units(&[3]).unwrap();
    assert_eq!(eval("return tostring(EntityCategoryContains(categories.LAND, __engine_unit(3)))"), "false");
}

/// Unit details reach FAF's API: a factory's build orders stack into the
/// construction panel's queue, a unit with orders isn't idle, and its work
/// progress and fire state read back.
#[test]
fn unit_details_feed_the_panels() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let bf = rts_core_engine::engine::sim::command::CommandKind::BuildFactory as u8;
    let detail = UnitDetail {
        id: 9,
        commands: vec![(bf, Some("uel0201".into()), 2, [0.0; 3]), (bf, Some("uel0201".into()), 1, [0.0; 3]), (bf, Some("uel0105".into()), 1, [0.0; 3])],
        fire_state: 1,
        ..Default::default()
    };
    vm.update_units(&[UnitInfo { id: 9, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.25, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(detail) }]).unwrap();
    let (queue, idle, work, fire): (String, bool, f64, i64) = vm
        .lua()
        .load(
            r#"
            local f = __engine_unit(9)
            local q = SetCurrentFactoryForQueueDisplay(f)
            local s = {}
            for _, e in q do table.insert(s, e.id .. 'x' .. e.count) end
            return table.concat(s, ','), f:IsIdle(), f:GetWorkProgress(), GetFireState({ f })
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(queue, "uel0201x3,uel0105x1");
    assert!(!idle);
    assert!((work - 0.25).abs() < 1e-6);
    assert_eq!(fire, 1);
    // A tank done: FAF hears the new queue (OnQueueChanged).
    vm.lua()
        .load("local gm = import('/lua/ui/game/gamemain.lua') local orig = gm.OnQueueChanged gm.OnQueueChanged = function(q) rawset(_G, 'NewQueue', q) return orig(q) end")
        .exec()
        .unwrap();
    let detail = UnitDetail { id: 9, commands: vec![(bf, Some("uel0201".into()), 2, [0.0; 3]), (bf, Some("uel0105".into()), 1, [0.0; 3])], ..Default::default() };
    vm.update_units(&[UnitInfo { id: 9, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(detail) }]).unwrap();
    let heard: String = vm.lua().load("local s = {} for _, e in (NewQueue or {}) do table.insert(s, e.id .. 'x' .. e.count) end return table.concat(s, ',')").eval().unwrap();
    assert_eq!(heard, "uel0201x2,uel0105x1", "OnQueueChanged with the new queue");
    // The panel's queue edits go to the sim for the shown factory, by entry.
    vm.take_orders().unwrap();
    vm.lua().load("IncreaseBuildCountInQueue(2, 5) DecreaseBuildCountInQueue(1, 1)").exec().unwrap();
    use rts_core_engine::engine::sim::input::Toggle;
    let edits: Vec<_> = vm.take_orders().unwrap().into_iter().map(|o| (o.units, o.toggle)).collect();
    assert_eq!(edits, [(Some(vec![9]), Some(Toggle::BuildCount(2, 5))), (Some(vec![9]), Some(Toggle::BuildCount(1, -1)))]);
}

/// Unit statistics (veterancy level / experience, ...) reach the interface:
/// FAF's unit panels read them through `UserUnit:GetStat(name, default)`.
#[test]
fn unit_stats_read_back_through_get_stat() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let detail = UnitDetail {
        id: 3,
        stats: vec![("VetExperience".into(), 112.0), ("VetLevel".into(), 1.0)],
        ..Default::default()
    };
    vm.update_units(&[UnitInfo { id: 3, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(detail) }]).unwrap();
    let (level, exp, missing): (f64, f64, f64) = vm
        .lua()
        .load("local u = __engine_unit(3) return u:GetStat('VetLevel', 0).Value, u:GetStat('VetExperience', 0).Value, u:GetStat('Nope', 42).Value")
        .eval()
        .unwrap();
    // A missing stat is 0 whatever the default, as moho's (`probe_ui_units` A).
    assert_eq!((level, exp, missing), (1.0, 112.0, 0.0));
    let shape: String = vm.lua().load("local s = __engine_unit(3):GetStat('VetLevel') return s.Name .. ' ' .. s.Type").eval().unwrap();
    assert_eq!(shape, "VetLevel Integer");
}

/// The sim's Sync reaches FAF's OnSync: a `PrintText` entry is printed on
/// screen by FAF's text display.
#[test]
fn sim_sync_reaches_faf_on_sync() {
    use rts_core_engine::engine::sync::SyncValue as V;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let s = |x: &str| V::Str(x.into());
    let entry = V::Table(vec![(s("text"), s("Hello from the sim")), (s("size"), V::Num(20.0)), (s("color"), s("ffffffff")), (s("duration"), V::Num(5.0)), (s("location"), s("center"))]);
    let sync = V::Table(vec![(s("PrintText"), V::Table(vec![(V::Num(1.0), entry)]))]);
    vm.sync(&sync).expect("OnSync");
    for _ in 0..30 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let shown = vm.draw_list().unwrap().into_iter().any(|i| matches!(i, DrawItem::Text { text, .. } if text.contains("Hello from the sim")));
    assert!(shown, "FAF printed the sim's text");
}

/// Cost of a UI frame with FAF's whole interface up and a unit selected
/// (user threads, OnFrame, draw list). Timing only:
/// `cargo test --release --test ui ui_frame_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn ui_frame_cost() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1920.0, 1080.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.update_units(&[UnitInfo { id: 7, blueprint: "uel0105".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[7]).unwrap();
    // The mouse over the world: FAF's cursor update runs every frame.
    vm.mouse(rts_core_engine::ui::controls::MouseEvent::Move, 960.0, 700.0, Default::default()).unwrap();
    let t = std::time::Instant::now();
    let mut items = 0;
    let n: u32 = std::env::var("UI_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    for _ in 0..n {
        vm.frame(1.0 / 60.0).unwrap();
        items = vm.draw_list().unwrap().len();
    }
    eprintln!("ui_frame_cost: {:.3} ms per frame (frame + draw list), {items} draw items", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}

/// A selection made while the interface is still behind its loading screen
/// shows its unit panels once the interface is up.
#[test]
fn early_selection_shows_unit_panels() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.update_units(&[UnitInfo { id: 7, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.set_selection(&[7]).unwrap();
    for _ in 0..480 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let with = vm.draw_list().unwrap().len();
    vm.set_selection(&[]).unwrap();
    for _ in 0..30 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let without = vm.draw_list().unwrap().len();
    eprintln!("early selection: {with} items selected, {without} without");
    assert!(with > without + 20, "panels for the early selection ({without} -> {with})");
}

/// An enemy unit selected: FAF's unit view looks its army up in
/// GetArmiesTable and shows the owner's nickname (it failed with an empty
/// armies table: `armyData.faction` on nil).
#[test]
fn unit_view_names_an_enemy_units_owner() {
    use rts_core_engine::engine::snapshot::ArmyInfo;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[
        ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false },
        ArmyInfo { index: 2, name: "ARMY_2".into(), nickname: "Rival".into(), faction: 3, human: false, civilian: false },
    ])
    .unwrap();
    // The view shows the selected unit (not just the hovered one) with
    // FAF's "enhanced unit view" option, off by default.
    vm.lua().load("import('/lua/user/prefs.lua').SetOption('gui_enhanced_unitview', 1)").exec().unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.update_units(&[UnitInfo { id: 8, blueprint: "url0107".into(), army: 2, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[8]).unwrap();
    for _ in 0..10 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let texts: Vec<String> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
        DrawItem::Text { text, .. } => Some(text),
        _ => None,
    }).collect();
    assert!(texts.iter().any(|t| t.contains("Rival")), "owner's nickname in the unit view: {texts:?}");
}

/// With the session's scenario info, FAF's score panel builds (it failed on
/// a missing `Options.Share`) and shows the map name.
#[test]
fn score_panel_shows_the_scenario() {
    use rts_core_engine::engine::sync::SyncValue as V;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    let s = |x: &str| V::Str(x.into());
    let info = V::Table(vec![
        (s("name"), s("Seton's Clutch")),
        (s("description"), s("A test map")),
        (s("type"), s("skirmish")),
        (s("size"), V::Table(vec![(V::Num(1.0), V::Num(1024.0)), (V::Num(2.0), V::Num(1024.0))])),
        (s("PlayableAreaWidth"), V::Num(1024.0)),
        (s("PlayableAreaHeight"), V::Num(1024.0)),
        (s("Options"), V::Table(vec![(s("Share"), s("ShareUntilDeath")), (s("Victory"), s("sandbox"))])),
    ]);
    vm.set_scenario(&info).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let texts: Vec<String> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
        DrawItem::Text { text, .. } => Some(text),
        _ => None,
    }).collect();
    assert!(texts.iter().any(|t| t.contains("Seton")), "map name in the score panel: {texts:?}");
}

/// A FAF StatusBar's bar follows its value: the bar is drawn from its
/// Left / Right edges (which the bar drives), not its texture width.
#[test]
fn status_bars_follow_their_value() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local StatusBar = import('/lua/maui/statusbar.lua').StatusBar
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local tex = '/textures/ui/common/game/unit-build-over-panel/healthbar_bg.dds'
            local bar = StatusBar(GetFrame(0), 0, 100, false, false, tex, tex, true)
            LayoutHelpers.AtLeftTopIn(bar, GetFrame(0), 100, 100)
            bar.Width:Set(200) bar.Height:Set(10)
            rawset(_G, 'TestBar', bar)
            "#,
        )
        .exec()
        .unwrap();
    let width_at = |v: f64| -> f32 {
        vm.lua().load(format!("TestBar:SetValue({v})")).exec().unwrap();
        let quads: Vec<[f32; 4]> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
            DrawItem::Quad { rect, .. } => Some(rect),
            _ => None,
        }).collect();
        // The bar is the second quad (the background is drawn first).
        quads.get(1).map_or(-1.0, |r| r[2] - r[0])
    };
    let (full, half) = (width_at(100.0), width_at(50.0));
    assert!((full - 200.0).abs() < 1.0 && (half - 100.0).abs() < 1.0, "bar width at 100: {full}, at 50: {half}");
}

/// Selecting a factory fills FAF's construction panel with the units it
/// can build: their icons are drawn.
#[test]
fn factory_selection_shows_build_icons() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(800.0, 600.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..362 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.update_units(&[UnitInfo { id: 9, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    // FAF's startup cleared the selection; the live loop takes that request.
    vm.take_selection_request().unwrap();
    vm.set_selection(&[9]).unwrap();
    // The live loop: the screen size every frame, a beat per sim tick (10
    // a second) with the unit's data refreshed. The panel stays up across
    // them (re-setting an unchanged screen size used to dirty the layout,
    // and FAF's grid clears itself when its edge goes dirty).
    let factory = || UnitInfo { id: 9, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(Default::default()) };
    for f in 0..60 {
        if f % 6 == 0 {
            vm.update_units(&[factory()]).unwrap();
            vm.beat(f / 6, &[]).unwrap();
        }
        vm.set_screen(800.0, 600.0).unwrap();
        vm.frame(1.0 / 60.0).unwrap();
        assert_eq!(vm.take_selection_request().unwrap(), None, "the interface left the selection alone (frame {f})");
    }
    let icons: Vec<String> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
        DrawItem::Quad { texture: Some(t), .. } if t.contains("/icons/units/") => Some(t),
        _ => None,
    }).collect();
    eprintln!("unit icons: {icons:?}");
    assert!(icons.iter().any(|t| t.contains("uel0105")), "the factory's engineer is offered: {icons:?}");
}

/// IsAlly / IsEnemy / IsNeutral answer from the sim's alliances (FAF's
/// score panel colours allied lines with them every beat).
#[test]
fn alliances_answer_is_ally() {
    use rts_core_engine::engine::sim::army::Alliance;
    let Some(vm) = vm() else { return };
    vm.set_alliances(&[(1, 2, Alliance::Ally), (2, 1, Alliance::Ally), (1, 3, Alliance::Neutral)]).unwrap();
    let r: (bool, bool, bool, bool, bool) = vm.lua().load("return IsAlly(1, 2), IsAlly(3, 3), IsNeutral(1, 3), IsEnemy(1, 4), IsAlly(1, 3)").eval().unwrap();
    assert_eq!(r, (true, true, true, true, false));
}

/// Unit blueprints carry moho's defaults for fields they leave out: FAF's
/// build-button tooltip formats them (`%d` on nil failed on rollover).
#[test]
fn blueprints_carry_moho_defaults() {
    let Some(vm) = vm() else { return };
    let r: (f64, f64, f64, String) = vm
        .lua()
        .load(
            r#"
            local bp = __blueprints.ueb0101
            return bp.Intel.WaterVisionRadius, bp.Defense.RegenRate, bp.General.CapCost,
                LOCF("<LOC uvd_0013>Vision: %d, Underwater Vision: %d, Regen: %.3g, Cap Cost: %.3g",
                    bp.Intel.VisionRadius, bp.Intel.WaterVisionRadius, bp.Defense.RegenRate, bp.General.CapCost)
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!((r.0, r.1, r.2), (10.0, 0.0, 1.0));
    assert!(r.3.contains("20") && r.3.contains("10"), "{}", r.3);
}

/// FAF's unit tooltip (shown when hovering a build button) runs for every
/// buildable unit without errors: it formats blueprint fields moho fills
/// with defaults.
#[test]
fn build_tooltips_show_for_every_buildable_unit() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let (count, errors): (i64, String) = vm
        .lua()
        .load(
            r#"
            local Show = import('/lua/ui/game/unitviewdetail.lua').Show
            local ids = {}
            for id, bp in __blueprints do
                if type(id) == 'string' and bp.Categories and bp.CategoriesHash then
                    for _, c in bp.Categories do
                        if string.find(c, '^BUILTBY') then table.insert(ids, id) break end
                    end
                end
            end
            table.sort(ids)
            local errors, seen = {}, {}
            for _, id in ids do
                local ok, e = xpcall(function() Show(__blueprints[id], nil, id) end, function(m) return tostring(m) .. ' @@ ' .. string.gsub(debug.traceback(), '\n', ' / ') end)
                if not ok then
                    local key = string.gsub(tostring(e), ' @@ .*', '')
                    if not seen[key] then seen[key] = true table.insert(errors, id .. ': ' .. tostring(e)) end
                end
            end
            return table.getn(ids), table.concat(errors, '\n')
            "#,
        )
        .eval()
        .unwrap();
    assert!(count > 300, "buildable units: {count}");
    assert!(errors.is_empty(), "tooltip errors:\n{errors}");
}

/// The category functions take the user layer's units: FAF's construction
/// panel splits an engineer's buildables into tech tabs only when
/// `EntityCategoryContains(ENGINEER + FACTORY, selection[1])` holds.
#[test]
fn engineer_buildables_split_into_tech_tabs() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.take_selection_request().unwrap();
    vm.update_units(&[UnitInfo { id: 7, blueprint: "uel0105".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[7]).unwrap();
    let (contains, shown, other): (bool, i64, String) = vm
        .lua()
        .load(
            r#"
            local u = __engine_unit(7)
            local grid = import('/lua/ui/game/construction.lua').controls.choices
            local n, other = 0, {}
            for _, item in grid.DisplayData or {} do
                if item.type == 'item' then
                    n = n + 1
                    if not EntityCategoryContains(categories.TECH1, item.id) then table.insert(other, item.id) end
                end
            end
            return EntityCategoryContains(categories.ENGINEER, u), n, table.concat(other, ',')
            "#,
        )
        .eval()
        .unwrap();
    assert!(contains, "EntityCategoryContains takes a UserUnit");
    assert!(shown > 5, "the T1 tab shows the engineer's structures ({shown})");
    assert!(other.is_empty(), "upgrades (T2 / T3) in the T1 tab: {other}");
}

/// Clicking a structure's build icon with an engineer selected arms FAF's
/// build command mode for it (the world click then places it). Needs the
/// `UpgradesFrom = 'none'` default: nil, the click was taken for an upgrade.
#[test]
fn clicking_a_build_icon_arms_build_mode() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.take_selection_request().unwrap();
    vm.update_units(&[UnitInfo { id: 7, blueprint: "uel0105".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    vm.set_selection(&[7]).unwrap();
    for _ in 0..10 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let rect = vm.draw_list().unwrap().into_iter().find_map(|i| match i {
        DrawItem::Quad { texture: Some(t), rect, .. } if t.ends_with("/ueb1101_icon.dds") => Some(rect),
        _ => None,
    });
    let rect = rect.expect("the power generator's build icon is drawn");
    let (x, y) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let left = Modifiers { left: true, ..Default::default() };
    assert!(vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap(), "over the icon");
    vm.frame(1.0 / 60.0).unwrap();
    vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
    vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    let mode = vm.command_mode().unwrap();
    assert_eq!(mode, Some(("build".to_string(), "ueb1101".to_string())));
}

/// The sim's build restrictions lock the construction panel's tech tabs: an
/// ACU (T2/T3 restricted until its engineering upgrade, as FAF's script
/// does) offers only T1, and the tabs follow when the restriction lifts.
#[test]
fn build_restrictions_lock_tech_tabs() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(800.0, 600.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..362 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let restricted: Vec<String> = vm
        .lua()
        .load("local ids = EntityCategoryGetUnitList(categories.UEF * (categories.BUILTBYTIER2COMMANDER + categories.BUILTBYTIER3COMMANDER)) table.sort(ids) return ids")
        .eval()
        .unwrap();
    assert!(!restricted.is_empty());
    let acu = |restricted: Vec<String>| UnitInfo { id: 5, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id: 5, restricted, ..Default::default() }) };
    vm.update_units(&[acu(restricted.clone())]).unwrap();
    vm.take_selection_request().unwrap();
    vm.set_selection(&[5]).unwrap();
    assert!(!vm.update_units(&[acu(restricted.clone())]).unwrap(), "unchanged restrictions don't refresh");
    let tabs = |vm: &UserVm| -> (bool, bool, bool, bool) {
        vm.lua()
            .load(
                r#"
                local c = import('/lua/ui/game/construction.lua')
                local _, _, buildable = GetUnitCommandData({ __engine_unit(5) })
                return c.GetTabByID('t1'):IsDisabled(), c.GetTabByID('t2'):IsDisabled(),
                    EntityCategoryContains(buildable, 'ueb1101'), EntityCategoryContains(buildable, 'ueb1201')
                "#,
            )
            .eval()
            .unwrap()
    };
    assert_eq!(tabs(&vm), (false, true, true, false), "(t1 disabled, t2 disabled, can build T1 power, can build T2 power)");
    // The upgrade lifts the restriction: the panel refreshes in place.
    assert!(vm.update_units(&[acu(Vec::new())]).unwrap());
    vm.refresh_selection().unwrap();
    assert_eq!(tabs(&vm), (false, false, true, true));
}

/// An upgrading extractor selected before the sim's details of it came
/// (they come a snapshot after the selection): the construction panel
/// first guesses from its blueprint and opens the construction tab; once
/// the details show the upgrade it is announced as a new selection, so
/// FAF opens the selection tab with construction disabled, as the real
/// game does at once (`probe_rf_visual2` `mex-sel-m2-live`).
#[test]
fn selection_announced_again_when_its_details_come() {
    use rts_core_engine::engine::sim::command::CommandKind;
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(800.0, 600.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..362 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let mex = |detail: Option<UnitDetail>| UnitInfo { id: 5, blueprint: "ueb1202".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.5, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail };
    vm.update_units(&[mex(None)]).unwrap();
    vm.take_selection_request().unwrap();
    vm.set_selection(&[5]).unwrap();
    let tabs = |vm: &UserVm| -> (bool, bool) {
        vm.lua().load("local c = import('/lua/ui/game/construction.lua').controls return c.constructionTab:IsChecked(), c.selectionTab:IsChecked()").eval().unwrap()
    };
    assert_eq!(tabs(&vm), (true, false), "(construction, selection) before the details");
    let upgrading = UnitDetail { id: 5, commands: vec![(CommandKind::Upgrade as u8, Some("ueb1302".into()), 1, [400.0, 20.0, 600.0])], ..Default::default() };
    assert!(vm.update_units(&[mex(Some(upgrading.clone()))]).unwrap());
    vm.refresh_selection().unwrap();
    assert_eq!(tabs(&vm), (false, true), "(construction, selection) once they came");
    // Later changes are refreshes of the same selection.
    assert!(!vm.update_units(&[mex(Some(upgrading))]).unwrap());
}

/// `GetUnitCommandData` over a mixed selection: the union of the
/// blueprints' command and toggle caps (sorted, each once), and what every
/// one of them can build (the real game: engineer + tank or engineer +
/// factory build nothing, `probe_ui_hover` build); a dead unit adds nothing,
/// and no units build nothing.
#[test]
fn unit_command_data_unions_the_selection() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, bp: &str| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.update_units(&[info(1, "uel0201"), info(2, "uel0201"), info(3, "uea0102"), info(4, "uel0105"), info(5, "uel0105"), info(6, "ueb0101"), info(7, "uel0105")]).unwrap();
    vm.remove_units(&[5]).unwrap();
    let (ok, why): (bool, String) = vm
        .lua()
        .load(
            r#"
            -- Registration leaves the caps as text (a name, or a number for
            -- several); FAF keeps the order table as `CommandCapsHash`.
            local function caps(ids, field)
                local seen, out = {}, {}
                for _, id in ids do
                    local general = __blueprints[id].General
                    local set = general.CommandCapsHash
                    if field == 'ToggleCaps' then
                        local text = general.ToggleCaps
                        set = {}
                        if tonumber(text) == nil then set[text] = true elseif tonumber(text) ~= 0 then error('several toggles: ' .. text) end
                    end
                    for cap, on in set do
                        if on and not seen[cap] then seen[cap] = true table.insert(out, cap) end
                    end
                end
                table.sort(out)
                return table.concat(out, ',')
            end
            local units = {}
            for i = 1, 5 do units[i] = __engine_unit(i) end
            local orders, toggles, buildable = GetUnitCommandData(units)
            local ids = { 'uel0201', 'uea0102', 'uel0105' }
            if table.concat(orders, ',') ~= caps(ids, 'CommandCaps') then return false, 'orders ' .. table.concat(orders, ',') end
            if table.concat(toggles, ',') ~= caps(ids, 'ToggleCaps') then return false, 'toggles ' .. table.concat(toggles, ',') end
            local _, _, engineer = GetUnitCommandData({ __engine_unit(4) })
            if not EntityCategoryContains(engineer, 'ueb1101') then return false, 'engineer' end
            if EntityCategoryContains(buildable, 'ueb1101') then return false, 'engineer + tank builds' end
            local _, _, both = GetUnitCommandData({ __engine_unit(4), __engine_unit(7) })
            if not (both == engineer) then return false, 'two engineers' end
            local _, _, mixed = GetUnitCommandData({ __engine_unit(4), __engine_unit(6) })
            if EntityCategoryContains(mixed, 'ueb1101') or EntityCategoryContains(mixed, 'uel0105') then return false, 'engineer + factory builds' end
            local o, t, none = GetUnitCommandData({})
            if table.getn(o) ~= 0 or table.getn(t) ~= 0 or EntityCategoryContains(none, 'ueb1101') then return false, 'empty' end
            return true, ''
            "#,
        )
        .eval()
        .unwrap();
    assert!(ok, "{why}");
}

/// `GetUnitCommandData` over another army's units, as a player: an enemy
/// factory clicked to inspect it offers no orders and nothing to build, so
/// the interface opens no build menu for it (#253); with the player's own
/// factory, only that one's. An observer sees the enemy's.
#[test]
fn unit_command_data_leaves_out_other_armies() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, army| UnitInfo { id, blueprint: "ueb0101".into(), army, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.update_units(&[info(1, 1), info(2, 2)]).unwrap();
    let check = || -> (bool, String) {
        vm.lua()
            .load(
                r#"
                local o, t, enemy = GetUnitCommandData({ __engine_unit(2) })
                local _, _, both = GetUnitCommandData({ __engine_unit(1), __engine_unit(2) })
                return table.getn(o) == 0 and table.getn(t) == 0 and not EntityCategoryContains(enemy, 'uel0105'),
                    EntityCategoryContains(both, 'uel0105')
                "#,
            )
            .eval::<(bool, bool)>()
            .map(|(none, own)| (none && own, format!("enemy empty {none}, own builds {own}")))
            .unwrap()
    };
    vm.lua().set_named_registry_value("user.focus_army", 1).unwrap();
    let (ok, why) = check();
    assert!(ok, "as army 1: {why}");
    vm.lua().set_named_registry_value("user.focus_army", -1).unwrap();
    let enemy: bool = vm.lua().load("local _, _, b = GetUnitCommandData({ __engine_unit(2) }) return EntityCategoryContains(b, 'uel0105')").eval().unwrap();
    assert!(enemy, "an observer sees the enemy factory's builds");
}

/// `GetUnitCommandData` for a structure with upgrades queued offers what
/// the last upgrade's structure builds, less that structure itself, not
/// its own buildables: a T2 extractor upgrading to T3 offers nothing (the
/// real game's selection tab, construction disabled: `probe_rf_visual3`), a
/// T1 radar with T2 and T3 queued nothing, a T1 factory upgrading T2 units.
/// Idle, the extractor offers its T3 upgrade; a factory building units
/// offers its own.
#[test]
fn unit_command_data_of_an_upgrading_structure() {
    use rts_core_engine::engine::sim::command::CommandKind;
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id: u32, bp: &str, commands: Vec<(CommandKind, &str)>| UnitInfo {
        id,
        blueprint: bp.into(),
        army: 1,
        health: 1.0,
        max_health: 100.0,
        build_rate: 0.0,
        build: 1.0,
        position: [0.0; 3],
        work: 0.0,
        shield: 0.0,
        econ: [0.0; 6],
        focus: None, paused: false, detail: Some(UnitDetail { id, commands: commands.into_iter().map(|(k, b)| (k as u8, Some(b.to_string()), 1, [0.0; 3])).collect(), ..Default::default() }),
    };
    vm.update_units(&[
        info(1, "ueb1202", vec![]),
        info(2, "ueb1202", vec![(CommandKind::Upgrade, "ueb1302")]),
        info(3, "ueb3101", vec![(CommandKind::Upgrade, "ueb3201"), (CommandKind::Upgrade, "ueb3104")]),
        info(4, "ueb0101", vec![(CommandKind::Upgrade, "ueb0201")]),
        info(5, "ueb0101", vec![(CommandKind::BuildFactory, "uel0201")]),
    ])
    .unwrap();
    let got: String = vm
        .lua()
        .load(
            r#"
            local function list(id)
                local _, _, c = GetUnitCommandData({ __engine_unit(id) })
                local l = EntityCategoryGetUnitList(c) or {}
                table.sort(l)
                return table.concat(l, ',')
            end
            local function has(id, bp)
                local _, _, c = GetUnitCommandData({ __engine_unit(id) })
                return tostring(EntityCategoryContains(c, bp))
            end
            return table.concat({ list(1), list(2), list(3), has(4, 'uel0202'), has(4, 'uel0201'), has(4, 'ueb0201'), has(5, 'uel0201') }, ' | ')
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, "ueb1302 |  |  | true | true | false | true");
}

/// `GetUnitCommandData` gives a unit's caps as a script has changed them
/// (`AddCommandCap`, `RemoveToggleCap`), not its blueprint's: the Nomads
/// commander's orbital strike upgrade adds the launch and silo build orders
/// (the real game shows both buttons). The script order and `RULEUCC_Invalid`
/// are never listed (`probe_script_click`: every other cap is). The
/// change refreshes the panel; other units of the selection keep their
/// blueprints' caps (`probe_nomads_ui`).
#[test]
fn unit_command_data_uses_caps_a_script_changed() {
    use rts_core_engine::engine::sim::unit_state::{cap_bit, COMMAND_CAPS, TOGGLE_CAPS};
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, bp: &str, caps| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id, caps, ..Default::default() }) };
    let order = |name: &str| cap_bit(&COMMAND_CAPS, name).unwrap();
    let changed = Some((order("RULEUCC_Move") | order("RULEUCC_Tactical") | order("RULEUCC_SiloBuildTactical") | order("RULEUCC_Script") | order("RULEUCC_Invalid"), cap_bit(&TOGGLE_CAPS, "RULEUTC_ShieldToggle").unwrap()));
    vm.update_units(&[info(1, "uel0201", None), info(2, "uea0102", None)]).unwrap();
    assert!(!vm.update_units(&[info(1, "uel0201", None), info(2, "uea0102", None)]).unwrap(), "blueprint caps don't refresh");
    let data = |vm: &UserVm, units: &str| -> (String, String) {
        vm.lua().load(format!("local o, t = GetUnitCommandData({units}) return table.concat(o, ','), table.concat(t, ',')")).eval().unwrap()
    };
    let (tank, _) = data(&vm, "{ __engine_unit(1) }");
    assert!(tank.contains("RULEUCC_Attack") && !tank.contains("RULEUCC_Tactical"), "{tank}");
    assert!(vm.update_units(&[info(1, "uel0201", changed), info(2, "uea0102", None)]).unwrap(), "changed caps refresh the panel");
    assert_eq!(data(&vm, "{ __engine_unit(1) }"), ("RULEUCC_Move,RULEUCC_SiloBuildTactical,RULEUCC_Tactical".into(), "RULEUTC_ShieldToggle".into()));
    // With a unit that has its blueprint's: the union.
    let (both, toggles) = data(&vm, "{ __engine_unit(1), __engine_unit(2) }");
    assert!(both.contains("RULEUCC_Tactical") && both.contains("RULEUCC_Attack"), "{both}");
    assert_eq!(toggles, "RULEUTC_ShieldToggle");
    assert!(!vm.update_units(&[info(1, "uel0201", changed), info(2, "uea0102", None)]).unwrap(), "unchanged caps don't refresh");
    // Restored: the blueprint's again.
    assert!(vm.update_units(&[info(1, "uel0201", None), info(2, "uea0102", None)]).unwrap());
    assert_eq!(data(&vm, "{ __engine_unit(1) }").0, tank);
}

/// Text in a family that is neither the game's nor a system font is Arial,
/// and a character no font has keeps the font's missing-glyph box (its
/// room). A family the system has (Calibri on Windows, as FAF's score panel
/// asks for) and a character a system symbol font has are used instead:
/// not checked here, the fonts differ by machine (`probe_nomads_ui`).
#[test]
fn unknown_font_family_and_missing_character_fall_back() {
    let Some(vm) = vm() else { return };
    let (same, missing, arial_missing): (bool, f64, f64) = vm
        .lua()
        .load(
            r#"
            local UIUtil = import('/lua/ui/uiutil.lua')
            local function width(text, family)
                local t = UIUtil.CreateText(GetFrame(0), text, 13, family)
                local w = t.Width()
                t:Destroy()
                return w
            end
            -- U+10FFFD: a private-use character.
            local none = '\244\143\191\189'
            return width('Hello World', 'No Such Family Xyz') == width('Hello World', 'Arial'), width(none, 'No Such Family Xyz'), width(none, 'Arial')
            "#,
        )
        .eval()
        .unwrap();
    assert!(same, "an unknown family measures as Arial");
    assert!(missing > 0.0 && missing == arial_missing, "the missing-glyph box: {missing} / {arial_missing}");
}

/// A selected unit's detail tables are rebuilt only when their part
/// changed: the same queue keeps its table from beat to beat, a changed
/// economy is rewritten, and a unit whose data was dropped gets all of it
/// back when it returns.
#[test]
fn unchanged_unit_details_keep_their_tables() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let unit = |econ: f32| UnitInfo {
        id: 9,
        blueprint: "uel0105".into(),
        army: 1,
        health: 1.0,
        max_health: 100.0,
        build_rate: 0.0,
        build: 1.0,
        position: [0.0; 3],
        work: 0.0,
        shield: 0.0,
        econ: [econ, 0.0, 0.0, 0.0, 0.0, 0.0],
        focus: None, paused: false, detail: Some(UnitDetail { id: 9, commands: vec![(1, None, 1, [10.0, 0.0, 20.0])], stats: vec![("VetLevel".into(), 1.0)], ..Default::default() }),
    };
    let eval = |code: &str| vm.lua().load(code).eval::<String>().unwrap();
    vm.update_units(&[unit(2.0)]).unwrap();
    eval("rawset(_G, '__q', __engine_unit_data[9].queue) rawset(_G, '__e', __engine_unit_data[9].econ) return ''");
    vm.update_units(&[unit(2.0)]).unwrap();
    assert_eq!(eval("return tostring(rawequal(__q, __engine_unit_data[9].queue)) .. tostring(rawequal(__e, __engine_unit_data[9].econ))"), "truetrue", "unchanged parts keep their tables");
    vm.update_units(&[unit(5.0)]).unwrap();
    assert_eq!(eval("return tostring(rawequal(__q, __engine_unit_data[9].queue)) .. ' ' .. __engine_unit_data[9].econ.massConsumed"), "true 5", "only the changed part is rewritten");
    vm.remove_units(&[9]).unwrap();
    vm.update_units(&[unit(5.0)]).unwrap();
    assert_eq!(eval("local d = __engine_unit_data[9] return table.getn(d.queue) .. ' ' .. d.econ.massConsumed .. ' ' .. d.stats.VetLevel"), "1 5 1", "a returning unit gets every part again");
}

/// `GetEconData` reads an unselected unit's economy from the frame (FAF's
/// assist-to-upgrade compares a T2 mass extractor's production with its
/// blueprint's to see adjacency, #254); a unit with none reads zeros, and
/// an unchanged economy keeps its table.
#[test]
fn get_econ_data_reads_unselected_units() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let unit = |id: u32, econ: [f32; 6]| UnitInfo { id, blueprint: "ueb1202".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ, focus: None, paused: false, detail: None };
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(42, [0.0, 0.0, 7.5, 0.0, 0.0, 0.0]), unit(43, [0.0; 6])]));
    let read = || -> (f64, f64) { vm.lua().load("return GetUnitById('42'):GetEconData().massProduced, GetUnitById('43'):GetEconData().massProduced").eval().unwrap() };
    assert_eq!(read(), (7.5, 0.0));
    // FAF's check: a T2 extractor with storage beside it produces more than its blueprint's 6.
    let adjacent: bool = vm.lua().load("local u = GetUnitById('42') return u:GetBlueprint().Economy.ProductionPerSecondMass < u:GetEconData().massProduced").eval().unwrap();
    assert!(adjacent, "assist-to-upgrade sees the adjacency");
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(42, [0.0, 0.0, 6.0, 0.0, 0.0, 0.0]), unit(43, [0.0; 6])]));
    assert_eq!(read(), (6.0, 0.0), "a later frame's economy is read");
}

/// Assisting a mass extractor with FAF's "assist to upgrade" option on:
/// an idle one is upgraded, then paused; one already upgrading is left
/// alone. FAF's `UpgradeUnit` tells them apart by the unselected
/// extractor's focus, which read nil: the upgrade under way was paused.
#[test]
fn assisting_an_upgrading_extractor_leaves_it_running() {
    use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
    use rts_core_engine::ui::UnitInfo;
    let unit = |id: u32, bp: &str, build: f32, focus: Option<u32>| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus, paused: false, detail: None };
    let assist = |focus: Option<u32>| -> Option<(usize, bool)> {
        let vm = vm()?;
        vm.set_screen(1280.0, 720.0).unwrap();
        vm.set_focus_army(1).unwrap();
        vm.start_hud().expect("game interface");
        vm.lua().load("import('/lua/user/prefs.lua').SetOption('assist_to_upgrade', 'Tech1Extractors')").exec().unwrap();
        vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(42, "ueb1103", 1.0, focus), unit(43, "uel0105", 1.0, None), unit(44, "ueb1202", 0.5, None)]));
        let known: bool = vm.lua().load("local f = GetUnitById('42'):GetFocus() return f ~= nil and f == GetUnitById('44')").eval().unwrap();
        assert_eq!(known, focus.is_some(), "the unselected extractor's focus");
        let _ = vm.take_orders().unwrap();
        vm.command_issued(CommandKind::Guard, CommandTarget::Entity(42), false, None, 1, &[43], None, 1).unwrap();
        let mut orders = Vec::new();
        for f in 0..120u64 {
            if f % 6 == 0 {
                vm.beat(f / 6 + 1, &[]).unwrap();
            }
            vm.frame(1.0 / 60.0).unwrap();
            orders.extend(vm.take_orders().unwrap());
        }
        let upgrades = orders.iter().filter(|o| o.command.contains("Upgrade")).count();
        let paused = orders.iter().any(|o| matches!(o.toggle, Some(rts_core_engine::engine::sim::input::Toggle::Paused(true))));
        Some((upgrades, paused))
    };
    let Some(idle) = assist(None) else { return };
    assert_eq!(idle, (1, true), "an idle extractor: FAF upgrades it and pauses the upgrade");
    assert_eq!(assist(Some(44)), Some((0, false)), "one already upgrading is left alone");
}

/// `GetIsPaused` reads an unselected unit's pause from the latest frame.
#[test]
fn get_is_paused_reads_unselected_units() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let unit = |paused| UnitInfo { id: 42, blueprint: "ueb1103".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused, detail: None };
    for paused in [true, false] {
        vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(paused)]));
        let read: bool = vm.lua().load("return GetIsPaused({ GetUnitById('42') })").eval().unwrap();
        assert_eq!(read, paused);
    }
}

/// Issue #251: `SelectUnits` given a unit riding a transport selects the
/// transport instead (the real game: `{factory, cargo}` gives `{factory,
/// transport}`), once; cargo the construction panel picks
/// (`AddToSessionExtraSelectList`) is what an unload then lets off, and
/// the engine keeps the list across selections (FAF clears it).
#[test]
fn select_units_selects_cargo_s_transport() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let unit = |id: u32, blueprint: &str| UnitInfo { id, blueprint: blueprint.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    let mut world = rts_core_engine::ui::UiWorld::from_units(vec![unit(10, "uea0107"), unit(11, "uel0201"), unit(12, "uel0201"), unit(20, "ueb0101")]);
    std::sync::Arc::get_mut(world.latest.as_mut().unwrap()).unwrap().carriers = vec![(11, 10), (12, 10)];
    vm.set_world(world);
    let selected = |code: &str| -> String {
        vm.lua().load(format!("{code} local s = GetSelectedUnits() or {{}} local t = {{}} for _, u in s do table.insert(t, u:GetEntityId()) end return table.concat(t, ',')")).eval().unwrap()
    };
    assert_eq!(selected("SelectUnits({ GetUnitById('11') })"), "10", "cargo selects its transport");
    assert_eq!(selected("SelectUnits({ GetUnitById('20'), GetUnitById('11'), GetUnitById('12') })"), "10,20", "with a factory, each once");
    vm.lua().load("AddToSessionExtraSelectList(GetUnitById('12')) AddToSessionExtraSelectList(GetUnitById('11')) RemoveFromSessionExtraSelectList(GetUnitById('11'))").exec().unwrap();
    assert_eq!(vm.session_extra_selection(), vec![12]);
    selected("SelectUnits({ GetUnitById('20') })");
    assert_eq!(vm.session_extra_selection(), vec![12], "a selection change keeps it");
    vm.lua().load("ClearSessionExtraSelectList()").exec().unwrap();
    assert!(vm.session_extra_selection().is_empty());
    // Script-issued unloads ignore the list (the real game's, #251 probe):
    // only the Unload click adds the listed cargo. `IssueCommand` goes to
    // the selection, `IssueUnitCommand` to the units it names.
    vm.lua().load("SelectUnits({ GetUnitById('10') }) AddToSessionExtraSelectList(GetUnitById('11'))").exec().unwrap();
    let _ = vm.take_orders().unwrap();
    vm.lua()
        .load("IssueCommand('UNITCOMMAND_TransportUnloadUnits', { 100, 20, 200 }, true) IssueUnitCommand({ GetUnitById('10') }, 'UNITCOMMAND_TransportUnloadSpecificUnits', { 100, 20, 200 }, true)")
        .exec()
        .unwrap();
    let orders: Vec<(String, Option<Vec<u32>>, Option<[f32; 3]>)> = vm.take_orders().unwrap().into_iter().map(|o| (o.command, o.units, o.position)).collect();
    // (At the point given: the real game targets 0,0,0 here; we don't.)
    let at = Some([100.0, 20.0, 200.0]);
    assert_eq!(
        orders,
        vec![("UNITCOMMAND_TransportUnloadUnits".to_string(), Some(vec![10]), at), ("UNITCOMMAND_TransportUnloadSpecificUnits".to_string(), Some(vec![10]), at)],
        "the transport alone, at the point: the listed cargo gets nothing"
    );
    assert_eq!(vm.session_extra_selection(), vec![11], "and the list stays");
}

/// Script-issued ground orders (`IssueCommand` / `IssueUnitCommand` with a
/// position, a `{x, y, z}` list or `x`/`y`/`z` keys) go to that point;
/// orders that take no ground point, or none given, carry no position.
#[test]
fn script_orders_keep_their_position() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let unit = UnitInfo { id: 10, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit]));
    vm.lua().load("SelectUnits({ GetUnitById('10') })").exec().unwrap();
    let _ = vm.take_orders().unwrap();
    vm.lua()
        .load(
            "IssueCommand('UNITCOMMAND_Move', { 1, 2, 3 }) \
             IssueCommand('UNITCOMMAND_Attack', { x = 4, y = 5, z = 6 }) \
             IssueUnitCommand({ GetUnitById('10') }, 'UNITCOMMAND_Patrol', Vector(7, 8, 9), true) \
             IssueCommand('UNITCOMMAND_Stop', { 1, 2, 3 }) \
             IssueCommand('UNITCOMMAND_Move')",
        )
        .exec()
        .unwrap();
    let got: Vec<(String, Option<[f32; 3]>)> = vm.take_orders().unwrap().into_iter().map(|o| (o.command, o.position)).collect();
    assert_eq!(
        got,
        vec![
            ("UNITCOMMAND_Move".into(), Some([1.0, 2.0, 3.0])),
            ("UNITCOMMAND_Attack".into(), Some([4.0, 5.0, 6.0])),
            ("UNITCOMMAND_Patrol".into(), Some([7.0, 8.0, 9.0])),
            ("UNITCOMMAND_Stop".into(), None),
            ("UNITCOMMAND_Move".into(), None),
        ]
    );
}

/// `GetUnitById` answers for any unit of the frame, not just selected ones
/// (FAF's notify overlay looks up the unit doing an enhancement), and a
/// unit gone from the frame reads as dead.
#[test]
fn get_unit_by_id_finds_unselected_units() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![UnitInfo { id: 42, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]));
    let (found, x, missing): (bool, f64, bool) = vm
        .lua()
        .load("local u = GetUnitById('42') local p = u and u:GetPosition() return u ~= nil, p and p[1] or -1, GetUnitById(43) == nil")
        .eval()
        .unwrap();
    assert!(found && missing);
    assert!((x - 100.0).abs() < 1e-3);
    assert_eq!(vm.known_units(), vec![42]);
    vm.remove_units(&[42]).unwrap();
    let dead: bool = vm.lua().load("return __engine_unit(42):IsDead()").eval().unwrap();
    assert!(dead);
}

/// Chat to the local client in a game without a network reaches it (FAF's
/// notify overlay sends the ACU upgrade ETA to its own player), once,
/// as a copy; a message for no local client doesn't.
#[test]
fn chat_to_the_local_client_loops_back_without_a_network() {
    let Some(vm) = vm() else { return };
    // No armies: the local client is an observer.
    vm.set_armies(&[]).unwrap();
    let got: String = vm
        .lua()
        .load(
            r#"
            local msg = { NotifyOverlay = true, data = { progress = 12 } }
            SessionSendChatMessage(1, msg)
            msg.data.progress = 99
            SessionSendChatMessage({ 7 }, { lost = true })
            SessionSendChatMessage({ to = 'all' })
            local out = {}
            for _, m in __net_chat_poll() do
                table.insert(out, m.sender .. ':' .. tostring(m.data.data and m.data.data.progress or m.data.to))
            end
            local again = table.getn(__net_chat_poll())
            return table.concat(out, ',') .. ' ' .. again
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, "Observer:12,Observer:all 0");
}

/// An unselected ACU building an enhancement: `GetWorkProgress` on its
/// UserUnit follows the sim's progress beat by beat (FAF's ACU
/// upgrade ETA polls it, and only showed once the ACU was selected).
#[test]
fn unselected_acu_work_progress_follows_the_sim() {
    use rts_core_engine::engine::sim::entity::EntityWorld;
    use rts_core_engine::engine::snapshot::{self, EntityView};
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else {
        return;
    };
    let mut engine = data.engine();
    let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    let acu: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0)
            IssueScript({acu}, { TaskName = 'EnhanceTask', Enhancement = 'AdvancedEngineering' })
            return tonumber(acu:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    // A beat as the frame gives it (`render/frame.rs`): every unit of the
    // snapshot for `GetUnitById`, the held ones refreshed; none selected.
    let mut views: Vec<EntityView> = Vec::new();
    let mut beat = |engine: &engine::Engine| {
        snapshot::build(&engine.sim_lua().app_data_ref::<EntityWorld>().unwrap(), None, 0, &mut views);
        let one_blueprint = views.iter().map(|e| EntityView { blueprint: 0, ..*e }).collect();
        vm.set_world(rts_core_engine::ui::UiWorld::from_views(one_blueprint, vec!["uel0001".into()]));
        vm.refresh_held_units(&[]).unwrap();
    };
    let sim_work = |engine: &engine::Engine| engine.sim_lua().load(format!("return GetEntityById({acu}):GetWorkProgress()")).eval::<f64>().unwrap();
    let ui_work = |vm: &UserVm| vm.lua().load(format!("return GetUnitById('{acu}'):GetWorkProgress()")).eval::<f64>().unwrap();
    let mut seen = Vec::new();
    for _ in 0..6 {
        for _ in 0..30 {
            engine.tick().unwrap();
        }
        beat(&engine);
        let (sim, ui) = (sim_work(&engine), ui_work(&vm));
        assert!((sim - ui).abs() < 1e-3, "the interface's progress {ui} is the sim's {sim}");
        seen.push(ui);
    }
    assert_eq!(vm.lua().load("return table.getn(GetSelectedUnits() or {})").eval::<i64>().unwrap(), 0, "never selected");
    assert!(seen[0] > 0.0 && seen.windows(2).all(|w| w[1] > w[0]), "progress advances beat by beat: {seen:?}");
}

/// Order feedback: an issued move gets FAF's Move marker
/// (`AddCommandFeedbackBlip`), drawn until its 0.7 s are up.
#[test]
fn issued_orders_leave_feedback_markers() {
    use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
    use rts_core_engine::engine::sim::math::FxVec3;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let at = CommandTarget::Ground(FxVec3::from_f64(100.0, 10.0, 120.0));
    vm.command_issued(CommandKind::Move, at, false, None, 1, &[], None, 1).unwrap();
    let meshes = vm.interface_meshes();
    let marker = meshes.iter().find(|m| m.mesh.eq_ignore_ascii_case("/meshes/game/Move_lod0.scm")).unwrap_or_else(|| panic!("a move marker: {meshes:?}"));
    assert_eq!(marker.shader, "CommandFeedback");
    assert_eq!([marker.position[0], marker.position[2]], [100.0, 120.0]);
    for _ in 0..60 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    // (The world border, which the interface also adds, stays.)
    assert!(!vm.interface_meshes().iter().any(|m| m.shader == "CommandFeedback"), "gone after its duration");
}

/// The world border (FAF's Render World Border, `UpdateWorldBorderState` on
/// starting the interface): the skin's border mesh round the map, centred,
/// scaled by the map's width x its blueprint's `UniformScale`, and gone
/// after `MapBorderClear`.
#[test]
fn world_border_frames_the_map() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    let border: Vec<_> = vm.interface_meshes().into_iter().filter(|m| m.shader == "MapImager").collect();
    assert!(!border.is_empty(), "a border mesh");
    let size: (f32, f32) = vm.lua().load("local s = SessionGetScenarioInfo().size return s[1], s[2]").eval().unwrap();
    for m in &border {
        assert!(m.mesh.starts_with("/meshes/game/map-border_") && m.mesh.ends_with("_lod0.scm"), "{m:?}");
        assert_eq!([m.position[0], m.position[2]], [size.0 / 2.0, size.1 / 2.0]);
        assert_eq!(m.scale[0], size.0 / 512.0);
    }
    vm.lua().load("MapBorderClear()").exec().unwrap();
    assert!(!vm.interface_meshes().iter().any(|m| m.shader == "MapImager"));
}

/// `WorldMesh` (FAF's rally flags): drawn once shown and placed, until
/// destroyed.
#[test]
fn world_meshes_follow_their_methods() {
    let Some(vm) = vm() else { return };
    let make = "rawset(_G, 'TestMesh', import('/lua/ui/controls/worldmesh.lua').WorldMesh())
        TestMesh:SetMesh({ MeshName = '/meshes/game/Rally_lod0.scm', TextureName = '/meshes/game/Rally_albedo.dds', ShaderName = 'RallyPoint', UniformScale = 0.1 })
        TestMesh:SetLifetimeParameter(10)
        TestMesh:SetStance(Vector(50, 20, 60))";
    vm.lua().load(make).exec().unwrap();
    assert!(vm.interface_meshes().is_empty(), "hidden until shown");
    vm.lua().load("TestMesh:SetHidden(false)").exec().unwrap();
    let meshes = vm.interface_meshes();
    assert_eq!(meshes.len(), 1, "{meshes:?}");
    assert_eq!((meshes[0].shader.as_str(), meshes[0].position, meshes[0].scale[0], meshes[0].lifetime), ("RallyPoint", [50.0, 20.0, 60.0], 0.1, 10.0));
    vm.lua().load("TestMesh:Destroy()").exec().unwrap();
    assert!(vm.interface_meshes().is_empty());
}

/// FAF's cinematics lock a world view's input: the world stops getting the
/// mouse there until it's unlocked.
#[test]
fn locked_world_view_takes_the_mouse_from_the_world() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let left = Modifiers { left: true, ..Default::default() };
    let press = |vm: &UserVm| {
        let took = vm.mouse(MouseEvent::Press(1), 640.0, 500.0, left).unwrap();
        vm.mouse(MouseEvent::Release(1), 640.0, 500.0, Modifiers::default()).unwrap();
        took
    };
    assert!(!press(&vm), "the world gets clicks on an unlocked view");
    let locked: bool = vm.lua().load("local wv = import('/lua/ui/game/worldview.lua') wv.viewLeft:LockInput() return wv.IsInputLocked()").eval().unwrap();
    assert!(locked);
    assert!(press(&vm), "a locked view keeps the click from the world");
    let locked: bool = vm.lua().load("local wv = import('/lua/ui/game/worldview.lua') wv.viewLeft:UnlockInput() return wv.IsInputLocked()").eval().unwrap();
    assert!(!locked);
    assert!(!press(&vm), "unlocked again");
}

/// A scrollbar scrolls the control set with `SetScrollable`, draws its
/// background and a thumb over the part of the range in view, drags with
/// its thumb and pages on a press beside it.
#[test]
fn scrollbar_scrolls_its_scrollable_and_draws_the_thumb() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local Scrollbar = import('/lua/maui/scrollbar.lua').Scrollbar
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local list = Group(GetFrame(0))
            list.top = 0
            list.GetScrollValues = function(self, axis) return 0, 100, self.top, self.top + 25 end
            list.ScrollLines = function(self, axis, delta) self.axis = axis self.top = self.top + delta end
            list.ScrollPages = function(self, axis, delta) self.top = self.top + delta * 25 end
            local dir = '/textures/ui/common/game/economic-overlay/'
            local bar = Scrollbar(GetFrame(0), 'Vert')
            LayoutHelpers.AtLeftTopIn(bar, GetFrame(0), 100, 100)
            bar.Width:Set(20) bar.Height:Set(400)
            bar:SetNewTextures(dir .. 'econ_bmp_m.dds', dir .. 'econ_bmp_l.dds', nil, nil)
            bar:SetScrollable(list)
            bar:DoScrollLines(10)
            bar:DoScrollPages(1)
            rawset(_G, 'List', list)
            "#,
        )
        .exec()
        .unwrap();
    let (top, axis): (f64, String) = vm.lua().load("return List.top, List.axis").eval().unwrap();
    assert_eq!((top, axis.as_str()), (35.0, "Vert"), "ten lines, then a page of 25");
    let quads: Vec<([f32; 4], String)> = vm
        .draw_list()
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            DrawItem::Quad { rect, texture: Some(t), .. } if t.contains("econ_bmp_") => Some((rect, t)),
            _ => None,
        })
        .collect();
    assert_eq!(quads.len(), 2, "background and thumb: {quads:?}");
    assert_eq!(quads[0].0, [100.0, 100.0, 120.0, 500.0], "background fills the bar");
    // In view: 35..60 of 0..100, so 140..240 of the 400 pixel bar.
    assert_eq!(quads[1].0, [100.0, 240.0, 120.0, 340.0], "thumb over the visible part");
    // Grab the thumb 10 px down and drag it 100 px: a quarter of the range.
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    vm.lua().load("List.ScrollSetTop = function(self, axis, top) self.top = top end").exec().unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    vm.mouse(MouseEvent::Press(1), 110.0, 250.0, left).unwrap();
    vm.mouse(MouseEvent::Move, 110.0, 350.0, left).unwrap();
    vm.mouse(MouseEvent::Move, 700.0, 350.0, left).unwrap(); // off the bar: still held
    vm.mouse(MouseEvent::Release(1), 700.0, 350.0, Modifiers::default()).unwrap();
    let top: f64 = vm.lua().load("return List.top").eval().unwrap();
    assert_eq!(top, 60.0, "dragged a quarter of the bar down");
    // A press on the bar below the thumb pages down.
    vm.mouse(MouseEvent::Press(1), 110.0, 490.0, left).unwrap();
    vm.mouse(MouseEvent::Release(1), 110.0, 490.0, Modifiers::default()).unwrap();
    let top: f64 = vm.lua().load("return List.top").eval().unwrap();
    assert_eq!(top, 85.0, "a page (25) down");
}

/// A popup opened over another (the key bindings dialog's "press a key" and
/// confirm dialogs) sits above it, so its buttons get the clicks: FAF's
/// `Popup` places itself at `GetTopmostDepth() + 10`.
#[test]
fn popup_over_the_key_bindings_dialog_gets_the_clicks() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let (x, y): (f32, f32) = vm
        .lua()
        .load(
            r#"
            import('/lua/ui/dialogs/keybindings.lua').CreateUI()
            rawset(_G, 'Answered', false)
            local d = import('/lua/ui/uiutil.lua').QuickDialog(GetFrame(0), 'Sure?', 'Yes', function() rawset(_G, 'Answered', true) end, 'No', nil, nil, nil, true, { worldCover = false })
            local b = d.content._button1 or d._button1
            return (b.Left() + b.Right()) / 2, (b.Top() + b.Bottom()) / 2
            "#,
        )
        .eval()
        .unwrap();
    for _ in 0..5 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let left = Modifiers { left: true, ..Default::default() };
    vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
    vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
    vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
    let answered: bool = vm.lua().globals().raw_get("Answered").unwrap();
    assert!(answered, "the confirm dialog's button at ({x}, {y}) got the click");
}

/// A quick second press on the same control is a `ButtonDClick` (the key
/// bindings dialog opens its "press a key" popup on one); the next press is
/// a plain one again.
#[test]
fn second_quick_press_is_a_double_click() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local g = import('/lua/maui/group.lua').Group(GetFrame(0))
            import('/lua/maui/layouthelpers.lua').AtLeftTopIn(g, GetFrame(0), 100, 100)
            g.Width:Set(50) g.Height:Set(50) g.Depth:Set(100000)
            rawset(_G, 'Events', {})
            g.HandleEvent = function(self, e)
                if e.Type ~= 'MouseMotion' and e.Type ~= 'MouseEnter' then table.insert(Events, e.Type) end
                return true
            end
            "#,
        )
        .exec()
        .unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    for _ in 0..3 {
        vm.mouse(MouseEvent::Press(1), 120.0, 120.0, left).unwrap();
        vm.mouse(MouseEvent::Release(1), 120.0, 120.0, Modifiers::default()).unwrap();
    }
    vm.frame(1.0).unwrap();
    vm.mouse(MouseEvent::Press(1), 120.0, 120.0, left).unwrap();
    let events: Vec<String> = vm.lua().load("return Events").eval().unwrap();
    assert_eq!(events, ["ButtonPress", "ButtonRelease", "ButtonDClick", "ButtonRelease", "ButtonPress", "ButtonRelease", "ButtonPress"], "a second apart: no double click");
}

/// The control with the keyboard focus gets key presses as `KeyDown`
/// (moho's `KeyCode`, Windows' `RawKeyCode`); one that blocks keeps them
/// from the key map. There is one holder: when the blocker abandons the
/// focus, the earlier taker doesn't get it back (`probe_ui_controls` focus).
#[test]
fn keyboard_focus_gets_key_downs() {
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    // The first frame unlocks input (FAF's OnFirstUpdate ends the start-up input lock).
    vm.frame(1.0 / 60.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            rawset(_G, 'Keys', {})
            local function taker(blocks)
                local g = Group(GetFrame(0))
                g.HandleEvent = function(self, e)
                    if e.Type == 'KeyDown' then table.insert(Keys, string.format('%d/%d/%s', e.KeyCode, e.RawKeyCode, tostring(e.Modifiers.Ctrl or false))) end
                end
                g:AcquireKeyboardFocus(blocks)
                return g
            end
            rawset(_G, 'Sharing', taker(false))
            rawset(_G, 'Blocking', taker(true))
            "#,
        )
        .exec()
        .unwrap();
    assert!(vm.key("F1", true, false, false).unwrap(), "a blocking focus keeps the key");
    vm.lua().load("Blocking:AbandonKeyboardFocus()").exec().unwrap();
    vm.key("S", false, false, false).unwrap();
    vm.lua().load("Sharing:Destroy()").exec().unwrap();
    vm.key("Esc", false, false, false).unwrap();
    let keys: Vec<String> = vm.lua().load("return Keys").eval().unwrap();
    assert_eq!(keys, ["342/112/true"], "F1 to the blocker; S to nobody once it abandons");
}

/// FAF's `Edit`: a click focuses it, typed characters go in at the caret,
/// Backspace and the arrows edit, Enter / Esc reach its callbacks (Esc
/// clears, and goes on up as a `KeyDown`), hotkeys don't fire while it has
/// the focus, and a click elsewhere takes the focus away.
#[test]
fn edits_take_typing() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local Edit = import('/lua/maui/edit.lua').Edit
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local box = Group(GetFrame(0))
            LayoutHelpers.AtLeftTopIn(box, GetFrame(0), 100, 100)
            box.Width:Set(300) box.Height:Set(30) box.Depth:Set(100000)
            rawset(_G, 'Log', {})
            box.HandleEvent = function(self, e) if e.Type == 'KeyDown' then table.insert(Log, 'parent ' .. e.KeyCode) end end
            local edit = Edit(box)
            LayoutHelpers.FillParent(edit, box)
            edit:SetFont('Arial', 14)
            edit:SetMaxChars(8)
            edit.OnTextChanged = function(self, new, old) table.insert(Log, old .. '>' .. new) end
            edit.OnEnterPressed = function(self, text) table.insert(Log, 'enter ' .. text) end
            edit.OnLoseKeyboardFocus = function(self) table.insert(Log, 'lost') end
            rawset(_G, 'TheEdit', edit)
            "#,
        )
        .exec()
        .unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    let click = |x, y| {
        vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
        vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
    };
    assert!(!vm.typing());
    click(250.0, 110.0);
    assert!(vm.typing(), "a click focuses the edit");
    assert!(vm.text("héllo").unwrap());
    vm.key("Backspace", false, false, false).unwrap();
    vm.key("LeftArrow", false, false, false).unwrap();
    vm.text("X").unwrap();
    assert!(vm.key("S", false, false, false).unwrap(), "the edit keeps hotkeys");
    vm.text("1234567").unwrap(); // past MaxChars
    let text: String = vm.lua().load("return TheEdit:GetText()").eval().unwrap();
    assert_eq!(text, "hélX123l", "edited at the caret, up to MaxChars (8)");
    let caret = vm.draw_list().unwrap().into_iter().any(|i| matches!(i, DrawItem::Quad { rect, texture: None, .. } if rect[2] - rect[0] == 1.0));
    assert!(caret, "the focused edit draws its caret");
    vm.key("Enter", false, false, false).unwrap();
    vm.key("Esc", false, false, false).unwrap();
    assert!(vm.typing(), "Esc clears but keeps the focus");
    click(700.0, 500.0);
    assert!(!vm.typing(), "a click elsewhere takes the focus");
    let log: Vec<String> = vm.lua().load("return Log").eval().unwrap();
    let log: Vec<&str> = log.iter().map(String::as_str).skip(5).collect();
    assert_eq!(log, ["héllo>héll", "parent 8", "parent 316", "héll>hélXl", "hélXl>hélX1l", "hélX1l>hélX12l", "hélX12l>hélX123l", "enter hélX123l", "parent 13", "parent 27", "lost"]);
}

/// Enter opens FAF's chat with its edit focused; Enter sends what's typed
/// (the box empties), and Enter on an empty box closes the chat.
#[test]
fn chat_opens_and_takes_typing() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    assert!(vm.key("Enter", false, false, false).unwrap());
    assert!(vm.typing(), "chat's edit has the focus");
    // FAF 3839's chat (`/lua/ui/game/chat/`) keeps its window private; what
    // Enter sends goes through `ChatController.Send`.
    vm.lua().load("local c = import('/lua/ui/game/chat/ChatController.lua') c.Send = function(text) Sent = text end").exec().unwrap();
    vm.text("gl hf").unwrap();
    vm.key("Enter", false, false, false).unwrap();
    let sent: Option<String> = vm.lua().load("return Sent").eval().unwrap();
    assert_eq!(sent.as_deref(), Some("gl hf"));
    assert!(vm.typing(), "still open");
    // Enter on an empty box (it emptied when it sent) closes the chat.
    vm.key("Enter", false, false, false).unwrap();
    assert!(!vm.typing(), "closed");
}

/// The wheel over a panel is the interface's: the control under it gets
/// `WheelRotation` (120 a notch); FAF's HUD clusters hand it back to the
/// world (`ZoomScale`), which zooms the camera by as many notches.
#[test]
fn wheel_over_panels_goes_to_the_interface() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.lua()
        .load(
            r#"
            local g = import('/lua/maui/group.lua').Group(GetFrame(0))
            import('/lua/maui/layouthelpers.lua').AtLeftTopIn(g, GetFrame(0), 600, 300)
            g.Width:Set(50) g.Height:Set(50) g.Depth:Set(100000)
            g.HandleEvent = function(self, e) if e.Type == 'WheelRotation' then rawset(_G, 'Wheel', e.WheelRotation .. '/' .. e.WheelDelta) return true end end
            "#,
        )
        .exec()
        .unwrap();
    assert!(vm.mouse(MouseEvent::Wheel(-120.0), 610.0, 310.0, Modifiers::default()).unwrap());
    let wheel: String = vm.lua().globals().raw_get("Wheel").unwrap();
    assert_eq!(wheel, "-120/120");
    vm.take_camera_requests().unwrap();
    // FAF's HUD clusters pass the wheel on through ForwardMouseWheelInput.
    vm.lua().load("import('/lua/ui/game/worldview.lua').ForwardMouseWheelInput({ MouseX = 640, MouseY = 400, WheelRotation = 240, WheelDelta = 120 })").exec().unwrap();
    let zooms: Vec<Option<f32>> = vm.take_camera_requests().unwrap().into_iter().map(|r| r.wheel).collect();
    assert_eq!(zooms, [Some(2.0)], "two notches on to the world");
}

/// FAF's combo box (the options dialog's drop-downs): a click opens its
/// item list, whose rows are drawn; a click on a row picks it and closes
/// the list; a click elsewhere closes it (`uimain.OnMouseButtonPress`).
#[test]
fn combo_drop_downs_open_pick_and_close() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface"); // (the skin's colours)
    // FAF's first frame (`OnFirstUpdate`) lifts the input lock the HUD
    // starts with (`worldview.LockInput`, an input capture).
    vm.frame(0.1).unwrap();
    vm.lua()
        .load(
            r#"
            local Combo = import('/lua/ui/controls/combo.lua').Combo
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local c = Combo(GetFrame(0), 14, 5, nil, nil)
            LayoutHelpers.AtLeftTopIn(c, GetFrame(0), 400, 200)
            c.Width:Set(200)
            c.Depth:Set(GetFrame(0):GetTopmostDepth() + 1)
            c:AddItems({ 'Low', 'Medium', 'High' }, 1)
            rawset(_G, 'Picked', nil)
            c.OnClick = function(self, index, text) rawset(_G, 'Picked', text) end
            rawset(_G, 'TheCombo', c)
            "#,
        )
        .exec()
        .unwrap();
    let (cx, cy, open): (f32, f32, bool) = vm.lua().load("local c = TheCombo return (c.Left() + c.Right()) / 2, (c.Top() + c.Bottom()) / 2, not c._dropdown:IsHidden()").eval().unwrap();
    assert!(!open, "starts closed");
    let left = Modifiers { left: true, ..Default::default() };
    let click = |x: f32, y: f32| {
        vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
        vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
        vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
        vm.frame(1.0).unwrap(); // (no double clicks)
    };
    click(cx, cy);
    let (open, top, row_h, list_left): (bool, f32, f32, f32) = vm.lua().load("local c = TheCombo return not c._dropdown:IsHidden(), c._list.Top(), c._list:GetRowHeight(), c._list.Left()").eval().unwrap();
    assert!(open, "a click opens it");
    let rows: Vec<String> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
        DrawItem::Text { text, rect, .. } if rect[1] >= top - 0.5 && (rect[0] - list_left).abs() < 0.5 => Some(text),
        _ => None,
    }).collect();
    assert_eq!(rows, ["Low", "Medium", "High"], "its rows are drawn");
    click(cx, top + row_h * 2.5);
    let (picked, open, label): (Option<String>, bool, String) = vm.lua().load("local c = TheCombo return Picked, not c._dropdown:IsHidden(), c._text:GetText()").eval().unwrap();
    assert_eq!((picked.as_deref(), open, label.as_str()), (Some("High"), false, "High"), "the third row picked, the list closed");
    click(cx, cy);
    click(900.0, 600.0);
    let open: bool = vm.lua().load("return not TheCombo._dropdown:IsHidden()").eval().unwrap();
    assert!(!open, "a click outside closes it");
}

/// FAF picks the cursor (`OnUpdateCursor` on the world view under the
/// mouse, each frame): its default over the world, the order's cursor in
/// command mode (animated ones frame by frame), the default again over a
/// panel.
#[test]
fn faf_picks_the_cursor() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.mouse(MouseEvent::Move, 640.0, 500.0, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    use rts_core_engine::ui::cursor::{Texture, Wanted};
    let texture = |vm: &UserVm| match vm.cursor() {
        Wanted::Texture(t) => t,
        other => panic!("no cursor texture: {other:?}"),
    };
    assert_eq!(texture(&vm), Texture { path: "/textures/ui/common/game/cursors/selectable.dds".into(), hotspot: [2.0, 2.0] });
    vm.lua().load("import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Move' })").exec().unwrap();
    for _ in 0..3 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let path = texture(&vm).path;
    assert!(path.starts_with("/textures/ui/common/game/cursors/move-") && path.ends_with(".dds"), "the move cursor's frames: {path}");
    vm.mouse(MouseEvent::Move, 60.0, 20.0, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    let path = texture(&vm).path;
    assert_eq!(path, "/textures/ui/common/game/cursors/selectable.dds", "over a panel: the default");
}

/// FAF's range overlay toggles reach the renderer as filters: colours (glow
/// from `AA`), thicknesses, the blueprints covered and the range kinds taken
/// in (the anti-air filter covers a destroyer but takes only anti-air
/// ranges, not its guns).
#[test]
fn range_overlay_filters_for_the_renderer() {
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    vm.lua()
        .load("SetOverlayFilter('AntiAir', categories.OVERLAYANTIAIR, '0029def2', '0852eafc', '1063efff', 0.02, 2.0, 0.04, 4.0) SetOverlayFilters({ 'AntiAir' })")
        .exec()
        .unwrap();
    // Every unit blueprint, as the renderer passes them.
    let mut ids: Vec<String> = vm.lua().load("return EntityCategoryGetUnitList(categories.ALLUNITS)").eval().unwrap();
    ids.sort();
    let filters = vm.take_overlay_filters(&ids).unwrap().expect("changed");
    assert_eq!(filters.len(), 1);
    let f = &filters[0];
    assert_eq!(f.name, "AntiAir");
    let member = |id: &str| f.members[ids.iter().position(|i| i == id).unwrap()];
    assert_eq!([member("uel0104"), member("uel0201"), member("ues0201")], [true, false, true], "AA tank and destroyer, not the Striker");
    let antiair = 1 << rts_core_engine::engine::snapshot::RANGE_KINDS.iter().position(|k| *k == "ANTIAIR").unwrap();
    assert_eq!(f.kinds, antiair, "anti-air ranges only");
    assert_eq!(f.colors[1][3], 8.0 / 255.0, "selected glow 08");
    assert!((f.colors[0][0] - 0x29 as f32 / 255.0).abs() < 1e-6);
    assert_eq!((f.inner, f.outer), ([0.02, 2.0], [0.04, 4.0]));
    assert!(vm.take_overlay_filters(&ids).unwrap().is_none(), "unchanged: nothing new");
    vm.lua().load("SetOverlayFilters({})").exec().unwrap();
    assert_eq!(vm.take_overlay_filters(&ids).unwrap(), Some(vec![]), "all off");
}

/// Each range kind's own style (the placement ghost's rings) comes from
/// FAF's `rangeoverlayparams.lua`: direct fire red, radar teal.
#[test]
fn range_styles_from_faf() {
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let styles = vm.range_styles().unwrap();
    let kind = |k: &str| rts_core_engine::engine::snapshot::RANGE_KINDS.iter().position(|n| *n == k).unwrap();
    let direct = styles[kind("DIRECTFIRE")].expect("direct fire");
    assert_eq!(direct.colors[0], [1.0, 0x2c as f32 / 255.0, 0x2c as f32 / 255.0, 0.0]);
    assert_eq!(direct.colors[1], [1.0, 0x52 as f32 / 255.0, 0x53 as f32 / 255.0, 8.0 / 255.0], "selected: brighter, a little glow");
    assert_eq!(direct.outer, [0.04, 4.0]);
    let radar = styles[kind("RADAR")].expect("radar");
    assert_eq!(radar.colors[0][..3], [0x15 as f32 / 255.0, 0x6f as f32 / 255.0, 0x79 as f32 / 255.0]);
    assert!(styles.iter().all(Option::is_some), "every kind has an overlay");
}

/// PNG interface textures (FAF's hotbuild key label background) decode and
/// size their bitmaps, as DDS ones do (less the 1-pixel border).
#[test]
fn png_ui_textures_load() {
    let Some(vm) = vm() else { return };
    let (w, h) = rts_core_engine::ui::controls::texture_dimensions(vm.lua(), "/textures/ui/bg.png");
    assert!(w > 0 && h > 0, "layout size {w}x{h}");
    let vfs = vm.lua().app_data_ref::<Arc<std::sync::RwLock<rts_core_engine::engine::vfs::Vfs>>>().unwrap().clone();
    let bytes = vfs.read().unwrap().read("/textures/ui/bg.png").unwrap();
    let t = rts_core_engine::engine::assets::dds::read_image(&bytes).expect("decodes");
    assert_eq!((t.width - 2, t.height - 2), (w, h));
    assert_eq!(t.levels[0].len(), (t.width * t.height * 4) as usize, "one RGBA level");
}

/// Moho's `OnHide`: returning true keeps it from that control's own
/// children only (siblings still get it), and a parent's alpha isn't passed
/// down. FAF's economy bar relies on both for its income/reclaim columns.
#[test]
fn on_hide_prunes_one_branch_and_alpha_is_per_control() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local Text = import('/lua/maui/text.lua').Text
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            calls = {}
            local root = Group(GetFrame(0))
            LayoutHelpers.FillParent(root, GetFrame(0))
            local first = Group(root)
            first.OnHide = function(self, hidden) table.insert(calls, 'first') return true end
            local inner = Group(first)
            inner.OnHide = function(self, hidden) table.insert(calls, 'inner') end
            local second = Group(root)
            second.OnHide = function(self, hidden) table.insert(calls, 'second') end
            root:Hide()
            root:Show()
            local faded = Group(GetFrame(0))
            LayoutHelpers.FillParent(faded, GetFrame(0))
            local label = Text(faded)
            label:SetFont('Arial', 14)
            label:SetText('still opaque')
            LayoutHelpers.AtLeftTopIn(label, faded, 10, 10)
            faded:SetAlpha(0)
            "#,
        )
        .exec()
        .unwrap();
    let calls: Vec<String> = vm.lua().load("return calls").eval::<Vec<String>>().unwrap();
    assert_eq!(calls, ["first", "second", "first", "second"]);
    let alpha = vm.draw_list().unwrap().into_iter().find_map(|i| match i {
        DrawItem::Text { text, color, .. } if text == "still opaque" => Some(color[3]),
        _ => None,
    });
    assert_eq!(alpha, Some(1.0));
}

/// Esc in the main menu reaches FAF's escape handlers (the key map's
/// `escape`, which the front end has): the exit question, and Esc again
/// answers no. The lobby's changelog (FAF opens it on a new version) closes
/// with its X button and with Esc (from the lobby's chat box).
#[test]
fn front_end_escape_and_the_lobby_changelog() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.start_front_end().expect("main menu");
    let run = |seconds: f32| {
        for _ in 0..(seconds * 60.0) as u32 {
            vm.frame(1.0 / 60.0).unwrap();
        }
    };
    run(7.0);
    // FAF's exit question is a QuickDialog (kept in a local): watch for it.
    vm.lua()
        .load("local UIUtil = import('/lua/ui/uiutil.lua') local quick = UIUtil.QuickDialog UIUtil.QuickDialog = function(...) local d = quick(...) rawset(_G, 'TestDialog', d) return d end")
        .exec()
        .unwrap();
    let exit_question = || -> bool { vm.lua().load("local d = rawget(_G, 'TestDialog') return d ~= nil and not IsDestroyed(d)").eval().unwrap() };
    assert!(vm.key("Esc", false, false, false).unwrap(), "Esc is bound in the main menu");
    run(0.5);
    assert!(exit_question(), "Esc asks whether to exit");
    vm.key("Esc", false, false, false).unwrap();
    run(0.5);
    assert!(!exit_question(), "Esc again answers no");
    vm.lua()
        .load("import('/lua/user/prefs.lua').SetToCurrentProfile('MenuTutorialPrompt', true) import('/lua/ui/menus/main.lua').ButtonSkirmish()")
        .exec()
        .unwrap();
    run(3.0);
    let open = || -> bool { vm.lua().load("return import('/lua/ui/lobby/changelog/changelogdialog.lua').ChangelogInstance and true or false").eval().unwrap() };
    assert!(open(), "the lobby opened the changelog");
    let (x, y): (f32, f32) = vm
        .lua()
        .load("local b = import('/lua/ui/lobby/changelog/changelogdialog.lua').ChangelogInstance.HeaderEscapeButton return (b.Left() + b.Right()) / 2, (b.Top() + b.Bottom()) / 2")
        .eval()
        .unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
    vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
    vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
    run(0.5);
    assert!(!open(), "the X closed it");

    vm.lua().load("import('/lua/ui/lobby/changelog/changelogdialog.lua').CreateChangelogDialog(GetFrame(0))").exec().unwrap();
    run(0.5);
    assert!(open());
    assert!(vm.key("Esc", false, false, false).unwrap(), "Esc is bound in the front end");
    run(0.5);
    assert!(!open(), "Esc closed it");
}

/// `GetArmyAvatars`: the focus army's units whose blueprint has
/// The main menu's Change Profile, then Create: the name dialog
/// (`profile.lua` `CreationDialog`, depth `GetFrame(0).Depth() + 10`) is
/// under the menu's full-screen `topLevelGroup` (depth 100), but it is the
/// input capture (`MakeInputModal`), so its OK button takes the click and
/// the profile is made. Returns the profiles' names afterwards.
fn create_profile_from_the_main_menu(vm: &UserVm) -> Vec<String> {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.start_front_end().expect("main menu");
    let run = |seconds: f32| {
        for _ in 0..(seconds * 60.0) as u32 {
            vm.frame(1.0 / 60.0).unwrap();
        }
    };
    // The centre of the topmost text reading `label`.
    let text_at = |label: &str| -> (f32, f32) {
        let items = vm.draw_list().unwrap();
        items
            .iter()
            .rev()
            .find_map(|i| match i {
                DrawItem::Text { rect, text, .. } if text == label => Some(((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no '{label}' drawn"))
    };
    let click = |(x, y): (f32, f32)| {
        vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
        vm.mouse(MouseEvent::Press(1), x, y, Modifiers { left: true, ..Default::default() }).unwrap();
        vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
    };
    run(7.0);
    click(text_at("Change Profile"));
    run(3.0);
    let modal: bool = vm.lua().load("return GetInputCapture() ~= nil").eval().unwrap();
    assert!(modal, "the Profile Manager is modal (its UpdateProfileList read the profile list)");
    click(text_at("Create"));
    run(1.0);
    assert!(vm.text("Tester").unwrap(), "the name box has the focus");
    click(text_at("OK"));
    run(1.0);
    vm.lua()
        .load("local names = {} for _, p in GetPreference('profile.profiles') or {} do table.insert(names, p.Name) end table.sort(names) return names")
        .eval()
        .unwrap()
}

#[test]
fn faf_profile_created_from_the_main_menu() {
    let Some(vm) = vm() else { return };
    assert_eq!(create_profile_from_the_main_menu(&vm), ["Player", "Tester"]);
}

/// LOUD (Git-LOUD checked out in the game folder, docs/guides/running.md):
/// the same, with LOUD's main menu and profile dialog. Skipped without it.
#[test]
fn loud_profile_created_from_the_main_menu() {
    let Some(game) = rts_core_engine::test_data::require_game_dir("LOUD UI test") else {
        return;
    };
    let loud_init = game.join("Git-LOUD/bin/SupComDataPath.lua");
    if !loud_init.is_file() {
        eprintln!("skipping: no LOUD at {}", loud_init.display());
        return;
    }
    let engine = GameData::new(&loud_init, &game).engine();
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    assert_eq!(create_profile_from_the_main_menu(&vm), ["Player", "Tester"]);
}

/// A fresh profile is moho's shape: a list, `current` its index. Prefs
/// this engine wrote before keyed profiles by name (`current = 'player'`):
/// they load as a list, `current` the index of the one it named.
#[test]
fn profiles_are_a_list_and_old_named_ones_migrate() {
    let Some(vm) = vm() else { return };
    let fresh: (i64, String) = vm.lua().load("return GetPreference('profile.current'), GetPreference('profile.profiles')[1].Name").eval().unwrap();
    assert_eq!(fresh, (1, "Player".to_string()));
    let path = std::env::temp_dir().join(format!("rts-core-engine-old-profile-{}.prefs", std::process::id()));
    std::fs::write(&path, "profile = {\n\tcurrent = \"player\",\n\tprofiles = {\n\t\t[1] = { Name = \"Tester\" },\n\t\tplayer = { Name = \"Player\", UserKeyMap = { K = \"stop\" } },\n\t},\n}\n").unwrap();
    vm.load_prefs(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let read: (i64, i64, String, String, String, Option<String>) = vm
        .lua()
        .load("local p = GetPreference('profile') local Prefs = import('/lua/user/prefs.lua') return p.current, table.getn(p.profiles), p.profiles[1].Name, p.profiles[2].Name, Prefs.GetCurrentProfile().Name, GetPreference('profile.profiles.' .. p.current .. '.UserKeyMap').K")
        .eval()
        .unwrap();
    assert_eq!(read, (2, 2, "Tester".to_string(), "Player".to_string(), "Player".to_string(), Some("stop".to_string())));
    assert_eq!(vm.profile_name().unwrap().as_deref(), Some("Player"));
}

/// Of controls at the same depth under the mouse, the first in tree order
/// takes the click, as moho's walk keeps it.
#[test]
fn equal_depths_hit_the_first_control() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            rawset(_G, 'Clicked', {})
            for _, name in { 'first', 'second' } do
                local g = Group(GetFrame(0), name)
                LayoutHelpers.AtLeftTopIn(g, GetFrame(0), 100, 100)
                g.Width:Set(200) g.Height:Set(200)
                g.Depth:Set(50)
                g.HandleEvent = function(self, e) if e.Type == 'ButtonPress' then table.insert(Clicked, name) end return true end
            end
            "#,
        )
        .exec()
        .unwrap();
    vm.mouse(MouseEvent::Press(1), 150.0, 150.0, Modifiers { left: true, ..Default::default() }).unwrap();
    let clicked: Vec<String> = vm.lua().load("return Clicked").eval().unwrap();
    assert_eq!(clicked, ["first"]);
}

/// `General.QuickSelectPriority` (FAF's ACUs), which FAF's first update
/// zooms to and its avatar panel shows; nil without any.
#[test]
fn army_avatars_are_the_focus_armys_commanders() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    let unit = |id, blueprint: &str, army| UnitInfo { id, blueprint: blueprint.into(), army, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(5, "uel0105", 1), unit(7, "uel0001", 1), unit(9, "ual0001", 2)]));
    let ids: Vec<String> = vm.lua().load("local out = {} for _, u in GetArmyAvatars() or {} do table.insert(out, u:GetEntityId() .. ' ' .. tostring(u:IsInCategory('COMMAND'))) end return out").eval().unwrap();
    assert_eq!(ids, ["7 true"], "army 1's ACU, not its engineer or army 2's ACU");
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(5, "uel0105", 1)]));
    assert!(vm.lua().load("return GetArmyAvatars() == nil").eval::<bool>().unwrap(), "nil without one");
}

/// The lobby's map preview (`MapPreview`) shows the map's own preview image
/// (`SetTextureFromMap`) when the scenario names no image file.
#[test]
fn map_preview_draws_the_maps_image() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    let (own, from_map): (bool, bool) = vm
        .lua()
        .load(
            r#"
            local MapPreview = import('/lua/ui/controls/mappreview.lua').MapPreview
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local preview = MapPreview(GetFrame(0))
            LayoutHelpers.AtLeftTopIn(preview, GetFrame(0), 10, 10)
            preview.Width:Set(200) preview.Height:Set(200)
            return preview:SetTexture(''), preview:SetTextureFromMap('/maps/scmp_009/scmp_009.scmap')
            "#,
        )
        .eval()
        .unwrap();
    assert!(!own && from_map);
    let drawn = vm.draw_list().unwrap().into_iter().any(|i| matches!(i, DrawItem::Quad { texture: Some(t), rect, .. } if t == "#scmap:/maps/scmp_009/scmp_009.scmap" && rect == [10.0, 10.0, 210.0, 210.0]));
    assert!(drawn, "the preview draws the map's image");
}

/// The profile's sound options set the volumes at start (moho's
/// `optionslogic.Apply(true)`); without an audio device they still read back.
#[test]
fn profile_volumes_apply() {
    let Some(vm) = vm() else { return };
    let (music, vo, world): (f32, f32, f32) = vm
        .lua()
        .load(
            "local Prefs = import('/lua/user/prefs.lua') \
             local o = Prefs.GetFromCurrentProfile('options') or {} \
             o.music_volume = 40 o.vo_volume = 0 o.fx_volume = 75 \
             Prefs.SetToCurrentProfile('options', o)",
        )
        .exec()
        .and_then(|_| vm.apply_startup_options())
        .and_then(|_| vm.lua().load("return GetVolume('Music'), GetVolume('VO'), GetVolume('World')").eval())
        .expect("sound options");
    assert_eq!((music, vo, world), (0.4, 0.0, 0.75));
}

/// The profile's Level Of Detail applies at start too: FAF's setter hands
/// the engine `SC_CameraScaleLOD <level>` (the camera's LOD scale).
#[test]
fn profile_level_of_detail_applies() {
    let Some(vm) = vm() else { return };
    vm.take_console().unwrap();
    vm.lua()
        .load(
            "local Prefs = import('/lua/user/prefs.lua') \
             local o = Prefs.GetFromCurrentProfile('options') or {} \
             o.level_of_detail = 2 \
             Prefs.SetToCurrentProfile('options', o)",
        )
        .exec()
        .and_then(|_| vm.apply_startup_options())
        .expect("options");
    let console = vm.take_console().unwrap();
    assert!(console.iter().any(|l| l == "SC_CameraScaleLOD 2"), "{console:?}");
}

/// An enhancement ordered from the interface reaches FAF's
/// `OnCommandIssued` with its `LuaParams`, so the enhancement queue (the
/// construction panel's enhancement item and progress bar) has it.
#[test]
fn enhancement_orders_reach_the_enhancement_queue() {
    use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![UnitInfo { id: 42, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]));
    vm.frame(1.0 / 60.0).unwrap();
    let text = rts_core_engine::engine::sim::lua_data::LuaData::string;
    let script = rts_core_engine::engine::sim::lua_data::LuaData::Table(vec![(text("Enhancement"), text("AdvancedEngineering")), (text("TaskName"), text("EnhanceTask"))]);
    vm.command_issued(CommandKind::Script, CommandTarget::None, false, None, 1, &[42], Some(&script), 1).unwrap();
    let queued: Option<String> = vm
        .lua()
        .load("local q = import('/lua/ui/notify/enhancementqueue.lua').getEnhancementQueue()['42'] return q and q[1] and q[1].Name")
        .eval()
        .unwrap();
    assert_eq!(queued.as_deref(), Some("<LOC enhancements_0037>Tech 2 Engineering Suite"));
}

/// Engineers ordered to assist a finished T2 extractor cap it with mass
/// storages: the guard names the extractor's blueprint, so FAF's
/// `OnGuardIssued` hands it to `capping.lua`, which asks the sim to ring it.
#[test]
fn assisting_a_tech2_extractor_caps_it_with_storages() {
    use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    let unit = |id, bp: &str, x| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [x, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(42, "uel0105", 100.0), unit(43, "ueb1202", 110.0)]));
    vm.frame(1.0 / 60.0).unwrap();
    vm.set_selection(&[42]).unwrap();
    // The order table as FAF's exe hands it over (FAF probe probe_guardcmd):
    // the guarded unit's blueprint, its id and position.
    vm.lua().load("local cm = import('/lua/ui/game/commandmode.lua') local f = cm.OnCommandIssued cm.OnCommandIssued = function(c) SeenCommand = c return f(c) end").exec().unwrap();
    vm.command_issued(CommandKind::Guard, CommandTarget::Entity(43), false, None, 1, &[42], None, 1).unwrap();
    let seen: String = vm.lua().load("local c = SeenCommand return c.Blueprint .. ' ' .. c.Target.Type .. ' ' .. c.Target.EntityId .. ' ' .. c.Target.Position[1]").eval().unwrap();
    assert_eq!(seen, "ueb1202 Entity 43 110");
    let callbacks: Vec<_> = vm.take_orders().unwrap().into_iter().filter_map(|o| o.callback.map(|c| (c.func, o.units))).collect();
    assert!(callbacks.iter().any(|(func, units)| func == "RingWithStorages" && units.as_deref() == Some(&[42][..])), "{callbacks:?}");
}

/// A selected UEF commander in the game's interface, for its upgrade queue.
struct UpgradingAcu {
    vm: rts_core_engine::ui::UserVm,
}

impl UpgradingAcu {
    fn new() -> Option<Self> {
        let vm = vm()?;
        vm.set_screen(1280.0, 720.0).unwrap();
        vm.set_focus_army(1).unwrap();
        vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
        vm.start_hud().expect("game interface");
        // Past the opening, when the panels are still hidden.
        for _ in 0..420 {
            vm.frame(1.0 / 60.0).unwrap();
        }
        let acu = Self { vm };
        acu.vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![Self::info(0)]));
        acu.vm.update_units(&[Self::info(0)]).unwrap();
        acu.vm.set_selection(&[42]).unwrap();
        acu.vm.frame(1.0 / 60.0).unwrap();
        // The panel shows it, on the upgrade tab (which also writes the IDs
        // into the blueprint's upgrades).
        acu.vm.lua().load("import('/lua/ui/game/construction.lua').controls.enhancementTab:SetCheck(true)").exec().unwrap();
        let shown: (usize, bool) = acu.vm.lua().load("return table.getn(GetSelectedUnits() or {}), import('/lua/ui/game/construction.lua').controls.enhancementTab:IsChecked()").eval().unwrap();
        assert_eq!(shown, (1, true), "the commander is selected, its upgrade tab open");
        Some(acu)
    }

    /// The commander as a snapshot has it, with `scripts` upgrade orders.
    fn info(scripts: usize) -> rts_core_engine::ui::UnitInfo {
        use rts_core_engine::engine::{sim::command::CommandKind, snapshot::UnitDetail};
        let commands = vec![(CommandKind::Script as u8, None, 1, [0.0; 3]); scripts];
        rts_core_engine::ui::UnitInfo { id: 42, blueprint: "uel0001".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id: 42, commands, ..Default::default() }) }
    }

    /// The player orders `enhancement`, the local client's command `sent`.
    fn order(&self, enhancement: &str, queue: bool, sent: u64) {
        use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget};
        use rts_core_engine::engine::sim::lua_data::LuaData;
        let text = LuaData::string;
        let script = LuaData::Table(vec![(text("Enhancement"), text(enhancement)), (text("TaskName"), text("EnhanceTask"))]);
        self.vm.command_issued(CommandKind::Script, CommandTarget::None, queue, None, 1, &[42], Some(&script), sent).unwrap();
    }

    /// A snapshot that has run the first `acked` commands, the commander
    /// with `scripts` upgrade orders; then FAF's construction panel builds
    /// its queue again (as a selection refresh or a reselect has it do),
    /// dropping the upgrades it finds no order for.
    fn snapshot(&self, acked: u64, scripts: usize) {
        self.vm.set_orders_acked(acked);
        self.vm.update_units(&[Self::info(scripts)]).unwrap();
        self.vm.lua().load("import('/lua/ui/game/construction.lua').updateCommandQueue()").exec().unwrap();
    }

    /// FAF's upgrade list | the unit's command queue.
    fn state(&self) -> String {
        self.vm
            .lua()
            .load(
                "local q = import('/lua/ui/notify/enhancementqueue.lua').getEnhancementQueue()['42'] or {} \
                 local c = {} for _, e in __engine_unit(42):GetCommandQueue() do table.insert(c, e.type) end \
                 local n = {} for _, e in q do table.insert(n, e.ID) end \
                 return table.concat(n, ',') .. ' | ' .. table.concat(c, ',')",
            )
            .eval()
            .unwrap()
    }
}

/// Enhancement orders are in the unit's command queue as soon as they're
/// given (moho's UserUnit queue has them at once; the sim's details come a
/// snapshot later): FAF's construction panel counts the queue's Script
/// commands against its enhancement queue at OnCommandIssued and dropped
/// both queued enhancements when they weren't there yet. The prediction
/// gives way to the sim's queue once the sim has run the orders, whatever
/// it made of them.
#[test]
fn enhancement_orders_stay_queued_until_the_sim_confirms() {
    let Some(acu) = UpgradingAcu::new() else { return };
    acu.order("AdvancedEngineering", false, 1);
    acu.order("Shield", true, 2);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script");
    // The sim hasn't run them yet: the same (empty) details keep the prediction.
    acu.snapshot(0, 0);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script");
    // The sim's queue arrives: its commands replace the prediction.
    acu.snapshot(2, 2);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script");
    // An unqueued order replaces the queue at once; the sim refuses it.
    acu.vm.command_issued(rts_core_engine::engine::sim::command::CommandKind::Script, rts_core_engine::engine::sim::command::CommandTarget::None, false, None, 1, &[42], None, 3).unwrap();
    assert_eq!(acu.state().split(" | ").nth(1), Some("Script"), "an unqueued order replaces the queue");
    acu.vm.set_orders_acked(3);
    acu.vm.update_units(&[UpgradingAcu::info(2)]).unwrap();
    assert_eq!(acu.state().split(" | ").nth(1), Some("Script,Script"), "the refused order goes, though the sim's queue is as it was");
}

/// The construction panel shows an engineer's queued structures (moho's
/// build queue takes mobile builds too), those just ordered included,
/// though a paused sim has run none of them; the same for a factory's builds
/// and the panel's edits of its queue.
#[test]
fn build_queues_show_orders_the_sim_has_not_run() {
    use rts_core_engine::engine::sim::command::{CommandKind as K, CommandTarget as T};
    use rts_core_engine::engine::{sim::math::FxVec3, snapshot::UnitDetail};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    let unit = |id: u32, bp: &str, commands: &[(K, &str, u32)]| {
        let commands = commands.iter().map(|&(k, bp, n)| (k as u8, Some(bp.to_owned()), n, [100.0, 20.0, 200.0])).collect();
        UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id, commands, ..Default::default() }) }
    };
    let units = [unit(42, "uel0105", &[(K::BuildMobile, "ueb1101", 1)]), unit(43, "ueb0101", &[(K::BuildFactory, "uel0201", 3)])];
    let mut world = rts_core_engine::ui::UiWorld::from_units(units.to_vec());
    std::sync::Arc::get_mut(world.latest.as_mut().unwrap()).unwrap().entities[1].kind = rts_core_engine::engine::snapshot::ViewKind::Structure;
    vm.set_world(world);
    vm.update_units(&units).unwrap();
    vm.lua().load("ShownQueues = {} local gm = import('/lua/ui/game/gamemain.lua') local f = gm.OnQueueChanged gm.OnQueueChanged = function(q) table.insert(ShownQueues, q) return f(q) end").exec().unwrap();
    let shown = |id: u32| -> String {
        vm.lua().load("local out = {} for _, e in SetCurrentFactoryForQueueDisplay(__engine_unit(...)) or {} do table.insert(out, e.id .. ' ' .. e.count) end return table.concat(out, ', ')").call(id).unwrap()
    };
    let heard = || -> i64 { vm.lua().load("return table.getn(ShownQueues)").eval().unwrap() };
    let at = T::Ground(FxVec3::from_f64(110.0, 20.0, 200.0));
    let give = |kind, target, queue, bp: Option<&str>, count, unit, sent| {
        let changed = vm.command_issued(kind, target, queue, bp, count, &[unit], None, sent).unwrap();
        vm.check_queue().unwrap();
        changed
    };
    assert_eq!(shown(42), "ueb1101 1", "what the sim has");
    give(K::BuildMobile, at, true, Some("ueb1101"), 1, 42, 1);
    give(K::BuildMobile, at, true, Some("ueb1103"), 1, 42, 2);
    assert_eq!(heard(), 2, "FAF's panel hears of each");
    assert_eq!(shown(42), "ueb1101 2, ueb1103 1");
    // The game resumes: the sim runs the first, then the second.
    vm.set_orders_acked(1);
    vm.update_units(&[unit(42, "uel0105", &[(K::BuildMobile, "ueb1101", 1), (K::BuildMobile, "ueb1101", 1)])]).unwrap();
    assert_eq!(shown(42), "ueb1101 2, ueb1103 1");
    give(K::Move, at, false, None, 0, 42, 3);
    assert_eq!(shown(42), "", "a move in place of the builds");

    assert_eq!(shown(43), "uel0201 3");
    assert!(!give(K::Move, at, false, None, 0, 43, 4));
    assert!(give(K::Upgrade, T::None, true, Some("ueb0201"), 1, 43, 5), "what it may build changed: the panel's tabs follow");
    give(K::BuildFactory, T::None, true, Some("uel0202"), 5, 43, 6);
    assert_eq!(shown(43), "uel0201 3, ueb0201 1, uel0202 5", "a rally order leaves a factory's builds");
    let before = heard();
    vm.build_count_changed(&[43], 1, -1, 7).unwrap();
    vm.build_count_changed(&[43], 3, 2, 8).unwrap();
    vm.check_queue().unwrap();
    assert_eq!(heard(), before + 1, "the edits of a frame are told together");
    assert_eq!(shown(43), "uel0201 2, ueb0201 1, uel0202 7");
    // The sim has run them all, and refused the upgrade.
    vm.set_orders_acked(8);
    vm.update_units(&[unit(43, "ueb0101", &[(K::BuildFactory, "uel0201", 2)])]).unwrap();
    assert_eq!(shown(43), "uel0201 2");
    // A unit the snapshots have no details of (deselected, another seat's)
    // is let go of its orders all the same.
    let mut bare = unit(44, "uel0105", &[]);
    bare.detail = None;
    let snapshot = |acked: u64| {
        let mut world = rts_core_engine::ui::UiWorld::from_units(vec![bare.clone()]);
        std::sync::Arc::get_mut(world.latest.as_mut().unwrap()).unwrap().local_acked = acked;
        vm.set_world(world);
    };
    snapshot(8);
    vm.update_units(std::slice::from_ref(&bare)).unwrap();
    give(K::BuildMobile, at, true, Some("ueb1101"), 1, 44, 9);
    snapshot(8);
    assert_eq!(shown(44), "ueb1101 1", "not run yet");
    snapshot(9);
    assert_eq!(shown(44), "", "run");
}

/// #325: upgrades clicked one after another. The sim confirms the first
/// while the others are still on their way: those stay in the queue, so
/// FAF's panel keeps showing every one. (All the predictions used to go
/// when the queue first changed, and the panel dropped an upgrade for
/// each order it then missed, the one being built first.)
#[test]
fn enhancement_orders_confirmed_one_by_one_all_stay_queued() {
    let Some(acu) = UpgradingAcu::new() else { return };
    let all = "AdvancedEngineering,Shield,HeavyAntiMatterCannon | Script,Script,Script";
    acu.order("AdvancedEngineering", false, 1);
    acu.order("Shield", true, 2);
    acu.snapshot(1, 1);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script", "the second is still on its way");
    acu.order("HeavyAntiMatterCannon", true, 3);
    assert_eq!(acu.state(), all);
    acu.snapshot(1, 1);
    assert_eq!(acu.state(), all);
    acu.snapshot(2, 2);
    assert_eq!(acu.state(), all);
    acu.snapshot(3, 3);
    assert_eq!(acu.state(), all);
    // The first is built: the panel moves on to the next two.
    acu.snapshot(3, 2);
    assert_eq!(acu.state(), "Shield,HeavyAntiMatterCannon | Script,Script");
}

/// #325: upgrades queued in a paused game. Nothing confirms them however
/// long the pause (they used to leave the queue after 2 s, and the panel
/// dropped them all), and they're all there when it runs on.
#[test]
fn enhancement_orders_given_while_paused_stay_queued() {
    let Some(acu) = UpgradingAcu::new() else { return };
    acu.order("AdvancedEngineering", false, 1);
    acu.order("Shield", true, 2);
    for _ in 0..600 {
        acu.vm.frame(1.0 / 60.0).unwrap();
    }
    acu.snapshot(0, 0);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script", "ten seconds into the pause");
    acu.snapshot(2, 2);
    assert_eq!(acu.state(), "AdvancedEngineering,Shield | Script,Script");
}

/// Hovering a structure in the build menu shows FAF's extended tooltip:
/// its description, armour, weapons (`gui_render_armament_detail`) and
/// vision lines, laid out on screen.
#[test]
fn build_tooltip_shows_weapon_details() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let report: String = vm
        .lua()
        .load(
            r#"
            local detail = import('/lua/ui/game/unitviewdetail.lua')
            detail.Show(__blueprints['ueb2101'], nil, 'ueb2101')
            local V = detail.View
            local D = V and V.Description
            if not D then return 'no Description (uvd_format ' .. tostring(Prefs.GetOption('uvd_format')) .. ')' end
            local lines = {}
            for i, t in D.Value or {} do
                if not t:IsHidden() and t:GetText() ~= '' then table.insert(lines, t:GetText()) end
            end
            return string.format('hidden=%s view_hidden=%s at %d,%d %dx%d | %s', tostring(D:IsHidden()), tostring(V:IsHidden()), D.Left(), D.Top(), D.Width(), D.Height(), table.concat(lines, ' / '))
            "#,
        )
        .eval()
        .unwrap();
    eprintln!("{report}");
    assert!(report.contains("hidden=false"), "{report}");
    assert!(report.contains("DPS"), "the weapon line: {report}");
}

/// The game ends: `SessionIsGameOver` turns true and FAF's
/// `uimain.NoteGameOver` runs once (focus army -1, "Game over." announced);
/// the score screen's `SessionEndGame` asks the engine to leave, taken once.
#[test]
fn game_over_reaches_the_interface() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    let lua = vm.lua();
    assert!(!lua.load("return SessionIsGameOver()").eval::<bool>().unwrap());
    // FAF's own handler, raising rather than logging its errors.
    lua.load("import('/lua/ui/uimain.lua').NoteGameOver()").exec().expect("NoteGameOver");
    vm.set_focus_army(1).unwrap();
    vm.set_game_over().unwrap();
    assert!(lua.load("return SessionIsGameOver()").eval::<bool>().unwrap());
    assert_eq!(lua.load("return GetFocusArmy()").eval::<i64>().unwrap(), -1, "NoteGameOver makes everyone an observer");
    vm.set_focus_army(1).unwrap();
    vm.set_game_over().unwrap();
    assert_eq!(lua.load("return GetFocusArmy()").eval::<i64>().unwrap(), 1, "noted once");
    assert!(!vm.take_session_left().unwrap());
    lua.load("SessionEndGame()").exec().unwrap();
    assert!(vm.take_session_left().unwrap());
    assert!(!vm.take_session_left().unwrap(), "taken once");
    // FAF's score screen's Continue (`ExitGame`) returns to the main menu,
    // not an exit of the engine (`UserVm::take_menu_request`).
    lua.load("ExitGame()").exec().unwrap();
    assert!(vm.take_session_left().unwrap());
    assert!(vm.take_menu_request().unwrap());
    assert!(!vm.take_menu_request().unwrap(), "taken once");
    assert!(!vm.exit_requested().unwrap(), "ExitGame returns to the menu, not out of the engine");
}

/// The retail game's score screen reads `scoreaccum.scoreData` (it has no
/// FAF `hotstats.lua`), which its `UserSync.lua` fills from the sim:
/// `SessionEndGame` neither imports a file the retail game doesn't have nor
/// writes over those scores. Zeros over them lacked the mass, energy and
/// wasted columns, and the score screen errored; retail shows them all.
#[test]
fn session_end_keeps_the_retail_sims_scores() {
    let Some(vm) = retail_vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    // What `UserSync.lua` does with the sim's `Sync.Score`.
    vm.lua()
        .load("import('/lua/ui/game/scoreaccum.lua').UpdateScoreData({ { general = { score = 330, mass = 720, energy = 7104 }, resources = { massover = 2, energyover = 52 } } })")
        .exec()
        .expect("the sim's scores");
    vm.lua().load("SessionEndGame()").exec().expect("SessionEndGame on the retail Lua");
    let scores: Vec<f64> = vm
        .lua()
        .load("local s = import('/lua/ui/game/scoreaccum.lua').scoreData.current[1] return { s.general.score, s.general.mass, s.general.energy, s.resources.massover, s.resources.energyover }")
        .eval()
        .expect("the retail score data");
    assert_eq!(scores, [330.0, 720.0, 7104.0, 2.0, 52.0]);
}

/// Quitting mid-match (`SessionEndGame`): as moho, this client's own sim
/// then ends its game with one last tick, which syncs its scores to the
/// interface. FAF's score screen waits for those (`hotstats.scoreData`: real
/// FAF shows them after quitting mid-match), then builds.
#[test]
fn quitting_a_match_gets_the_score_screen_the_sims_scores() {
    use rts_core_engine::engine::api::sim_time::current_tick;
    use rts_core_engine::engine::snapshot::{self, ArmyInfo};
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else { return };
    let mut engine = data.engine();
    let session = engine::session::SessionConfig { ticks: Some(0), ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    // Long enough for the commanders to have made some mass.
    for _ in 0..100 {
        engine.tick().expect("tick");
    }
    let vm = vm_on(&data);
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[
        ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false },
        ArmyInfo { index: 2, name: "ARMY_2".into(), nickname: "Rival".into(), faction: 3, human: false, civilian: false },
    ])
    .unwrap();
    vm.start_hud().expect("game interface");
    let ready = || {
        vm.lua()
            .load("local s = import('/lua/ui/dialogs/hotstats.lua').scoreData return not not (s.interval and s.current and s.history)")
            .eval::<bool>()
            .unwrap_or(false)
    };
    let (sink, rx, _request) = snapshot::channel();
    engine.set_snapshot_sink(sink);
    let control = snapshot::SimControl::new(100);
    engine.set_sim_control(control.clone());
    vm.lua().load("SessionEndGame()").exec().unwrap();
    assert!(!ready(), "the score screen waits for the sim's scores");
    // What the window does with `SessionEndGame` (`render::frame`).
    assert!(vm.take_session_left().unwrap());
    control.leave();
    let left_at = current_tick(engine.sim_lua());
    let renderer = std::thread::spawn(move || {
        let mut synced = Vec::new();
        while let Ok(mut s) = rx.recv_timeout(std::time::Duration::from_secs(5)) {
            drop(s.ticket.take());
            synced.append(&mut s.sync);
            if s.game_over {
                break;
            }
        }
        // Time for more ticks (100 ms each), were the sim still running.
        std::thread::sleep(std::time::Duration::from_millis(500));
        control.close();
        synced
    });
    engine.run_realtime().expect("sim");
    for v in renderer.join().unwrap() {
        vm.sync(&v).expect("sync");
    }
    assert_eq!(current_tick(engine.sim_lua()), left_at + 1, "one last tick, then the sim stays stopped");
    assert!(ready(), "the sim's last tick gives the score screen its data");
    let mined: f64 = vm
        .lua()
        .load("return import('/lua/ui/dialogs/hotstats.lua').scoreData.current[1].resources.massin.total")
        .eval()
        .expect("scores");
    assert!(mined > 0.0, "the sim's scores: {mined} mass");
    // The score screen FAF's score tab opens: it waits (its thread pumps
    // frames) for the data, then builds the dialog.
    vm.lua().load("import('/lua/ui/game/tabs.lua').EndGame()").exec().unwrap();
    for _ in 0..90 {
        vm.frame(1.0 / 60.0).expect("score frames");
    }
    assert!(
        vm.lua().load("return import('/lua/ui/dialogs/score.lua').scoreScreenActive").eval::<bool>().unwrap(),
        "the score screen is up"
    );
    let texts: Vec<String> = vm
        .draw_list()
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            DrawItem::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t.contains("Continue")), "the score screen's dialog built: {texts:?}");
}

/// The user function `SetFocusArmy` is 1-based like `GetFocusArmy` (-1 the
/// observer view) and raises outside 1 .. armies; the console command of the
/// same name is 0-based (FAF's score board sends `armyID - 1`). Real game
/// (`probe_focus_rule`): `SetFocusArmy(1)` shows army 1, `SetFocusArmy(0)`,
/// `(-2)` and `(99)` raise "Invalid army index of 0; must be between 1 and 10
/// inclusive.", the console's `SetFocusArmy 1` shows army 2.
#[test]
fn set_focus_army_is_one_based() {
    let Some(vm) = vm() else { return };
    vm.set_armies(&two_armies(false)).unwrap();
    let r: (i64, i64, i64) = vm.lua().load("SetFocusArmy(1) local a = GetFocusArmy() SetFocusArmy(2) local b = GetFocusArmy() SetFocusArmy(-1) return a, b, GetFocusArmy()").eval().expect("focus");
    assert_eq!(r, (1, 2, -1));
    assert_eq!(vm.focus_army(), None);
    for bad in [0, -2, 3] {
        let err = vm.lua().load(format!("SetFocusArmy({bad})")).exec().expect_err("out of range raises");
        assert!(err.to_string().contains(&format!("Invalid army index of {bad}; must be between 1 and 2 inclusive.")), "{err}");
    }
    assert_eq!(vm.lua().load("return GetFocusArmy()").eval::<i64>().unwrap(), -1, "unchanged");
    vm.console("SetFocusArmy 1").unwrap();
    assert_eq!(vm.lua().load("return GetFocusArmy()").eval::<i64>().unwrap(), 2, "the console's is 0-based");
}

/// Two armies, AIs (an observer's game) or army 1 a human player's.
fn two_armies(human: bool) -> [rts_core_engine::engine::snapshot::ArmyInfo; 2] {
    use rts_core_engine::engine::snapshot::ArmyInfo;
    [
        ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "North".into(), faction: 1, human, civilian: false },
        ArmyInfo { index: 2, name: "ARMY_2".into(), nickname: "South".into(), faction: 3, human: false, civilian: false },
    ]
}

/// FAF's game interface for a two-army game as the renderer hands it over
/// (`render::frame`): `own` the client's army (-1 an observer), a beat of
/// scores so the score board lays its lines out.
fn score_board(own: i64) -> Option<UserVm> {
    use rts_core_engine::engine::sim::army::Alliance;
    use rts_core_engine::engine::sync::SyncValue as V;
    let vm = vm()?;
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_armies(&two_armies(own == 1)).unwrap();
    vm.set_alliances(&[(1, 2, Alliance::Enemy), (2, 1, Alliance::Enemy)]).unwrap();
    let s = |x: &str| V::Str(x.into());
    vm.set_scenario(&V::Table(vec![
        (s("name"), s("Seton's Clutch")),
        (s("type"), s("skirmish")),
        (s("size"), V::Table(vec![(V::Num(1.0), V::Num(1024.0)), (V::Num(2.0), V::Num(1024.0))])),
        (s("PlayableAreaWidth"), V::Num(1024.0)),
        (s("PlayableAreaHeight"), V::Num(1024.0)),
        (s("Options"), V::Table(vec![(s("Share"), s("ShareUntilDeath")), (s("Victory"), s("demoralization"))])),
    ]))
    .unwrap();
    vm.set_session_flags(false, own < 1).unwrap();
    vm.set_focus_army(own).unwrap();
    vm.start_hud().expect("game interface");
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    let score = |name: &str| V::Table(vec![(s("name"), s(name)), (s("general"), V::Table(vec![(s("score"), V::Num(100.0))]))]);
    let econ = |army| rts_core_engine::engine::snapshot::ArmyEconomy { army, mass: [army as f32 * 100.0, 650.0, 1.0, 0.0, 0.0, 0.0], energy: [0.0; 6], resource_sharing: true };
    let beat = |tick: u64| {
        vm.sync(&V::Table(vec![(s("Score"), V::Table(vec![(V::Num(1.0), score("North")), (V::Num(2.0), score("South"))]))])).expect("OnSync");
        vm.beat(tick, &[econ(1), econ(2)]).expect("beat");
        vm.frame(0.1).unwrap();
    };
    beat(10);
    beat(11);
    Some(vm)
}

/// Clicks the middle of the score board's line for army `army` (0: the
/// Observer line), as FAF's `HandleEvent` there hears it.
fn click_score_line(vm: &UserVm, army: i64) {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let (x, y): (f64, f64) = vm
        .lua()
        .load(format!(
            "for _, l in import('/lua/ui/game/score.lua').controls.armyLines do \
                if l.armyID == {army} and not l:IsHidden() then return (l.Left() + l.Right()) / 2, (l.Top() + l.Bottom()) / 2 end \
            end error('no visible score line for army {army}')"
        ))
        .eval()
        .expect("score line");
    let left = Modifiers { left: true, ..Default::default() };
    vm.mouse(MouseEvent::Move, x as f32, y as f32, Modifiers::default()).unwrap();
    assert!(vm.mouse(MouseEvent::Press(1), x as f32, y as f32, left).unwrap(), "the score line takes the click at ({x}, {y})");
    vm.mouse(MouseEvent::Release(1), x as f32, y as f32, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
}

/// An observer clicks an army's line in FAF's score board (`ConExecute
/// 'SetFocusArmy n'`): the interface now shows that army (`GetFocusArmy`,
/// `GetArmiesTable().focusArmy`, its economy in the top bar, and FAF's panels
/// hear `Sync.FocusArmyChanged`); the Observer line goes back to every army.
#[test]
fn an_observer_switches_army_from_the_score_board() {
    use rts_core_engine::engine::sync::SyncValue as V;
    let Some(vm) = score_board(-1) else { return };
    // FAF caches `GetArmiesTable` (`/lua/ui/override/ArmiesTable.lua`,
    // refreshed every 4 s): wait that out before reading it.
    let focus = || -> (i64, i64) {
        for _ in 0..300 {
            vm.frame(1.0 / 60.0).unwrap();
        }
        vm.lua().load("return GetFocusArmy(), GetArmiesTable().focusArmy").eval().unwrap()
    };
    assert_eq!(focus(), (-1, -1));
    click_score_line(&vm, 2);
    assert_eq!(focus(), (2, 2), "army 2's view");
    assert_eq!(vm.focus_army(), Some(2), "the engine draws army 2's intel");
    // The next Sync tells FAF's panels (avatars, tabs, ...).
    vm.lua().load("rawset(_G, '__test_changed', false) local f = import('/lua/ui/game/avatars.lua').FocusArmyChanged import('/lua/ui/game/avatars.lua').FocusArmyChanged = function() rawset(_G, '__test_changed', true) f() end").exec().unwrap();
    vm.sync(&V::Table(vec![])).unwrap();
    let changed: (bool, i64, i64) = vm.lua().load("return rawget(_G, '__test_changed'), Sync.FocusArmyChanged.new, Sync.FocusArmyChanged.old").eval().unwrap();
    assert_eq!(changed, (true, 2, -1));
    vm.sync(&V::Table(vec![])).unwrap();
    assert!(vm.lua().load("return Sync.FocusArmyChanged == nil").eval::<bool>().unwrap(), "noted once");
    // Army 2's economy in the top bar.
    vm.beat(12, &[
        rts_core_engine::engine::snapshot::ArmyEconomy { army: 1, mass: [100.0, 650.0, 1.0, 0.0, 0.0, 0.0], energy: [0.0; 6], resource_sharing: true },
        rts_core_engine::engine::snapshot::ArmyEconomy { army: 2, mass: [200.0, 650.0, 1.0, 0.0, 0.0, 0.0], energy: [0.0; 6], resource_sharing: true },
    ]).unwrap();
    let stored: f64 = vm.lua().load("return GetEconomyTotals().stored.MASS").eval().unwrap();
    assert_eq!(stored, 200.0);
    click_score_line(&vm, 0);
    assert_eq!(focus(), (-1, -1), "the Observer line: every army again");
    assert_eq!(vm.focus_army(), None);
}

/// A player in a live game can't take another army's view nor drop to the
/// observer view (moho's `ValidateFocusArmyRequest`): clicking a line, the
/// console command and the user function all leave the focus on their own
/// army. Real game (`probe_focus_rule`, cheats off): `SetFocusArmy(-1)` and
/// `ConExecute('SetFocusArmy -1')` leave army 1's view. (Another army's view
/// went through there only because a single-player `/map` launch gives its
/// one client every army's command source; a lobby game gives each player
/// their own army's.) With cheats on, both go through.
#[test]
fn a_player_keeps_their_armys_view() {
    let Some(vm) = score_board(1) else { return };
    click_score_line(&vm, 2);
    let focus = || -> i64 { vm.lua().load("return GetFocusArmy()").eval().unwrap() };
    assert_eq!(focus(), 1);
    vm.console("SetFocusArmy 1").unwrap();
    vm.console("SetFocusArmy -1").unwrap();
    vm.lua().load("SetFocusArmy(-1)").exec().unwrap();
    vm.lua().load("SetFocusArmy(2)").exec().unwrap();
    assert_eq!(focus(), 1);
    assert_eq!(vm.focus_army(), Some(1));
    // Their own army is always theirs to show; cheats allow any, and the
    // observer view, and back.
    vm.lua().load("SetFocusArmy(1)").exec().unwrap();
    assert_eq!(focus(), 1);
    vm.lua().load("rawget(_G, '__engine_session').Options.CheatsEnabled = 'true' SetFocusArmy(2)").exec().unwrap();
    assert_eq!(focus(), 2, "cheats on");
    vm.lua().load("SetFocusArmy(-1)").exec().unwrap();
    assert_eq!(focus(), -1, "cheats on: the observer view");
    vm.lua().load("SetFocusArmy(1)").exec().unwrap();
    assert_eq!(focus(), 1, "and back to their own army");
}

/// A profile list as FAF writes it (`profiles` an array, `current` an
/// index): `GetPreference('profile.profiles.1.options')` reaches it, so the
/// options survive init (FAF's `GetCurrent` would otherwise fill a fresh
/// set of defaults over them) and `GetOptions` reads them.
#[test]
fn preferences_reach_profiles_by_index() {
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else {
        return;
    };
    let engine = data.engine();
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    let p = std::env::temp_dir().join(format!("profiles-by-index-{}.prefs", std::process::id()));
    std::fs::write(&p, "profile = {\n current = 1,\n profiles = {\n { Name = 'tester', options = { secondary_adapter = '1920,1080,60', vsync = 0 } },\n },\n}\n").unwrap();
    vm.load_prefs(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    vm.init().expect("userInit.lua");
    let read: (String, i64, String) = vm.lua().load("return GetOptions('secondary_adapter'), GetOptions('vsync'), import('/lua/user/prefs.lua').GetCurrentProfile().Name").eval().unwrap();
    assert_eq!(read, ("1920,1080,60".to_string(), 0, "tester".to_string()));
}

/// Picture-in-picture popups from the sim's requests: a player sees their
/// own side's and allies' events, never an enemy's; observers see all; a
/// reason turned off shows nothing; the same event replaces its popup.
#[test]
fn pip_requests_follow_the_focus_army() {
    use rts_core_engine::engine::sim::army::Alliance;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_alliances(&[(1, 3, Alliance::Ally), (3, 1, Alliance::Ally)]).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let shown = |code: &str| -> i64 {
        vm.lua()
            .load(format!("local PiP = import('/lua/ui/game/pip.lua') PiP.SetSlots(0) PiP.SetSlots(4) {code} return table.getn(PiP.Popups())"))
            .eval()
            .unwrap()
    };
    let request = |army: u32, reason: &str, id: u32| format!("{{ army = {army}, reason = '{reason}', entities = {{ {id} }}, position = {{ 100, 20, 100 }} }}");
    let send = |list: &[String]| format!("PiP.OnRequests({{ {} }})", list.join(", "));
    assert_eq!(shown(&send(&[request(1, "acu_death", 5)])), 1, "own commander");
    assert_eq!(shown(&send(&[request(3, "experimental_started", 6)])), 1, "an ally's experimental");
    assert_eq!(shown(&send(&[request(2, "acu_death", 7)])), 0, "an enemy's: never");
    assert_eq!(shown(&send(&[request(1, "acu_death", 5), request(1, "acu_death", 5)])), 1, "the same event replaces its popup");
    assert_eq!(shown(&format!("PiP.Reasons.acu_death = false {}", send(&[request(1, "acu_death", 5)]))), 0, "turned off");
    let keys: String = vm.lua().load("local items = import('/lua/options/options.lua').options.ui.items local keys = {} for _, it in items do if string.find(it.key or '', '^pip_') then table.insert(keys, it.key) end end return table.concat(keys, ',')").eval().unwrap();
    assert_eq!(keys, "pip_acu_death,pip_experimental_started", "the Interface tab's options");
    let option_off = "local Prefs = import('/lua/user/prefs.lua') local o = Prefs.GetFromCurrentProfile('options') or {} o.pip_experimental_started = 0 Prefs.SetToCurrentProfile('options', o)";
    assert_eq!(shown(&format!("{option_off} {}", send(&[request(1, "experimental_started", 9)]))), 0, "the player's option off");
    vm.set_focus_army(-1).unwrap();
    assert_eq!(shown(&format!("PiP.Reasons.acu_death = {{ zoom = 40 }} {}", send(&[request(2, "acu_death", 7), request(4, "mod_event", 8)]))), 2, "observers see every side, and a mod's reason");
}

/// A popup keeps its distance from the screen's edges when the screen
/// changes size: where it opens by itself, and where a player dragged it
/// (from the nearest edges); so does the next one to open there.
#[test]
fn pip_popups_stay_by_their_edge_when_the_screen_resizes() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    // (The score panel, which the popup lines up with, slides in and out.)
    let settle = || (0..180).for_each(|_| vm.frame(1.0 / 60.0).unwrap());
    settle();
    vm.lua().load("import('/lua/ui/game/score.lua').ToggleScoreControl(true)").exec().unwrap();
    settle();
    let show = || vm.lua().load("import('/lua/ui/game/pip.lua').Show { id = 'test', position = { 100, 20, 100 }, title = 'Test' }").exec().unwrap();
    // The popup's left, top, right, bottom, then the screen's right and bottom.
    let edges = || -> [f32; 6] {
        vm.frame(1.0 / 60.0).unwrap();
        vm.lua().load("local p = import('/lua/ui/game/pip.lua').Popups()[1] local f = GetFrame(0) return { p.Left(), p.Top(), p.Right(), p.Bottom(), f.Right(), f.Bottom() }").eval().unwrap()
    };
    let near = |a: [f32; 4], b: [f32; 4], what: &str| assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1.0), "{what}: {a:?}, not {b:?}");
    let right_bottom = |e: [f32; 6]| [e[4] - e[2], e[5] - e[3], e[2] - e[0], e[3] - e[1]];
    let sizes = [(1920.0, 1080.0), (1024.0, 768.0), (1280.0, 720.0)];

    show();
    let opened = right_bottom(edges());
    for (w, h) in sizes {
        vm.set_screen(w, h).unwrap();
        near(right_bottom(edges()), opened, "never moved, open");
        show();
        near(right_bottom(edges()), opened, "never moved, the next one");
    }

    // The score panel put away, off the screen: the popup stays on it.
    let toggle_score = || vm.lua().load("import('/lua/ui/game/score.lua').ToggleScoreControl()").exec().unwrap();
    toggle_score();
    settle();
    let e = edges();
    assert!(e[0] >= 0.0 && e[2] <= e[4], "open while the score panel is put away: {e:?}");
    show();
    let e = edges();
    assert!(e[0] >= 0.0 && e[2] <= e[4], "opened with the score panel away: {e:?}");
    toggle_score();
    settle();
    near(right_bottom(edges()), opened, "the score panel back");

    // Dragged by its title bar.
    let drag = |dx: f32, dy: f32| {
        let e = edges();
        let (x, y) = (e[0] + 100.0, e[1] + 20.0);
        let left = Modifiers { left: true, ..Default::default() };
        for (event, x, y, m) in [
            (MouseEvent::Move, x, y, Modifiers::default()),
            (MouseEvent::Press(1), x, y, left),
            (MouseEvent::Move, x + dx / 2.0, y + dy / 2.0, left),
            (MouseEvent::Move, x + dx, y + dy, left),
            (MouseEvent::Release(1), x + dx, y + dy, Modifiers::default()),
        ] {
            vm.mouse(event, x, y, m).unwrap();
            vm.frame(1.0 / 60.0).unwrap();
        }
        let to = edges();
        near([to[0], to[1], to[2], to[3]], [e[0] + dx, e[1] + dy, e[2] + dx, e[3] + dy], "dragged");
        to
    };
    let moved = right_bottom(drag(-30.0, 40.0));
    for (w, h) in sizes {
        vm.set_screen(w, h).unwrap();
        near(right_bottom(edges()), moved, "moved by the right edge, open");
        show();
        near(right_bottom(edges()), moved, "moved by the right edge, the next one");
    }
    let left_top = |e: [f32; 6]| [e[0], e[1], e[2] - e[0], e[3] - e[1]];
    let e = edges();
    let moved = left_top(drag(50.0 - e[0], 90.0 - e[1]));
    for (w, h) in sizes {
        vm.set_screen(w, h).unwrap();
        near(left_top(edges()), moved, "moved to the left edge, open");
        show();
        near(left_top(edges()), moved, "moved to the left edge, the next one");
    }
}

/// The create-unit (cheat) dialog sorts units by layer from the registered
/// `Physics.BuildOnLayerCaps` text: naval structures go under sea,
/// not land. Only the two Land+Air structures (`'17'`) aren't identified:
/// FAF's `GetLayerGroup` takes `17 mod 16 = 1` for impossible, in the real
/// game too.
#[test]
fn create_unit_dialog_identifies_every_layer() {
    let Some(vm) = vm() else { return };
    let (unknown, naval, extractor, sonar): (String, String, String, String) = vm
        .lua()
        .load(
            r#"
            local unknown = {}
            local alert = _ALERT
            _ALERT = function(_, id, cap) table.insert(unknown, tostring(id) .. '=' .. tostring(cap)) end
            local logic = import('/lua/ui/dialogs/createunit.logic.lua')
            for id, bp in __blueprints do
                if type(id) == 'string' and bp.Physics and bp.Physics.MotionType then logic.GetLayerGroup(id) end
            end
            _ALERT = alert
            table.sort(unknown)
            return table.concat(unknown, ' '), logic.GetLayerGroup('ueb0103'), logic.GetLayerGroup('uab1103'), logic.GetLayerGroup('ueb3102')
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!((unknown.as_str(), naval.as_str(), extractor.as_str(), sonar.as_str()), ("ueb5208=17 urb5206=17", "sea", "amph", "sea"));
}

/// FAF's draggable build queue (option `gui_draggable_queue`, off by
/// default): pressing a factory's queue entry, moving over another and
/// releasing reorders the queue (construction.lua's `MoveItemInQueue` /
/// `UpdateBuildList`: the queue cut back to the first moved entry, then
/// built again in the new order).
#[test]
fn dragging_a_queue_entry_reorders_the_factory_queue() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.lua().load("import('/lua/user/prefs.lua').SetOption('gui_draggable_queue', 1)").exec().unwrap();
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.set_focus_army(1).unwrap();
    vm.set_armies(&[rts_core_engine::engine::snapshot::ArmyInfo { index: 1, name: "ARMY_1".into(), nickname: "Player".into(), faction: 1, human: true, civilian: false }]).unwrap();
    vm.start_hud().unwrap();
    for _ in 0..420 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    vm.take_selection_request().unwrap();
    let bf = rts_core_engine::engine::sim::command::CommandKind::BuildFactory as u8;
    let detail = UnitDetail {
        id: 9,
        commands: vec![(bf, Some("uel0201".into()), 2, [0.0; 3]), (bf, Some("uel0105".into()), 1, [0.0; 3]), (bf, Some("uel0101".into()), 1, [0.0; 3])],
        ..Default::default()
    };
    let factory = UnitInfo { id: 9, blueprint: "ueb0101".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(detail) };
    vm.update_units(std::slice::from_ref(&factory)).unwrap();
    vm.set_selection(&[9]).unwrap();
    for f in 0..30 {
        if f % 6 == 0 {
            vm.update_units(std::slice::from_ref(&factory)).unwrap();
            vm.beat(f / 6, &[]).unwrap();
        }
        vm.frame(1.0 / 60.0).unwrap();
    }
    let icons: Vec<(String, [f32; 4])> = vm.draw_list().unwrap().into_iter().filter_map(|i| match i {
        DrawItem::Quad { texture: Some(t), rect, .. } if t.contains("/icons/units/") => Some((t, rect)),
        _ => None,
    }).collect();
    eprintln!("unit icons: {icons:?}");
    // The queue row: the lowest row of icons (the build tab sits above).
    let top = icons.iter().map(|(_, r)| r[1]).fold(f32::MIN, f32::max);
    let queue: Vec<&(String, [f32; 4])> = icons.iter().filter(|(_, r)| (r[1] - top).abs() < 1.0).collect();
    let centre = |id: &str| {
        let (_, r) = queue.iter().find(|(t, _)| t.contains(id)).unwrap_or_else(|| panic!("{id} in the queue row: {queue:?}"));
        ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0)
    };
    let (from, to) = (centre("uel0201"), centre("uel0101"));
    vm.take_orders().unwrap();
    let left = Modifiers { left: true, ..Default::default() };
    vm.mouse(MouseEvent::Move, from.0, from.1, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.mouse(MouseEvent::Press(1), from.0, from.1, left).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.mouse(MouseEvent::Move, (from.0 + to.0) / 2.0, from.1, left).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.mouse(MouseEvent::Move, to.0, to.1, left).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    vm.mouse(MouseEvent::Release(1), to.0, to.1, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    let orders: Vec<String> = vm.take_orders().unwrap().into_iter().map(|o| match o.toggle {
        Some(t) => format!("{t:?}"),
        None => format!("{} {} x{}", o.command, o.blueprint.unwrap_or_default(), o.count),
    }).collect();
    eprintln!("orders: {orders:?}");
    assert_eq!(
        orders,
        [
            "BuildCount(3, -1)",
            "BuildCount(2, -1)",
            "BuildCount(1, -2)",
            "UNITCOMMAND_BuildFactory uel0105 x1",
            "UNITCOMMAND_BuildFactory uel0101 x1",
            "UNITCOMMAND_BuildFactory uel0201 x2",
        ]
    );
}

/// A unit's maximum health and build rate changed by scripts (here 5000
/// instead of a scout's 29, and 45): the interface's `GetMaxHealth` /
/// `GetHealth` / `GetBuildRate` follow the sim, not the blueprint.
#[test]
fn ui_unit_values_follow_the_sim() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.update_units(&[UnitInfo { id: 5, blueprint: "uel0101".into(), army: 1, health: 0.25, max_health: 5000.0, build_rate: 45.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
    let got: (f64, f64, f64) = vm.lua().load("local u = __engine_unit(5) return u:GetHealth(), u:GetMaxHealth(), u:GetBuildRate()").eval().unwrap();
    assert_eq!(got, (1250.0, 5000.0, 45.0));
}

/// What the sim changes reaches the interface's UserUnit: `SetBuildRate`
/// (an ACU's engineering upgrade) through the unit's snapshot view, and
/// `SetCustomName` (AI and campaign commanders) through the snapshots'
/// name list; a name given in the interface (FAF's rename dialog) wins.
#[test]
fn sim_build_rate_and_names_reach_the_interface() {
    use rts_core_engine::ui::UnitInfo;
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else {
        return;
    };
    let mut engine = data.engine();
    let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    let (sink, rx, _request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    let acu: u32 = engine
        .sim_lua()
        .load("local acu = CreateUnitHPR('uel0001', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0) acu:SetBuildRate(45) acu:SetCustomName('Brick') return tonumber(acu:GetEntityId())")
        .eval()
        .unwrap();
    let (mut view, mut names) = (None, None);
    for _ in 0..3 {
        engine.tick().expect("tick");
        while let Ok(mut snap) = rx.try_recv() {
            drop(snap.ticket.take());
            view = snap.entities.iter().find(|e| e.id == acu).copied().or(view);
            names = snap.custom_names.take().or(names);
        }
    }
    let view = view.expect("the ACU in a snapshot");
    let names = names.expect("the names sent");
    assert_eq!(view.build_rate, 45.0);
    assert_eq!(&names[..], &[(acu, "Brick".to_string())]);

    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    vm.update_units(&[UnitInfo::from_view(&view, "uel0001".into())]).unwrap();
    vm.set_custom_names(&names).unwrap();
    let got: (f64, String) = vm.lua().load(format!("local u = GetUnitById('{acu}') return u:GetBuildRate(), u:GetCustomName()")).eval().unwrap();
    assert_eq!(got, (45.0, "Brick".to_string()));
    let renamed: String = vm.lua().load(format!("local u = GetUnitById('{acu}') u:SetCustomName('Mine') return u:GetCustomName()")).eval().unwrap();
    assert_eq!(renamed, "Mine");
}

/// `SelectUnits` and `UISelectionByCategory` are synchronous, as in moho
/// (`probe_ui_units` X, C): `GetSelectedUnits()` on the next line sees the new
/// selection, and FAF's select / order / reselect in one frame
/// (construction.lua, hotbuild.lua) gives the order to the unit selected
/// when it was issued, not the one selected at the end of the frame.
#[test]
fn selecting_from_lua_is_synchronous() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let unit = |id, blueprint: &str| UnitInfo { id, blueprint: blueprint.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    let units = [unit(3, "uel0201"), unit(5, "ueb0101")];
    vm.update_units(&units).unwrap();
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(units.to_vec()));
    vm.set_selection(&[3]).unwrap();
    vm.take_orders().unwrap();
    let (same_frame, same_object): (u32, bool) = vm
        .lua()
        .load(
            r#"
            local tank, fac = GetUnitById(3), GetUnitById(5)
            SelectUnits({ fac })
            local now = GetSelectedUnits()
            IssueBlueprintCommand('UNITCOMMAND_BuildFactory', 'uel0106', 1)
            SelectUnits({ tank })
            return table.getn(now), now[1] == fac
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!((same_frame, same_object), (1, true), "GetSelectedUnits() on the next line");
    let orders = vm.take_orders().unwrap();
    assert_eq!(orders.len(), 1, "{orders:?}");
    assert_eq!(orders[0].units, Some(vec![5]), "the build goes to the factory selected when it was issued");
    assert_eq!(vm.take_selection_request().unwrap(), Some(vec![3]), "the frame ends with the tank selected");
    let by_category: String = vm
        .lua()
        .load("UISelectionByCategory('FACTORY', false, false, false, false) local s = GetSelectedUnits() return s[1]:GetUnitId() .. ' ' .. table.getn(s)")
        .eval()
        .unwrap();
    assert_eq!(by_category, "ueb0101 1", "UISelectionByCategory: seen on the next line");
    assert_eq!(vm.take_selection_request().unwrap(), Some(vec![5]));
    let cleared: bool = vm.lua().load("SelectUnits(nil) return GetSelectedUnits() == nil").eval().unwrap();
    assert!(cleared, "SelectUnits(nil): nil at once");
}

/// The key map's `UI_SelectByCategory` selects at once too (#276): FAF's
/// smart select (Ctrl-A's "select all air fighters") runs it through
/// `ConExecute` and reads `GetSelectedUnits()` on the next line, so a
/// selection queued for the renderer was read back as the old one. Its
/// flags: `+excludeengineers` leaves the engineer out, `+add` keeps the
/// selection.
#[test]
fn select_by_category_console_command_is_synchronous() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let unit = |id, blueprint: &str| UnitInfo { id, blueprint: blueprint.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    let units = [unit(3, "uel0201"), unit(5, "ueb0101"), unit(7, "uel0105")];
    vm.update_units(&units).unwrap();
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(units.to_vec()));
    let booting = vm.take_console().unwrap();
    let selected = |code: &str| -> String {
        vm.lua()
            .load(format!("SelectUnits({{ GetUnitById(5) }}) {code} local out = {{}} for _, u in GetSelectedUnits() or {{}} do table.insert(out, u:GetEntityId()) end return table.concat(out, ',')"))
            .eval()
            .unwrap()
    };
    assert_eq!(selected("ConExecute('UI_SelectByCategory MOBILE LAND')"), "3,7", "seen on the next line");
    assert_eq!(selected("ConExecute('UI_SelectByCategory +excludeengineers MOBILE')"), "3");
    assert_eq!(selected("ConExecute('UI_SelectByCategory +add +excludeengineers MOBILE')"), "3,5");
    assert_eq!(selected("ConExecute('UI_SelectByCategory NAVAL')"), "5", "none found: the selection stays");
    assert_eq!(vm.take_selection_request().unwrap(), Some(vec![5]), "the renderer adopts it");
    assert!(vm.take_console().unwrap().is_empty(), "nothing left for the renderer (booting queued {booting:?})");
}

/// `UISelectionByCategory('ALLUNITS')` takes a structure still being built
/// and leaves out cargo in a transport, as the real game does
/// (`probe_ui_units` A, B).
#[test]
fn select_by_category_takes_construction_sites_not_cargo() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let unit = |id, blueprint: &str, army, build| UnitInfo { id, blueprint: blueprint.into(), army, health: 1.0, max_health: 100.0, build_rate: 0.0, build, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    // A tank, a factory half built, cargo (id 9) and an enemy tank.
    let mut world = rts_core_engine::ui::UiWorld::from_units(vec![unit(3, "uel0201", 1, 1.0), unit(5, "ueb0101", 1, 0.5), unit(9, "uel0106", 1, 1.0), unit(11, "uel0201", 2, 1.0)]);
    let snap = std::sync::Arc::get_mut(world.latest.as_mut().unwrap()).unwrap();
    snap.entities.iter_mut().find(|e| e.id == 9).unwrap().attached = true;
    vm.set_world(world);
    let ids: String = vm
        .lua()
        .load("UISelectionByCategory('ALLUNITS', false, false, false, false) local out = {} for _, u in GetSelectedUnits() do table.insert(out, u:GetEntityId()) end return table.concat(out, ',')")
        .eval()
        .unwrap();
    assert_eq!(ids, "3,5");
}

/// Selecting from the interface takes only the focus army's units, as the
/// real game does (`probe_selcat_focus`): `UISelectionByCategory('LAND')`
/// leaves out the enemy's tank and land factory, `SelectUnits` handed them
/// drops them, and an observer (focus -1) gets nothing by category but can
/// still be handed any army's units.
#[test]
fn selecting_takes_only_the_focus_army() {
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    let unit = |id, blueprint: &str, army| UnitInfo { id, blueprint: blueprint.into(), army, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None };
    let units = [unit(3, "uel0201", 1), unit(5, "ueb0101", 1), unit(7, "uel0201", 2), unit(9, "ueb0101", 2)];
    vm.update_units(&units).unwrap();
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(units.to_vec()));
    let selected = |code: &str| -> String {
        vm.lua()
            .load(format!("SelectUnits(nil) {code} local out = {{}} for _, u in GetSelectedUnits() or {{}} do table.insert(out, u:GetEntityId()) end return table.concat(out, ',')"))
            .eval()
            .unwrap()
    };
    let all = "SelectUnits({ GetUnitById(3), GetUnitById(5), GetUnitById(7), GetUnitById(9) })";
    assert_eq!(selected("UISelectionByCategory('LAND', false, false, false, false)"), "3,5", "the land factory is LAND; the enemy's units aren't selected");
    assert_eq!(selected(all), "3,5", "SelectUnits drops the enemy's units");
    assert_eq!(selected(&format!("{all} AddSelectUnits({{ GetUnitById(9) }})")), "3,5");
    vm.set_focus_army(-1).unwrap();
    assert_eq!(selected("UISelectionByCategory('LAND', false, false, false, false)"), "", "an observer selects nothing by category");
    assert_eq!(selected(all), "3,5,7,9", "an observer can be handed any army's units");
}

/// `UserUnit:GetFocus()` is the unit a builder works on although the
/// interface has no data for it yet (a structure still being built), and an
/// upgrading structure's rollover has `focusUpgrade` (`probe_ui_units` A,
/// `probe_ui_hover` orders).
#[test]
fn builders_focus_the_unit_they_build() {
    use rts_core_engine::engine::sim::command::CommandKind;
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.start_hud().expect("game interface");
    let unit = |id, blueprint: &str, build, detail| UnitInfo { id, blueprint: blueprint.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail };
    let engineer = unit(7, "uel0105", 1.0, Some(UnitDetail { id: 7, commands: vec![(CommandKind::BuildMobile as u8, Some("ueb0101".into()), 1, [410.0, 20.0, 600.0])], focus: Some(9), ..Default::default() }));
    let radar = unit(8, "ueb3101", 1.0, Some(UnitDetail { id: 8, commands: vec![(CommandKind::Upgrade as u8, Some("ueb3201".into()), 1, [400.0, 20.0, 600.0])], focus: Some(10), ..Default::default() }));
    // The sites: only in the frame's units.
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![unit(9, "ueb0101", 0.2, None), unit(10, "ueb3201", 0.1, None)]));
    vm.update_units(&[engineer, radar]).unwrap();
    let got: (String, String, String) = vm
        .lua()
        .load(
            r#"
            local f = __engine_unit(7):GetFocus()
            rawset(_G, '__engine_rollover', 7)
            local eng = GetRolloverInfo()
            rawset(_G, '__engine_rollover', 8)
            local radar = GetRolloverInfo()
            return f and f:GetUnitId() or 'nil', eng.focus and eng.focus.blueprintId or 'nil', radar.focusUpgrade and radar.focusUpgrade.blueprintId or 'nil'
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, ("ueb0101".into(), "ueb0101".into(), "ueb3201".into()));
}

/// `Hide` / `Show` / `SetHidden` set the flag down the tree, calling
/// `OnHide` each time, except below a child whose `OnHide` returns true;
/// `EnableHitTest()` isn't recursive (`probe_ui_controls` ctl, real game).
#[test]
fn hidden_flag_goes_down_the_tree() {
    let Some(vm) = vm() else { return };
    let got: Vec<String> = vm
        .lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local g = Group(GetFrame(0))
            local child = Group(g)
            local grand = Group(child)
            local out, hides = {}, ''
            local function flags() return tostring(g:IsHidden()) .. ' ' .. tostring(child:IsHidden()) .. ' ' .. tostring(grand:IsHidden()) end
            child.OnHide = function(self, hidden) hides = hides .. 'child:' .. tostring(hidden) .. ';' end
            grand.OnHide = function(self, hidden) hides = hides .. 'grand:' .. tostring(hidden) .. ';' end
            g:Hide()
            table.insert(out, flags() .. ' ' .. hides) hides = ''
            child:Show()
            table.insert(out, flags() .. ' ' .. hides) hides = ''
            g:Show() hides = ''
            g:SetHidden(true) g:SetHidden(true)
            table.insert(out, flags() .. ' ' .. hides) hides = ''
            child.OnHide = function(self, hidden) hides = hides .. 'veto;' return true end
            g:Show()
            table.insert(out, flags() .. ' ' .. hides)
            child.OnHide = nil
            g:Show()
            g:DisableHitTest(true)
            g:EnableHitTest()
            table.insert(out, tostring(g:IsHitTestDisabled()) .. ' ' .. tostring(child:IsHitTestDisabled()) .. ' ' .. tostring(grand:IsHitTestDisabled()))
            return out
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(
        got,
        [
            "true true true child:true;grand:true;",
            "true false false child:false;grand:false;",
            "true true true child:true;grand:true;child:true;grand:true;",
            "false true true veto;",
            "false true true",
        ]
    );
}

/// A bitmap is its texture less the 1-pixel border (moho; `probe_ui_controls`
/// bmp: a 64 x 64 icon is 62 x 62, the 4 x 32 economy strip 2 x 30), it draws
/// the texture's inner pixels, and `GetTextureDimensions` agrees.
#[test]
fn bitmaps_leave_out_the_texture_border() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    let sizes: Vec<f64> = vm
        .lua()
        .load(
            r#"
            local Bitmap = import('/lua/maui/bitmap.lua').Bitmap
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local icon = Bitmap(GetFrame(0), '/textures/ui/common/icons/units/uel0001_icon.dds')
            LayoutHelpers.AtLeftTopIn(icon, GetFrame(0), 10, 20)
            local strip = Bitmap(GetFrame(0), '/textures/ui/common/game/economic-overlay/econ_bmp_m.dds')
            local w, h = GetTextureDimensions('/textures/ui/common/game/economic-overlay/econ_bmp_m.dds')
            return { icon.BitmapWidth(), icon.BitmapHeight(), strip.BitmapWidth(), strip.BitmapHeight(), w, h }
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(sizes, [62.0, 62.0, 2.0, 30.0, 2.0, 30.0]);
    let quad = vm.draw_list().unwrap().into_iter().find_map(|i| match i {
        DrawItem::Quad { rect, texture: Some(t), uv, .. } if t.contains("uel0001_icon") => Some((rect, uv)),
        _ => None,
    });
    let (rect, uv) = quad.expect("the icon draws");
    assert_eq!(rect, [10.0, 20.0, 72.0, 82.0]);
    assert_eq!(uv, [1.0 / 64.0, 1.0 / 64.0, 63.0 / 64.0, 63.0 / 64.0], "its inner 62 x 62 pixels");
}

/// Text measures in whole pixels as moho does (`probe_ui_controls` text):
/// the `hdmx` / `VDMX` tables where the font has them, full-hinted advances
/// where it doesn't (Arial 14, 18), no kerning, control characters take no
/// room, "Arial Gras" is plain Arial and size 0 is a 20-pixel em.
#[test]
fn text_measures_like_moho() {
    let Some(vm) = vm() else { return };
    let got: Vec<String> = vm
        .lua()
        .load(
            r#"
            local Text = import('/lua/maui/text.lua').Text
            local t = Text(GetFrame(0))
            local out = {}
            local function m(family, size)
                t:SetFont(family, size)
                t:SetText('Hello World')
                table.insert(out, string.format('%s %g: %d %d %d M%d AV%d long%d', family, size, t.FontAscent(), t.FontDescent(), t.TextAdvance(),
                    t:GetStringAdvance('M'), t:GetStringAdvance('AV'), t:GetStringAdvance('The quick brown fox jumps over the lazy dog')))
            end
            m('Arial', 12) m('Arial', 14)
            table.insert(out, string.format('%d %d %d', t:GetStringAdvance('a\nb'), t:GetStringAdvance('a\tb'), t:GetStringAdvance('ab')))
            m('Arial', 18) m('Arial', 24) m('Arial Bold', 14) m('Arial Gras', 14) m('Butterbelly', 14)
            t:SetFont('Arial', 0)
            table.insert(out, string.format('size 0: %d %d', t.FontAscent(), t.TextAdvance()))
            return out
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(
        got,
        [
            "Arial 12: 12 3 64 M9 AV14 long239",
            "Arial 14: 13 3 72 M11 AV18 long279",
            "16 16 16",
            "Arial 18: 17 4 93 M15 AV22 long354",
            "Arial 24: 21 6 126 M19 AV30 long480",
            "Arial Bold 14: 13 3 81 M13 AV18 long313",
            "Arial Gras 14: 13 3 72 M11 AV18 long279",
            "Butterbelly 14: 11 3 68 M10 AV12 long243",
            "size 0: 19 101",
        ]
    );
}

/// One keyboard focus holder, which `GetCurrentFocusControl` returns on any
/// control; when it abandons nobody has the focus (`probe_ui_controls`
/// focus).
#[test]
fn keyboard_focus_has_one_holder() {
    let Some(vm) = vm() else { return };
    let got: Vec<bool> = vm
        .lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local Edit = import('/lua/maui/edit.lua').Edit
            local g, t = Group(GetFrame(0)), Group(GetFrame(0))
            local e = Edit(GetFrame(0))
            local out = { g:GetCurrentFocusControl() == nil }
            g:AcquireKeyboardFocus(false)
            table.insert(out, t:GetCurrentFocusControl() == g)
            t:AcquireKeyboardFocus(true)
            table.insert(out, g:GetCurrentFocusControl() == t)
            t:AbandonKeyboardFocus()
            table.insert(out, g:GetCurrentFocusControl() == nil)
            e:AcquireFocus()
            table.insert(out, g:GetCurrentFocusControl() == e)
            g:AbandonKeyboardFocus()
            table.insert(out, g:GetCurrentFocusControl() == e)
            e:AbandonFocus()
            table.insert(out, g:GetCurrentFocusControl() == nil)
            return out
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, [true; 7]);
}

/// `Edit:SetText` and `ClearText` call `OnTextChanged(new, old)`
/// (`probe_ui_controls` edit: `>abcdef;`, then `123>;`), even when the text
/// is the same (retail exe 0x796910: FAF's key bindings dialog fills its
/// list that way), but not from inside the edit's own `OnTextChanged`.
#[test]
fn edit_set_text_calls_on_text_changed() {
    let Some(vm) = vm() else { return };
    let log: String = vm
        .lua()
        .load(
            r#"
            local Edit = import('/lua/maui/edit.lua').Edit
            local e = Edit(GetFrame(0))
            local log = ''
            e.OnTextChanged = function(self, new, old) log = log .. old .. '>' .. new .. ';' end
            e:SetText('abcdef')
            e:SetText('abcdef')
            e:SetMaxChars(3)
            e:SetText('123456')
            e:ClearText()
            -- A digits-only filter sets its own text from the handler.
            e.OnTextChanged = function(self, new, old)
                log = log .. old .. '>' .. new .. ';'
                self:SetText(string.gsub(new, '[^0-9]', ''))
            end
            e:SetText('a1')
            return log .. e:GetText()
            "#,
        )
        .eval()
        .unwrap();
    // `SetMaxChars(3)` already cut the text to `abc` (`probe_ui_controls` edit).
    assert_eq!(log, ">abcdef;abcdef>abcdef;abc>123;123>;>a1;1");
}

/// `GetFireState(units)` is the units' shared state, or -1 when one has no
/// retaliate toggle or they differ (`probe_ui_units` A: engineer, radar,
/// transport and `{tank, factory}` give -1).
#[test]
fn fire_state_of_units_without_the_toggle_is_minus_one() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, bp: &str, fire_state| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id, fire_state, ..Default::default() }) };
    vm.update_units(&[info(1, "uel0201", 1), info(2, "uel0105", 0), info(3, "ueb0101", 2), info(4, "ueb3101", 2), info(5, "uea0107", 0), info(6, "uel0201", 1)]).unwrap();
    let got: Vec<i32> = vm
        .lua()
        .load(
            r#"
            local u = __engine_unit
            return { GetFireState({ u(1) }), GetFireState({ u(2) }), GetFireState({ u(3) }), GetFireState({ u(4) }), GetFireState({ u(5) }),
                GetFireState({ u(1), u(3) }), GetFireState({ u(1), u(6) }), GetFireState({}) }
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, [1, -1, 2, -1, -1, -1, 1, -1]);
}

/// `ToggleFireState(units, state)` moves the units on from `state` to the
/// next fire state, as FAF's cycle hotkey expects (`probe_ui_units` C: 0
/// ends at 1); a mix (-1) starts the cycle at 0.
#[test]
fn toggle_fire_state_moves_on_to_the_next_state() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some(vm) = vm() else { return };
    vm.take_orders().unwrap();
    vm.lua().load("for _, s in { 0, 1, 2, -1, 'HoldFire' } do ToggleFireState({}, s) end").exec().unwrap();
    let got: Vec<_> = vm.take_orders().unwrap().into_iter().map(|o| o.toggle).collect();
    let want: Vec<_> = [1, 2, 0, 0, 2].into_iter().map(|v| Some(Toggle::FireState(v))).collect();
    assert_eq!(got, want);
}

/// `SetCurrentFactoryForQueueDisplay` of an idle factory or of a unit that
/// isn't one is nil, as moho's (`probe_ui_units` Q): FAF's
/// `ResetOrderQueue` tests `if queue`.
#[test]
fn an_empty_factory_queue_is_nil() {
    use rts_core_engine::engine::snapshot::UnitDetail;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    let info = |id, bp: &str| UnitInfo { id, blueprint: bp.into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [0.0; 3], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: Some(UnitDetail { id, ..Default::default() }) };
    vm.update_units(&[info(1, "ueb0101"), info(2, "uel0201")]).unwrap();
    let got: (bool, bool) = vm.lua().load("return SetCurrentFactoryForQueueDisplay(__engine_unit(1)) == nil, SetCurrentFactoryForQueueDisplay(__engine_unit(2)) == nil").eval().unwrap();
    assert_eq!(got, (true, true));
}

/// Front-end data round-trips as a copy and outlives the interface that set
/// it (moho keeps it in the engine: FAF's campaign briefing and replay
/// restart read it from the next Lua state; `probe_ui_globals` prefs).
#[test]
fn front_end_data_outlives_the_interface() {
    let Some(first) = vm() else { return };
    let same: String = first.lua().load("local t = { a = 1 } SetFrontEndData('test_k', t) t.a = 2 return GetFrontEndData('test_k').a .. tostring(GetFrontEndData('test_none'))").eval().unwrap();
    assert_eq!(same, "1nil");
    drop(first);
    let Some(next) = vm() else { return };
    let got: f64 = next.lua().load("return GetFrontEndData('test_k').a").eval().unwrap();
    assert_eq!(got, 1.0);
    let gone: bool = next.lua().load("SetFrontEndData('test_k', nil) return GetFrontEndData('test_k') == nil").eval().unwrap();
    assert!(gone);
}

/// New controls take moho's defaults: a group is named `group`, a bitmap
/// `Bitmap`, and both draw in render pass 8 (`probe_ui_controls` ctl,
/// `probe_api_spot` ui.control).
#[test]
fn new_controls_take_mohos_name_and_render_pass() {
    let Some(vm) = vm() else { return };
    let got: (String, String, i32, i32) = vm
        .lua()
        .load(
            r#"
            local g = import('/lua/maui/group.lua').Group(GetFrame(0))
            local b = import('/lua/maui/bitmap.lua').Bitmap(g)
            return g:GetName(), b:GetName(), g:GetRenderPass(), b:GetRenderPass()
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, ("group".into(), "Bitmap".into(), 8, 8));
}

/// `ApplyFunction` visits the control and its direct children only
/// (`probe_ui_controls` ctl: `renamed;probe_child;`).
#[test]
fn apply_function_goes_one_level_down() {
    let Some(vm) = vm() else { return };
    let got: String = vm
        .lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local g = Group(GetFrame(0), 'g')
            local child = Group(g, 'child')
            Group(child, 'grand')
            local out = ''
            g:ApplyFunction(function(c) out = out .. c:GetName() .. ';' end)
            return out
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, "g;child;");
}

/// A game being played is recorded, and observing reads false without an
/// `AllowObservers` option, as in the real game's single-player session
/// (`probe_api_spot` ui.session3).
#[test]
fn a_played_session_is_recorded() {
    let Some(vm) = vm() else { return };
    let got: (bool, bool) = vm.lua().load("return SessionIsBeingRecorded(), SessionIsObservingAllowed()").eval().unwrap();
    assert_eq!(got, (true, false));
}

/// Observing is allowed by the game's `AllowObservers` option, and always
/// in a replay (moho's session, read from SupremeCommander.exe).
#[test]
fn observing_follows_the_game_option() {
    use rts_core_engine::engine::sync::SyncValue as V;
    let Some(vm) = vm() else { return };
    let s = |x: &str| V::Str(x.into());
    let scenario = |allow: bool| V::Table(vec![(s("Options"), V::Table(vec![(s("Share"), s("ShareUntilDeath")), (s("AllowObservers"), V::Bool(allow))]))]);
    let allowed = || vm.lua().load("return SessionIsObservingAllowed()").eval::<bool>().unwrap();
    vm.set_scenario(&scenario(true)).unwrap();
    assert!(allowed());
    vm.set_scenario(&scenario(false)).unwrap();
    assert!(!allowed());
    vm.set_session_flags(true, true).unwrap();
    assert!(allowed(), "a replay");
}

/// The world is playing in a game and not at the main menu (moho's world
/// state, read from SupremeCommander.exe's `WorldIsPlaying`).
#[test]
fn the_world_plays_only_in_a_game() {
    let Some(vm) = vm() else { return };
    let playing = || vm.lua().load("return WorldIsPlaying()").eval::<bool>().unwrap();
    assert!(playing());
    vm.lua().load("SessionRequestPause()").exec().unwrap();
    assert!(playing(), "paused is still playing");
    vm.start_front_end().expect("main menu");
    assert!(!playing(), "no world at the main menu");
}

/// An edit's limit is 1024 characters by default and `SetMaxChars` cuts
/// the text to a new one (`probe_ui_controls` edit).
#[test]
fn set_max_chars_cuts_the_text() {
    let Some(vm) = vm() else { return };
    let got: (i64, String, i64) = vm
        .lua()
        .load(
            r#"
            local e = import('/lua/maui/edit.lua').Edit(GetFrame(0))
            local default = e:GetMaxChars()
            e:SetText('abcdef')
            e:SetMaxChars(3)
            return default, e:GetText(), e:GetCaretPosition()
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(got, (1024, "abc".into(), 3));
}

/// Every key in FAF's US strings database resolves to its text through
/// `LOC` (`_Idle`, `_Tech`, ...), with an active mod hooking the database
/// as AI mods do: its `hook/loc/us/strings_db.lua` starts with a BOM, which
/// left mid-chunk failed the whole file, so only keys with inline text
/// still read right.
#[test]
fn every_strings_db_key_resolves_through_loc() {
    let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_max_level(tracing::Level::WARN).try_init();
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("loc_hook_mod_{}", std::process::id()));
    let hook = dir.join("mods/lochook/hook/loc/us/strings_db.lua");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "\u{feff}\r\nlochook_0001=\"Hooked\"\r\n").unwrap();
    let engine = data.engine();
    let mut vfs = engine.vfs.read().unwrap().clone();
    vfs.mount_folder(engine::vfs::MountPoint { source: dir.clone(), mountpoint: "/".into() }).expect("mount");
    let vfs = Arc::new(std::sync::RwLock::new(vfs));
    let cache = Arc::new(engine::lua::script_cache::ScriptCache::new(vfs.clone()));
    let vm = UserVm::with_cache(vfs, cache).expect("user vm");
    vm.lua().load("__active_mods = { { uid = 'lochook', name = 'lochook', location = '/mods/lochook' } }").exec().unwrap();
    vm.init().expect("userInit.lua");
    let lua = vm.lua();
    let loc: mlua::Function = lua.globals().get("LOC").expect("LOC");
    let loc = |s: &str| -> String { loc.call(s).expect("LOC") };
    // The keys and texts as FAF's file assigns them, read on its own (from the unhooked engine VFS).
    let raw = engine.vfs.read().unwrap().read("/loc/us/strings_db.lua").expect("strings_db.lua");
    let src = String::from_utf8_lossy(&raw);
    let env = lua.create_table().unwrap();
    lua.load(src.trim_start_matches('\u{feff}')).set_name("=strings_db").set_environment(env.clone()).exec().expect("strings_db.lua");
    let (mut total, mut failed) = (0, Vec::new());
    for pair in env.pairs::<String, String>() {
        let (key, text) = pair.unwrap();
        total += 1;
        // `LOC` expands the text's `{...}` directives; so does `LocExpand`.
        let (got, want) = (loc(&format!("<LOC {key}>")), loc(&text));
        if got != want && !(cfg!(not(windows)) && key == "_Exit_to_Windows") {
            failed.push(format!("{key}: {got:?}, want {want:?}"));
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(total > 7000, "read {total} keys");
    assert!(failed.is_empty(), "{} of {total} keys failed:\n{}", failed.len(), failed[..failed.len().min(20)].join("\n"));
    assert_eq!(loc("<LOC lochook_0001>"), "Hooked", "the hook's keys");
}

/// The game interface with FAF's key bindings dialog to drive: texts on
/// screen, clicks and the selected tank (entity 3) for key actions.
mod key_bindings {
    use super::*;
    use rts_core_engine::engine::sim::command::CommandKind;
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    use rts_core_engine::ui::UnitInfo;

    pub fn game(prefs: Option<&std::path::Path>) -> Option<UserVm> {
        let vm = vm()?;
        if let Some(p) = prefs {
            vm.load_prefs(p).unwrap();
        }
        vm.set_screen(1280.0, 720.0).unwrap();
        vm.set_focus_army(1).unwrap();
        vm.start_hud().expect("game interface");
        for _ in 0..420 {
            vm.frame(1.0 / 60.0).unwrap();
        }
        vm.update_units(&[UnitInfo { id: 3, blueprint: "uel0201".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [400.0, 20.0, 600.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]).unwrap();
        vm.set_selection(&[3]).unwrap();
        vm.take_orders().unwrap();
        Some(vm)
    }

    pub fn texts(vm: &UserVm) -> Vec<([f32; 4], String)> {
        vm.draw_list().unwrap().into_iter().filter_map(|i| match i { DrawItem::Text { rect, text, .. } => Some((rect, text)), _ => None }).collect()
    }

    /// The middle of the text shown that starts with `t`.
    pub fn find(vm: &UserVm, t: &str) -> Option<(f32, f32)> {
        texts(vm).into_iter().find(|(_, s)| s.starts_with(t)).map(|(r, _)| ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0))
    }

    pub fn click(vm: &UserVm, t: &str, double: bool) {
        let (x, y) = find(vm, t).unwrap_or_else(|| panic!("{t:?} not shown: {:?}", texts(vm).iter().map(|t| &t.1).collect::<Vec<_>>()));
        let left = Modifiers { left: true, ..Default::default() };
        vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
        for _ in 0..if double { 2 } else { 1 } {
            vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
            vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
        }
        vm.frame(1.0 / 60.0).unwrap();
    }

    /// Does key `k` stop the selected tank?
    pub fn stops(vm: &UserVm, k: &str) -> bool {
        vm.take_orders().unwrap();
        vm.key(k, false, false, false).unwrap();
        vm.take_orders().unwrap().iter().any(|o| rts_core_engine::ui::command_kind(&o.command) == Some(CommandKind::Stop))
    }

    /// The key bindings dialog: binds Stop to H, which is select nearest
    /// factory's, answering Yes to the conflict prompt, and closes it.
    pub fn bind_stop_to_h(vm: &UserVm) {
        assert!(vm.key("F1", false, false, false).unwrap(), "F1 opens the dialog");
        vm.frame(1.0 / 60.0).unwrap();
        assert!(vm.typing(), "the filter box has the focus");
        vm.text("stop").unwrap();
        vm.frame(1.0 / 60.0).unwrap();
        click(vm, "Stop and cancel all Orders", true);
        assert!(find(vm, "Hit the key combination").is_some(), "double click asks for a key");
        assert!(!vm.typing(), "the key popup has the focus, not the filter");
        vm.key("H", false, false, false).unwrap();
        vm.frame(1.0 / 60.0).unwrap();
        assert!(texts(vm).iter().any(|(_, t)| t == "H"), "the pressed key is shown");
        click(vm, "Ok", false);
        assert!(find(vm, "The H key is already mapped").is_some(), "H is taken: asked to confirm");
        click(vm, "Yes", false);
        assert!(texts(vm).iter().any(|(_, t)| t == "H"), "Stop's row shows H");
        click(vm, "Close", false);
        assert!(find(vm, "Key Bindings").is_none(), "closed");
    }
}

/// FAF's key bindings dialog (F1) lists the key map's actions by category
/// (its `SetText('')` fills the list through `OnTextChanged`), a header
/// opens its category, and the wheel scrolls the list.
#[test]
fn key_bindings_dialog_lists_actions() {
    use key_bindings::*;
    let Some(vm) = game(None) else { return };
    assert!(vm.key("F1", false, false, false).unwrap());
    vm.frame(1.0 / 60.0).unwrap();
    let shown = |vm: &UserVm, t: &str| texts(vm).iter().any(|(_, s)| s == t);
    assert!(shown(&vm, "Key Bindings"));
    for header in ["Orders", "Selection", "Camera", "UI"] {
        assert!(shown(&vm, header), "{header} listed");
    }
    assert!(!shown(&vm, "Assist"), "categories start collapsed");
    click(&vm, "Orders", false);
    assert!(shown(&vm, "Assist") && shown(&vm, "Shift + I"), "Orders opened, with their keys");
    let top = |vm: &UserVm| texts(vm).into_iter().find(|(r, s)| r[0] > 360.0 && r[1] > 80.0 && r[1] < 100.0 && !s.is_empty()).map(|t| t.1);
    let first = top(&vm);
    let (x, y) = find(&vm, "Assist").unwrap();
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
    vm.mouse(MouseEvent::Wheel(-1.0), x, y, Modifiers::default()).unwrap();
    vm.frame(1.0 / 60.0).unwrap();
    assert_ne!(top(&vm), first, "the wheel scrolled the list");
}

/// A key bound in the dialog is the key map's at once, is kept in the
/// profile and is the key map's on the next start; the action's old key
/// no longer does it.
#[test]
fn key_bindings_dialog_rebind_applies_and_persists() {
    use key_bindings::*;
    let Some(vm) = game(None) else { return };
    assert!(stops(&vm, "S"));
    bind_stop_to_h(&vm);
    assert!(stops(&vm, "H"), "H stops");
    assert!(!stops(&vm, "S"), "S no longer does");
    // Its Shift version follows (FAF's dialog moves `shift_stop` too).
    let map: (String, Option<String>, Option<String>) = vm.lua().load("local m = GetPreference('profile.profiles.1.UserKeyMap') return m.H, m.S, m['Shift-H']").eval().unwrap();
    assert_eq!(map, ("stop".to_string(), None, Some("shift_stop".to_string())));
    // Written as Game.prefs and read by the next game.
    let path = std::env::temp_dir().join(format!("rts-core-engine-keybind-{}.prefs", std::process::id()));
    rts_core_engine::ui::prefs::save_file(&path, &vm.prefs().unwrap()).unwrap();
    drop(vm);
    let next = game(Some(&path));
    let _ = std::fs::remove_file(&path);
    let vm = next.unwrap();
    assert!(stops(&vm, "H"), "H stops after a restart");
    assert!(!stops(&vm, "S"));
}

/// The dialog's Default Preset (confirmed) puts FAF's default map back.
#[test]
fn key_bindings_dialog_resets_to_defaults() {
    use key_bindings::*;
    let Some(vm) = game(None) else { return };
    bind_stop_to_h(&vm);
    assert!(vm.key("F1", false, false, false).unwrap());
    vm.frame(1.0 / 60.0).unwrap();
    click(&vm, "Default Preset", false);
    assert!(find(&vm, "Are you sure you want to reset").is_some(), "asked to confirm");
    click(&vm, "Yes", false);
    click(&vm, "Close", false);
    assert!(stops(&vm, "S"), "S stops again");
    assert!(!stops(&vm, "H"));
}

/// A click in the script command mode (a unit ability aimed at a spot):
/// FAF's `VerifyScriptCommand` says whether it's an order, for which units,
/// and what the order holds. Its `AuthorizedUnits` stay in the interface.
#[test]
fn script_mode_click_is_verified_by_faf() {
    use rts_core_engine::engine::sim::lua_data::LuaData;
    use rts_core_engine::engine::sim::math::FxVec3;
    use rts_core_engine::ui::UnitInfo;
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    vm.start_hud().expect("game interface");
    vm.set_world(rts_core_engine::ui::UiWorld::from_units(vec![UnitInfo { id: 42, blueprint: "xab3301".into(), army: 1, health: 1.0, max_health: 100.0, build_rate: 0.0, build: 1.0, position: [100.0, 20.0, 200.0], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }]));
    vm.frame(1.0 / 60.0).unwrap();
    let at = FxVec3::from_f64(300.0, 20.0, 500.0);
    vm.lua().load("import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Script', AbilityName = 'TargetLocation', TaskName = 'TargetLocation' })").exec().unwrap();
    let (units, script) = vm.verify_script_command(at, false, &[42]).unwrap().expect("an order");
    assert_eq!(units, [42]);
    let (text, number) = (LuaData::string, LuaData::number);
    assert_eq!(
        script,
        LuaData::Table(vec![
            (text("Location"), LuaData::Table(vec![(number(1.0), number(300.0)), (number(2.0), number(20.0)), (number(3.0), number(500.0))])),
            (text("TaskName"), text("TargetLocation")),
            (text("UserValidated"), LuaData::Bool(true)),
        ])
    );
    // In another order's mode FAF leaves the click unvalidated: no order.
    vm.lua().load("import('/lua/ui/game/commandmode.lua').StartCommandMode('order', { name = 'RULEUCC_Attack' })").exec().unwrap();
    assert_eq!(vm.verify_script_command(at, false, &[42]).unwrap(), None);
}

/// A control is drawn by its own hidden flag, whatever its parents' (real
/// game, `probe_ui_hidden`): one shown or moved under a hidden parent is
/// drawn, as is a FAF grid's item (the grid itself stays hidden when its
/// parent is shown again). One made under a hidden parent starts hidden.
#[test]
fn a_control_is_drawn_by_its_own_hidden_flag() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1280.0, 720.0).unwrap();
    let flags: String = vm
        .lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            local Text = import('/lua/maui/text.lua').Text
            local LayoutHelpers = import('/lua/maui/layouthelpers.lua')
            local function label(parent, text)
                local t = Text(parent)
                t:SetFont('Arial', 14)
                t:SetText(text)
                LayoutHelpers.AtLeftTopIn(t, GetFrame(0), 10, 10)
                return t
            end
            local a = Group(GetFrame(0))
            local shown = label(a, 'shown')
            a:Hide()
            shown:Show()
            local b = Group(GetFrame(0))
            b:Hide()
            local made = label(b, 'made')
            local c = Group(GetFrame(0))
            c:Hide()
            local moved = label(GetFrame(0), 'moved')
            moved:SetParent(c)
            local d = Group(GetFrame(0))
            local grid = Group(d)
            local item = label(grid, 'item')
            grid.OnHide = function(self, hidden)
                item:SetHidden(false)
                return not hidden
            end
            d:Hide()
            d:Show()
            return table.concat({ tostring(shown:IsHidden()), tostring(made:IsHidden()), tostring(moved:IsHidden()), tostring(grid:IsHidden()), tostring(item:IsHidden()) }, ' ')
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(flags, "false true false true false");
    let mut drawn: Vec<String> = vm
        .draw_list()
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            DrawItem::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    drawn.sort();
    assert_eq!(drawn, ["item", "moved", "shown"]);
}

/// FAF's lobby Mods Manager with many mods, one of them with a description
/// in Cyrillic that FAF cuts to 235 bytes (`string.sub`), in the middle of
/// a character: its text controls take the bytes that aren't UTF-8 (moho's
/// strings are bytes) instead of failing, so the list is built to the end
/// and the grid hides the rows past its height, and typing in the search
/// box filters the list (issue #187).
#[test]
fn mods_manager_lists_many_mods_and_searches() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1920.0, 1040.0).unwrap();
    // The front end sets up the skin (UIUtil's colours) the dialog uses.
    vm.start_front_end().expect("main menu");
    vm.lua()
        .load(
            r#"
            local Mods = import('/lua/mods.lua')
            local all = {}
            local function add(uid, name, description, ui)
                all[uid] = { uid = uid, name = name, version = 1, description = description, author = 'tester',
                    ui_only = ui, selectable = true, enabled = true, exclusive = false, location = '/mods/' .. uid }
            end
            for i = 1, 30 do add(string.format('test-ui-%02d', i), string.format('Test UI Mod %02d', i), 'A UI mod.', true) end
            add('test-cyrillic', 'Test UI Mod 05b', string.rep('Описание мода ', 30), true)
            add('test-brew', 'BrewLAN Test', 'Brewed.', true)
            Mods.AllSelectableMods = function() return all end
            Mods.GetSelectedMods = function() return {} end
            Mods.GetDependencies = function() return {} end
            TestModsDialog = import('/lua/ui/lobby/modsmanager.lua').CreateDialog(GetFrame(0), false, nil, nil)
            "#,
        )
        .exec()
        .unwrap();
    for _ in 0..10 {
        vm.frame(1.0 / 60.0).unwrap();
    }
    // (rows, shown rows, the grid's visible count)
    let rows = || -> (i64, i64, i64) {
        vm.lua()
            .load(
                r#"
                local grid = TestModsDialog.Grid
                local _, n = grid:GetDimensions()
                local shown = 0
                for row = 1, n do
                    local item = grid:GetItem(1, row)
                    if item and not item:IsHidden() then shown = shown + 1 end
                end
                local _, visible = grid:GetVisible()
                return n, shown, visible
                "#,
            )
            .eval()
            .unwrap()
    };
    let (n, shown, visible) = rows();
    assert_eq!(n, 32, "every mod is listed");
    assert!(visible > 0 && visible < n, "the grid shows {visible} rows of {n}");
    assert_eq!(shown, visible, "rows past the grid's height are hidden");
    let subtitle = vm.draw_list().unwrap().into_iter().any(|i| matches!(i, DrawItem::Text { text, .. } if text.contains("mods activated")));
    assert!(subtitle, "the dialog was built to the end (its subtitle counts the active mods)");

    assert!(vm.typing(), "the search box has the focus");
    for ch in ["B", "r", "e", "w"] {
        vm.key(ch, false, false, false).unwrap();
        vm.text(&ch.to_lowercase()).unwrap();
    }
    vm.frame(1.0 / 60.0).unwrap();
    let (n, shown, _) = rows();
    assert_eq!((n, shown), (1, 1), "typing 'brew' leaves BrewLAN");
}

/// The offline lobby (the Skirmish button) is hosting when `HostGame`
/// returns, as in the real game: hosting a frame later drew FAF's
/// "connecting" box.
#[test]
fn offline_lobby_is_hosting_when_host_game_returns() {
    let Some(vm) = vm() else { return };
    let hosted: bool = vm
        .lua()
        .load(
            r#"
            local lobby = import('/lua/ui/lobby/lobbycomm.lua').CreateLobbyComm('None', 0, 'Player')
            local hosted = false
            lobby.Hosting = function() hosted = true end
            lobby:HostGame()
            return hosted
            "#,
        )
        .eval()
        .unwrap();
    assert!(hosted);
}

/// The host's way to the Mods Manager: the lobby's Game Options, then the
/// map dialog's Mods button. The search box has the focus and typing in
/// it filters the list (issue #187).
#[test]
fn mods_manager_search_from_the_lobby() {
    use rts_core_engine::ui::controls::{Modifiers, MouseEvent};
    let Some(vm) = vm() else { return };
    vm.set_screen(1920.0, 1040.0).unwrap();
    vm.start_front_end().expect("main menu");
    let run = |seconds: f32| {
        for _ in 0..(seconds * 60.0) as u32 {
            vm.frame(1.0 / 60.0).unwrap();
        }
    };
    run(7.0);
    vm.lua()
        .load(
            r#"
            local Mods = import('/lua/mods.lua')
            local all = {}
            for i = 1, 30 do
                local uid = string.format('test-%02d', i)
                all[uid] = { uid = uid, name = string.format('Test Mod %02d', i), version = 1, description = 'A mod.', author = 'tester',
                    ui_only = i > 20, selectable = true, enabled = true, exclusive = false, location = '/mods/' .. uid }
            end
            all['test-brew'] = { uid = 'test-brew', name = 'BrewLAN Test', version = 1, description = 'Brewed.', author = 'tester',
                ui_only = false, selectable = true, enabled = true, exclusive = false, location = '/mods/test-brew' }
            -- A description FAF cuts mid-character, as in the first test.
            all['test-cyr'] = { uid = 'test-cyr', name = 'Test Mod 15b', version = 1, description = string.rep('Описание мода ', 30), author = 'tester',
                ui_only = false, selectable = true, enabled = true, exclusive = false, location = '/mods/test-cyr' }
            Mods.AllSelectableMods = function() return all end
            Mods.GetDependencies = function() return {} end
            local UIUtil = import('/lua/ui/uiutil.lua')
            local make = UIUtil.CreateButtonWithDropshadow
            UIUtil.CreateButtonWithDropshadow = function(parent, path, label, ...)
                local b = make(parent, path, label, ...)
                if label == '<LOC _Options>' then rawset(_G, 'TestOptionsButton', b) end
                return b
            end
            local mapselect = import('/lua/ui/dialogs/mapselect.lua')
            local create = mapselect.CreateDialog
            mapselect.CreateDialog = function(...)
                local p = create(...)
                rawset(_G, 'TestMapDialog', p)
                return p
            end
            local modsmanager = import('/lua/ui/lobby/modsmanager.lua')
            local createMods = modsmanager.CreateDialog
            modsmanager.CreateDialog = function(...)
                local d = createMods(...)
                rawset(_G, 'TestModsDialog', d)
                return d
            end
            import('/lua/user/prefs.lua').SetToCurrentProfile('MenuTutorialPrompt', true)
            import('/lua/ui/menus/main.lua').ButtonSkirmish()
            "#,
        )
        .exec()
        .unwrap();
    run(3.0);
    vm.lua()
        .load("local c = import('/lua/ui/lobby/changelog/changelogdialog.lua').ChangelogInstance if c then c:Close() end")
        .exec()
        .unwrap();
    run(0.5);
    let click = |control: &str| {
        let (x, y): (f32, f32) = vm
            .lua()
            .load(format!("local b = {control} return (b.Left() + b.Right()) / 2, (b.Top() + b.Bottom()) / 2"))
            .eval()
            .unwrap();
        let left = Modifiers { left: true, ..Default::default() };
        vm.mouse(MouseEvent::Move, x, y, Modifiers::default()).unwrap();
        vm.mouse(MouseEvent::Press(1), x, y, left).unwrap();
        vm.mouse(MouseEvent::Release(1), x, y, Modifiers::default()).unwrap();
        run(0.5);
    };
    click("rawget(_G, 'TestOptionsButton')");
    click("rawget(_G, 'TestMapDialog').content.modButton");
    let listed = || -> i64 {
        vm.lua()
            .load(
                r#"
                local d = rawget(_G, 'TestModsDialog')
                if not d then return -1 end
                local _, rows = d.Grid:GetDimensions()
                return rows
                "#,
            )
            .eval()
            .unwrap()
    };
    assert_eq!(listed(), 32, "the Mods Manager lists every mod");
    assert!(vm.typing(), "its search box has the focus");
    for ch in ["B", "r", "e", "w"] {
        vm.key(ch, false, false, false).unwrap();
        vm.text(&ch.to_lowercase()).unwrap();
        run(0.1);
    }
    assert_eq!(listed(), 1, "typing 'brew' leaves BrewLAN");
}

/// An icon mod the player selected gives its units other strategic icons in
/// the interface's blueprints, by FAF's own `mod_icons.lua` rules (a list,
/// and a function given the units); one not selected changes nothing.
#[test]
fn an_icon_mod_changes_strategic_icons() {
    let Some(data) = rts_core_engine::test_data::require_game("UI tests") else { return };
    let vault = std::env::temp_dir().join(format!("icon_mods_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    for (folder, uid, icons) in [
        ("Big Icons", "big-1", "UnitIconAssignments = { { BlueprintId = 'UEL0001', IconSet = 'icon_big' } }\nfunction ScriptedIconAssignments(units, projectiles, icons)\n local out = {}\n for id, bp in units do if id == 'ueb0101' and table.getn(icons) == 1 then table.insert(out, { BlueprintId = id, IconSet = bp.StrategicIconName }) end end\n return out\nend"),
        ("other", "other-1", "UnitIconAssignments = { { BlueprintId = 'UAL0001', IconSet = 'icon_other' } }"),
    ] {
        let dir = vault.join("mods").join(folder);
        std::fs::create_dir_all(dir.join("custom-strategic-icons")).unwrap();
        std::fs::write(dir.join("custom-strategic-icons/icon_big_rest.dds"), "").unwrap();
        std::fs::write(dir.join("mod_info.lua"), format!("name = '{folder}'\nuid = '{uid}'\nversion = 1\nauthor = 'me'\nui_only = true\n")).unwrap();
        std::fs::write(dir.join("mod_icons.lua"), icons).unwrap();
    }
    let engine = data.engine_with_vault(Some(&vault));
    let all = Arc::new(engine::mods::discover(&engine.vfs.read().unwrap()));
    let vm = UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.lua().load("SetPreference('active_mods', { ['big-1'] = true })").exec().unwrap();
    vm.activate_session_mods(&engine::mods::SessionMods { all, ..Default::default() }).expect("mods");
    vm.init().expect("init");
    let icons = vm.mod_icons().expect("icons");
    assert_eq!(icons.keys().collect::<Vec<_>>(), ["ueb0101", "uel0001"]);
    assert_eq!(icons["uel0001"], "big icons/icon_big");
    assert!(icons["ueb0101"].starts_with("big icons/icon_factory"), "{icons:?}");
    assert!(engine.vfs.read().unwrap().contains("/textures/ui/common/game/strategicicons/big icons/icon_big_rest.dds"));
    let left: bool = vm.lua().load("return DiskFindFiles('/preferences', 'Game.prefs')[1] == nil").eval().unwrap();
    assert!(left, "the pre-game data is only there while blueprints load");
    let _ = std::fs::remove_dir_all(&vault);
}

/// The screenshot key (`Dump_Frame`, Ctrl-F) works where FAF blocks key
/// bindings: with a modal dialog up and in a focused text box, which keep
/// every other key.
#[test]
fn screenshot_key_reaches_past_dialogs_and_text_boxes() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.start_front_end().expect("main menu");
    vm.lua()
        .load(
            r#"
            local Group = import('/lua/maui/group.lua').Group
            rawset(_G, 'Answers', {})
            local dialog = Group(GetFrame(0))
            import('/lua/ui/uiutil.lua').MakeInputModal(dialog, function() table.insert(Answers, 'enter') end, function() table.insert(Answers, 'esc') end)
            rawset(_G, 'TheDialog', dialog)
            "#,
        )
        .exec()
        .unwrap();
    vm.take_console().unwrap();
    let dumps = |key: &str, ctrl: bool| {
        assert!(vm.key(key, ctrl, false, false).unwrap(), "{key} is taken");
        vm.take_console().unwrap()
    };
    assert_eq!(dumps("F", true), ["Dump_Frame"], "in a modal dialog");
    for (key, ctrl) in [("A", true), ("C", true), ("Enter", false), ("Esc", false)] {
        assert!(dumps(key, ctrl).is_empty(), "{key} stays with the dialog");
    }
    let answers: Vec<String> = vm.lua().load("return Answers").eval().unwrap();
    assert_eq!(answers, ["enter", "esc"]);
    vm.lua()
        .load(
            r#"
            TheDialog:Destroy()
            local edit = import('/lua/maui/edit.lua').Edit(GetFrame(0))
            edit:SetMaxChars(20)
            edit:AcquireFocus()
            rawset(_G, 'TheEdit', edit)
            "#,
        )
        .exec()
        .unwrap();
    assert!(vm.typing());
    assert_eq!(dumps("F", true), ["Dump_Frame"], "in a text box");
    // A typed key is the box's: its character follows the key press.
    assert!(dumps("F", false).is_empty());
    vm.text("f").unwrap();
    let text: String = vm.lua().load("return TheEdit:GetText()").eval().unwrap();
    assert_eq!(text, "f");
}

/// It is whatever chord the player bound to the screenshot key, if that
/// chord types nothing.
#[test]
fn rebound_screenshot_key_reaches_a_text_box() {
    let Some(vm) = vm() else { return };
    let path = std::env::temp_dir().join(format!("rts-core-engine-test-shot-{}.prefs", std::process::id()));
    std::fs::write(&path, "profile = {\n    current = 'player',\n    profiles = {\n        player = { Name = 'Player', UserKeyMap = { ['F11'] = 'cap_frame', ['K'] = 'cap_frame' } },\n    },\n}\n").unwrap();
    vm.load_prefs(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.start_front_end().expect("main menu");
    vm.lua().load("import('/lua/maui/edit.lua').Edit(GetFrame(0)):AcquireFocus()").exec().unwrap();
    vm.take_console().unwrap();
    let dumps = |key: &str, ctrl: bool| {
        vm.key(key, ctrl, false, false).unwrap();
        vm.take_console().unwrap()
    };
    assert_eq!(dumps("F11", false), ["Dump_Frame"], "a function key types nothing");
    assert!(dumps("F", true).is_empty(), "Ctrl-F isn't bound any more");
    assert!(dumps("K", false).is_empty(), "K types");
}

/// Runs the interface for `seconds` of frames.
fn run_for(vm: &UserVm, seconds: f32) {
    for _ in 0..(seconds * 60.0) as u32 {
        vm.frame(1.0 / 60.0).unwrap();
    }
}

fn draws_movie(vm: &UserVm) -> bool {
    vm.draw_list().unwrap().iter().any(|i| matches!(i, DrawItem::Movie { .. }))
}

/// Runs frames until a movie is drawn (its decoder has a thread of its own).
fn a_movie_shows(vm: &UserVm) -> bool {
    (0..500).any(|_| {
        vm.frame(1.0 / 60.0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        draws_movie(vm)
    })
}

/// The main menu's Change Profile button is drawn.
fn main_menu_shows(vm: &UserVm) -> bool {
    vm.draw_list().unwrap().iter().any(|i| matches!(i, DrawItem::Text { text, .. } if text == "Change Profile"))
}

/// The startup movies (FAF's `splash.lua`): a key skips to the intro, another
/// to the main menu, which takes their place (`EngineStartFrontEndUI`).
#[test]
fn startup_movies_give_way_to_the_main_menu() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.start_splash_screens().expect("startup movies");
    assert!(a_movie_shows(&vm), "a logo movie plays");
    assert!(!main_menu_shows(&vm), "no main menu yet");
    vm.key("Esc", false, false, false).unwrap();
    assert!(a_movie_shows(&vm), "the intro plays");
    vm.key("Esc", false, false, false).unwrap();
    run_for(&vm, 7.0);
    assert!(main_menu_shows(&vm), "the main menu is up");
    let captured: bool = vm.lua().load("return GetInputCapture() ~= nil").eval().unwrap();
    assert!(!captured, "the splash let go of the input");
}

/// With the movies turned off (`movie.nologo`, as `/nomovie`) the main menu
/// starts at once.
#[test]
fn startup_movies_turned_off_go_straight_to_the_main_menu() {
    let Some(vm) = vm() else { return };
    vm.set_screen(1024.0, 768.0).unwrap();
    vm.lua().load("SetPreference('movie.nologo', true)").exec().unwrap();
    vm.start_splash_screens().expect("main menu");
    run_for(&vm, 7.0);
    assert!(main_menu_shows(&vm));
}

/// The loading screen (`gamemain.lua`'s `LoadDialog`): the faction's loading
/// movie while `WorldIsLoading`, until the game interface takes its place.
#[test]
fn loading_dialog_plays_until_the_game_interface_starts() {
    let Some(vm) = vm() else { return };
    vm.set_focus_army(1).unwrap();
    let loading = || -> bool { vm.lua().load("return WorldIsLoading()").eval().unwrap() };
    vm.start_loading_dialog().expect("loading dialog");
    assert!(a_movie_shows(&vm), "the loading movie plays");
    assert!(loading());
    vm.start_hud().expect("game interface");
    vm.frame(1.0 / 60.0).unwrap();
    assert!(!loading());
    assert!(!draws_movie(&vm), "the loading movie is gone");
}
