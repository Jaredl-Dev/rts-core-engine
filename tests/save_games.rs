//! Save games (`engine::save`): a game saved partway loads into a fresh
//! engine of its session and plays on as the original does, and a
//! campaign operation's save sends its objectives to the interface again
//! (`OnPostLoad`).
//!
//! Needs FAF's Lua and game data; fails without them
//! (`RTS_SKIP_DATA_TESTS=1` skips). The campaign test needs the retail
//! game's Lua (`bin/SupComDataPath.lua`) and is skipped without it.

use std::path::PathBuf;

use rts_core_engine::engine::{self, save, sim};
use rts_core_engine::test_data::GameData;

fn tick_of(engine: &engine::Engine) -> u64 {
    engine::api::sim_time::current_tick(engine.sim_lua())
}

/// Ticks `engine` to the end of the next collection tick at or after `at`.
fn to_collection_tick(engine: &mut engine::Engine, at: u64) {
    while tick_of(engine) < at || !sim::gc::due(tick_of(engine)) {
        engine.tick().expect("tick");
    }
}

/// A file in the test's own temporary folder.
fn temp_save(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rts-save-games-{}", std::process::id())).join(format!("{name}.{}", save::EXTENSION))
}

/// Loads the save at `path` into a fresh engine (the save's session, to its
/// base, then the keyframe and `OnPostLoad`), with `prepare` to attach
/// what it needs first (a snapshot sink).
fn load(data: &GameData, path: &std::path::Path, prepare: impl FnOnce(&mut engine::Engine)) -> engine::Engine {
    let game = save::SaveGame::read(path).expect("read the save");
    let session = engine::session::SessionConfig { ticks: Some(0), ..game.session.clone() };
    let mut engine = data.engine();
    prepare(&mut engine);
    engine.load_save(game);
    engine.start(&session).expect("start the saved session");
    assert!(engine.is_loaded_save());
    engine
}

/// The default skirmish (two AIs on Seton's Clutch) saved at its first
/// collection tick after a minute, loaded into a fresh engine: the same
/// tick and state, and the same game for 400 ticks after.
#[test]
fn a_loaded_save_plays_on_as_the_original() {
    let Some(data) = rts_core_engine::test_data::require_game("save games") else {
        return;
    };
    const AFTER: u64 = 400;
    let mut original = data.engine();
    original.start(&engine::session::SessionConfig { ticks: Some(0), ..Default::default() }).expect("session");
    to_collection_tick(&mut original, 600);
    let at = tick_of(&original);
    let path = temp_save("skirmish");
    original.save_game(&path, "skirmish").expect("save");

    let mut loaded = load(&data, &path, |_| {});
    let _ = std::fs::remove_file(&path);
    assert_eq!(tick_of(&loaded), at, "the loaded game is at the saved tick");
    assert_eq!(loaded.checksum(), original.checksum(), "checksum straight after the load");
    for _ in 0..AFTER {
        original.tick().expect("tick");
        loaded.tick().expect("tick");
        assert_eq!(loaded.checksum(), original.checksum(), "checksums part at tick {}", tick_of(&original));
    }
}

