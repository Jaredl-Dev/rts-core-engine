//! Player commands end to end: commands enter through the sim's command
//! stream (as the renderer sends them), are applied at their tick, checked
//! against the sending army, and replay exactly from a recording.
//!
//! Needs FAF's Lua and game data, like the scenario tests (fails
//! without them; `RTS_SKIP_DATA_TESTS=1` skips).

use mlua::prelude::*;
use rts_core_engine::engine;
use rts_core_engine::engine::sim::command::{CommandKind, CommandTarget, Commands};
use rts_core_engine::engine::sim::entity::EntityWorld;
use rts_core_engine::engine::sim::input::{PlayerCommand, Scheduled, SimCallback};
use rts_core_engine::engine::sim::lua_data::LuaData;
use rts_core_engine::engine::sim::math::FxVec3;
use rts_core_engine::test_data::GameData;

/// Fails without the game data (`RTS_SKIP_DATA_TESTS=1` skips instead).
fn game_data() -> Option<GameData> {
    rts_core_engine::test_data::require_game("player order tests")
}

/// [`setup_on`] the game data, unrecorded; `None` when skipping without it.
fn setup() -> Option<(engine::Engine, Vec<u32>, u32)> {
    Some(setup_on(&game_data()?, None))
}

/// A session with no AI; army 1 gets six tanks, army 2 one tank to shoot at.
/// Returns (engine, army 1 tanks, army 2 tank).
fn setup_on(data: &GameData, record: Option<&std::path::Path>) -> (engine::Engine, Vec<u32>, u32) {
    let mut engine = data.engine();
    if let Some(p) = record {
        engine.record_commands(p).expect("record");
    }
    let session = engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() };
    engine.start(&session).expect("session");
    let ids: LuaTable = engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for i = 0, 5 do
                local x, z = 390 + math.mod(i, 3) * 3, 580 + math.floor(i / 3) * 3
                local u = CreateUnitHPR('uel0201', 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0)
                table.insert(ids, tonumber(u:GetEntityId()))
            end
            local e = CreateUnitHPR('uel0201', 'ARMY_2', 440, GetTerrainHeight(440, 600), 600, 0, 0, 0)
            table.insert(ids, tonumber(e:GetEntityId()))
            return ids
            "#,
        )
        .eval()
        .expect("spawn");
    let mut ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let enemy = ids.pop().unwrap();
    (engine, ids, enemy)
}

fn tick_now(engine: &engine::Engine) -> u64 {
    rts_core_engine::engine::api::sim_time::current_tick(engine.sim_lua())
}

fn send(engine: &engine::Engine, tick: u64, seq: u32, command: PlayerCommand) {
    rts_core_engine::engine::api::player_input::schedule(engine.sim_lua(), [Scheduled { tick, client: 0, seq, command }]);
}

fn position(engine: &engine::Engine, id: u32) -> (f64, f64) {
    let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
    let (x, _, z) = w.get(id).unwrap().position().to_f64();
    (x, z)
}

fn ground(x: f64, z: f64) -> CommandTarget {
    CommandTarget::Ground(FxVec3::from_f64(x, 0.0, z))
}

fn move_to(army: u32, units: &[u32], x: f64, z: f64) -> PlayerCommand {
    // What the renderer sends for a right-click: a plain move, no
    // formation (FAF's UI only ever sends RULEUCC_Move).
    PlayerCommand { army, kind: CommandKind::Move, units: units.to_vec(), target: ground(x, z), queue: false, formation: None, facing: None, blueprint: None, count: 0, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None }
}

/// A hand-issued multi-unit move goes out as a plain `Move` to every unit
/// (FAF's UI only ever sends `RULEUCC_Move`): no slots, no travelling
/// formation. Formations come only from sim-side callers (`IssueFormMove`,
/// platoons).
#[test]
fn hand_issued_multi_unit_move_is_a_plain_move() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &tanks, 420.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    for &id in &tanks {
        let kinds: Vec<CommandKind> = c.queue(id).map(|c| c.kind).collect();
        assert_eq!(kinds, vec![CommandKind::Move], "tank {id} beelines, never forms up");
        assert!(c.queue(id).all(|c| c.formation.is_empty() && c.travel.is_empty()), "tank {id} has no slots");
    }
}

#[test]
fn plain_move_from_the_command_stream_arrives() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &tanks, 420.0, 640.0));
    for _ in 0..400 {
        engine.tick().unwrap();
    }
    let pts: Vec<(f64, f64)> = tanks.iter().map(|&id| position(&engine, id)).collect();
    for (i, p) in pts.iter().enumerate() {
        let d = ((p.0 - 420.0).powi(2) + (p.1 - 640.0).powi(2)).sqrt();
        assert!(d < 15.0, "tank {i} at {p:?}, {d:.1} from the goal");
    }
}

/// The player's patrol to one point loops: the interface's leg back to
/// where the unit started follows it (`Command::patrol_home`), where a
/// script's single `IssuePatrol` point just ends (tests/scenarios
/// patrol_single).
#[test]
fn players_single_point_patrol_loops_back() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    let start = position(&engine, tanks[0]);
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::Patrol, ..move_to(1, &tanks[..1], 405.0, 580.0) });
    let (mut back, mut given) = (false, false);
    for _ in 0..400 {
        engine.tick().unwrap();
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let q: Vec<_> = c.queue(tanks[0]).map(|x| (x.kind, x.target)).collect();
        given |= !q.is_empty();
        assert!(!given || !q.is_empty(), "the patrol never ends");
        if let [(CommandKind::Patrol, CommandTarget::Ground(p))] = q[..] {
            let (x, _, z) = p.to_f64();
            back |= (x - start.0).abs() < 1.0 && (z - start.1).abs() < 1.0;
        }
    }
    assert!(given && back, "a leg back to the start followed the first");
}

#[test]
fn commands_only_move_the_senders_units() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let before: Vec<(f64, f64)> = tanks.iter().map(|&id| position(&engine, id)).collect();
    let t = tick_now(&engine) + 1;
    // Army 2 tries to order army 1's tanks; army 1 tries to order army 2's.
    send(&engine, t, 0, move_to(2, &tanks, 420.0, 640.0));
    send(&engine, t, 1, move_to(1, &[enemy], 300.0, 300.0));
    for _ in 0..50 {
        engine.tick().unwrap();
    }
    let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    for (&id, b) in tanks.iter().zip(&before) {
        assert!(c.is_idle(id), "tank {id} took another army's order");
        assert_eq!(position(&engine, id), *b);
    }
    assert!(c.is_idle(enemy));
}

/// An observer, or a player naming an army that isn't theirs, changes
/// nothing on an AI's units without cheats (#255): the sim judges the
/// command by the command source it came from (moho's `OkayToMessWith`),
/// never by the army the command names. A factory's queue edits, pause,
/// stop, upgrade and a move are all dropped; with cheats on the observer's
/// pause goes through (the engine's watching mode).
#[test]
fn observer_and_foreign_commands_leave_an_ai_factory_alone() {
    use rts_core_engine::engine::api::command_source::Cheats;
    use rts_core_engine::engine::sim::army::Armies;
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, _tanks, _)) = setup() else { return };
    // Army 1 is player 0's; army 2 is an AI (no command source); source 5
    // is an observer. A lobby game without cheats.
    {
        let lua = engine.sim_lua();
        let mut armies = lua.app_data_mut::<Armies>().unwrap();
        armies.get_mut(1).unwrap().command_sources = [0].into();
        armies.get_mut(2).unwrap().command_sources = Default::default();
        drop(armies);
        lua.app_data_mut::<Cheats>().unwrap().enabled = false;
    }
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[2]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_2', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            IssueBuildFactory({ fac }, 'uel0105', 3)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    for _ in 0..10 {
        engine.tick().unwrap();
    }
    let state = |e: &engine::Engine| {
        let lua = e.sim_lua();
        let queue: Vec<(CommandKind, u32, String)> = lua.app_data_ref::<Commands>().unwrap().queue(fac).map(|c| (c.kind, c.count, c.blueprint.clone().unwrap_or_default())).collect();
        let w = lua.app_data_ref::<EntityWorld>().unwrap();
        let u = w.get(fac).unwrap().unit.as_deref().unwrap();
        (queue, u.paused, u.fire_state)
    };
    let before = state(&engine);
    assert_eq!(before.0, vec![(CommandKind::BuildFactory, 3, "uel0105".to_string())], "the AI's factory is building");
    let base = PlayerCommand { army: 2, kind: CommandKind::Stop, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: None, count: 0, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    let attempts = [
        PlayerCommand { kind: CommandKind::BuildFactory, blueprint: Some("uel0201".into()), count: 5, ..base.clone() },
        PlayerCommand { toggle: Some(Toggle::BuildCount(1, -2)), ..base.clone() },
        PlayerCommand { toggle: Some(Toggle::Paused(true)), ..base.clone() },
        PlayerCommand { toggle: Some(Toggle::FireState(1)), ..base.clone() },
        PlayerCommand { queue: false, ..base.clone() },
        PlayerCommand { kind: CommandKind::Upgrade, blueprint: Some("ueb0201".into()), queue: false, ..base.clone() },
        move_to(2, &[fac], 420.0, 600.0),
    ];
    for client in [5, 0] {
        let t = tick_now(&engine) + 1;
        let scheduled = attempts.iter().cloned().enumerate().map(|(seq, command)| Scheduled { tick: t, client, seq: seq as u32, command });
        rts_core_engine::engine::api::player_input::schedule(engine.sim_lua(), scheduled);
        engine.tick().unwrap();
        engine.tick().unwrap();
        let after = state(&engine);
        assert_eq!((&after.0, after.1, after.2), (&before.0, false, before.2), "source {client}'s commands changed the AI's factory");
    }
    assert_eq!(engine.sim_lua().app_data_ref::<Cheats>().unwrap().cheaters, vec![0, 5], "both noted as trying to cheat");
    // With cheats on, the observer may (the engine's watching mode).
    engine.sim_lua().app_data_mut::<Cheats>().unwrap().enabled = true;
    let t = tick_now(&engine) + 1;
    rts_core_engine::engine::api::player_input::schedule(engine.sim_lua(), [Scheduled { tick: t, client: 5, seq: 0, command: attempts[2].clone() }]);
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert!(state(&engine).1, "with cheats on the observer's pause applies");
}

/// A queued waypoint dragged in the command graph (moho's
/// `SetCommandTarget`): the shared order moves for every unit on it and they
/// go to the new spot; another army can't move it, and a ground order can't
/// be dragged onto a unit.
#[test]
fn a_dragged_waypoint_moves_the_order() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &tanks, 420.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let id = engine.sim_lua().app_data_ref::<Commands>().unwrap().current(tanks[0]).unwrap().id;
    let drag = |army: u32, target: CommandTarget| PlayerCommand { units: Vec::new(), target, retarget: Some(id), ..move_to(army, &[], 0.0, 0.0) };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, drag(2, ground(300.0, 300.0)));
    send(&engine, t, 1, drag(1, CommandTarget::Entity(enemy)));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(engine.sim_lua().app_data_ref::<Commands>().unwrap().get(id).unwrap().target, ground(420.0, 640.0), "neither moved it");
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, drag(1, ground(400.0, 520.0)));
    for _ in 0..400 {
        engine.tick().unwrap();
    }
    for (i, &tank) in tanks.iter().enumerate() {
        let p = position(&engine, tank);
        let d = ((p.0 - 400.0).powi(2) + (p.1 - 520.0).powi(2)).sqrt();
        assert!(d < 15.0, "tank {i} at {p:?}, {d:.1} from the moved waypoint");
    }
}

/// Shift+Ctrl+right click on an order's waypoint (moho's
/// `RemoveCommandFromUnitQueue`): the order leaves every unit that has it,
/// whatever kind it is and wherever it stands, and the rest carry on; not
/// another army's, and a factory's rally orders too (#360).
#[test]
fn a_cancelled_order_leaves_the_rest_of_the_queue() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let cancel = |army: u32, id: u32| PlayerCommand { kind: CommandKind::Stop, queue: true, target: CommandTarget::None, toggle: Some(Toggle::CancelOrder(id)), ..move_to(army, &[], 0.0, 0.0) };
    let queue = |engine: &engine::Engine, u: u32| -> Vec<(u32, CommandKind)> { engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(u).map(|c| (c.id, c.kind)).collect() };
    let queued = |kind, target| PlayerCommand { kind, target, queue: true, ..move_to(1, &tanks[..2], 0.0, 0.0) };
    let t = tick_now(&engine) + 1;
    let orders = [
        queued(CommandKind::Move, ground(500.0, 640.0)),
        queued(CommandKind::Attack, CommandTarget::Entity(enemy)),
        queued(CommandKind::Guard, CommandTarget::Entity(tanks[5])),
        queued(CommandKind::Patrol, ground(420.0, 640.0)),
    ];
    let count = orders.len();
    for (i, c) in orders.into_iter().enumerate() {
        send(&engine, t, i as u32, c);
    }
    let factory = spawn_factories(&engine, &[("ueb0101", 360.0, 560.0)])[0];
    for (i, x) in [380.0, 400.0].into_iter().enumerate() {
        send(&engine, t, 10 + i as u32, PlayerCommand { units: vec![factory], queue: true, ..move_to(1, &[], x, 540.0) });
    }
    engine.tick().unwrap();
    engine.tick().unwrap();
    let before = queue(&engine, tanks[0]);
    assert_eq!(before.len(), count, "{before:?}");
    // The enemy can't; the last, then the first (under way), then the rest.
    send(&engine, tick_now(&engine) + 1, 0, cancel(2, before[1].0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(queue(&engine, tanks[0]), before);
    let mut left = before;
    for i in [3, 0, 1, 0] {
        let (id, kind) = left.remove(i);
        send(&engine, tick_now(&engine) + 1, 0, cancel(1, id));
        engine.tick().unwrap();
        engine.tick().unwrap();
        for &tank in &tanks[..2] {
            assert_eq!(queue(&engine, tank), left, "{kind:?} cancelled");
        }
    }
    let rally = |engine: &engine::Engine| -> Vec<u32> { engine.sim_lua().app_data_ref::<Commands>().unwrap().factory_queue(factory).map(|c| c.id).collect() };
    let mut points = rally(&engine);
    assert!(points.len() >= 2, "{points:?}");
    let cancelled = points.remove(1);
    send(&engine, tick_now(&engine) + 1, 0, cancel(1, cancelled));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(rally(&engine), points);
}

/// The first of an engineer's planned structures cancelled while it builds
/// it: it goes on to the next, and the one begun stays unfinished (#360).
#[test]
fn a_cancelled_build_under_way_gives_way_to_the_next() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, _, _)) = setup() else { return };
    let engineer = spawn_factories(&engine, &[("uel0105", 390.0, 560.0)])[0];
    let t = tick_now(&engine) + 1;
    for (i, x) in [394.5, 400.5].into_iter().enumerate() {
        let build = PlayerCommand { kind: CommandKind::BuildMobile, blueprint: Some("ueb1101".into()), count: 1, queue: true, ..move_to(1, &[engineer], x, 560.5) };
        send(&engine, t, i as u32, build);
    }
    let built = |engine: &engine::Engine| -> Vec<(f64, f64)> {
        let script = "local out = {} for _, u in ArmyBrains[1]:GetListOfUnits(categories.ueb1101, false) or {} do table.insert(out, u:GetPosition()[1]) table.insert(out, u:GetFractionComplete()) end return out";
        let flat: Vec<f64> = engine.sim_lua().load(script).eval().unwrap();
        flat.chunks(2).map(|c| (c[0], c[1])).collect()
    };
    for _ in 0..200 {
        engine.tick().unwrap();
        if !built(&engine).is_empty() {
            break;
        }
    }
    for _ in 0..10 {
        engine.tick().unwrap();
    }
    let id = engine.sim_lua().app_data_ref::<Commands>().unwrap().current(engineer).unwrap().id;
    let begun = built(&engine);
    assert!(begun.len() == 1 && begun[0].1 < 1.0, "the first is under way: {begun:?}");
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::Stop, queue: true, toggle: Some(Toggle::CancelOrder(id)), ..move_to(1, &[], 0.0, 0.0) });
    for _ in 0..600 {
        engine.tick().unwrap();
    }
    let after = built(&engine);
    let at = |x: f64| after.iter().find(|b| (b.0 - x).abs() < 0.6).map(|b| b.1);
    assert_eq!(at(400.5), Some(1.0), "the second is built: {after:?}");
    assert!(at(394.5).is_none_or(|f| f < 1.0), "the first isn't: {after:?}");
}

/// A ferry route's waypoint dragged: the beacon (the order's focus unit,
/// made where the route was set) goes with it, so units sent to the beacon
/// gather at the new spot.
#[test]
fn a_dragged_ferry_waypoint_takes_its_beacon() {
    let Some((mut engine, _, _)) = setup() else { return };
    let transport: u32 = engine
        .sim_lua()
        .load("return tonumber(CreateUnitHPR('uea0104', 'ARMY_1', 400, GetTerrainHeight(400, 560) + 8, 560, 0, 0, 0):GetEntityId())")
        .eval()
        .expect("transport");
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::Ferry, ..move_to(1, &[transport], 420.0, 640.0) });
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    let (id, beacon) = {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let cmd = c.queue(transport).find(|c| c.kind == CommandKind::Ferry).expect("ferry order");
        (cmd.id, cmd.focus.expect("a beacon"))
    };
    let p = position(&engine, beacon);
    assert!((p.0 - 420.0).abs() < 0.5 && (p.1 - 640.0).abs() < 0.5, "beacon made at the route's point: {p:?}");
    let t = tick_now(&engine) + 1;
    send(&engine, t, 1, PlayerCommand { units: Vec::new(), target: ground(380.0, 600.0), retarget: Some(id), ..move_to(1, &[], 0.0, 0.0) });
    engine.tick().unwrap();
    engine.tick().unwrap();
    let p = position(&engine, beacon);
    assert!((p.0 - 380.0).abs() < 0.5 && (p.1 - 600.0).abs() < 0.5, "beacon moved with the waypoint: {p:?}");
}

/// A transport assisting another's ferry beacon (the right click: a Guard
/// on it) joins that route: moho's guard task runs a ferry task of its own
/// at the beacon (0x101fe9b0 -> `CUnitFerryTask` 0x101f8d30), flying the
/// route of the transport whose ferry command owns the beacon (0x101f9890).
/// B, near the beacon, picks up the tanks waiting there and sets them down
/// at the route's end before A (far away) arrives; no second beacon.
#[test]
fn a_transport_assisting_a_ferry_beacon_joins_its_route() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let spawn = |x: f64, z: f64| -> u32 {
        engine.sim_lua().load(format!("return tonumber(CreateUnitHPR('uea0104', 'ARMY_1', {x}, GetTerrainHeight({x}, {z}) + 8, {z}, 0, 0, 0):GetEntityId())")).eval().expect("transport")
    };
    let (a, b) = (spawn(250.0, 450.0), spawn(404.0, 596.0));
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::Ferry, ..move_to(1, &[a], 400.0, 600.0) });
    send(&engine, t, 1, PlayerCommand { kind: CommandKind::Ferry, queue: true, ..move_to(1, &[a], 432.0, 592.0) });
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    let beacon = {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        c.queue(a).find(|c| c.kind == CommandKind::Ferry).and_then(|c| c.focus).expect("A's beacon")
    };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 2, PlayerCommand { kind: CommandKind::Guard, target: CommandTarget::Entity(beacon), ..move_to(1, &[b], 0.0, 0.0) });
    send(&engine, t, 3, PlayerCommand { kind: CommandKind::TransportLoadUnits, target: CommandTarget::Entity(beacon), ..move_to(1, &tanks[..2], 0.0, 0.0) });
    let beacons = |e: &engine::Engine| -> u32 { e.sim_lua().load("return table.getn(ArmyBrains[1]:GetListOfUnits(categories.FERRYBEACON, false))").eval().unwrap() };
    let state = |e: &engine::Engine, id: u32, s: &str| -> bool { e.sim_lua().load(format!("return GetEntityById({id}):IsUnitState('{s}')")).eval().unwrap() };
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    assert!(state(&engine, b, "Ferrying"), "B ferries");
    let mut rode_b = [false; 2];
    let mut delivered = false;
    for _ in 0..1500 {
        engine.tick().unwrap();
        {
            let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
            for (i, &tank) in tanks[..2].iter().enumerate() {
                if w.get(tank).and_then(|e| e.attachment.as_ref()).is_some_and(|at| at.parent == b) {
                    rode_b[i] = true;
                }
            }
        }
        delivered = rode_b.iter().all(|&r| r)
            && tanks[..2].iter().all(|&tank| {
                let p = position(&engine, tank);
                let attached = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(tank).is_some_and(|e| e.attachment.is_some());
                !attached && ((p.0 - 432.0).powi(2) + (p.1 - 592.0).powi(2)).sqrt() < 12.0
            });
        if delivered {
            break;
        }
    }
    assert_eq!(rode_b, [true, true], "both tanks rode B");
    assert!(delivered, "B set them down at the route's end: {:?}", tanks[..2].iter().map(|&t| position(&engine, t)).collect::<Vec<_>>());
    assert_eq!(beacons(&engine), 1, "one beacon, A's");
    assert!(state(&engine, b, "Ferrying"), "B still ferries");
    let guarding = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(b).any(|c| c.kind == CommandKind::Guard && c.target == CommandTarget::Entity(beacon));
    assert!(guarding, "B keeps its assist on the beacon");
}

/// A transport assisting a factory ferries what it builds along its rally
/// route (moho's guard task +0x78 -> a ferry task whose route is the
/// factory's command queue: picks up at the factory, unloads at the end of
/// the leading rally moves; the built units skip those moves).
#[test]
fn a_transport_assisting_a_factory_ferries_its_rally_route() {
    let Some((mut engine, _tanks, enemy)) = setup() else { return };
    engine.sim_lua().load(format!("GetEntityById({enemy}):Destroy()")).exec().unwrap();
    let (fac, tr): (u32, u32) = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 380, GetTerrainHeight(380, 640), 640, 0, 0, 0)
            local tr = CreateUnitHPR('uea0107', 'ARMY_1', 370, GetTerrainHeight(370, 620) + 8, 620, 0, 0, 0)
            return tonumber(fac:GetEntityId()), tonumber(tr:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &[fac], 420.0, 620.0));
    send(&engine, t, 1, PlayerCommand { queue: true, ..move_to(1, &[fac], 400.0, 590.0) });
    send(&engine, t, 2, PlayerCommand { kind: CommandKind::Guard, target: CommandTarget::Entity(fac), ..move_to(1, &[tr], 0.0, 0.0) });
    let build = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0106".into()), count: 2, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 3, build);
    let state = |e: &engine::Engine, id: u32, s: &str| -> bool { e.sim_lua().load(format!("return GetEntityById({id}):IsUnitState('{s}')")).eval().unwrap() };
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    assert!(state(&engine, tr, "Ferrying"), "the transport ferries");
    let built = |e: &engine::Engine| -> Vec<u32> {
        e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == "uel0106" && x.army == Some(1) && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).map(|x| x.id).collect()
    };
    let mut checked_orders = false;
    let mut rode = std::collections::BTreeSet::new();
    let mut delivered = false;
    for _ in 0..4000 {
        engine.tick().unwrap();
        let units = built(&engine);
        if !checked_orders && let Some(&first) = units.first() {
            // The built unit loads onto the factory and skips the leading
            // rally moves, which it rides.
            let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
            let loads = c.queue(first).any(|cmd| cmd.kind == CommandKind::TransportLoadUnits && cmd.target == CommandTarget::Entity(fac));
            let rally = c.factory_queue(fac).map(|cmd| cmd.id).collect::<Vec<_>>();
            assert!(loads, "a built unit loads onto its factory: {:?}", c.queue(first).map(|c| c.kind).collect::<Vec<_>>());
            assert!(!c.queue(first).any(|cmd| rally.contains(&cmd.id)), "it skips the rally moves");
            checked_orders = true;
        }
        {
            let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
            for &u in &units {
                if w.get(u).and_then(|e| e.attachment.as_ref()).is_some_and(|at| at.parent == tr) {
                    rode.insert(u);
                }
            }
        }
        delivered = units.len() == 2
            && rode.len() == 2
            && units.iter().all(|&u| {
                let p = position(&engine, u);
                let attached = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(u).is_some_and(|e| e.attachment.is_some());
                !attached && ((p.0 - 400.0).powi(2) + (p.1 - 590.0).powi(2)).sqrt() < 12.0
            });
        if delivered {
            break;
        }
    }
    assert!(checked_orders, "the factory built a unit");
    assert_eq!(rode.len(), 2, "both units rode the transport");
    assert!(delivered, "it set them down at the end of the rally moves: {:?}", built(&engine).iter().map(|&u| position(&engine, u)).collect::<Vec<_>>());
    assert!(state(&engine, tr, "Ferrying"), "it still ferries");
}

#[test]
fn queued_orders_append_and_stop_clears() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &tanks, 420.0, 640.0));
    let mut attack = PlayerCommand { kind: CommandKind::Attack, target: CommandTarget::Entity(enemy), queue: true, ..move_to(1, &tanks, 0.0, 0.0) };
    send(&engine, t, 1, attack.clone());
    engine.tick().unwrap();
    engine.tick().unwrap();
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let kinds: Vec<CommandKind> = c.queue(tanks[0]).map(|c| c.kind).collect();
        assert_eq!(kinds, vec![CommandKind::Move, CommandKind::Attack]);
    }
    // Without shift, the attack replaces the queue.
    attack.queue = false;
    send(&engine, tick_now(&engine), 2, attack);
    engine.tick().unwrap();
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let kinds: Vec<CommandKind> = c.queue(tanks[0]).map(|c| c.kind).collect();
        assert_eq!(kinds, vec![CommandKind::Attack]);
    }
    let stop = PlayerCommand { kind: CommandKind::Stop, target: CommandTarget::None, ..move_to(1, &tanks, 0.0, 0.0) };
    send(&engine, tick_now(&engine), 3, stop);
    engine.tick().unwrap();
    let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    assert!(tanks.iter().all(|&id| c.is_idle(id)));
}

#[test]
fn attack_order_kills_the_target() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let attack = PlayerCommand { kind: CommandKind::Attack, target: CommandTarget::Entity(enemy), ..move_to(1, &tanks, 0.0, 0.0) };
    send(&engine, tick_now(&engine) + 1, 0, attack);
    let alive = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(enemy).is_some_and(|x| !x.destroyed);
    for _ in 0..600 {
        if !alive(&engine) {
            break;
        }
        engine.tick().unwrap();
    }
    assert!(!alive(&engine), "six tanks should kill one in a minute");
}

#[test]
fn recorded_commands_replay_to_the_same_state() {
    let Some(data) = game_data() else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("rts-replay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("orders.txt");
    let run = |record: Option<&std::path::Path>, replay: Option<&std::path::Path>| -> u64 {
        let (mut engine, tanks, enemy) = setup_on(&data, record);
        if let Some(r) = replay {
            assert_eq!(engine.replay_commands(r).unwrap().0, 4);
        } else {
            let t = tick_now(&engine);
            send(&engine, t + 1, 0, move_to(1, &tanks[..3], 420.0, 640.0));
            send(&engine, t + 20, 1, PlayerCommand { kind: CommandKind::Attack, target: CommandTarget::Entity(enemy), ..move_to(1, &tanks[3..], 0.0, 0.0) });
            send(&engine, t + 25, 2, PlayerCommand { kind: CommandKind::Patrol, queue: true, ..move_to(1, &tanks[..3], 400.0, 600.0) });
            // A formation placed with the held right button, queued.
            send(&engine, t + 30, 3, PlayerCommand { kind: CommandKind::FormMove, queue: true, formation: Some("GrowthFormation".into()), facing: Some(-135), ..move_to(1, &tanks[..3], 380.0, 560.0) });
        }
        for _ in 0..300 {
            engine.tick().unwrap();
        }
        engine.checksum()
    };
    let recorded = run(Some(&file), None);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().filter(|l| !l.starts_with('#')).count(), 4, "recording:\n{text}");
    assert!(text.starts_with("# rts-core-engine replay 1\n# build "), "a header naming the build: {text}");
    let replayed = run(None, Some(&file));
    assert_eq!(recorded, replayed, "replay diverged; recording:\n{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A game recorded into the replays folder (the default recording) replays
/// from the file alone: its header gives the session (here an AI game with
/// a seed), so the replay ends in the same state.
#[test]
fn default_recording_replays_from_the_file_alone() {
    let Some(data) = game_data() else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("rts-replays-default-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let session = engine::session::SessionConfig { seed: 7, ai_armies: 2, ticks: Some(0), human_army: Some(1), ..Default::default() };
    // Played: the human army's ACU walks off while the AI plays.
    let recorded = {
        let mut engine = data.engine();
        engine.record_into(&dir);
        engine.start(&session).expect("session");
        let acu: u32 = engine.sim_lua().load("return tonumber(ArmyBrains[1]:GetListOfUnits(categories.COMMAND, false)[1]:GetEntityId())").eval().unwrap();
        send(&engine, tick_now(&engine) + 1, 0, move_to(1, &[acu], 300.0, 300.0));
        for _ in 0..300 {
            engine.tick().unwrap();
        }
        engine.checksum()
    };
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(files.len(), 1, "one recording: {files:?}");
    assert!(files[0].to_string_lossy().ends_with("_scmp_009.rtsreplay"), "named by time and map: {:?}", files[0]);
    // Replayed: nothing but the file.
    let replayed = {
        let mut engine = data.engine();
        let (n, header) = engine.replay_commands(&files[0]).unwrap();
        assert_eq!(n, 1);
        let recorded_session = header.session.expect("the header's session");
        assert_eq!(recorded_session.seed, 7);
        engine.start(&engine::session::SessionConfig { ticks: Some(0), ..recorded_session }).expect("session");
        for _ in 0..300 {
            engine.tick().unwrap();
        }
        engine.checksum()
    };
    assert_eq!(recorded, replayed, "the replay diverged");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Builds from the command stream (what the construction panel sends): an
/// engineer builds a structure at a point; a factory queues units.
#[test]
fn build_orders_from_the_command_stream() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local eng = CreateUnitHPR('uel0105', 'ARMY_1', 420, GetTerrainHeight(420, 620), 620, 0, 0, 0)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            return { tonumber(eng:GetEntityId()), tonumber(fac:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (eng, fac): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    let t = tick_now(&engine) + 1;
    let build = PlayerCommand { kind: CommandKind::BuildMobile, units: vec![eng], target: ground(426.5, 620.5), queue: false, formation: None, facing: None, blueprint: Some("ueb1101".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    let factory = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0105".into()), count: 2, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 0, build);
    send(&engine, t, 1, factory);
    let count = |e: &engine::Engine, bp: &str| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..1200 {
        engine.tick().unwrap();
        if count(&engine, "ueb1101") >= 1 && count(&engine, "uel0105") >= 3 {
            break;
        }
    }
    assert_eq!(count(&engine, "ueb1101"), 1, "the engineer built the power generator");
    assert!(count(&engine, "uel0105") >= 3, "the factory built two engineers (plus the first)");
}

/// A factory build of something the factory can't build, or an upgrade that
/// isn't its own, from the command stream is refused, and a refused order
/// leaves the queue as it was (no clear); valid ones are queued (#189: a
/// "T1 Land Factory" entry in an upgrading factory's queue).
#[test]
fn factory_refuses_builds_and_upgrades_it_cannot_take() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load("return tonumber(CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0):GetEntityId())")
        .eval()
        .unwrap();
    let order = |kind: CommandKind, bp: &str, queue: bool| PlayerCommand { kind, units: vec![fac], target: CommandTarget::None, queue, formation: None, facing: None, blueprint: Some(bp.into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    let queue = |e: &engine::Engine| -> Vec<(CommandKind, String)> {
        let c = e.sim_lua().app_data_ref::<Commands>().unwrap();
        c.queue(fac).map(|o| (o.kind, o.blueprint.clone().unwrap_or_default())).collect()
    };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, order(CommandKind::BuildFactory, "uel0105", true));
    send(&engine, t, 1, order(CommandKind::BuildFactory, "ueb0101", false));
    send(&engine, t, 2, order(CommandKind::Upgrade, "ueb3201", false));
    send(&engine, t, 3, order(CommandKind::Upgrade, "ueb0201", true));
    while tick_now(&engine) <= t {
        engine.tick().unwrap();
    }
    assert_eq!(
        queue(&engine),
        vec![(CommandKind::BuildFactory, "uel0105".to_string()), (CommandKind::Upgrade, "ueb0201".to_string())],
        "the T1 Land Factory build and the T2 radar upgrade were refused without clearing the queue"
    );
}

/// Unit settings from the command stream (the order panel's toggles) go
/// through the units' own methods: fire state, pause, and script bits.
#[test]
fn toggles_from_the_command_stream() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, tanks, _)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    let base = PlayerCommand { kind: CommandKind::Stop, target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: None, count: 0, ..move_to(1, &tanks[..2], 0.0, 0.0) };
    send(&engine, t, 0, PlayerCommand { toggle: Some(Toggle::FireState(1)), ..base.clone() });
    send(&engine, t, 1, PlayerCommand { toggle: Some(Toggle::Paused(true)), ..base.clone() });
    send(&engine, t, 2, PlayerCommand { toggle: Some(Toggle::ScriptBit(3, true)), ..base.clone() });
    engine.tick().unwrap();
    engine.tick().unwrap();
    let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
    for &id in &tanks[..2] {
        let u = w.get(id).unwrap().unit.as_deref().unwrap();
        assert_eq!((u.fire_state, u.paused, u.script_bits & (1 << 3) != 0), (1, true, true), "tank {id}");
    }
    let other = w.get(tanks[2]).unwrap().unit.as_deref().unwrap();
    assert_eq!((other.fire_state, other.paused), (0, false), "unselected tank untouched");
}

/// Repeat build from the command stream (`ProcessInfo('SetRepeatQueue')`):
/// FAF hears `OnStartRepeatQueue`, and a factory with a one-unit order keeps
/// building it (each finished build goes back on its queue).
#[test]
fn repeat_queue_from_the_command_stream() {
    use rts_core_engine::engine::sim::input::{decode, encode, Toggle};
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            rawset(_G, 'RepeatCalls', 0)
            fac.OnStartRepeatQueue = function(self) RepeatCalls = RepeatCalls + 1 end
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    let toggle = PlayerCommand { kind: CommandKind::Stop, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: Some(Toggle::RepeatQueue(true)), script: None, callback: None, category: None, retarget: None, spawn: None };
    let line = encode(&Scheduled { tick: t, client: 0, seq: 0, command: toggle.clone() });
    assert_eq!(decode(&line).unwrap().command, toggle, "the toggle round-trips through the replay format");
    send(&engine, t, 0, toggle);
    let build = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0105".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 1, build);
    let count = |e: &engine::Engine| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == "uel0105" && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..2400 {
        engine.tick().unwrap();
        if count(&engine) >= 2 {
            break;
        }
    }
    let calls: u32 = engine.sim_lua().globals().get("RepeatCalls").unwrap();
    assert_eq!(calls, 1, "OnStartRepeatQueue once");
    assert!(count(&engine) >= 2, "a one-unit order on repeat built more than one");
}

/// A script order from the command stream (the enhancement tab's): the ACU
/// builds AdvancedEngineering through FAF's EnhanceTask.
#[test]
fn enhancement_from_the_command_stream() {
    let Some((mut engine, _, _)) = setup() else { return };
    let acu: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0)
            rawset(_G, 'TestAcu', acu)
            return tonumber(acu:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    let text = LuaData::string;
    let script = Some(LuaData::Table(vec![(text("Enhancement"), text("AdvancedEngineering")), (text("TaskName"), text("EnhanceTask"))]));
    let cmd = PlayerCommand { kind: CommandKind::Script, units: vec![acu], target: CommandTarget::None, queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, cmd);
    let done = |e: &engine::Engine| e.sim_lua().load("return TestAcu:HasEnhancement('AdvancedEngineering')").eval::<bool>().unwrap();
    for _ in 0..1600 {
        engine.tick().unwrap();
        if done(&engine) {
            break;
        }
    }
    assert!(done(&engine), "the ACU finished AdvancedEngineering");
}

/// A move order to a factory sets its rally point (keeping its build
/// queue), and what it builds then heads there.
#[test]
fn move_order_to_a_factory_sets_its_rally_point() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 380, GetTerrainHeight(380, 640), 640, 0, 0, 0)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    let build = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0201".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 0, build);
    send(&engine, t + 1, 0, PlayerCommand { formation: None, facing: None, ..move_to(1, &[fac], 410.0, 660.0) });
    engine.tick().unwrap();
    engine.tick().unwrap();
    engine.tick().unwrap();
    let queued = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(fac).map(|c| c.kind).collect::<Vec<_>>();
    assert_eq!(queued, vec![CommandKind::BuildFactory], "the move didn't replace the build");
    let rally: Vec<f64> = engine.sim_lua().load("local p = GetEntityById(...):GetRallyPoint() return p and { p[1], p[3] } or {}").call(fac).unwrap();
    assert_eq!(rally, vec![410.0, 660.0]);
    let tank = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "uel0201" && x.army == Some(1) && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE && x.id > fac).map(|x| x.id);
    let mut arrived = false;
    for _ in 0..1500 {
        engine.tick().unwrap();
        if let Some(id) = tank(&engine) {
            let (x, z) = position(&engine, id);
            if (x - 410.0).abs() < 4.0 && (z - 660.0).abs() < 4.0 {
                arrived = true;
                break;
            }
        }
    }
    assert!(arrived, "the new tank went to the rally point");
}

/// An attack-move given to a factory (the attack command mode's click on
/// the ground, `render::player`) is its rally: what it builds rolls off
/// with an aggressive move there.
#[test]
fn factory_aggressive_move_rally_passes_to_what_it_builds() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 380, GetTerrainHeight(380, 640), 640, 0, 0, 0)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::AggressiveMove, ..move_to(1, &[fac], 410.0, 660.0) });
    let build = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0201".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 1, build);
    engine.tick().unwrap();
    engine.tick().unwrap();
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        assert_eq!(c.factory_queue(fac).map(|x| x.kind).collect::<Vec<_>>(), vec![CommandKind::AggressiveMove], "the factory's rally");
        assert_eq!(c.queue(fac).map(|x| x.kind).collect::<Vec<_>>(), vec![CommandKind::BuildFactory], "its build queue untouched");
    }
    let tank = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "uel0201" && x.army == Some(1) && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE && x.id > fac).map(|x| x.id);
    let mut built = None;
    for _ in 0..1500 {
        engine.tick().unwrap();
        built = tank(&engine);
        if built.is_some() {
            break;
        }
    }
    let built = built.expect("a tank was built");
    engine.tick().unwrap();
    let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    let kinds: Vec<CommandKind> = c.queue(built).map(|x| x.kind).collect();
    assert!(kinds.contains(&CommandKind::AggressiveMove), "the new tank attack-moves to the rally: {kinds:?}");
}