/// A save the interface asks for is taken at the end of the very next
/// tick, not the next collection tick; off the collection schedule it
/// collects the heap, and the game's recording notes it (`# collect`) so
/// its replay collects there too and plays on as the game did. The save
/// loads at the tick it was asked for.
#[test]
fn a_save_is_taken_at_the_next_tick_and_its_replay_keeps_up() {
    let Some(data) = rts_core_engine::test_data::require_game("save games") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("rts-save-instant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let recording = dir.join("game.rtsreplay");
    let path = dir.join(format!("instant.{}", save::EXTENSION));
    let mut original = data.engine();
    original.record_commands(&recording).expect("record");
    original.serve_saves();
    original.start(&engine::session::SessionConfig { ticks: Some(0), ..Default::default() }).expect("session");
    // A weakly held table only a collection takes away: what scripts see
    // of when the heap was collected.
    let weak = |e: &engine::Engine| {
        e.sim_lua().load("__save_test_weak = setmetatable({}, { __mode = 'k' }); __save_test_weak[{}] = true").exec().expect("weak table");
    };
    let weak_left = |e: &engine::Engine| -> usize { e.sim_lua().load("local n = 0; for _ in __save_test_weak do n += 1 end; return n").eval().expect("count") };
    while tick_of(&original) < 650 {
        original.tick().expect("tick");
    }
    weak(&original);
    let id = save::request(path.clone(), "instant".into());
    original.tick().expect("tick");
    let at = tick_of(&original);
    assert!(!sim::gc::due(at), "tick {at} is off the collection schedule");
    assert_eq!(weak_left(&original), 0, "the save collected the heap");
    let outcome = (0..500)
        .find_map(|_| {
            let r = save::take_results(|i| i == id).pop();
            if r.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            r
        })
        .expect("the save is written");
    assert_eq!(outcome.1, Ok(()));
    let mut checksums = Vec::new();
    while tick_of(&original) < 1000 {
        original.tick().expect("tick");
        checksums.push((tick_of(&original), original.checksum()));
    }
    drop(original);
    let text = std::fs::read_to_string(&recording).unwrap();
    assert!(text.lines().any(|l| l == format!("# collect {at}")), "the recording notes the save's collection");

    let loaded = load(&data, &path, |_| {});
    assert_eq!(tick_of(&loaded), at, "the save is of the tick after the request");
    drop(loaded);

    let mut replay = data.engine();
    let (_, header) = replay.replay_commands(&recording).expect("replay");
    replay.start(&engine::session::SessionConfig { ticks: Some(0), ..header.session.expect("session") }).expect("session");
    while tick_of(&replay) < 650 {
        replay.tick().expect("tick");
    }
    weak(&replay);
    while tick_of(&replay) < at {
        replay.tick().expect("tick");
    }
    assert_eq!(weak_left(&replay), 0, "the replay collects where the save did");
    for (tick, sum) in checksums {
        replay.tick().expect("tick");
        assert_eq!((tick_of(&replay), replay.checksum()), (tick, sum), "the replay parts from the game");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A save names what's wrong with a file the load dialog picks.
#[test]
fn a_bad_save_says_why() {
    let path = temp_save("not-a-save");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"# rts-core-engine replay 1\n").unwrap();
    assert_eq!(save::SaveGame::read(&path).unwrap_err().code(), "InvalidFormat");
    let _ = std::fs::remove_file(&path);
    assert_eq!(save::SaveGame::read(&path).unwrap_err().code(), "CantOpen");
}

/// Runs the engine binary with `args` (the retail game's Lua), its log to
/// `log`; the log's text.
fn run_engine(args: &[&str], log: &std::path::Path) -> String {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rts-core-engine"))
        .args(args)
        .arg("--log")
        .arg(log)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run the engine");
    let text = std::fs::read_to_string(log).unwrap_or_default();
    assert!(status.success(), "the engine failed ({status}); log {}", log.display());
    text
}

/// The `SAVETEST` lines the scripts logged, their words joined by spaces.
fn marks(log: &str) -> Vec<String> {
    log.lines().filter_map(|l| l.split_once("SAVETEST").map(|(_, m)| m.split_whitespace().collect::<Vec<_>>().join(" "))).collect()
}

/// Forged Alliance's first operation (the retail game's Lua), played with
/// its interface (`--headless-with-ui`) until its objectives are up, then
/// saved by the interface (`InternalSaveGame`), and the save loaded
/// (`--load`): the loaded game's interface has the objectives again
/// (`SimObjectives.OnPostLoad`), knows it's the campaign and a saved game,
/// and plays on without errors.
#[test]
fn a_campaign_save_loads_with_its_objectives() {
    let Some(data) = rts_core_engine::test_data::require_retail("campaign save test") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("rts-campaign-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("op1.{}", save::CAMPAIGN_EXTENSION));
    let lua_path = path.to_string_lossy().replace('\\', "/");
    // The interface saves once its objectives panel has some.
    let save_ui = format!(
        r#"ForkThread(function()
            local objectives = import('/lua/ui/game/objectives2.lua')
            while table.getsize(objectives.GetCurrentObjectiveTable()) == 0 do WaitSeconds(0.1) end
            LOG('SAVETEST objectives ', table.getsize(objectives.GetCurrentObjectiveTable()))
            InternalSaveGame('{lua_path}', 'op 1', function(worked, why) LOG('SAVETEST saved ', tostring(worked), ' ', tostring(why)) end)
        end)"#
    );
    let common = ["--fa", data.init_str(), "--game-dir", data.game_str(), "--headless-with-ui"];
    let play = [
        &common[..],
        &["--map", "/maps/X1CA_001/X1CA_001_scenario.lua", "--difficulty", "1", "--faction", "uef", "--script", "tests/scenarios/campaign_faction.lua", "--ticks", "600", "--ui-lua", &save_ui],
    ]
    .concat();
    let first = marks(&run_engine(&play, &dir.join("play.log")));
    let given: usize = first.iter().find_map(|m| m.strip_prefix("objectives ")?.parse().ok()).expect("the operation gave objectives");
    assert!(first.iter().any(|m| m == "saved true nil"), "the save's oncompletion: {first:?}");
    assert!(path.exists(), "no save at {}", path.display());

    let check_ui = r#"LOG('SAVETEST loaded ', table.getsize(import('/lua/ui/game/objectives2.lua').GetCurrentObjectiveTable()), ' ',
        tostring(import('/lua/ui/campaign/campaignmanager.lua').campaignMode), ' ', tostring(import('/lua/ui/game/gamemain.lua').IsSavedGame))"#;
    let load = [&common[..], &["--load", path.to_str().unwrap(), "--ticks", "200", "--ui-lua", check_ui]].concat();
    let log = run_engine(&load, &dir.join("load.log"));
    let loaded = marks(&log);
    assert!(loaded.contains(&format!("loaded {given} true true")), "after the load (want {given} objectives, the campaign and IsSavedGame): {loaded:?}");
    let errors: Vec<&str> = log.lines().filter(|l| l.contains(" ERROR ") || l.contains("OnPostLoad() failed")).take(5).collect();
    assert!(errors.is_empty(), "errors in the loaded game: {errors:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