/// A factory's rally orders are a queue of their own.
/// A move then shift-queued patrol points given to a factory all stay (in
/// its factory command queue, not its build queue), a new unit takes every
/// one of them (sharing the factory's commands) and patrols, a move without
/// Shift replaces them, and `IssueClearFactoryCommands` empties them
/// without touching the builds.
#[test]
fn factory_rally_orders_queue_and_pass_to_what_it_builds() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 380, GetTerrainHeight(380, 640), 640, 0, 0, 0)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    let patrol = |x: f64, z: f64| PlayerCommand { kind: CommandKind::Patrol, queue: true, ..move_to(1, &[fac], x, z) };
    send(&engine, t, 0, move_to(1, &[fac], 410.0, 640.0));
    send(&engine, t, 1, patrol(430.0, 640.0));
    send(&engine, t, 2, patrol(430.0, 670.0));
    let build = PlayerCommand { kind: CommandKind::BuildFactory, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some("uel0201".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, t, 3, build);
    engine.tick().unwrap();
    engine.tick().unwrap();
    let rally_orders = |e: &engine::Engine, unit: u32| -> Vec<(u32, CommandKind, (i64, i64))> {
        let c = e.sim_lua().app_data_ref::<Commands>().unwrap();
        c.factory_queue(unit)
            .map(|cmd| match cmd.target {
                CommandTarget::Ground(p) => (cmd.id, cmd.kind, (p.x.to_num::<f64>().round() as i64, p.z.to_num::<f64>().round() as i64)),
                _ => (cmd.id, cmd.kind, (0, 0)),
            })
            .collect()
    };
    let factory_orders = rally_orders(&engine, fac);
    assert_eq!(
        factory_orders.iter().map(|o| (o.1, o.2)).collect::<Vec<_>>(),
        vec![(CommandKind::Move, (410, 640)), (CommandKind::Patrol, (430, 640)), (CommandKind::Patrol, (430, 670))],
        "the move and both shift-queued patrol points are kept, in order"
    );
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        assert_eq!(c.queue(fac).map(|x| x.kind).collect::<Vec<_>>(), vec![CommandKind::BuildFactory], "the build queue is the factory's own");
        assert!(c.is_idle(fac) || c.current(fac).is_some_and(|x| x.kind == CommandKind::BuildFactory));
    }
    let rally: Vec<f64> = engine.sim_lua().load("local p = GetEntityById(...):GetRallyPoint() return p and { p[1], p[3] } or {}").call(fac).unwrap();
    assert_eq!(rally, vec![410.0, 640.0], "GetRallyPoint: the first rally order");

    // The first tank out takes all three, sharing the factory's commands.
    let tank = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "uel0201" && x.army == Some(1) && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE && x.id > fac).map(|x| x.id);
    let mut first = None;
    for _ in 0..1500 {
        engine.tick().unwrap();
        first = tank(&engine);
        if first.is_some() {
            break;
        }
    }
    let first = first.expect("a tank was built");
    engine.tick().unwrap();
    let ids: Vec<u32> = factory_orders.iter().map(|o| o.0).collect();
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let queued: Vec<u32> = c.queue(first).map(|x| x.id).collect();
        assert!(queued.ends_with(&ids), "the new tank's queue ends with the factory's commands: {queued:?} vs {ids:?}");
        for &id in &ids {
            assert!(c.get(id).unwrap().units.contains(&fac) && c.get(id).unwrap().units.contains(&first), "shared by the factory and the tank");
        }
    }
    // It goes on to patrol the two points (round and round).
    let near = |p: (f64, f64), x: f64, z: f64| (p.0 - x).abs() < 4.0 && (p.1 - z).abs() < 4.0;
    let (mut at_a, mut at_b, mut back_at_a) = (false, false, false);
    for _ in 0..3000 {
        engine.tick().unwrap();
        let p = position(&engine, first);
        if near(p, 430.0, 640.0) {
            if at_b {
                back_at_a = true;
                break;
            }
            at_a = true;
        }
        if at_a && near(p, 430.0, 670.0) {
            at_b = true;
        }
    }
    assert!(at_a && at_b && back_at_a, "the tank patrols between the factory's patrol points");
    assert_eq!(rally_orders(&engine, fac).len(), 3, "the factory keeps its rally orders");

    // A move without Shift replaces them; clearing empties them.
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &[fac], 400.0, 690.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(rally_orders(&engine, fac).iter().map(|o| (o.1, o.2)).collect::<Vec<_>>(), vec![(CommandKind::Move, (400, 690))]);
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        assert!(c.queue(first).any(|x| x.kind == CommandKind::Patrol), "the tank already out keeps its patrol");
    }
    engine.sim_lua().load("local f = GetEntityById(...) IssueBuildFactory({ f }, 'uel0201', 3) IssueClearFactoryCommands({ f })").call::<()>(fac).unwrap();
    assert!(rally_orders(&engine, fac).is_empty());
    let has_build = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(fac).any(|x| x.kind == CommandKind::BuildFactory);
    assert!(has_build, "IssueClearFactoryCommands leaves the builds");
    let none: bool = engine.sim_lua().load("return GetEntityById(...):GetRallyPoint() == nil").call(fac).unwrap();
    assert!(none, "no rally point once cleared");
}

/// A factory's rally orders reach the command graph, for the
/// factory selected and, with Shift held, unselected; and its details for
/// the interface (`GetCommandQueue`).
#[test]
fn factory_rally_orders_reach_the_command_graph() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine.sim_lua().load("return tonumber(CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0):GetEntityId())").eval().unwrap();
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &[fac], 470.0, 640.0));
    send(&engine, t, 1, PlayerCommand { kind: CommandKind::Patrol, queue: true, ..move_to(1, &[fac], 490.0, 640.0) });
    engine.tick().unwrap();
    engine.tick().unwrap();
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    let snapshot = |engine: &mut engine::Engine| {
        let mut last = None;
        for _ in 0..3 {
            engine.tick().unwrap();
            while let Ok(mut s) = rx.try_recv() {
                drop(s.ticket.take());
                if !s.entities.is_empty() {
                    last = Some(s);
                }
            }
        }
        last.expect("a snapshot")
    };
    let kinds = |s: &engine::snapshot::Snapshot| -> Vec<u8> { s.debug.orders.iter().find(|(u, _)| *u == fac).map(|(_, m)| m.iter().map(|m| m.kind).collect()).unwrap_or_default() };
    let expected = vec![CommandKind::Move as u8, CommandKind::Patrol as u8];
    {
        let mut r = request.lock().unwrap();
        r.view = engine::snapshot::View::Army(1);
        r.selection = vec![fac];
    }
    let s = snapshot(&mut engine);
    assert_eq!(kinds(&s), expected, "the selected factory's waypoints");
    let detail = s.debug.units.iter().find(|d| d.id == fac).expect("its details");
    assert_eq!(detail.factory_commands.iter().map(|c| c.0).collect::<Vec<_>>(), expected);
    {
        let mut r = request.lock().unwrap();
        r.selection.clear();
        r.all_orders = true;
    }
    let s = snapshot(&mut engine);
    assert_eq!(kinds(&s), expected, "Shift shows an unselected factory's waypoints");
    request.lock().unwrap().all_orders = false;
    let s = snapshot(&mut engine);
    assert!(kinds(&s).is_empty(), "not without Shift");
}

#[test]
fn special_action_calls_the_units_hook() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    engine
        .sim_lua()
        // (The tank has no `RULEUCC_SpecialAction`, without which moho
        // refuses the order: 0x102ca420 case 38.)
        .load("SpecialActions = {} local u = GetEntityById(...) u:AddCommandCap('RULEUCC_SpecialAction') u.OnSpecialAction = function(self, at) table.insert(SpecialActions, at) end")
        .call::<()>(tanks[0])
        .expect("hook");
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::SpecialAction, formation: None, facing: None, ..move_to(1, &tanks[..1], 410.0, 620.0) });
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    let calls: LuaTable = engine.sim_lua().globals().get("SpecialActions").unwrap();
    assert_eq!(calls.raw_len(), 1, "OnSpecialAction once");
    let at: LuaTable = calls.raw_get(1).unwrap();
    assert_eq!((at.raw_get::<f64>(1).unwrap(), at.raw_get::<f64>(3).unwrap()), (410.0, 620.0));
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(tanks[0]), "the order pops");
}

/// The construction panel's queue edits from the command stream: a factory
/// building five engineers is cut to two (taken from the back), given one
/// more, then cut to none, which cancels the engineer in progress.
#[test]
fn build_counts_change_from_the_command_stream() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let order = |toggle: Option<Toggle>, count| PlayerCommand { kind: if toggle.is_some() { CommandKind::Stop } else { CommandKind::BuildFactory }, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: toggle.is_none().then(|| "uel0105".into()), count, army: 1, toggle, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, order(None, 5));
    let queued = |e: &engine::Engine| -> u32 { e.sim_lua().app_data_ref::<Commands>().unwrap().queue(fac).map(|c| c.count).sum() };
    let building = |e: &engine::Engine| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == "uel0105" && x.fraction_complete < rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    assert_eq!((queued(&engine), building(&engine)), (5, 1), "building the first of five");
    send(&engine, tick_now(&engine) + 1, 0, order(Some(Toggle::BuildCount(1, -3)), 0));
    send(&engine, tick_now(&engine) + 1, 1, order(Some(Toggle::BuildCount(1, 1)), 0));
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    assert_eq!((queued(&engine), building(&engine)), (3, 1), "five less three plus one, still building");
    send(&engine, tick_now(&engine) + 1, 0, order(Some(Toggle::BuildCount(1, -3)), 0));
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    assert_eq!((queued(&engine), building(&engine)), (0, 0), "all gone, the engineer in progress with them");
}

/// A guard order whose units include the guarded unit (a selection of
/// engineers right-clicked onto one of themselves) skips that unit and
/// leaves its queue alone, as moho's `UNIT_IssueCommand` (0x102cbd20) does:
/// its per-unit check (0x102ca420) fails a guard of the unit itself before
/// the queue is cleared. The others assist its build.
#[test]
fn a_guard_given_to_the_guarded_unit_leaves_its_orders() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:GiveStorage('MASS', 50000) b:GiveStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local ids = {}
            for _, x in { 390, 396, 402 } do
                table.insert(ids, tonumber(CreateUnitHPR('uel0105', 'ARMY_1', x, GetTerrainHeight(x, 600), 600, 0, 0, 0):GetEntityId()))
            end
            IssueBuildMobile({ GetUnitById(tostring(ids[2])) }, { 396.5, GetTerrainHeight(396.5, 612.5), 612.5 }, 'ueb1101', {})
            return ids
            "#,
        )
        .eval()
        .unwrap();
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let builder = ids[1];
    let focus = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref()?.focus);
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| c.kind);
    for _ in 0..100 {
        engine.tick().unwrap();
        if focus(&engine, builder).is_some() {
            break;
        }
    }
    let structure = focus(&engine, builder).expect("the engineer started its power generator");
    let guard = PlayerCommand { kind: CommandKind::Guard, units: ids.clone(), target: CommandTarget::Entity(builder), queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, guard);
    for _ in 0..200 {
        engine.tick().unwrap();
        if [ids[0], ids[2]].iter().all(|&e| focus(&engine, e).is_some()) {
            break;
        }
    }
    assert_eq!(current(&engine, builder), Some(CommandKind::BuildMobile), "the guarded engineer keeps its build");
    assert_eq!(focus(&engine, builder), Some(structure));
    for e in [ids[0], ids[2]] {
        assert_eq!(current(&engine, e), Some(CommandKind::Guard), "engineer {e} assists");
        assert_eq!(focus(&engine, e), Some(structure), "engineer {e} helps build it");
    }
}

/// One order for a mixed selection: moho sends the whole
/// selection the one order and its per-unit check (MohoEngine.dll
/// 0x102ca420) refuses it to the units that can't take it, which keep
/// their queues: tanks (not `REPAIR`) told to repair keep moving, an attack
/// on an own unit is refused, an engineer (mobile) takes an attack, and
/// the same move given again to the same units leaves their order be.
#[test]
fn units_refused_an_order_keep_their_queue() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    let engineer: u32 = engine
        .sim_lua()
        .load(format!(
            "local d = GetEntityById({}) d:SetHealth(d, d:GetMaxHealth() / 2)
             return tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 400, GetTerrainHeight(400, 590), 590, 0, 0, 0):GetEntityId())",
            tanks[5]
        ))
        .eval()
        .unwrap();
    let order = |kind: CommandKind, units: Vec<u32>, target: CommandTarget| PlayerCommand { kind, units, target, ..move_to(1, &[], 0.0, 0.0) };
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.id, c.kind, c.target));
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[..2], 420.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let moving = current(&engine, tanks[0]).expect("moving");
    // Repair the damaged tank: the engineer takes it, the tanks keep moving.
    send(&engine, tick_now(&engine) + 1, 0, order(CommandKind::Repair, vec![tanks[0], tanks[1], engineer], CommandTarget::Entity(tanks[5])));
    // An attack on an own tank: refused.
    send(&engine, tick_now(&engine) + 1, 1, order(CommandKind::Attack, vec![tanks[2]], CommandTarget::Entity(tanks[5])));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some(moving), "a tank keeps its move");
    assert_eq!(current(&engine, engineer).map(|c| c.1), Some(CommandKind::Repair), "the engineer repairs");
    assert_eq!(current(&engine, tanks[2]), None, "no attack on an own unit");
    // An engineer can be given an attack (it can move).
    send(&engine, tick_now(&engine) + 1, 0, order(CommandKind::Attack, vec![engineer, tanks[3]], CommandTarget::Entity(enemy)));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, engineer).map(|c| c.1), Some(CommandKind::Attack), "the engineer takes the attack");
    // The same move again: the tanks' order isn't replaced.
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[..2], 420.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some(moving), "the same move leaves the order be");
    // To another point it's a new order.
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[..2], 430.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_ne!(current(&engine, tanks[0]).map(|c| c.0), Some(moving.0), "a new move replaces it");
}

/// An order on a point outside the playable area is refused (moho's
/// per-unit check, MohoEngine.dll 0x102ca6f6: `FUN_102167b0` on the
/// playable rect, edges included; an army that ignores it may go anywhere
/// on the map): player and script orders alike, and the unit keeps its
/// orders.
#[test]
fn orders_outside_the_playable_area_are_refused() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    engine.sim_lua().load("SetPlayableRect(300, 500, 420, 620)").exec().unwrap();
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[..1], 410.0, 600.0));
    send(&engine, tick_now(&engine) + 1, 1, move_to(1, &tanks[1..2], 450.0, 600.0));
    send(&engine, tick_now(&engine) + 1, 2, move_to(1, &tanks[2..3], 420.0, 620.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some((CommandKind::Move, ground(410.0, 600.0))), "inside");
    assert_eq!(current(&engine, tanks[1]), None, "outside: refused");
    assert_eq!(current(&engine, tanks[2]), Some((CommandKind::Move, ground(420.0, 620.0))), "on the edge");
    // The tank inside keeps its move when told to go outside.
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[..1], 450.0, 600.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some((CommandKind::Move, ground(410.0, 600.0))), "keeps its move");
    // A script order too.
    engine.sim_lua().load(format!("IssueMove({{ GetEntityById({}) }}, {{ 450, 0, 600 }})", tanks[3])).exec().unwrap();
    assert_eq!(current(&engine, tanks[3]), None, "a script move outside: refused");
    // An army that ignores the playable area goes anywhere on the map.
    engine.sim_lua().load("SetIgnorePlayableRect(1, true)").exec().unwrap();
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &tanks[1..2], 450.0, 600.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[1]), Some((CommandKind::Move, ground(450.0, 600.0))), "ignoring the playable area");
}

/// A load onto a transport that can't carry the unit is refused (moho's
/// per-unit check asks the transport's `TransportCanCarryUnit`,
/// MohoEngine.dll 0x101d3140; ours the shared `sim::carry` rule): an
/// aircraft onto a T1 transport, a commander onto one that isn't
/// `CANTRANSPORTCOMMANDER`, a load onto a unit that carries nothing; a tank
/// onto the T1 transport and the commander onto the T2 one are taken, and
/// a transport ordered onto an aircraft is refused.
#[test]
fn loads_a_transport_cant_carry_are_refused() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local function spawn(bp, x, z) return tonumber(CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0):GetEntityId()) end
            return { spawn('uea0107', 410, 600), spawn('uea0104', 420, 600), spawn('uea0101', 400, 610), spawn('uel0001', 405, 590) }
            "#,
        )
        .eval()
        .unwrap();
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (t1, t2, scout, acu) = (ids[0], ids[1], ids[2], ids[3]);
    let order = |kind: CommandKind, units: Vec<u32>, target: u32| PlayerCommand { kind, units, target: CommandTarget::Entity(target), ..move_to(1, &[], 0.0, 0.0) };
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, order(CommandKind::TransportLoadUnits, vec![tanks[0], scout, acu], t1));
    send(&engine, t, 1, order(CommandKind::TransportLoadUnits, vec![tanks[1]], tanks[2]));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some((CommandKind::TransportLoadUnits, CommandTarget::Entity(t1))), "a tank boards the T1 transport");
    assert_eq!(current(&engine, scout), None, "an aircraft doesn't");
    assert_eq!(current(&engine, acu), None, "nor a commander");
    assert_eq!(current(&engine, tanks[1]), None, "a tank carries nothing");
    send(&engine, tick_now(&engine) + 1, 0, order(CommandKind::TransportLoadUnits, vec![acu], t2));
    send(&engine, tick_now(&engine) + 1, 1, order(CommandKind::TransportReverseLoadUnits, vec![t1], scout));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, acu), Some((CommandKind::TransportLoadUnits, CommandTarget::Entity(t2))), "the commander boards the T2 transport");
    // (It keeps the load order it joined to fetch the tank, nothing more.)
    assert_eq!(current(&engine, t1), Some((CommandKind::TransportLoadUnits, CommandTarget::Entity(t1))), "the transport comes for the tank");
    assert_eq!(engine.sim_lua().app_data_ref::<Commands>().unwrap().queue_len(t1), 1, "the transport won't pick up an aircraft");
    // A ferry route: only for a transport (0x102ca420 case 17).
    engine.sim_lua().load(format!("IssueClearCommands({{ GetEntityById({t1}) }})")).exec().unwrap();
    engine.sim_lua().load(format!("IssueFerry({{ GetEntityById({}), GetEntityById({}) }}, {{ 380, 0, 560 }})", tanks[3], t1)).exec().unwrap();
    assert_eq!(current(&engine, tanks[3]), None, "a tank takes no ferry route");
    assert_eq!(current(&engine, t1).map(|c| c.0), Some(CommandKind::Ferry), "the transport does");
}

/// moho's per-unit order check (MohoEngine.dll 0x102ca420) also refuses a
/// guard of a unit that guards the unit, and the check runs for script
/// orders too (`IssueGuard` goes through `UNIT_IssueCommand`): a refused
/// unit keeps its orders.
#[test]
fn a_guard_of_a_guard_or_of_itself_is_refused() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let (a, b) = (tanks[0], tanks[1]);
    let guard = |units: Vec<u32>, target: u32| PlayerCommand { kind: CommandKind::Guard, units, target: CommandTarget::Entity(target), queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    // b moves off; a guards b.
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &[b], 420.0, 640.0));
    send(&engine, tick_now(&engine) + 1, 1, guard(vec![a], b));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    assert_eq!(current(&engine, a), Some((CommandKind::Guard, CommandTarget::Entity(b))));
    // b told to guard a, which guards it: refused, b keeps moving.
    send(&engine, tick_now(&engine) + 1, 0, guard(vec![b], a));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, b), Some((CommandKind::Move, ground(420.0, 640.0))), "b keeps its move");
    // The same from a script, and a script guard of the unit itself.
    let lua = engine.sim_lua();
    lua.load(format!("local a, b = GetUnitById('{a}'), GetUnitById('{b}') IssueGuard({{ b }}, a) IssueGuard({{ b }}, b) IssueRepair({{ b }}, b)")).exec().unwrap();
    assert_eq!(lua.app_data_ref::<Commands>().unwrap().queue(b).count(), 1, "nothing queued behind b's move");
}

/// Engineers assisting a commander help with what it assists: the
/// ACU assists an extractor's upgrade, and the engineers guarding the ACU
/// work on the upgrade too.
#[test]
fn engineers_assisting_the_acu_help_what_it_assists() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local mex = CreateUnitHPR('ueb1103', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', 446, GetTerrainHeight(446, 640), 640, 0, 0, 0)
            local e1 = CreateUnitHPR('uel0105', 'ARMY_1', 452, GetTerrainHeight(452, 636), 636, 0, 0, 0)
            local e2 = CreateUnitHPR('uel0105', 'ARMY_1', 452, GetTerrainHeight(452, 644), 644, 0, 0, 0)
            IssueUpgrade({ mex }, 'ueb1202')
            return { tonumber(mex:GetEntityId()), tonumber(acu:GetEntityId()), tonumber(e1:GetEntityId()), tonumber(e2:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (mex, acu, engineers) = (ids[0], ids[1], &ids[2..]);
    let guard = |units: Vec<u32>, target: u32| PlayerCommand { kind: CommandKind::Guard, units, target: CommandTarget::Entity(target), queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    // The engineers assist the ACU first, then the ACU assists the upgrade.
    send(&engine, tick_now(&engine) + 1, 0, guard(engineers.to_vec(), acu));
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    send(&engine, tick_now(&engine) + 1, 0, guard(vec![acu], mex));
    let focus = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref()?.focus);
    let upgrade = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "ueb1202").map(|x| x.id);
    for _ in 0..200 {
        engine.tick().unwrap();
        if engineers.iter().all(|&e| focus(&engine, e).is_some() && focus(&engine, e) == upgrade(&engine)) {
            break;
        }
    }
    let up = upgrade(&engine).expect("upgrading");
    assert_eq!(focus(&engine, acu), Some(up), "the ACU assists the upgrade");
    for &e in engineers {
        assert_eq!(focus(&engine, e), Some(up), "engineer {e} helps the upgrade through the ACU");
    }
}

/// Engineers assisting the ACU walk over and reclaim what it reclaims,
/// carry on when it's told to stop, then go back to assisting it.
#[test]
fn engineers_assisting_the_acu_help_it_reclaim() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            ArmyBrains[1]:__engine_SetStorage('MASS', 50000)
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', 446, GetTerrainHeight(446, 640), 640, 0, 0, 0)
            local e1 = CreateUnitHPR('uel0105', 'ARMY_1', 470, GetTerrainHeight(470, 636), 636, 0, 0, 0)
            local e2 = CreateUnitHPR('uel0105', 'ARMY_1', 470, GetTerrainHeight(470, 644), 644, 0, 0, 0)
            local rock = CreateProp({ 440, GetTerrainHeight(440, 640), 640 }, '/env/evergreen/props/rocks/fieldstone01_prop.bp')
            rock:SetMaxReclaimValues(1, 4000, 0)
            local id = function(x) return tonumber(x:GetEntityId()) end
            return { id(rock), id(acu), id(e1), id(e2) }
            "#,
        )
        .eval()
        .unwrap();
    let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let (rock, acu, engineers) = (ids[0], ids[1], &ids[2..]);
    send(&engine, tick_now(&engine) + 1, 0, guard_order(engineers.to_vec(), acu, false));
    send(&engine, tick_now(&engine) + 2, 1, PlayerCommand { kind: CommandKind::Reclaim, ..guard_order(vec![acu], rock, false) });
    let reclaims = |e: &engine::Engine, id: u32| {
        let state = engine::sim::unit_state::UnitStates::index("Reclaiming").unwrap();
        e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref()).is_some_and(|u| u.states.contains(state) && u.focus == Some(rock))
    };
    let left = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(rock).filter(|x| !x.destroyed).map(|x| x.fraction_complete.to_num::<f64>());
    let mut alone = None;
    for _ in 0..200 {
        let before = left(&engine);
        engine.tick().unwrap();
        if alone.is_none() && reclaims(&engine, acu) && before < Some(1.0) {
            alone = Some(before.unwrap() - left(&engine).unwrap());
        }
        if engineers.iter().all(|&e| reclaims(&engine, e)) {
            break;
        }
    }
    assert!(engineers.iter().all(|&e| reclaims(&engine, e)), "both engineers reclaim the rock too");
    let before = left(&engine).expect("some rock left");
    engine.tick().unwrap();
    let together = before - left(&engine).expect("some rock left");
    assert!(together > alone.unwrap() * 1.5, "faster together: {together} a tick, the ACU alone {alone:?}");
    // The ACU walks off: they finish the rock, then follow it.
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::Move, target: ground(470.0, 640.0), ..move_to(1, &[acu], 0.0, 0.0) });
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    assert!(!reclaims(&engine, acu) && engineers.iter().all(|&e| reclaims(&engine, e)), "they carry on without it");
    for _ in 0..1500 {
        engine.tick().unwrap();
        if left(&engine).is_none() {
            break;
        }
    }
    assert_eq!(left(&engine), None, "the rock is used up");
    for _ in 0..100 {
        engine.tick().unwrap();
    }
    for &e in engineers {
        assert_eq!(engine.sim_lua().app_data_ref::<Commands>().unwrap().current(e).map(|c| c.kind), Some(CommandKind::Guard), "still assisting");
        let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
        let (a, b) = (w.get(e).unwrap().position(), w.get(acu).unwrap().position());
        let d = ((a.x - b.x).to_num::<f64>()).hypot((a.z - b.z).to_num::<f64>());
        assert!(d < 12.0, "back by the ACU: {d}");
    }
}

/// Upgrades queued from the construction panel: a T1 extractor
/// upgrading to T2 is clicked for T3, and FAF's panel sends the chain T2,
/// T3 queued behind the upgrade in progress. The T2 extractor carries on
/// to T3.
#[test]
fn queued_upgrades_carry_on_to_the_next_tier() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let mex: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local mex = CreateUnitHPR('ueb1103', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            return tonumber(mex:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let upgrade = |bp: &str| PlayerCommand { kind: CommandKind::Upgrade, units: vec![mex], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some(bp.into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, upgrade("ueb1202"));
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    send(&engine, tick_now(&engine) + 1, 0, upgrade("ueb1202"));
    send(&engine, tick_now(&engine) + 1, 1, upgrade("ueb1302"));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let queue: Vec<String> = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(mex).filter_map(|c| c.blueprint.clone()).collect();
    assert_eq!(queue, ["ueb1202", "ueb1302"], "T3 queued behind the upgrade in progress, T2 not twice");
    // The upgrade's structure is `BeingUpgraded` until it is finished (the
    // interface won't select it meanwhile).
    let being_upgraded = |e: &engine::Engine, bp: &str| -> Vec<bool> {
        let state = rts_core_engine::engine::sim::unit_state::UnitStates::index("BeingUpgraded").unwrap();
        e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp).map(|x| x.unit.as_deref().unwrap().states.contains(state)).collect()
    };
    assert_eq!(being_upgraded(&engine, "ueb1202"), [true], "the T2 shell");
    assert_eq!(being_upgraded(&engine, "ueb1103"), [false], "the old extractor");
    let finished = |e: &engine::Engine, bp: &str| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..6000 {
        engine.tick().unwrap();
        if finished(&engine, "ueb1302") == 1 {
            break;
        }
    }
    assert_eq!((finished(&engine, "ueb1103"), finished(&engine, "ueb1202"), finished(&engine, "ueb1302")), (0, 0, 1), "upgraded through to T3");
    assert_eq!(being_upgraded(&engine, "ueb1302"), [false], "finished");
}

/// A structure still going up takes the orders FAF lets it (`CQUEMOV`, its
/// exe patch): an extractor's upgrade, a tower's target. They wait until it
/// is finished. One without the category (a power generator) takes none.
#[test]
fn a_structure_being_built_queues_its_upgrade() {
    let Some((mut engine, _tanks, enemy)) = setup() else { return };
    engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            for i, bp in { 'ueb1103', 'ueb2101', 'ueb1101' } do
                local x, z = 384 + i * 10, 610
                if bp == 'ueb1103' then
                    local best
                    for _, m in import('/lua/sim/scenarioutilities.lua').GetMarkers() do
                        local d = m.type == 'Mass' and VDist2(m.position[1], m.position[3], 440, 640)
                        if d and (not best or d < best) then
                            best, x, z = d, m.position[1], m.position[3]
                        end
                    end
                end
                local eng = CreateUnitHPR('uel0105', 'ARMY_1', x, GetTerrainHeight(x, z + 6), z + 6, 0, 0, 0)
                IssueBuildMobile({ eng }, Vector(x, GetTerrainHeight(x, z), z), bp, {})
            end
            "#,
        )
        .exec()
        .unwrap();
    let one = rts_core_engine::engine::sim::math::Fx::ONE;
    let find = |e: &engine::Engine, bp: &str| -> Option<(u32, bool)> { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == bp).map(|x| (x.id, x.fraction_complete >= one)) };
    let order = |unit: u32, kind, target, bp: Option<&str>| PlayerCommand { kind, target, queue: true, blueprint: bp.map(Into::into), count: 1, ..move_to(1, &[unit], 0.0, 0.0) };
    let kinds = |e: &engine::Engine, id: u32| -> Vec<CommandKind> { e.sim_lua().app_data_ref::<Commands>().unwrap().queue(id).map(|c| c.kind).collect() };
    // Each ordered as soon as it is started.
    let mut taken: Vec<(&str, Vec<CommandKind>)> = Vec::new();
    for _ in 0..400 {
        engine.tick().unwrap();
        for bp in ["ueb1103", "ueb2101", "ueb1101"] {
            let Some((id, finished)) = find(&engine, bp).filter(|_| taken.iter().all(|t| t.0 != bp)) else { continue };
            let command = match bp {
                "ueb1103" => order(id, CommandKind::Upgrade, CommandTarget::None, Some("ueb1202")),
                _ => order(id, CommandKind::Attack, CommandTarget::Entity(enemy), None),
            };
            let t = tick_now(&engine) + 1;
            send(&engine, t, 0, command);
            engine.tick().unwrap();
            engine.tick().unwrap();
            assert!(!finished && find(&engine, bp).is_some_and(|(_, finished)| !finished), "{bp} still going up");
            taken.push((bp, kinds(&engine, id)));
        }
        if taken.len() == 3 {
            break;
        }
    }
    taken.sort_by_key(|t| t.0);
    assert_eq!(taken, [("ueb1101", vec![]), ("ueb1103", vec![CommandKind::Upgrade]), ("ueb2101", vec![CommandKind::Attack])], "ueb1101 has no CQUEMOV");
    let mut started_early = false;
    for _ in 0..4000 {
        engine.tick().unwrap();
        started_early |= find(&engine, "ueb1202").is_some() && find(&engine, "ueb1103").is_some_and(|(_, finished)| !finished);
        if find(&engine, "ueb1202").is_some_and(|(_, finished)| finished) {
            break;
        }
    }
    assert!(!started_early, "the upgrade waits for the extractor");
    assert!(find(&engine, "ueb1202").is_some_and(|(_, finished)| finished) && find(&engine, "ueb1103").is_none(), "then it upgrades");
}

/// Next-tier units queued on an upgrading factory: a T1 land factory
/// upgrading to T2 is given a T2 tank; the T2 factory builds it.
#[test]
fn units_queued_behind_a_factory_upgrade_are_built_by_the_new_factory() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local fac = CreateUnitHPR('ueb0101', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            return tonumber(fac:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let order = |kind, bp: &str| PlayerCommand { kind, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some(bp.into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, order(CommandKind::Upgrade, "ueb0201"));
    send(&engine, tick_now(&engine) + 1, 1, order(CommandKind::BuildFactory, "uel0202"));
    let finished = |e: &engine::Engine, bp: &str| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..8000 {
        engine.tick().unwrap();
        if finished(&engine, "uel0202") == 1 {
            break;
        }
    }
    assert_eq!((finished(&engine, "ueb0101"), finished(&engine, "ueb0201"), finished(&engine, "uel0202")), (0, 1, 1), "upgraded, then the T2 factory built the tank");
}

/// An upgraded factory keeps its rally orders: the new factory takes
/// the old one's factory command queue (the same, shared commands, as
/// moho's `NotifyUpgrade`), so its `GetRallyPoint`, its queue for the
/// interface (`GetCommandQueue`) and the units it then builds follow them,
/// and a unit built before the upgrade keeps patrolling.
#[test]
fn upgraded_factory_keeps_its_rally_orders() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let fac: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            return tonumber(CreateUnitHPR('ueb0101', 'ARMY_1', 380, GetTerrainHeight(380, 640), 640, 0, 0, 0):GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let t = tick_now(&engine) + 1;
    let order = |kind, bp: &str| PlayerCommand { kind, units: vec![fac], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some(bp.into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    let patrol = |x: f64, z: f64| PlayerCommand { kind: CommandKind::Patrol, queue: true, ..move_to(1, &[fac], x, z) };
    send(&engine, t, 0, move_to(1, &[fac], 410.0, 640.0));
    send(&engine, t, 1, patrol(430.0, 640.0));
    send(&engine, t, 2, patrol(430.0, 670.0));
    send(&engine, t, 3, order(CommandKind::BuildFactory, "uel0201"));
    send(&engine, t, 4, order(CommandKind::Upgrade, "ueb0201"));
    send(&engine, t, 5, order(CommandKind::BuildFactory, "uel0202"));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let rally_ids = |e: &engine::Engine, unit: u32| -> Vec<u32> { e.sim_lua().app_data_ref::<Commands>().unwrap().factory_queue(unit).map(|c| c.id).collect() };
    let ids = rally_ids(&engine, fac);
    assert_eq!(ids.len(), 3);
    // (Made after the factory: `setup`'s own tanks are older.)
    let built = |e: &engine::Engine, bp: &str| -> Option<u32> { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.id >= fac && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).map(|x| x.id) };
    let mut t2_factory = None;
    for _ in 0..8000 {
        engine.tick().unwrap();
        if built(&engine, "ueb0101").is_none() {
            t2_factory = built(&engine, "ueb0201");
            if t2_factory.is_some() {
                break;
            }
        }
    }
    let t2_factory = t2_factory.expect("upgraded");
    let t1_tank = built(&engine, "uel0201").expect("the tank built before the upgrade");
    assert_eq!(rally_ids(&engine, t2_factory), ids, "the upgraded factory has the same rally orders");
    let rally: Vec<f64> = engine.sim_lua().load("local p = GetEntityById(...):GetRallyPoint() return p and { p[1], p[3] } or {}").call(t2_factory).unwrap();
    assert_eq!(rally, vec![410.0, 640.0]);
    {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        let tank_queue: Vec<(u32, CommandKind)> = c.queue(t1_tank).map(|x| (x.id, x.kind)).collect();
        assert!(tank_queue.iter().any(|&(id, kind)| ids.contains(&id) && kind == CommandKind::Patrol), "the earlier tank still patrols on the shared orders: {tank_queue:?} vs {ids:?}");
    }
    // Its queue for the interface (a FACTORY's `GetCommandQueue`).
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    {
        let mut r = request.lock().unwrap();
        r.view = engine::snapshot::View::Army(1);
        r.selection = vec![t2_factory];
    }
    let mut detail = None;
    for _ in 0..3 {
        engine.tick().unwrap();
        while let Ok(mut s) = rx.try_recv() {
            drop(s.ticket.take());
            if let Some(d) = s.debug.units.iter().find(|d| d.id == t2_factory) {
                detail = Some(d.factory_commands.iter().map(|c| c.0).collect::<Vec<_>>());
            }
        }
    }
    assert_eq!(detail, Some(vec![CommandKind::Move as u8, CommandKind::Patrol as u8, CommandKind::Patrol as u8]));
    // The T2 tank it builds next takes them.
    let mut t2_tank = None;
    for _ in 0..4000 {
        engine.tick().unwrap();
        t2_tank = built(&engine, "uel0202");
        if t2_tank.is_some() {
            break;
        }
    }
    let t2_tank = t2_tank.expect("the T2 tank");
    engine.tick().unwrap();
    let queued: Vec<u32> = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(t2_tank).map(|c| c.id).collect();
    assert!(queued.ends_with(&ids), "the new tank follows the rally orders: {queued:?} vs {ids:?}");
}

/// Engineers sharing a build keep no progress once it's done: the
/// first to finish the structure stops the others, whose progress bars
/// (`GetWorkProgress`) must go with it.
#[test]
fn shared_build_leaves_no_progress_behind() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local ids = {}
            for i = 0, 2 do
                local z = 616 + i * 4
                table.insert(ids, tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 420, GetTerrainHeight(420, z), z, 0, 0, 0):GetEntityId()))
            end
            return ids
            "#,
        )
        .eval()
        .unwrap();
    let engineers: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
    let build = PlayerCommand { kind: CommandKind::BuildMobile, units: engineers.clone(), target: ground(426.5, 620.5), queue: false, formation: None, facing: None, blueprint: Some("ueb1101".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, build);
    let finished = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().any(|x| !x.destroyed && x.cold.blueprint_id == "ueb1101" && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE);
    let progress = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref().map(|u| u.work_progress.to_num::<f64>())).unwrap();
    let mut shared = false;
    for _ in 0..1200 {
        engine.tick().unwrap();
        shared |= engineers.iter().filter(|&&e| progress(&engine, e) > 0.0).count() > 1;
        if finished(&engine) {
            break;
        }
    }
    assert!(finished(&engine), "built");
    assert!(shared, "more than one engineer worked on it");
    engine.tick().unwrap();
    for &e in &engineers {
        assert_eq!(progress(&engine, e), 0.0, "engineer {e} keeps no progress");
    }
}

/// An engineer assisting (Repair) a structure another engineer is building
/// shows the structure's progress as its own: moho's build task
/// helper writes the target's fraction complete into every helper's work
/// lane, not only the builder's.
#[test]
fn assisting_engineer_shows_the_targets_progress() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local ids = {}
            for i = 0, 1 do
                local z = 616 + i * 4
                table.insert(ids, tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 420, GetTerrainHeight(420, z), z, 0, 0, 0):GetEntityId()))
            end
            return ids
            "#,
        )
        .eval()
        .unwrap();
    let (builder, helper): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    let build = PlayerCommand { kind: CommandKind::BuildMobile, units: vec![builder], target: ground(426.5, 620.5), queue: false, formation: None, facing: None, blueprint: Some("ueb1101".into()), count: 1, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, build);
    let structure = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "ueb1101").map(|x| (x.id, x.fraction_complete.to_num::<f64>()));
    let progress = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref().map(|u| u.work_progress.to_num::<f64>())).unwrap();
    let mut target = None;
    for _ in 0..600 {
        engine.tick().unwrap();
        if let Some((id, _)) = structure(&engine).filter(|s| s.1 > 0.0) {
            target = Some(id);
            break;
        }
    }
    let target = target.expect("construction started");
    let repair = PlayerCommand { kind: CommandKind::Repair, units: vec![helper], target: CommandTarget::Entity(target), queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 1, repair);
    let mut tracked = 0;
    for _ in 0..1200 {
        engine.tick().unwrap();
        let Some((_, fraction)) = structure(&engine) else { break };
        if fraction >= 1.0 {
            break;
        }
        let helping = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(helper).and_then(|x| x.unit.as_deref().map(|u| u.focus)).flatten() == Some(target);
        if helping {
            let p = progress(&engine, helper);
            assert!(p > 0.0 && (p - fraction).abs() < 0.05, "helper's progress {p} tracks the structure's {fraction}");
            tracked += 1;
        }
    }
    assert!(tracked > 5, "the helper assisted for a while ({tracked} ticks)");
    engine.tick().unwrap();
    assert_eq!(progress(&engine, helper), 0.0, "the helper keeps no progress once it is built");
}

/// An engineer assisting a missile silo while it builds a missile helps
/// build it and shows the silo's progress as its own (moho's build
/// task helper copies the silo's work progress for a silo assist).
#[test]
fn engineer_assisting_a_silo_shows_the_missiles_progress() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local silo = CreateUnitHPR('ueb2108', 'ARMY_1', 426, GetTerrainHeight(426, 620), 620, 0, 0, 0)
            local alone = CreateUnitHPR('ueb2108', 'ARMY_1', 446, GetTerrainHeight(446, 640), 640, 0, 0, 0)
            local eng = CreateUnitHPR('uel0105', 'ARMY_1', 421, GetTerrainHeight(421, 620), 620, 0, 0, 0)
            IssueSiloBuildTactical({silo, alone}, 1)
            IssueGuard({eng}, silo)
            return { tonumber(silo:GetEntityId()), tonumber(alone:GetEntityId()), tonumber(eng:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (silo, alone, eng): (u32, u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap(), ids.raw_get(3).unwrap());
    let unit = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref().map(|u| (u.work_progress.to_num::<f64>(), u.tactical_ammo, u.focus))).unwrap();
    let mut tracked = 0;
    for _ in 0..1200 {
        engine.tick().unwrap();
        let (silo_progress, ammo, _) = unit(&engine, silo);
        if ammo > 0 {
            break;
        }
        let (progress, _, focus) = unit(&engine, eng);
        if focus == Some(silo) && silo_progress > 0.0 {
            assert_eq!(progress, silo_progress, "the engineer shows the silo's progress");
            tracked += 1;
        }
    }
    assert_eq!(unit(&engine, silo).1, 1, "the missile was built");
    assert!(tracked > 5, "the engineer assisted for a while ({tracked} ticks)");
    assert_eq!(unit(&engine, alone).1, 0, "the engineer's help built it sooner than a silo alone");
    engine.tick().unwrap();
    assert_eq!(unit(&engine, eng).0, 0.0, "the engineer keeps no progress once the missile is built");
}

/// A tactical launcher building a missile shows the missile's drain as its
/// economy and one missile in progress in its details (`GetEconData`,
/// `GetMissileInfo`: `probe_ui_units` A reads 120 energy, 8.33 mass a
/// second and `tacticalSiloBuildCount` 1).
#[test]
fn a_silo_building_a_missile_shows_its_drain() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let silo: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local silo = CreateUnitHPR('ueb2108', 'ARMY_1', 426, GetTerrainHeight(426, 620), 620, 0, 0, 0)
            IssueSiloBuildTactical({silo}, 1)
            return tonumber(silo:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    {
        let mut r = request.lock().unwrap();
        r.view = engine::snapshot::View::Army(1);
        r.selection = vec![silo];
    }
    let mut last = None;
    for _ in 0..20 {
        engine.tick().unwrap();
        while let Ok(mut s) = rx.try_recv() {
            drop(s.ticket.take());
            if let Some(d) = s.debug.units.iter().find(|d| d.id == silo) {
                last = Some((d.clone(), s.debug.econ.iter().find(|&&(id, _)| id == silo).map_or([0.0; 6], |&(_, e)| e)));
            }
        }
    }
    let (d, econ) = last.expect("its details");
    assert_eq!(d.missiles[3], 1.0, "one tactical missile in progress");
    assert!((econ[4] - 8.33).abs() < 0.01 && (econ[5] - 120.0).abs() < 0.01, "the missile's drain: {:?}", econ);
    assert_eq!(econ[0], econ[4], "fully served");
}

/// A player can queue a build behind a commander's upgrade that the upgrade
/// will allow (FAF's construction panel offers it: `ModifyBuildablesForACU`);
/// it's built once the upgrade is done. What the blueprint can never build
/// is refused, as is the same order from a script (`probe_acuassist`).
#[test]
fn a_build_the_upgrade_will_allow_queues_behind_it() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: Vec<u32> = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local acu = CreateUnitHPR('uel0001', 'ARMY_1', 426, GetTerrainHeight(426, 620), 620, 0, 0, 0)
            local eng = CreateUnitHPR('uel0105', 'ARMY_1', 440, GetTerrainHeight(440, 620), 620, 0, 0, 0)
            rawset(_G, 'acu', acu)
            IssueScript({ acu }, { TaskName = 'EnhanceTask', Enhancement = 'AdvancedEngineering' })
            return { tonumber(acu:GetEntityId()), tonumber(eng:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (acu, eng) = (ids[0], ids[1]);
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    // Scripts are refused, upgrading or not.
    engine.sim_lua().load("IssueBuildMobile({ acu }, { 427, GetTerrainHeight(427, 606), 606 }, 'ueb1201', {})").exec().unwrap();
    let queued = |engine: &engine::Engine, id: u32| engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(id).map(|c| c.kind).collect::<Vec<_>>();
    assert_eq!(queued(&engine, acu), vec![CommandKind::Script], "a script's order is refused");
    let build = |units: Vec<u32>| PlayerCommand { kind: CommandKind::BuildMobile, units, queue: true, blueprint: Some("ueb1201".into()), ..move_to(1, &[], 427.0, 606.0) };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, build(vec![acu]));
    send(&engine, t, 1, build(vec![eng]));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(queued(&engine, acu), vec![CommandKind::Script, CommandKind::BuildMobile], "the player's waits behind the upgrade");
    assert_eq!(queued(&engine, eng), Vec::<CommandKind>::new(), "a T1 engineer never builds it");
    let built = |engine: &engine::Engine| engine.sim_lua().load("return table.getn(ArmyBrains[1]:GetListOfUnits(categories.ueb1201, false)) > 0").eval::<bool>().unwrap();
    for _ in 0..3000 {
        if built(&engine) {
            break;
        }
        engine.tick().unwrap();
    }
    assert!(engine.sim_lua().load("return acu:HasEnhancement('AdvancedEngineering')").eval::<bool>().unwrap(), "upgraded");
    assert!(built(&engine), "then it builds the T2 generator");
}

/// What an own unit works on, and that it's paused, reach the interface
/// selected or not (`GetFocus`, `GetIsPaused`); an enemy's don't.
#[test]
fn unselected_own_units_carry_their_job() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: Vec<u32> = engine
        .sim_lua()
        .load(
            r#"
            local ids = {}
            for army, x in { ARMY_1 = 426, ARMY_2 = 466 } do
                local u = CreateUnitHPR('ueb0101', army, x, GetTerrainHeight(x, 620), 620, 0, 0, 0)
                IssueUpgrade({ u }, 'ueb0201')
                u:SetPaused(true)
                ids[army == 'ARMY_1' and 1 or 2] = tonumber(u:GetEntityId())
            end
            return ids
            "#,
        )
        .eval()
        .unwrap();
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    request.lock().unwrap().view = engine::snapshot::View::Army(1);
    let mut last = None;
    for _ in 0..10 {
        engine.tick().unwrap();
        while let Ok(mut s) = rx.try_recv() {
            drop(s.ticket.take());
            last = Some(s.debug.jobs.clone());
        }
    }
    let jobs = last.expect("a snapshot");
    let (_, focus, paused) = *jobs.iter().find(|j| j.0 == ids[0]).expect("the upgrading factory");
    assert!(focus.is_some() && paused, "{jobs:?}");
    assert!(!jobs.iter().any(|j| j.0 == ids[1]), "an enemy's isn't sent");
}

/// The hovered unit's details reach the interface unselected (FAF's hover
/// panel: veterancy, regeneration, fuel, the queue of the factory it
/// assists); of an enemy only its stats and fuel, not its orders.
#[test]
fn the_hovered_unit_carries_its_details() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: Vec<u32> = engine
        .sim_lua()
        .load(
            r#"
            local function make(bp, army, x) return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, 620), 620, 0, 0, 0) end
            local main, helper = make('ueb0101', 'ARMY_1', 426), make('ueb0101', 'ARMY_1', 440)
            local enemy, other = make('uel0105', 'ARMY_2', 466), make('uel0201', 'ARMY_2', 470)
            IssueBuildFactory({ main }, 'uel0201', 3)
            IssueFactoryAssist({ helper }, main)
            IssueGuard({ enemy }, other)
            for _, u in { main, helper, enemy } do u:UpdateStat('VetExperience', 12.75) end
            return { tonumber(main:GetEntityId()), tonumber(helper:GetEntityId()), tonumber(enemy:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (main, helper, enemy) = (ids[0], ids[1], ids[2]);
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    request.lock().unwrap().view = engine::snapshot::View::Army(1);
    let mut hover = |unit: Option<u32>| {
        request.lock().unwrap().hovered = unit;
        let mut last = None;
        for _ in 0..5 {
            engine.tick().unwrap();
            while let Ok(mut s) = rx.try_recv() {
                drop(s.ticket.take());
                last = Some(s.debug.units.clone());
            }
        }
        last.expect("a snapshot")
    };
    assert!(hover(None).is_empty(), "nothing hovered or selected");
    let units = hover(Some(helper));
    assert_eq!(units.iter().map(|u| u.id).collect::<Vec<_>>(), vec![helper, main], "with the factory it assists");
    assert_eq!(units[0].guarding, Some(main));
    assert!(units[0].stats.iter().any(|(k, v)| k == "VetExperience" && *v == 12.0), "{:?}", units[0].stats);
    assert!(!units[1].commands.is_empty(), "the main factory's queue");
    let units = hover(Some(enemy));
    assert_eq!(units.iter().map(|u| u.id).collect::<Vec<_>>(), vec![enemy], "not what an enemy assists");
    assert_eq!(units[0].guarding, None);
    assert!(units[0].stats.iter().any(|(k, _)| k == "VetExperience"));
}

/// Every own unit's economy reaches the interface, selected or not
/// (`GetEconData`: FAF's assist-to-upgrade reads an unselected T2 mass
/// extractor's production to see its adjacency, #254); an enemy's doesn't.
#[test]
fn unselected_own_units_carry_their_economy() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let (own, enemy): (u32, u32) = engine
        .sim_lua()
        .load(
            r#"
            local a = CreateUnitHPR('ueb1101', 'ARMY_1', 426, GetTerrainHeight(426, 620), 620, 0, 0, 0)
            local b = CreateUnitHPR('ueb1101', 'ARMY_2', 446, GetTerrainHeight(446, 620), 620, 0, 0, 0)
            return tonumber(a:GetEntityId()), tonumber(b:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    request.lock().unwrap().view = engine::snapshot::View::Army(1);
    let mut last = None;
    for _ in 0..5 {
        engine.tick().unwrap();
        while let Ok(mut s) = rx.try_recv() {
            drop(s.ticket.take());
            last = Some(s.debug.econ.clone());
        }
    }
    let econ = last.expect("a snapshot");
    assert!(econ.windows(2).all(|w| w[0].0 < w[1].0), "in id order");
    let mine = econ.iter().find(|&&(id, _)| id == own).map(|&(_, e)| e).expect("the unselected generator's economy");
    assert!(mine[3] > 0.0, "it produces energy: {mine:?}");
    assert!(!econ.iter().any(|&(id, _)| id == enemy), "an enemy's economy isn't sent");
}

/// A Kennel's drone assists and repairs by itself: it repairs a
/// damaged structure in the Kennel's radius, then flies home and goes idle.
#[test]
fn kennel_drone_repairs_what_is_near_and_comes_home() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local kennel = CreateUnitHPR('xeb0104', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            local hurt = CreateUnitHPR('ueb1101', 'ARMY_1', 448, GetTerrainHeight(448, 640), 640, 0, 0, 0)
            hurt:AdjustHealth(nil, -400)
            return { tonumber(kennel:GetEntityId()), tonumber(hurt:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (kennel, hurt): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    let drone = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().find(|x| !x.destroyed && x.cold.blueprint_id == "xea3204").map(|x| x.id);
    let health = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).map(|x| (x.health, x.max_health)).unwrap();
    let mut repaired_by_drone = false;
    for _ in 0..600 {
        engine.tick().unwrap();
        let (h, max) = health(&engine, hurt);
        repaired_by_drone |= h >= max && drone(&engine).is_some();
        let home = drone(&engine).is_some_and(|d| {
            let (dp, kp) = (position(&engine, d), position(&engine, kennel));
            engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(d) && (dp.0 - kp.0).hypot(dp.1 - kp.1) < 2.0
        });
        if repaired_by_drone && home {
            break;
        }
    }
    let (h, max) = health(&engine, hurt);
    assert!(h >= max, "the drone repaired it: {h:?} / {max:?}");
    let d = drone(&engine).expect("the Kennel made its drone");
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(d), "then went idle");
    let (dp, kp) = (position(&engine, d), position(&engine, kennel));
    assert!((dp.0 - kp.0).hypot(dp.1 - kp.1) < 2.0, "back over the Kennel: {dp:?} vs {kp:?}");
}

/// A player's load order brings the transport: it drops the move it was on
/// (the order isn't queued), flies to the tanks, they board together, and a
/// player's unload order then sets them down at the point. Queued (Shift),
/// the load waits behind what the transport was doing.
#[test]
fn load_order_brings_the_transport() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let transport: u32 = engine
        .sim_lua()
        .load("return tonumber(CreateUnitHPR('uea0107', 'ARMY_1', 440, GetTerrainHeight(440, 560) + 8, 560, 0, 0, 0):GetEntityId())")
        .eval()
        .expect("transport");
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    let queue = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().queue(id).map(|c| c.kind).collect::<Vec<_>>();
    let aboard = |e: &engine::Engine| {
        let w = e.sim_lua().app_data_ref::<EntityWorld>().unwrap();
        tanks.iter().filter(|&&t| w.get(t).is_some_and(|x| x.attachment.is_some_and(|a| a.parent == transport))).count()
    };
    let load = |queue: bool| PlayerCommand { kind: CommandKind::TransportLoadUnits, units: tanks.clone(), target: CommandTarget::Entity(transport), queue, ..move_to(1, &[], 0.0, 0.0) };
    // Queued behind a move: the transport finishes the move first.
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &[transport], 470.0, 560.0));
    send(&engine, tick_now(&engine) + 1, 1, load(true));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(queue(&engine, transport), vec![CommandKind::Move, CommandKind::TransportLoadUnits], "a queued load waits its turn");
    // Not queued: it drops the move and comes.
    send(&engine, tick_now(&engine) + 1, 0, load(false));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, transport), Some((CommandKind::TransportLoadUnits, CommandTarget::Entity(transport))), "the load order replaces the move");
    assert_eq!(queue(&engine, transport).len(), 1, "and is all it has");
    let start = position(&engine, tanks[0]);
    let mut first = None;
    for i in 0..300 {
        engine.tick().unwrap();
        if first.is_none() && aboard(&engine) > 0 {
            first = Some((i, aboard(&engine)));
        }
        if aboard(&engine) == tanks.len() {
            break;
        }
    }
    assert_eq!(aboard(&engine), tanks.len(), "every tank boarded");
    assert_eq!(first.map(|f| f.1), Some(tanks.len()), "all on the same tick");
    let at = position(&engine, tanks[0]);
    assert!((at.0 - start.0).hypot(at.1 - start.1) < 15.0, "the transport came to them: the tank moved {:?} -> {:?}", start, at);
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(transport), "the load order is done");
    // The player's unload order sets them down at the point.
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::TransportUnloadUnits, target: ground(470.0, 560.0), ..move_to(1, &[transport], 0.0, 0.0) });
    for _ in 0..300 {
        engine.tick().unwrap();
        if aboard(&engine) == 0 && engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(tanks[0]).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.layer == rts_core_engine::engine::sim::layer::Layer::Land) {
            break;
        }
    }
    assert_eq!(aboard(&engine), 0, "unloaded");
    let down = position(&engine, tanks[0]);
    assert!((down.0 - 470.0).hypot(down.1 - 560.0) < 6.0, "at the drop point: {down:?}");
}

/// A passenger ordered out of its transport (`DetachFromTransport`, as the
/// interface sends it) bails mid-flight: set down on the ground, detached,
/// its order done.
#[test]
fn detach_from_transport_bails_the_passenger_out() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let transport: u32 = engine
        .sim_lua()
        .load(format!(
            "DetachTransport = CreateUnitHPR('uea0107', 'ARMY_1', 400, 40, 600, 0, 0, 0) \
             DetachTank = GetUnitById('{t0}') \
             IssueTransportLoad({{ DetachTank }}, DetachTransport) \
             return tonumber(DetachTransport:GetEntityId())",
            t0 = tanks[0],
        ))
        .eval()
        .expect("transport");
    let attached = |e: &engine::Engine| {
        e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(tanks[0]).is_some_and(|x| x.attachment.is_some_and(|a| a.parent == transport))
    };
    for _ in 0..200 {
        engine.tick().unwrap();
        if attached(&engine) {
            break;
        }
    }
    assert!(attached(&engine), "the tank boarded first");
    // Fly off, then order the passenger out mid-flight.
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::Move, target: ground(460.0, 600.0), ..move_to(1, &[transport], 0.0, 0.0) });
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    let detach = PlayerCommand { kind: CommandKind::DetachFromTransport, target: CommandTarget::None, ..move_to(1, &[tanks[0]], 0.0, 0.0) };
    send(&engine, tick_now(&engine), 1, detach);
    for _ in 0..30 {
        engine.tick().unwrap();
    }
    assert!(!attached(&engine), "the tank left the transport");
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(tanks[0]), "its detach order is done");
    let (x, y, z) = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(tanks[0]).unwrap().position().to_f64();
    let _ = (x, z);
    assert!(y < 40.0, "set down from the air, not left hanging: y={y}");
}

/// Live cargo let go in flight with `DetachFrom(true)` (`skipBallistic`)
/// hears no transport callbacks, doesn't fall (it sinks at most 8, to no
/// lower than 0.25 above the ground) and stays in the `Air` layer, moving
/// or not; it isn't made immobile, so it takes a move order. The real
/// game's (`probe_cargodrop`): still `Air` 600 ticks on, and after moving.
#[test]
fn skip_ballistic_detach_leaves_live_cargo_hanging_in_the_air_layer() {
    use rts_core_engine::engine::sim::layer::Layer;
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::Move, target: ground(460.0, 600.0), ..move_to(1, &[transport], 0.0, 0.0) });
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    let tank = cargo[0];
    let heard: bool = engine
        .sim_lua()
        .load(format!(
            "local u = GetUnitById('{tank}') \
             SkipHeard = false \
             local f = u.OnDetachedFromTransport \
             u.OnDetachedFromTransport = function(self, a, b) SkipHeard = true return f(self, a, b) end \
             u:DetachFrom(true) \
             return SkipHeard or u:IsUnitState('Immobile')"
        ))
        .eval()
        .expect("detach");
    assert!(!heard, "no transport callbacks, not immobile");
    let state = |e: &engine::Engine| {
        let w = e.sim_lua().app_data_ref::<EntityWorld>().unwrap();
        let t = w.get(tank).unwrap();
        let p = t.position();
        let ground = e.sim_lua().app_data_ref::<rts_core_engine::engine::sim::terrain::Terrain>().unwrap().surface_at(p.x, p.z);
        (t.attachment.is_none(), (p.y - ground).to_num::<f64>(), t.unit.as_deref().unwrap().layer, p)
    };
    let (_, up0, _, at) = state(&engine);
    for _ in 0..30 {
        engine.tick().unwrap();
        let (free, up, layer, _) = state(&engine);
        assert!(free, "let go");
        assert!(up >= 0.2 && (up - up0).abs() < 1e-6, "held where it settled, not falling: {up} (first {up0})");
        assert_eq!(layer, Layer::Air);
    }
    send(&engine, tick_now(&engine) + 1, 0, move_to(1, &[tank], at.x.to_num::<f64>() + 15.0, at.z.to_num::<f64>()));
    for _ in 0..80 {
        engine.tick().unwrap();
    }
    let (_, _, layer, p) = state(&engine);
    assert!((p.x - at.x).to_num::<f64>() > 5.0, "it moved: {p:?} from {at:?}");
    assert_eq!(layer, Layer::Air, "still Air after moving");
}

/// Three of the tanks loaded into a T1 transport: (engine, transport,
/// the three tanks).
fn loaded_transport() -> Option<(engine::Engine, u32, Vec<u32>)> {
    let (mut engine, tanks, _) = setup()?;
    let cargo = tanks[..3].to_vec();
    let transport: u32 = engine
        .sim_lua()
        .load(format!(
            "local tr = CreateUnitHPR('uea0107', 'ARMY_1', 400, 40, 600, 0, 0, 0) \
             IssueTransportLoad({{ GetUnitById('{}'), GetUnitById('{}'), GetUnitById('{}') }}, tr) \
             return tonumber(tr:GetEntityId())",
            cargo[0], cargo[1], cargo[2],
        ))
        .eval()
        .expect("transport");
    for _ in 0..300 {
        engine.tick().unwrap();
        if cargo.iter().all(|&t| aboard_of(&engine, t) == Some(transport)) {
            break;
        }
    }
    assert!(cargo.iter().all(|&t| aboard_of(&engine, t) == Some(transport)), "all three boarded");
    Some((engine, transport, cargo))
}

fn aboard_of(engine: &engine::Engine, unit: u32) -> Option<u32> {
    engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(unit).and_then(|e| e.attachment.map(|a| a.parent))
}

/// Killed by the engine's own `Unit::Kill` (FAF's `KillCargo` out of the
/// way, as in the base game's Lua), a transport takes its cargo with it:
/// each let go (`OnTransportDetach`), then killed 10 times over, before the
/// transport's own `OnKilled` (`probe_trans_death`). Each unit's `SetDead`
/// comes before its death does anything else.
#[test]
fn a_killed_transport_takes_its_cargo_with_it() {
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    send(&engine, tick_now(&engine) + 1, 0, PlayerCommand { kind: CommandKind::Move, target: ground(460.0, 600.0), ..move_to(1, &[transport], 0.0, 0.0) });
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    let list = cargo.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", ");
    let heard: String = engine
        .sim_lua()
        .load(format!(
            "local tr = GetUnitById('{transport}') \
             local heard = {{}} \
             local function note(u, name, cb) \
                 local f = u[cb] \
                 u[cb] = function(self, a, b, c) table.insert(heard, name .. cb .. (cb == 'OnKilled' and c or '')) return f(self, a, b, c) end \
             end \
             note(tr, 'tr ', 'OnTransportDetach') note(tr, 'tr ', 'SetDead') note(tr, 'tr ', 'OnKilled') \
             for _, id in {{ {list} }} do note(GetUnitById(id), '', 'SetDead') note(GetUnitById(id), '', 'OnKilled') end \
             moho.entity_methods.Kill(tr) \
             return table.concat(heard, ', ')"
        ))
        .eval()
        .expect("kill");
    // (1 in 100 is let go alive, by the sim's own random numbers: none here.)
    let each = "tr OnTransportDetach, SetDead, OnKilled10, ";
    assert_eq!(heard, format!("tr SetDead, {}tr OnKilled0", each.repeat(3)));
    let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
    assert!(cargo.iter().all(|&c| w.get(c).is_none_or(|e| e.cold.killed && e.attachment.is_none())), "all dead, none still hanging on");
}

/// Two transports ordered to unload at one point set down apart, each on
/// free ground: the first at the point, the second one step of the search
/// (twice its footprint's longer side: 8) away (`probe_trans_drop`
/// `twoatonce`).
#[test]
fn a_transport_unloads_beside_a_spot_already_taken() {
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    let other: u32 = engine
        .sim_lua()
        .load(
            "local tr = CreateUnitHPR('uea0107', 'ARMY_1', 380, 40, 600, 0, 0, 0) \
             local tank = CreateUnitHPR('uel0201', 'ARMY_1', 380, 25, 600, 0, 0, 0) \
             tank:AttachBoneTo(0, tr, 'Left_Attachpoint_sml_01') \
             return tonumber(tr:GetEntityId())",
        )
        .eval()
        .expect("second transport");
    engine.tick().unwrap();
    let unload = PlayerCommand { kind: CommandKind::TransportUnloadUnits, target: ground(432.0, 592.0), ..move_to(1, &[transport, other], 0.0, 0.0) };
    send(&engine, tick_now(&engine) + 1, 0, unload);
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    let spot = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).unwrap().unit.as_deref().unwrap().drop_spot.as_deref().map(|s| (s.1.x.to_num::<f64>(), s.1.z.to_num::<f64>()));
    let (a, b) = (spot(&engine, transport).expect("a spot"), spot(&engine, other).expect("a spot"));
    assert_eq!(a, (432.0, 592.0), "the first has the point itself");
    assert_eq!((b.0 - a.0).abs().max((b.1 - a.1).abs()), 8.0, "the second one step off: {b:?}");
    run_unloads(&mut engine, transport);
    let at = position(&engine, cargo[0]);
    assert!((at.0 - 432.0).hypot(at.1 - 592.0) < 6.0, "at the point: {at:?}");
}

/// The Unload mode's click with cargo picked in FAF's construction panel
/// (`AddToSessionExtraSelectList`), as the interface sends it: one
/// unload-specific order for the transport and the picked cargo.
fn unload_specific(units: &[u32], x: f64, z: f64, queue: bool) -> PlayerCommand {
    PlayerCommand { kind: CommandKind::TransportUnloadSpecificUnits, target: ground(x, z), queue, ..move_to(1, units, 0.0, 0.0) }
}

/// Ticks until the transport is idle again (its orders, sent for the next
/// tick, done), then a little more for the cargo to land.
fn run_unloads(engine: &mut engine::Engine, transport: u32) {
    engine.tick().unwrap();
    engine.tick().unwrap();
    for _ in 0..600 {
        engine.tick().unwrap();
        if engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(transport) {
            break;
        }
    }
    for _ in 0..30 {
        engine.tick().unwrap();
    }
}

/// Issue #251: an unload with one of three cargo units picked lets off
/// only that one, at the point; it holds the order aboard until then, and
/// the rest stay aboard.
#[test]
fn unload_specific_lets_off_only_the_picked_cargo() {
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    send(&engine, tick_now(&engine) + 1, 0, unload_specific(&[transport, cargo[1]], 432.0, 592.0, false));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.id));
    let (tk, tid) = current(&engine, transport).expect("the transport has the order");
    assert_eq!(tk, CommandKind::TransportUnloadSpecificUnits);
    assert_eq!(current(&engine, cargo[1]), Some((tk, tid)), "the picked cargo shares it, aboard");
    run_unloads(&mut engine, transport);
    assert_eq!(aboard_of(&engine, cargo[1]), None, "the picked tank is off");
    let at = position(&engine, cargo[1]);
    assert!((at.0 - 432.0).hypot(at.1 - 592.0) < 6.0, "at the point: {at:?}");
    assert_eq!(aboard_of(&engine, cargo[0]), Some(transport), "the others stay aboard");
    assert_eq!(aboard_of(&engine, cargo[2]), Some(transport), "the others stay aboard");
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(cargo[1]), "its order is done once off");
}

/// None of the picked cargo still aboard (ordered out first): the
/// transport lets off everything left, as the real game does.
#[test]
fn unload_specific_with_no_picked_cargo_aboard_lets_off_the_rest() {
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    send(&engine, tick_now(&engine) + 1, 0, unload_specific(&[transport, cargo[1]], 432.0, 592.0, false));
    let detach = PlayerCommand { kind: CommandKind::DetachFromTransport, target: CommandTarget::None, ..move_to(1, &[cargo[1]], 0.0, 0.0) };
    send(&engine, tick_now(&engine) + 3, 0, detach);
    run_unloads(&mut engine, transport);
    for &t in &cargo {
        assert_eq!(aboard_of(&engine, t), None, "{t} is off");
    }
    let at = position(&engine, cargo[0]);
    assert!((at.0 - 432.0).hypot(at.1 - 592.0) < 8.0, "the rest at the point: {at:?}");
}

/// Two queued unloads, each picked its own unit: each lets off its own
/// at its own point; the third stays aboard.
#[test]
fn queued_unload_specifics_keep_their_own_picks() {
    let Some((mut engine, transport, cargo)) = loaded_transport() else { return };
    send(&engine, tick_now(&engine) + 1, 0, unload_specific(&[transport, cargo[0]], 432.0, 592.0, false));
    send(&engine, tick_now(&engine) + 1, 1, unload_specific(&[transport, cargo[1]], 400.0, 580.0, true));
    run_unloads(&mut engine, transport);
    let (a, b) = (position(&engine, cargo[0]), position(&engine, cargo[1]));
    assert_eq!((aboard_of(&engine, cargo[0]), aboard_of(&engine, cargo[1])), (None, None), "both picked are off");
    assert!((a.0 - 432.0).hypot(a.1 - 592.0) < 6.0, "first at the first point: {a:?}");
    assert!((b.0 - 400.0).hypot(b.1 - 580.0) < 6.0, "second at the second point: {b:?}");
    assert_eq!(aboard_of(&engine, cargo[2]), Some(transport), "the third stays aboard");
}

fn callback(func: &str, args: LuaData, units: &[u32]) -> PlayerCommand {
    PlayerCommand {
        kind: CommandKind::Stop,
        target: CommandTarget::None,
        formation: None,
        facing: None,
        callback: Some(SimCallback { func: func.into(), args, with_selection: !units.is_empty() }),
        ..move_to(1, units, 0.0, 0.0)
    }
}

/// `SimCallback` runs FAF's `DoCallback(Func, Args, units)` as its sender's
/// command source: the args arrive exactly, the units as sim units (nil
/// without a selection), and FAF's `SecureUnits` only lets a player touch
/// their own army's units (cheats off).
#[test]
fn sim_callbacks_run_as_their_command_source() {
    let Some((mut engine, tanks, enemy)) = setup() else { return };
    engine.sim_lua().set_app_data(rts_core_engine::engine::api::command_source::Cheats { enabled: false, cheaters: Vec::new() });
    engine
        .sim_lua()
        .load(
            r#"
            SeenCallbacks = {}
            local module = import('/lua/SimCallbacks.lua')
            RealDoCallback = module.DoCallback
            module.DoCallback = function(name, data, units)
                table.insert(SeenCallbacks, { name = name, data = data, units = units and table.getn(units) or 'nil',
                    source = GetCurrentCommandSource(), own = OkayToMessWithArmy(1), other = OkayToMessWithArmy(2) })
            end
            "#,
        )
        .exec()
        .unwrap();
    let t = tick_now(&engine) + 1;
    let args = LuaData::Table(vec![(LuaData::number(1.0), LuaData::number(0.1)), (LuaData::string("Name"), LuaData::string("ping"))]);
    send(&engine, t, 0, callback("EngineTest", args, &[tanks[0], tanks[1], enemy]));
    rts_core_engine::engine::api::player_input::schedule(engine.sim_lua(), [Scheduled { tick: t, client: 1, seq: 0, command: callback("EngineTest", LuaData::Nil, &[]) }]);
    engine.tick().unwrap();
    engine.tick().unwrap();
    let seen: LuaTable = engine.sim_lua().globals().get("SeenCallbacks").unwrap();
    assert_eq!(seen.raw_len(), 2);
    let first: LuaTable = seen.get(1).unwrap();
    let data: LuaTable = first.get("data").unwrap();
    assert_eq!(data.get::<f64>(1).unwrap().to_bits(), 0.1f64.to_bits());
    assert_eq!(data.get::<String>("Name").unwrap(), "ping");
    assert_eq!(first.get::<String>("name").unwrap(), "EngineTest");
    // Every live unit of the selection, whatever its army.
    assert_eq!(first.get::<i64>("units").unwrap(), 3);
    assert_eq!(first.get::<i64>("source").unwrap(), 1);
    assert!(first.get::<bool>("own").unwrap() && !first.get::<bool>("other").unwrap());
    let second: LuaTable = seen.get(2).unwrap();
    assert_eq!(second.get::<String>("units").unwrap(), "nil");
    assert_eq!(second.get::<LuaValue>("data").unwrap(), LuaValue::Nil);
    assert_eq!(second.get::<i64>("source").unwrap(), 2);
    assert!(!second.get::<bool>("own").unwrap() && second.get::<bool>("other").unwrap());

    // FAF's ClearCommands: army 2's player can't clear army 1's tanks; army 1's can.
    engine.sim_lua().load("import('/lua/SimCallbacks.lua').DoCallback = RealDoCallback").exec().unwrap();
    send(&engine, tick_now(&engine), 1, move_to(1, &tanks, 420.0, 640.0));
    engine.tick().unwrap();
    let clear = callback("ClearCommands", LuaData::Table(Vec::new()), &tanks);
    rts_core_engine::engine::api::player_input::schedule(engine.sim_lua(), [Scheduled { tick: tick_now(&engine), client: 1, seq: 1, command: clear.clone() }]);
    engine.tick().unwrap();
    assert!(!engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(tanks[0]), "another player's callback must not touch army 1");
    send(&engine, tick_now(&engine), 2, clear);
    engine.tick().unwrap();
    let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    assert!(tanks.iter().all(|&id| c.is_idle(id)));
}

#[test]
fn paused_upgrade_assisted_by_engineer_advances_progress_and_completes() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: mlua::Table = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local mex = CreateUnitHPR('ueb1103', 'ARMY_1', 440, GetTerrainHeight(440, 640), 640, 0, 0, 0)
            local eng = CreateUnitHPR('uel0105', 'ARMY_1', 443, GetTerrainHeight(443, 640), 640, 0, 0, 0)
            IssueUpgrade({ mex }, 'ueb1202')
            return { tonumber(mex:GetEntityId()), tonumber(eng:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (mex, eng): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    engine.tick().unwrap();
    let pause = PlayerCommand { kind: CommandKind::Pause, units: vec![mex], target: CommandTarget::None, queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, category: None, toggle: Some(rts_core_engine::engine::sim::input::Toggle::Paused(true)), script: None, callback: None, retarget: None, spawn: None };
    let guard = PlayerCommand { kind: CommandKind::Guard, units: vec![eng], target: CommandTarget::Entity(mex), queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, category: None, toggle: None, script: None, callback: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, pause);
    send(&engine, tick_now(&engine) + 1, 1, guard);
    let progress = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref().map(|u| u.work_progress.to_num::<f64>()));
    let paused = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(id).and_then(|x| x.unit.as_deref().map(|u| u.paused)).unwrap_or(false);
    let finished = |e: &engine::Engine, bp: &str| -> usize { e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).count() };
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    assert!(paused(&engine, mex), "mex is paused");
    let initial_progress = progress(&engine, mex).expect("mex exists");
    let mut saw_progress_advance = false;
    for _ in 0..4000 {
        engine.tick().unwrap();
        if let Some(p) = progress(&engine, mex)
            && p > initial_progress && p < 1.0 {
            saw_progress_advance = true;
            assert!(paused(&engine, mex), "mex stays paused while progress advances");
        }
        if finished(&engine, "ueb1103") == 0 && finished(&engine, "ueb1202") == 1 {
            break;
        }
    }
    assert!(saw_progress_advance, "paused mex work_progress advanced while assisted");
    assert_eq!((finished(&engine, "ueb1103"), finished(&engine, "ueb1202")), (0, 1), "paused upgrade completed via engineer assist");
}

/// A player's factory build order (`BuildFactory`, added to the queue as
/// the construction panel does).
fn factory_build(factory: u32, bp: &str, count: u32) -> PlayerCommand {
    PlayerCommand { kind: CommandKind::BuildFactory, units: vec![factory], target: CommandTarget::None, queue: true, formation: None, facing: None, blueprint: Some(bp.into()), count, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None }
}

/// A right-click assist (`Guard`; `IssueFactoryAssist` issues the same).
fn guard_order(units: Vec<u32>, target: u32, queue: bool) -> PlayerCommand {
    PlayerCommand { kind: CommandKind::Guard, units, target: CommandTarget::Entity(target), queue, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script: None, callback: None, category: None, retarget: None, spawn: None }
}

/// Finished, live units of blueprint `bp`.
fn finished_units(engine: &engine::Engine, bp: &str) -> Vec<u32> {
    engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).map(|x| x.id).collect()
}

fn queue_of(engine: &engine::Engine, unit: u32) -> Vec<(CommandKind, Option<String>, u32)> {
    engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(unit).map(|cmd| (cmd.kind, cmd.blueprint.clone(), cmd.count)).collect()
}

fn focus_of(engine: &engine::Engine, unit: u32) -> Option<u32> {
    engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(unit).and_then(|x| x.unit.as_deref()?.focus)
}

/// Spawns factories of army 1 (blueprint, x, z) with resources to spare;
/// returns their ids.
fn spawn_factories(engine: &engine::Engine, factories: &[(&str, f64, f64)]) -> Vec<u32> {
    let mut script = String::from(
        "local b = ArmyBrains[1]
        b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
        b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
        local ids = {}\n",
    );
    for (bp, x, z) in factories {
        script.push_str(&format!("table.insert(ids, tonumber(CreateUnitHPR('{bp}', 'ARMY_1', {x}, GetTerrainHeight({x}, {z}), {z}, 0, 0, 0):GetEntityId()))\n"));
    }
    script.push_str("return ids");
    let ids: mlua::Table = engine.sim_lua().load(script).eval().unwrap();
    ids.sequence_values::<u32>().map(Result::unwrap).collect()
}

/// A factory assisting another: moho's guard task for a
/// FACTORY (MohoEngine.dll 0x101fd140) takes units one at a time off the
/// main factory's queue — the main's order counts down — and builds them
/// from its own pad, never beaming onto the main or what it builds. The
/// queue is shared, not copied: four ordered, four built between them,
/// and the assister's products head for the main factory's rally point.
#[test]
fn factory_assist_shares_the_queue_of_the_main() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0101", 430.0, 620.0), ("ueb0101", 450.0, 620.0)]);
    let (main, sub) = (ids[0], ids[1]);
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, factory_build(main, "uel0105", 4));
    send(&engine, t, 1, guard_order(vec![sub], main, false));
    // The main factory's rally point (a move order to it).
    send(&engine, t + 1, 0, move_to(1, &[main], 470.0, 690.0));
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    assert_eq!(queue_of(&engine, sub), vec![(CommandKind::Guard, None, 0)], "the assister copies nothing into its own queue");
    assert_eq!(queue_of(&engine, main), vec![(CommandKind::BuildFactory, Some("uel0105".into()), 3)], "it took one of the main's four");
    let sub_pad = position(&engine, sub);
    let mut from_sub = Vec::new();
    for _ in 0..3000 {
        engine.tick().unwrap();
        if let Some(f) = focus_of(&engine, sub) {
            assert_ne!(f, main, "the assister never works on the main factory itself");
            assert!(engine.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(f).is_some_and(|x| x.cold.blueprint_id == "uel0105"), "the assister builds engineers of its own");
            if !from_sub.contains(&f) {
                from_sub.push(f);
            }
        }
        if finished_units(&engine, "uel0105").len() == 4 && engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(main) && focus_of(&engine, sub).is_none() {
            break;
        }
    }
    assert_eq!(finished_units(&engine, "uel0105").len(), 4, "four ordered, four built between the two factories");
    assert!(engine.sim_lua().app_data_ref::<Commands>().unwrap().is_idle(main), "the main's queue is spent");
    assert!(!from_sub.is_empty() && from_sub.len() < 4, "the assister built some of them, the main the rest: {from_sub:?}");
    for _ in 0..100 {
        engine.tick().unwrap();
    }
    assert_eq!(finished_units(&engine, "uel0105").len(), 4, "nothing more once the queue is spent");
    assert_eq!(queue_of(&engine, sub), vec![(CommandKind::Guard, None, 0)], "the assister stands at its assist order");
    // The assister's product rolled off its own pad towards the main
    // factory's rally point.
    let product = from_sub[0];
    let (x, z) = position(&engine, product);
    assert!((x - sub_pad.0).abs() > 4.0 || (z - sub_pad.1).abs() > 4.0, "the assister's product rolled off");
    let heading: Vec<(CommandKind, f64, f64)> = engine
        .sim_lua()
        .app_data_ref::<Commands>()
        .unwrap()
        .queue(product)
        .filter_map(|cmd| match cmd.target {
            CommandTarget::Ground(p) => Some((cmd.kind, p.x.to_num::<f64>(), p.z.to_num::<f64>())),
            _ => None,
        })
        .collect();
    let at_rally = heading.iter().any(|&(k, x, z)| k == CommandKind::Move && (x - 470.0).abs() < 0.01 && (z - 690.0).abs() < 0.01);
    let (px, pz) = position(&engine, product);
    assert!(at_rally || ((px - 470.0).abs() < 6.0 && (pz - 690.0).abs() < 6.0), "the assister's product headed for the main factory's rally point: {heading:?} at ({px}, {pz})");
}

/// A land factory assisting an air factory can build nothing of
/// its queue (`CanBuild`), so it takes nothing — and it doesn't stop:
/// what is added to its own queue is built behind the assist order, which
/// stays at the front.
#[test]
fn land_factory_assisting_an_air_factory_still_builds_its_own_queue() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0102", 430.0, 620.0), ("ueb0101", 460.0, 620.0)]);
    let (air, land) = (ids[0], ids[1]);
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, factory_build(air, "uea0101", 3));
    send(&engine, t, 1, guard_order(vec![land], air, false));
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    assert_eq!(queue_of(&engine, land), vec![(CommandKind::Guard, None, 0)], "the land factory took none of the air factory's queue");
    assert_eq!(focus_of(&engine, land), None, "and works on nothing of the air factory's");
    // The player queues an engineer on the assisting land factory.
    send(&engine, tick_now(&engine) + 1, 0, factory_build(land, "uel0105", 1));
    let mut built_by_land = None;
    for _ in 0..1500 {
        engine.tick().unwrap();
        if let Some(f) = focus_of(&engine, land) {
            built_by_land = Some(f);
        }
        if finished_units(&engine, "uel0105").len() == 1 && finished_units(&engine, "uea0101").len() == 3 {
            break;
        }
    }
    assert_eq!(finished_units(&engine, "uel0105").len(), 1, "the assisting land factory built the engineer queued on it");
    assert_eq!(built_by_land.map(|f| finished_units(&engine, "uel0105").contains(&f)), Some(true), "built by the land factory");
    assert_eq!(finished_units(&engine, "uea0101").len(), 3, "the air factory built its own three");
    assert_eq!(queue_of(&engine, land), vec![(CommandKind::Guard, None, 0)], "its order done, the land factory is back at its assist");
}

/// A factory told to assist something that isn't a factory — an
/// engineer here — never repairs it and goes on building what is queued on
/// it. moho refuses the order outright (0x102ca420: a `FACTORY` may only
/// guard a `FACTORY`), so the factory keeps its queue and no assist order
/// joins it (before, ours took the order and the factory sat on it).
#[test]
fn factory_assisting_a_unit_keeps_building_and_never_repairs() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0101", 430.0, 620.0), ("uel0105", 437.0, 620.0)]);
    let (factory, engineer) = (ids[0], ids[1]);
    engine.sim_lua().load(format!("local e = GetEntityById({engineer}) e:SetHealth(e, e:GetMaxHealth() / 2)")).exec().unwrap();
    let health = |e: &engine::Engine| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().get(engineer).unwrap().health;
    let before = health(&engine);
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, guard_order(vec![factory], engineer, false));
    send(&engine, t, 1, factory_build(factory, "uel0105", 2));
    for _ in 0..1500 {
        engine.tick().unwrap();
        assert_ne!(focus_of(&engine, factory), Some(engineer), "the factory never works on the unit it assists");
        if finished_units(&engine, "uel0105").len() == 3 {
            break;
        }
    }
    assert_eq!(finished_units(&engine, "uel0105").len(), 3, "the factory built the two engineers queued on it");
    assert_eq!(health(&engine), before, "no repair from a factory");
    assert_eq!(queue_of(&engine, factory), vec![], "the assist order was refused");
}

/// Factories assisting each other round a cycle: none has a unit to spare
/// (one order for one unit, being built), so the one engineer ordered is
/// built once, and all stand down at their assists — no chasing round the
/// cycle. (Three of them: a guard of a factory whose guard task guards the
/// one ordered is refused, MohoEngine.dll 0x102ca420, so two can't make one
/// this way: `a_guard_of_a_guard_or_of_itself_is_refused`.)
#[test]
fn factories_assisting_each_other_do_not_chase_queues() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0101", 430.0, 640.0), ("ueb0101", 450.0, 640.0), ("ueb0101", 440.0, 660.0)]);
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, factory_build(a, "uel0105", 1));
    send(&engine, t + 1, 0, guard_order(vec![b], a, false));
    send(&engine, t + 2, 0, guard_order(vec![c], b, false));
    send(&engine, t + 3, 0, guard_order(vec![a], c, true));
    for _ in 0..1400 {
        engine.tick().unwrap();
    }
    for id in [a, b, c] {
        assert_eq!(queue_of(&engine, id), vec![(CommandKind::Guard, None, 0)], "factory {id} stands down at its assist");
    }
    assert_eq!(finished_units(&engine, "uel0105").len(), 1, "the one engineer ordered, built once");
}

/// A factory assisting a repeating factory takes from its queue too, and
/// the unit it took comes round again on the main's queue: the repeat loop
/// keeps its length.
#[test]
fn factory_assist_on_a_repeating_factory_keeps_the_loop() {
    use rts_core_engine::engine::sim::input::Toggle;
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0101", 430.0, 620.0), ("ueb0101", 450.0, 620.0)]);
    let (main, sub) = (ids[0], ids[1]);
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, PlayerCommand { kind: CommandKind::Stop, units: vec![main], target: CommandTarget::None, queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: Some(Toggle::RepeatQueue(true)), script: None, callback: None, category: None, retarget: None, spawn: None });
    send(&engine, t + 1, 0, factory_build(main, "uel0105", 1));
    send(&engine, t + 1, 1, factory_build(main, "uel0105", 1));
    send(&engine, t + 2, 0, guard_order(vec![sub], main, false));
    let mut sub_built = false;
    for _ in 0..2000 {
        engine.tick().unwrap();
        let units: u32 = queue_of(&engine, main).iter().filter(|q| q.0 == CommandKind::BuildFactory).map(|q| q.2).sum();
        if tick_now(&engine) > t + 3 {
            assert_eq!(units, 2, "the repeating main's loop keeps its two units");
        }
        sub_built |= focus_of(&engine, sub).is_some();
        if finished_units(&engine, "uel0105").len() >= 4 {
            break;
        }
    }
    assert!(sub_built, "the assister took from the repeating queue");
    assert!(finished_units(&engine, "uel0105").len() >= 4, "the loop goes on");
}

/// FAF's assist-to-cap (`RingWithStorages`, sent when engineers assist a
/// T2/T3 extractor): the engineer queues a mass storage on each of the
/// extractor's four sides and builds them.
#[test]
fn ring_with_storages_caps_an_extractor() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let ids: LuaTable = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
            b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
            local mex = CreateUnitHPR('ueb1202', 'ARMY_1', 380.5, GetTerrainHeight(380.5, 570.5), 570.5, 0, 0, 0)
            local eng = CreateUnitHPR('uel0105', 'ARMY_1', 374, GetTerrainHeight(374, 570), 570, 0, 0, 0)
            return { tonumber(mex:GetEntityId()), tonumber(eng:GetEntityId()) }
            "#,
        )
        .eval()
        .unwrap();
    let (mex, eng): (u32, u32) = (ids.raw_get(1).unwrap(), ids.raw_get(2).unwrap());
    let args = LuaData::Table(vec![(LuaData::string("target"), LuaData::string(&mex.to_string()))]);
    send(&engine, tick_now(&engine) + 1, 0, callback("RingWithStorages", args, &[eng]));
    engine.tick().unwrap();
    engine.tick().unwrap();
    // A storage on each side (after reclaiming any props in the way).
    let queued: i64 = engine.sim_lua().load("local n = 0 for _, c in GetEntityById(...):GetCommandQueue() do if c.blueprintId == 'ueb1106' then n = n + 1 end end return n").call(eng).unwrap();
    assert_eq!(queued, 4, "a storage on each side");
    let storages = |e: &engine::Engine| -> Vec<(f64, f64)> {
        let w = e.sim_lua().app_data_ref::<EntityWorld>().unwrap();
        let mut at: Vec<_> = w.iter().filter(|x| !x.destroyed && x.cold.blueprint_id == "ueb1106" && x.fraction_complete >= rts_core_engine::engine::sim::math::Fx::ONE).map(|x| {
            let (x, _, z) = x.position().to_f64();
            (x, z)
        }).collect();
        at.sort_by(|a, b| a.partial_cmp(b).unwrap());
        at
    };
    for _ in 0..3000 {
        engine.tick().unwrap();
        if storages(&engine).len() == 4 {
            break;
        }
    }
    assert_eq!(storages(&engine), vec![(378.5, 570.5), (380.5, 568.5), (380.5, 572.5), (382.5, 570.5)]);
}

/// Loads onto a ferry beacon (moho's per-unit check 0x102ca420 case 22 and
/// the interface's factory command for factories, 0x103e89c0 case 0x200):
/// a tank waits there; a transport (`TRANSPORTATION`) is refused, its own
/// route's beacon too; a factory's order goes on its factory command queue,
/// and the tank it builds joins it and waits at the beacon.
#[test]
fn loads_onto_a_ferry_beacon() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let ids = spawn_factories(&engine, &[("ueb0101", 430.0, 620.0), ("uea0107", 410.0, 600.0), ("uea0107", 414.0, 604.0)]);
    let (factory, ferry, other) = (ids[0], ids[1], ids[2]);
    engine.sim_lua().load(format!("IssueFerry({{ GetEntityById({ferry}) }}, {{ 440, 0, 640 }}) IssueFerry({{ GetEntityById({ferry}) }}, {{ 470, 0, 660 }})")).exec().unwrap();
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    let beacon: u32 = engine.sim_lua().load(format!("return tonumber(GetEntityById({ferry}):GetTransportFerryBeacon():GetEntityId())")).eval().unwrap();
    let load = |units: Vec<u32>| PlayerCommand { kind: CommandKind::TransportLoadUnits, units, target: CommandTarget::Entity(beacon), ..move_to(1, &[], 0.0, 0.0) };
    let current = |e: &engine::Engine, id: u32| e.sim_lua().app_data_ref::<Commands>().unwrap().current(id).map(|c| (c.kind, c.target));
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, load(vec![tanks[0], other]));
    send(&engine, t, 1, load(vec![ferry]));
    send(&engine, t, 2, load(vec![factory]));
    send(&engine, t, 3, factory_build(factory, "uel0201", 1));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(current(&engine, tanks[0]), Some((CommandKind::TransportLoadUnits, CommandTarget::Entity(beacon))), "the tank waits at the beacon");
    let waiting: bool = engine.sim_lua().load(format!("return GetEntityById({}):IsUnitState('WaitForFerry')", tanks[0])).eval().unwrap();
    assert!(waiting, "in WaitForFerry");
    assert_eq!(current(&engine, other), None, "a transport isn't ferried");
    assert_eq!(current(&engine, ferry).map(|c| c.0), Some(CommandKind::Move), "the ferry keeps its route (heading for its beacon), not a load onto it");
    let factory_queue: Vec<CommandKind> = engine.sim_lua().app_data_ref::<Commands>().unwrap().factory_queue(factory).map(|c| c.kind).collect();
    assert_eq!(factory_queue, vec![CommandKind::TransportLoadUnits], "the factory's load is a factory command");
    let first_new = ids.iter().max().copied().unwrap() + 1;
    let built = |e: &engine::Engine| finished_units(e, "uel0201").into_iter().filter(|&u| u >= first_new).collect::<Vec<_>>();
    for _ in 0..1500 {
        engine.tick().unwrap();
        if !built(&engine).is_empty() {
            break;
        }
    }
    let new = *built(&engine).first().expect("the factory built a tank");
    let mut joined = false;
    for _ in 0..200 {
        engine.tick().unwrap();
        let queue: Vec<(CommandKind, CommandTarget)> = engine.sim_lua().app_data_ref::<Commands>().unwrap().queue(new).map(|c| (c.kind, c.target)).collect();
        if queue.contains(&(CommandKind::TransportLoadUnits, CommandTarget::Entity(beacon))) {
            joined = true;
            break;
        }
    }
    assert!(joined, "the new tank goes to wait at the beacon");
}

/// A script order aimed at a spot (an ability clicked on the ground): the
/// task gets the order's whole table, nested fields too. An Eye of
/// Rhianne's `TargetLocation` looks where `Location` says.
#[test]
fn targeted_script_order_carries_its_table() {
    let Some((mut engine, _, _)) = setup() else { return };
    let eye: u32 = engine
        .sim_lua()
        .load(
            r#"
            local b = ArmyBrains[1]
            b:GiveStorage('ENERGY', 500000) b:GiveResource('ENERGY', 500000)
            local eye = CreateUnitHPR('xab3301', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0)
            rawset(_G, 'TestEye', eye)
            return tonumber(eye:GetEntityId())
            "#,
        )
        .eval()
        .unwrap();
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    let (text, number) = (LuaData::string, LuaData::number);
    let script = Some(LuaData::Table(vec![
        (text("Location"), LuaData::Table(vec![(number(1.0), number(300.0)), (number(2.0), number(20.0)), (number(3.0), number(500.0))])),
        (text("TaskName"), text("TargetLocation")),
        (text("UserValidated"), LuaData::Bool(true)),
    ]));
    let target = CommandTarget::Ground(FxVec3::from_f64(300.0, 20.0, 500.0));
    let cmd = PlayerCommand { kind: CommandKind::Script, units: vec![eye], target, queue: false, formation: None, facing: None, blueprint: None, count: 0, army: 1, toggle: None, script, callback: None, category: None, retarget: None, spawn: None };
    send(&engine, tick_now(&engine) + 1, 0, cmd);
    for _ in 0..20 {
        engine.tick().unwrap();
    }
    let at: Option<Vec<f64>> = engine.sim_lua().load("local d = TestEye.RemoteViewingData return d and d.VisibleLocation and { d.VisibleLocation[1], d.VisibleLocation[3] }").eval().unwrap();
    assert_eq!(at, Some(vec![300.0, 500.0]), "the eye looks where the order said");
}

/// An aimed script order keeps where it was clicked in the unit's queue:
/// FAF's attack move button gives a dummy `AttackMove` script order, then
/// its sim callback reads the spot back from `GetCommandQueue` and gives the
/// aggressive move there (the real game: both tanks end with one
/// AggressiveMove order, `probe_script_click`).
#[test]
fn attack_move_button_reads_its_spot_from_the_script_order() {
    let Some((mut engine, _, _)) = setup() else { return };
    let tank: u32 = engine
        .sim_lua()
        .load("local t = CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 640), 640, 0, 0, 0) rawset(_G, 'TestTank', t) return tonumber(t:GetEntityId())")
        .eval()
        .unwrap();
    for _ in 0..5 {
        engine.tick().unwrap();
    }
    let script = Some(LuaData::Table(vec![(LuaData::string("TaskName"), LuaData::string("AttackMove")), (LuaData::string("UserValidated"), LuaData::Bool(true))]));
    let target = CommandTarget::Ground(FxVec3::from_f64(430.0, 20.0, 600.0));
    let order = PlayerCommand { kind: CommandKind::Script, target, formation: None, facing: None, script, ..move_to(1, &[tank], 0.0, 0.0) };
    let at = tick_now(&engine) + 1;
    send(&engine, at, 0, order);
    send(&engine, at, 1, callback("AttackMove", LuaData::Table(vec![(LuaData::string("Clear"), LuaData::Bool(true))]), &[tank]));
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    let q = engine.sim_lua().app_data_ref::<Commands>().unwrap();
    let orders: Vec<(CommandKind, CommandTarget)> = q.queue(tank).map(|c| (c.kind, c.target)).collect();
    assert_eq!(orders.len(), 1, "{orders:?}");
    assert_eq!(orders[0].0, CommandKind::AggressiveMove);
    let CommandTarget::Ground(p) = orders[0].1 else { panic!("{orders:?}") };
    let (x, _, z) = p.to_f64();
    assert!((x - 430.0).abs() < 0.01 && (z - 600.0).abs() < 0.01, "where the click was: {x} {z}");
}

/// The `CreateUnit` console command (the spawn menu): with cheats on, a
/// unit of the blueprint for the army asked for, on the footprint grid; with
/// them off, nothing, and the sender is noted as a cheater (moho's
/// `Sim::CreateUnit` command, MohoEngine.dll 0x10317b90).
#[test]
fn spawn_command_makes_a_unit_only_with_cheats_on() {
    use rts_core_engine::engine::api::command_source::Cheats;
    let Some((mut engine, _, _)) = setup() else { return };
    let spawn = |army: u32| PlayerCommand { kind: CommandKind::Stop, units: Vec::new(), target: ground(400.3, 600.8), blueprint: Some("uel0201".into()), spawn: Some(army), ..move_to(1, &[], 0.0, 0.0) };
    let tanks = |engine: &engine::Engine| -> Vec<(u32, f64, f64)> {
        let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
        let out = w.iter().filter(|e| !e.destroyed && e.cold.blueprint_id == "uel0201" && e.army == Some(2)).map(|e| {
            let (x, _, z) = e.position().to_f64();
            (e.id, x, z)
        });
        out.collect()
    };
    let before = tanks(&engine).len();

    engine.sim_lua().app_data_mut::<Cheats>().unwrap().enabled = false;
    send(&engine, tick_now(&engine) + 1, 0, spawn(2));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(tanks(&engine).len(), before, "no cheats: nothing made");
    assert_eq!(engine.sim_lua().app_data_ref::<Cheats>().unwrap().cheaters, vec![0], "the sender is noted");

    engine.sim_lua().app_data_mut::<Cheats>().unwrap().enabled = true;
    send(&engine, tick_now(&engine) + 1, 1, spawn(2));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let made = tanks(&engine);
    assert_eq!(made.len(), before + 1, "cheats on: one tank for army 2");
    // A 1 x 1 footprint stands on a cell's centre.
    let (_, x, z) = *made.last().unwrap();
    assert!((x - 400.5).abs() < 1e-3 && (z - 600.5).abs() < 1e-3, "snapped to the grid: {x}, {z}");

    // An army that isn't there: nothing.
    send(&engine, tick_now(&engine) + 1, 2, spawn(99));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(tanks(&engine).len(), before + 1);
}

/// A formation order to a point off the map is refused as a plain one is
/// (dev/probes probe_offmappatrol `D`: the real game drops it; LOUD's
/// perimeter patrols give such points, and its scouts sat on the edge).
#[test]
fn formation_orders_off_the_map_are_refused() {
    let Some((engine, tanks, _)) = setup() else { return };
    let queued = |engine: &engine::Engine| -> Vec<usize> {
        let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
        tanks.iter().map(|&id| c.queue(id).count()).collect()
    };
    let lua = engine.sim_lua();
    let ids: LuaTable = lua.create_sequence_from(tanks.iter().map(|&id| rts_core_engine::engine::api::entity::object(lua, id).unwrap().unwrap())).unwrap();
    lua.globals().set("probe_tanks", ids).unwrap();
    lua.load("IssueFormMove(probe_tanks, {400, 0, -100}, 'AttackFormation', 0)").exec().unwrap();
    assert_eq!(queued(&engine), vec![0; tanks.len()], "off the map: refused");
    lua.load("IssueFormPatrol(probe_tanks, {400, 0, -100}, 'AttackFormation', 0)").exec().unwrap();
    assert_eq!(queued(&engine), vec![0; tanks.len()], "a patrol too");
    lua.load("IssueFormMove(probe_tanks, {400, 0, 600}, 'AttackFormation', 0)").exec().unwrap();
    assert_eq!(queued(&engine), vec![1; tanks.len()], "on the map: queued");
}

/// The interface's Lua state, for the formation preview (FAF's
/// `formations.lua` run on its `UserUnit`s).
fn preview_vm(engine: &engine::Engine) -> rts_core_engine::ui::UserVm {
    let vm = rts_core_engine::ui::UserVm::with_cache(engine.vfs.clone(), engine.script_cache.clone()).expect("user vm");
    vm.init().expect("userInit.lua");
    vm
}

/// `units` as the interface gets them from a snapshot (f32 positions),
/// told to `vm`; returned as the preview takes them.
fn show_units(engine: &engine::Engine, vm: &rts_core_engine::ui::UserVm, units: &[u32]) -> Vec<(u32, [f32; 3], f32)> {
    use rts_core_engine::ui::UnitInfo;
    let w = engine.sim_lua().app_data_ref::<EntityWorld>().unwrap();
    let infos: Vec<UnitInfo> = units
        .iter()
        .map(|&id| {
            let e = w.get(id).unwrap();
            let (x, y, z) = e.position().to_f64();
            UnitInfo { id, blueprint: e.cold.blueprint_id.as_str().into(), army: 1, health: 1.0, max_health: 1.0, build_rate: 0.0, build: 1.0, position: [x as f32, y as f32, z as f32], work: 0.0, shield: 0.0, econ: [0.0; 6], focus: None, paused: false, detail: None }
        })
        .collect();
    let facings: Vec<f32> = units.iter().map(|&id| w.get(id).unwrap().orientation.heading().to_num::<f32>()).collect();
    drop(w);
    vm.update_units(&infos).expect("units");
    infos.iter().zip(facings).map(|(u, f)| (u.id, u.position, f)).collect()
}

/// A formation placed with the held right button lays out, slot for slot,
/// what its preview drew: the preview runs `formations.lua` in the
/// interface's state through the sim's own step and places it with the
/// sim's function at the order's whole-degree facing (`FormMove` with the
/// formation and facing, as the renderer sends it on release). For a group
/// of identical tanks and for a mixed one (footprints 1 and 3, an air pair
/// laid out apart), in both formations and at several facings.
#[test]
fn held_formation_move_lays_out_what_the_preview_showed() {
    use rts_core_engine::engine::api::formation::place;
    let Some(data) = game_data() else { return };
    for blueprints in [&["uel0201"; 6][..], &["uel0201", "uel0201", "uel0201", "uel0201", "uel0303", "uel0303", "xsl0401", "uea0101", "uea0101"][..]] {
        let mut engine = data.engine();
        engine.start(&engine::session::SessionConfig { ticks: Some(0), create_initial_units: false, ai: false, ..Default::default() }).expect("session");
        let list = blueprints.iter().map(|b| format!("'{b}'")).collect::<Vec<_>>().join(", ");
        let ids: LuaTable = engine
            .sim_lua()
            .load(format!(
                r#"
                local ids = {{}}
                for i, bp in ipairs({{ {list} }}) do
                    local x, z = 380 + math.mod(i, 4) * 7, 560 + math.floor(i / 4) * 7
                    table.insert(ids, tonumber(CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0):GetEntityId()))
                end
                return ids
                "#
            ))
            .eval()
            .expect("spawn");
        let ids: Vec<u32> = ids.sequence_values::<u32>().map(Result::unwrap).collect();
        engine.tick().unwrap();
        let vm = preview_vm(&engine);
        let air = blueprints.contains(&"uea0101");
        let mut seq = 0;
        for formation in ["AttackFormation", "GrowthFormation"] {
            for facing in [0, 37, -120, 180] {
                // What the preview draws (`render::formation_preview::slots`),
                // from where the units are as the order is given.
                let units = show_units(&engine, &vm, &ids);
                // (A new point each time: the same order again to the same
                // point is one moho leaves alone, `command::refuses`.)
                let target = FxVec3::from_f64(420.25 + f64::from(seq) * 3.0, 0.0, 640.5);
                let groups = vm.formation_layout(formation, &units).expect("layout").expect("a formation");
                assert_eq!(groups.len(), if air { 2 } else { 1 }, "surface and air laid out apart");
                let mut shown: Vec<(u32, _, _)> = place(&groups, target, Some(f64::from(facing))).into_iter().flat_map(|g| g.slots).map(|s| (s.unit, s.dx, s.dz)).collect();
                shown.sort_unstable_by_key(|s| s.0);
                assert_eq!(shown.len(), ids.len(), "every unit has a slot");
                // The order the release gives (the sim runs it a tick later; the units barely move meanwhile).
                let t = tick_now(&engine) + 1;
                send(&engine, t, seq, PlayerCommand { kind: CommandKind::FormMove, target: CommandTarget::Ground(target), formation: Some(formation.into()), facing: Some(facing), ..move_to(1, &ids, 0.0, 0.0) });
                seq += 1;
                engine.tick().unwrap();
                engine.tick().unwrap();
                let c = engine.sim_lua().app_data_ref::<Commands>().unwrap();
                let cmd = c.current(ids[0]).expect("a formation move");
                assert_eq!(cmd.kind, CommandKind::FormMove);
                let laid: Vec<(u32, _, _)> = cmd.formation.iter().map(|s| (s.unit, s.dx, s.dz)).collect();
                assert_eq!(laid, shown, "{formation} at {facing} degrees: the sim's slots are the preview's ({blueprints:?})");
            }
        }
    }
}

/// The two formations give the same tanks a wide, shallow front
/// (`AttackFormation`) and a narrower, deeper block (`GrowthFormation`),
/// turned to the facing given.
#[test]
fn attack_formation_is_wider_and_growth_deeper() {
    use rts_core_engine::engine::api::formation::place;
    let Some((engine, _, _)) = setup() else { return };
    let more: LuaTable = engine
        .sim_lua()
        .load("local ids = {} for i = 0, 15 do table.insert(ids, tonumber(CreateUnitHPR('uel0201', 'ARMY_1', 350 + math.mod(i, 4) * 4, 0, 520 + math.floor(i / 4) * 4, 0, 0, 0):GetEntityId())) end return ids")
        .eval()
        .unwrap();
    let ids: Vec<u32> = more.sequence_values::<u32>().map(Result::unwrap).collect();
    let vm = preview_vm(&engine);
    let units = show_units(&engine, &vm, &ids);
    let extent = |name: &str, facing: f64| {
        let groups = vm.formation_layout(name, &units).unwrap().unwrap();
        let slots: Vec<(f64, f64)> = place(&groups, FxVec3::from_f64(0.0, 0.0, 0.0), Some(facing)).into_iter().flat_map(|g| g.slots).map(|s| (s.dx.to_num::<f64>(), s.dz.to_num::<f64>())).collect();
        let span = |f: &dyn Fn(&(f64, f64)) -> f64| slots.iter().map(f).fold(f64::MIN, f64::max) - slots.iter().map(f).fold(f64::MAX, f64::min);
        (span(&|s| s.0), span(&|s| s.1))
    };
    // Facing south (+z): width along x, depth along z.
    let (attack_w, attack_d) = extent("AttackFormation", 0.0);
    let (growth_w, growth_d) = extent("GrowthFormation", 0.0);
    assert!(attack_w > attack_d && attack_w > growth_w && growth_d > attack_d, "attack {attack_w:.1} x {attack_d:.1}, growth {growth_w:.1} x {growth_d:.1}");
    // Facing east: the same front runs along z.
    let (w, d) = extent("AttackFormation", 90.0);
    assert!((w - attack_d).abs() < 0.01 && (d - attack_w).abs() < 0.01, "turned: {w:.2} x {d:.2}");
}

/// While paused the sim still answers what the renderer asks of it (a unit
/// just selected: its orders and details; a build ghost's spot), with the
/// same tick offered again: nothing in the sim moves on. A request that
/// stays the same brings no more snapshots.
#[test]
fn a_paused_sim_answers_the_renderers_requests() {
    let Some((mut engine, tanks, _)) = setup() else { return };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, move_to(1, &tanks[..1], 420.0, 640.0));
    engine.tick().unwrap();
    engine.tick().unwrap();
    let (sink, rx, request) = engine::snapshot::channel();
    engine.set_snapshot_sink(sink);
    engine.tick().unwrap();
    let control = engine::snapshot::SimControl::new(100);
    control.set_paused(true);
    engine.set_sim_control(control.clone());
    let before = (tick_now(&engine), engine.checksum());
    let tank = tanks[0];
    let renderer = std::thread::spawn(move || {
        let next = |wait: u64| {
            let mut s = rx.recv_timeout(std::time::Duration::from_millis(wait)).ok()?;
            drop(s.ticket.take());
            Some(s)
        };
        while next(300).is_some() {}
        {
            let mut r = request.lock().unwrap();
            r.selection = vec![tank];
            r.placement = vec![("ueb1101".into(), [420.0, 20.0, 600.0])];
        }
        let answer = next(5000);
        let more = next(500).is_some();
        control.close();
        (answer, more)
    });
    engine.run_realtime().unwrap();
    let (answer, more) = renderer.join().unwrap();
    let s = answer.expect("an answer while paused");
    assert!(s.debug.orders.iter().any(|(u, m)| *u == tank && !m.is_empty()), "the tank's orders");
    assert!(s.debug.units.iter().any(|d| d.id == tank && !d.commands.is_empty()), "and its details");
    assert!(s.placement.iter().any(|p| p.0 == "ueb1101" && p.2.is_some()), "the ghost's outline: {:?}", s.placement);
    assert!(!more, "answered once");
    assert_eq!((tick_now(&engine), engine.checksum()), before, "the sim stood still");
}

/// The construction panel's queue edit on an engineer: its structures are
/// entries like a factory's builds. Taking off the one it is building stops
/// it there (the structure is left as far as it got) and it goes on to the
/// next.
#[test]
fn an_engineers_queued_structures_can_be_taken_off() {
    let Some((mut engine, _tanks, _)) = setup() else { return };
    let eng: u32 = engine.sim_lua().load("return tonumber(CreateUnitHPR('uel0105', 'ARMY_1', 400, GetTerrainHeight(400, 604), 604, 0, 0, 0):GetEntityId())").eval().unwrap();
    let build = |bp: &str, x: f64| PlayerCommand { kind: CommandKind::BuildMobile, queue: true, blueprint: Some(bp.into()), count: 1, ..move_to(1, &[eng], x, 610.0) };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, build("ueb1101", 400.0));
    send(&engine, t, 1, build("ueb2101", 410.0));
    send(&engine, t, 2, build("ueb1101", 420.0));
    let blueprints = |e: &engine::Engine| -> Vec<String> { e.sim_lua().app_data_ref::<Commands>().unwrap().queue(eng).filter_map(|c| c.blueprint.clone()).collect() };
    let started = |e: &engine::Engine, bp: &str| e.sim_lua().app_data_ref::<EntityWorld>().unwrap().iter().filter(|x| !x.destroyed && x.cold.blueprint_id == bp).count();
    for _ in 0..200 {
        engine.tick().unwrap();
        if started(&engine, "ueb1101") == 1 {
            break;
        }
    }
    assert_eq!(blueprints(&engine), ["ueb1101", "ueb2101", "ueb1101"]);
    let edit = |index| PlayerCommand { toggle: Some(rts_core_engine::engine::sim::input::Toggle::BuildCount(index, -1)), kind: CommandKind::Stop, queue: true, target: CommandTarget::None, ..move_to(1, &[eng], 0.0, 0.0) };
    let t = tick_now(&engine) + 1;
    send(&engine, t, 0, edit(3));
    send(&engine, t, 1, edit(1));
    engine.tick().unwrap();
    engine.tick().unwrap();
    assert_eq!(blueprints(&engine), ["ueb2101"]);
    assert_eq!(started(&engine, "ueb1101"), 1, "the first is left as it was (to decay)");
    for _ in 0..300 {
        engine.tick().unwrap();
        if started(&engine, "ueb2101") == 1 {
            break;
        }
    }
    assert_eq!(started(&engine, "ueb2101"), 1, "on to the next");
}
