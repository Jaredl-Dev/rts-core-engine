//! Applies player commands (`sim::input`) at the start of each tick: what
//! moho does with the command stream from the user layer / the network.
//!
//! Each command is checked like any untrusted network input: only live units
//! of the army it names take it, and only when its command source (the
//! client it arrived from, never its own say) may command that army
//! (`OkayToMessWithArmy`: the army's players, else cheats). Entity targets
//! must exist. Then it acts like the matching `Issue*` call: the units' orders are cleared unless it is
//! queued. A right click's move is a plain `Move` to the target for every
//! unit: units beeline, they never form up. A move placed with the held
//! right button is a `FormMove` (`FormAggressiveMove` with Alt) carrying
//! its formation and facing, laid out as `IssueFormMove` lays it out
//! (`api::formation`), as moho's interface sends it once its formation
//! preview shows (MohoEngine.dll 0x103e92b6).

use mlua::prelude::*;

use crate::engine::api::callbacks::AIBrainCallbacks;
use crate::engine::api::command::issue;
use crate::engine::api::entity;
use crate::lua_api::Obj;
use crate::engine::sim::command::{CommandKind, CommandTarget, Commands};
use crate::engine::sim::entity::{EntityId, EntityKind};
use crate::engine::sim::input::{CommandStream, InputLink, PlayerCommand, Recorder, Scheduled, SimCallback};

pub fn register(lua: &Lua) -> LuaResult<()> {
    lua.set_app_data(CommandStream::default());
    Ok(())
}

/// Connects the local client's input (windowed runs).
pub fn set_link(lua: &Lua, link: InputLink) {
    lua.set_app_data(link);
}

/// Queues commands to run (replays, tests).
pub fn schedule(lua: &Lua, commands: impl IntoIterator<Item = Scheduled>) {
    if let Some(mut s) = lua.app_data_mut::<CommandStream>() {
        for c in commands {
            s.schedule(c);
        }
    }
}

/// Start of tick: takes in the local client's input and applies everything
/// due this tick.
///
/// Input is numbered by turn: the ticks finished before this one (this
/// tick's number less one; `GetGameTick()` between ticks). Commands, net
/// turns, replays and the `# tick` marks keep that numbering, which the
/// tick number going up at the start of the beat left as it was.
pub fn tick(lua: &Lua) -> LuaResult<()> {
    let now = crate::engine::api::sim_time::current_tick(lua).saturating_sub(1);
    // How far the game got, for the replay timeline's length.
    if now > 0 && now.is_multiple_of(crate::engine::replay::TICK_MARK_EVERY) {
        crate::engine::api::replay::write_line(lua, &format!("# tick {now}"));
    }
    // A replay reached the end of its recording: the game ends this tick
    // (the interface says "Replay over").
    if lua.app_data_ref::<crate::engine::api::replay::ReplayEnd>().is_some_and(|e| now + 1 >= e.0) {
        crate::engine::api::sim_time::end_game(lua);
    }
    let networked = take_networked_input(lua, now);
    let Some(due) = take_due(lua, now, networked) else { return Ok(()) };
    for s in due {
        // Every command the sim runs, on the tick it runs (the replay line):
        // when two runs' checksums differ, diffing these says whether input
        // did it (`grep "command applied"`).
        tracing::info!(tick = now, line = %crate::engine::sim::input::encode(&s), "command applied");
        if let Some(mut r) = lua.app_data_mut::<Recorder>() {
            use std::io::Write;
            let _ = writeln!(r.0, "{}", crate::engine::sim::input::encode(&s));
            let _ = r.0.flush();
        }
        // A game speed request: not the sim's, but applied at its tick by
        // every client alike.
        if let Some(crate::engine::sim::input::Toggle::GameSpeed(step)) = s.command.toggle {
            crate::net::lockstep::apply_game_speed(lua, s.client, step);
            continue;
        }
        let result = crate::engine::api::command_source::with_source(lua, s.client, || apply(lua, &s.command));
        // A bad command (or a formation script error) never stops the sim.
        if let Err(e) = result {
            tracing::warn!(error = %e, tick = s.tick, client = s.client, "player command failed");
        }
    }
    Ok(())
}

/// A networked game: our commands go to every peer as this tick's turn,
/// and the tick waits until every peer's commands for it are in (`true`).
fn take_networked_input(lua: &Lua, now: u64) -> bool {
    if lua.app_data_ref::<crate::net::lockstep::Lockstep>().is_none() {
        return false;
    }
    let limit = crate::engine::snapshot::consumer_commands(lua);
    let mut local = lua.app_data_mut::<InputLink>().map(|mut l| l.drain(limit)).unwrap_or_default();
    if let Some(mut bot) = lua.app_data_mut::<crate::net::bot::Bot>() {
        local.extend(bot.commands(lua, now));
    }
    if let Some(mut lockstep) = lua.remove_app_data::<crate::net::lockstep::Lockstep>() {
        // Out of app data while it runs: it takes the command stream.
        let sent = lockstep.tick(lua, now, local);
        lua.set_app_data(lockstep);
        // Sent as a turn: what it held runs on that turn's tick (for the
        // renderer's drawn-ahead orders; not sim state).
        if let (Some(sched), Some(mut link)) = (sent, lua.app_data_mut::<InputLink>()) {
            link.mark_scheduled(sched);
        }
    }
    true
}

/// Everything due this tick (`None`: nothing scheduled at all), with the
/// local client's input taken in first unless `networked`.
fn take_due(lua: &Lua, now: u64, networked: bool) -> Option<Vec<Scheduled>> {
    let mut stream = lua.app_data_mut::<CommandStream>()?;
    // Not when networked: lockstep took the input above, and anything the
    // player gave while it waited for the peers goes in the next turn.
    // Taken here it would run on this client only (a desync).
    if let Some(mut link) = lua.app_data_mut::<InputLink>().filter(|_| !networked) {
        // Watching a replay: only its own commands play; the viewer's
        // game speed changes still apply (as moho's replay speed keys).
        let replay = lua.app_data_ref::<crate::engine::api::army::Replay>().is_some_and(|r| r.0);
        let keep = |c: &PlayerCommand| !replay || matches!(c.toggle, Some(crate::engine::sim::input::Toggle::GameSpeed(_)));
        let limit = crate::engine::snapshot::consumer_commands(lua);
        link.drain_into(&mut stream, now, crate::engine::api::command_source::local_source(lua), limit, keep);
    }
    (!stream.is_empty()).then(|| stream.take_due(now))
}

/// Orders a player may give by hand (others, like builds, come later
/// with their own UI).
fn allowed(kind: CommandKind) -> bool {
    use CommandKind as K;
    matches!(
        kind,
        K::Stop | K::Move | K::FormMove | K::Attack | K::AggressiveMove | K::FormAggressiveMove | K::Patrol | K::Guard | K::Reclaim | K::Repair | K::Capture | K::Dive
            | K::BuildFactory | K::BuildMobile | K::Upgrade | K::Nuke | K::Tactical | K::Teleport | K::Ferry | K::OverCharge
            | K::TransportLoadUnits | K::TransportReverseLoadUnits | K::TransportUnloadUnits | K::TransportUnloadSpecificUnits | K::DetachFromTransport
            | K::BuildSiloTactical | K::BuildSiloNuke | K::Script | K::SpecialAction
    )
}

/// The `CreateUnit` console command (the spawn menu): a finished unit of
/// `c.blueprint` for `army` at the `c.target` ground point. As moho's
/// `Sim::CreateUnit` command (MohoEngine.dll 0x10317b90), in order: only
/// with cheats on (`CheatsEnabled`, which notes the sender as a cheater
/// otherwise), for an army that exists and is still in the game, of a
/// blueprint that exists, then through the scripted spawn's path (the unit
/// cap, `OnUnitCapLimitReached`), facing 0. The point is snapped to the
/// footprint's grid (moho's interface does it, `COORDS_GridSnap`, before
/// sending: the same result).
fn spawn(lua: &Lua, army: u32, c: &PlayerCommand) {
    use crate::engine::api::blueprints::BlueprintKind;
    use crate::engine::sim::math::{Fx, FxQuat};
    let (Some(bp), CommandTarget::Ground(site)) = (c.blueprint.as_deref(), c.target) else { return };
    if !crate::engine::api::command_source::cheats_enabled(lua) {
        return;
    }
    let in_game = lua.app_data_ref::<crate::engine::sim::army::Armies>().is_some_and(|a| a.get(army).is_some_and(|a| !a.out_of_game));
    let bp = bp.to_lowercase();
    if !in_game || entity::blueprint_table(lua, BlueprintKind::Unit, &bp).is_err() {
        return;
    }
    let made = crate::engine::api::unit::script_spawn_cap(lua, &bp, army)
        .and_then(|()| crate::engine::api::construction::snap_site(lua, &bp, site))
        .and_then(|at| crate::engine::api::unit::spawn_unit(lua, &bp, army, at, FxQuat::from_hpr(Fx::ZERO, Fx::ZERO, Fx::ZERO)));
    match made {
        Ok(_) => tracing::debug!(target: "lua", army, bp, "CreateUnit: made"),
        Err(e) => tracing::warn!(target: "lua", army, bp, "CreateUnit: {e}"),
    }
}

/// The command's units that may take it: live units of its army, in id
/// order; none when the sender may not command that army. The army is the
/// sender's say; whether they may command it is the sim's, by the command
/// source the command arrived from (moho's `Sim::IssueCommand`,
/// `ProcessInfoPair` and the command-queue edits drop each unit
/// `OkayToMessWith` refuses: MohoEngine.dll 0x1031842c, 0x10317e6b). So
/// an observer, or a player naming an army not theirs, changes nothing
/// unless cheats are on (#255).
fn own_units(lua: &Lua, c: &PlayerCommand) -> Vec<EntityId> {
    let mut units: Vec<EntityId> = {
        let w = entity::world(lua);
        c.units.iter().copied().filter(|&id| w.get(id).is_some_and(|e| e.kind == EntityKind::Unit && !e.destroyed && e.army == Some(c.army))).collect()
    };
    if units.is_empty() || !crate::engine::api::command_source::okay_to_mess_with_army(lua, c.army) {
        return Vec::new();
    }
    units.sort_unstable();
    units.dedup();
    units
}

pub fn apply(lua: &Lua, c: &PlayerCommand) -> LuaResult<()> {
    if let Some(army) = c.spawn {
        spawn(lua, army, c);
        return Ok(());
    }
    if let Some(callback) = &c.callback {
        return sim_callback(lua, callback, &c.units);
    }
    if let Some(id) = c.retarget {
        retarget(lua, c.army, id, c.target);
        return Ok(());
    }
    if let Some(crate::engine::sim::input::Toggle::CancelOrder(id)) = c.toggle {
        cancel_order(lua, c.army, id);
        return Ok(());
    }
    let units = own_units(lua, c);
    if units.is_empty() {
        return Ok(());
    }
    // A setting rather than an order: through the units' own methods, so
    // FAF's callbacks run (`OnScriptBitSet` / `OnScriptBitClear`).
    if let Some(t) = c.toggle {
        for u in units {
            let Some(obj) = entity::object(lua, u)? else { continue };
            let result = match t {
                crate::engine::sim::input::Toggle::FireState(s) => obj.call_method::<()>("SetFireState", s),
                crate::engine::sim::input::Toggle::Paused(p) => obj.call_method::<()>("SetPaused", p),
                crate::engine::sim::input::Toggle::ScriptBit(b, on) => obj.call_method::<()>("SetScriptBit", (b, on)),
                crate::engine::sim::input::Toggle::RepeatQueue(on) => crate::engine::api::unit::set_repeat_queue(lua, u, on),
                crate::engine::sim::input::Toggle::AutoMode(on) => obj.call_method::<()>("SetAutoMode", on),
                crate::engine::sim::input::Toggle::AutoSurfaceMode(on) => obj.call_method::<()>("SetAutoSurfaceMode", on),
                // Handled before (`tick`, above): no units.
                crate::engine::sim::input::Toggle::GameSpeed(_) | crate::engine::sim::input::Toggle::CancelOrder(_) => Ok(()),
                crate::engine::sim::input::Toggle::BuildCount(index, delta) => {
                    lua.app_data_mut::<Commands>().expect("Commands not in app_data").change_build_count(u, index as usize, delta);
                    Ok(())
                }
                crate::engine::sim::input::Toggle::StagingVo(busy) => {
                    // Once per order, from its first unit's army.
                    let army = entity::world(lua).get(u).and_then(|e| e.army);
                    let r = match army.map(|a| crate::engine::api::army::brain(lua, a)).transpose()? {
                        Some(LuaValue::Table(b)) => {
                            let b = Obj::<crate::engine::api::moho::AIBrain>::new(b);
                            if busy {
                                AIBrainCallbacks::on_play_busy_staging_platforms_vo(lua, &b, "brain")
                            } else {
                                AIBrainCallbacks::on_play_no_staging_platforms_vo(lua, &b, "brain")
                            }
                        }
                        _ => Ok(()),
                    };
                    if let Err(e) = r {
                        tracing::warn!(target: "lua", unit = u, "toggle failed: {e}");
                    }
                    break;
                }
            };
            if let Err(e) = result {
                tracing::warn!(target: "lua", unit = u, "toggle failed: {e}");
            }
        }
        return Ok(());
    }
    if !allowed(c.kind) {
        return Ok(());
    }
    let target = match c.target {
        CommandTarget::Entity(id) if entity::world(lua).get(id).is_none_or(|e| e.destroyed) => return Ok(()),
        t => t,
    };
    // Each unit moho's per-unit check refuses keeps its orders
    // (`command::refuses`, asked before the queue is cleared); ours also
    // leaves out every order on the unit itself (moho takes an attack,
    // reclaim or load of itself there).
    let all = units.clone();
    let refused = |u: EntityId| crate::engine::api::command::refuses(lua, u, c.kind, target, !c.queue, &all);
    if let CommandTarget::Entity(id) = target {
        // A load onto a ferry beacon given to structures (factories) is a
        // factory command, as moho's interface sends it (0x103e89c0 case
        // 0x200, `ISSUE_FactoryCommand`): the units they finish wait there.
        let units: Vec<EntityId> = if c.kind == CommandKind::TransportLoadUnits && crate::engine::api::ferry::is_beacon(lua, id) {
            let (structures, movers): (Vec<EntityId>, Vec<EntityId>) = {
                let w = entity::world(lua);
                units.iter().copied().partition(|&u| w.get(u).and_then(|e| e.unit.as_deref()).is_some_and(|d| d.motion_params.kind == crate::engine::sim::movement::MotionKind::None))
            };
            if !structures.is_empty() {
                let mut q = lua.app_data_mut::<Commands>().expect("Commands not in app_data");
                let id = q.issue_factory(&structures, c.kind, target, !c.queue);
                if c.kind == CommandKind::Patrol
                    && let Some(cmd) = q.get_mut(id) {
                    cmd.patrol_home = true;
                }
            }
            movers
        } else {
            units.clone()
        };
        let rest: Vec<EntityId> = units.iter().copied().filter(|&u| u != id && !refused(u)).collect();
        if rest.is_empty() {
            return Ok(());
        }
        return finish(lua, c, &rest, target);
    }
    // A move (attack-move, patrol) to the ground given to a structure is a
    // factory command (moho's interface sends the selection's factories
    // `ISSUE_FactoryCommand`, MohoEngine.dll 0x103e9474, clearing unless
    // Shift is held): it goes on the structure's factory command queue, for
    // the units it finishes, leaving its own queue (builds) alone.
    let units = match (c.kind, target) {
        (CommandKind::Move | CommandKind::FormMove | CommandKind::AggressiveMove | CommandKind::FormAggressiveMove | CommandKind::Patrol, CommandTarget::Ground(_)) => {
            let (structures, movers): (Vec<EntityId>, Vec<EntityId>) = {
                let w = entity::world(lua);
                units.into_iter().partition(|&u| w.get(u).and_then(|e| e.unit.as_deref()).is_some_and(|d| d.motion_params.kind == crate::engine::sim::movement::MotionKind::None))
            };
            if !structures.is_empty() {
                // (A factory's rally takes no formation.)
                let kind = match c.kind {
                    CommandKind::FormMove => CommandKind::Move,
                    CommandKind::FormAggressiveMove => CommandKind::AggressiveMove,
                    k => k,
                };
                let mut q = lua.app_data_mut::<Commands>().expect("Commands not in app_data");
                let id = q.issue_factory(&structures, kind, target, !c.queue);
                if c.kind == CommandKind::Patrol
                    && let Some(cmd) = q.get_mut(id) {
                    cmd.patrol_home = true;
                }
            }
            movers
        }
        _ => units,
    };
    // A factory build the unit can't build, or an upgrade that isn't the
    // unit's (`build::can_upgrade`), is refused before its queue is
    // cleared, as `IssueBuildFactory` / `IssueUpgrade` refuse one: queued,
    // the construction panel listed it (a factory's "T1 Land Factory",
    // #189) until it came up. A Shift-queued one is judged as what the unit
    // will be once its queued upgrades are done (`build::queued_blueprint`).
    let buildable = |u: EntityId| -> LuaResult<bool> {
        match (c.kind, c.blueprint.as_deref().map(str::to_lowercase)) {
            (CommandKind::BuildFactory, Some(bp)) if c.queue => crate::engine::api::build::can_build_queued(lua, u, &bp),
            (CommandKind::BuildFactory, Some(bp)) => crate::engine::api::build::can_build(lua, u, &bp),
            (CommandKind::Upgrade, Some(bp)) if c.queue => crate::engine::api::build::can_upgrade(lua, u, &bp),
            (CommandKind::Upgrade, Some(bp)) => crate::engine::api::build::can_upgrade_now(lua, u, &bp),
            _ => Ok(true),
        }
    };
    let mut kept = Vec::with_capacity(units.len());
    for u in units {
        if !refused(u) && buildable(u)? {
            kept.push(u);
        }
    }
    let units = kept;
    if units.is_empty() {
        return Ok(());
    }
    finish(lua, c, &units, target)
}

fn finish(lua: &Lua, c: &PlayerCommand, units: &[EntityId], target: CommandTarget) -> LuaResult<()> {
    if !c.queue || c.kind == CommandKind::Stop {
        let mut q = lua.app_data_mut::<Commands>().expect("Commands not in app_data");
        for &u in units {
            q.clear(u);
        }
    }
    match c.kind {
        // Moho's Stop dispatch stops the attacker (`api::orders::attacker_stop`).
        CommandKind::Stop => {
            for &u in units {
                crate::engine::api::orders::attacker_stop(lua, u);
            }
        }
        // A mobile build goes to every selected builder, as one shared order
        // (moho's): the first there starts the structure, the rest join in,
        // and it's done for all when the structure is (`construction`).
        CommandKind::BuildMobile if matches!(target, CommandTarget::Ground(_)) => {
            let Some(bp) = c.blueprint.as_deref().map(str::to_lowercase) else { return Ok(()) };
            crate::engine::api::command::issue_from(lua, units, CommandKind::BuildMobile, target, Some(bp), 1, true);
        }
        // Script tasks (enhancements, abilities aimed at a spot): the order
        // table from its fields, as `IssueScript` stores it. An aimed one
        // keeps where it was clicked (the real game's `GetCommandQueue`
        // gives it: FAF's attack move reads it from the dummy script order,
        // `probe_script_click`); nothing walks there for it.
        CommandKind::Script => {
            let Some(LuaValue::Table(order)) = c.script.as_ref().map(|d| d.to_lua(lua)).transpose()? else { return Ok(()) };
            let target = match c.target {
                CommandTarget::Ground(at) => CommandTarget::Ground(at),
                _ => CommandTarget::None,
            };
            let handle = issue(lua, units, CommandKind::Script, target, None, 0);
            crate::engine::api::script_task::store_order(lua, handle.0, order)?;
        }
        CommandKind::BuildFactory | CommandKind::Upgrade => {
            let Some(bp) = c.blueprint.as_deref().map(str::to_lowercase) else { return Ok(()) };
            // FAF's construction panel queues the whole upgrade chain (T2,
            // T3) when T3 is clicked on an extractor already upgrading to
            // T2: a unit with that upgrade queued doesn't take it twice.
            let units: Vec<EntityId> = if c.kind == CommandKind::Upgrade {
                let q = lua.app_data_ref::<Commands>().expect("Commands not in app_data");
                units.iter().copied().filter(|&u| !q.queue(u).any(|o| o.kind == CommandKind::Upgrade && o.blueprint.as_deref() == Some(bp.as_str()))).collect()
            } else {
                units.to_vec()
            };
            issue(lua, &units, c.kind, CommandTarget::None, Some(bp), c.count.max(1));
        }
        // Unload-specific: one order shared by the transports and the cargo
        // picked in the construction panel (the interface sends both), so
        // the transport lets off the cargo holding it (`api::transport`).
        // It may carry a cargo filter too (a raw expression here, parsed
        // against the category domain: unparsable or absent means none).
        CommandKind::TransportUnloadSpecificUnits => {
            let handle = issue(lua, units, CommandKind::TransportUnloadSpecificUnits, target, None, 0);
            match c.category.as_deref() {
                None => {}
                Some(expr) => match crate::engine::api::categories::domain(lua).and_then(|d| d.parse(expr).map_err(LuaError::runtime)) {
                    Ok(set) => {
                        if let Some(cmd) = lua.app_data_mut::<Commands>().expect("Commands not in app_data").get_mut(handle.0) {
                            cmd.category = Some(set);
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "bad unload-specific category; unloading everything"),
                },
            }
        }
        // A formation placed with the held right button (moho's
        // `SSTICommandIssueData::SetFormation`: the formation, its facing
        // and a scale the interface always leaves at 1): laid out by
        // `formations.lua` as `IssueFormMove` lays it out.
        CommandKind::FormMove | CommandKind::FormAggressiveMove if matches!(target, CommandTarget::Ground(_)) => {
            crate::engine::api::command::issue_formation(lua, units, c.kind, target, c.formation.as_deref(), c.facing.map(f64::from))?;
        }
        kind => {
            let handle = issue(lua, units, kind, target, None, 0);
            // An air transport comes for the units ordered aboard it,
            // dropping what it was doing unless the order is queued.
            if kind == CommandKind::TransportLoadUnits {
                crate::engine::api::transport::join_pickup(lua, handle.0, !c.queue);
            }
            // The interface's patrol loops home (`Command::patrol_home`).
            if kind == CommandKind::Patrol
                && let Some(cmd) = lua.app_data_mut::<Commands>().expect("Commands not in app_data").get_mut(handle.0) {
                cmd.patrol_home = true;
            }
        }
    }
    Ok(())
}

/// Moho's `Sim::SetCommandTarget` / `SetCommandCells` (MohoEngine.dll
/// 0x10318760 / 0x10318880): queued command `id`, its waypoint or build
/// site dragged, moves to `target`. Only an order of the sender's own (every
/// unit on it of its army: moho's `OkayToMessWith`). A ground order stays on
/// the ground; an order on a unit moves to another live unit, never one of
/// its own (a prop's can't be moved, as `commandgraph.lua` says); a mobile
/// build only until its structure is started.
fn retarget(lua: &Lua, army: u32, id: crate::engine::sim::command::CommandId, target: CommandTarget) {
    let Some((kind, old, units)) = lua.app_data_ref::<Commands>().and_then(|q| q.get(id).map(|c| (c.kind, c.target, c.units.clone()))) else { return };
    {
        let w = entity::world(lua);
        if units.is_empty() || !units.iter().all(|&u| w.get(u).is_some_and(|e| e.army == Some(army))) {
            return;
        }
        let is_unit = |t: EntityId| w.get(t).is_some_and(|e| e.kind == EntityKind::Unit && !e.destroyed);
        let movable = match (old, target) {
            (CommandTarget::Ground(_), CommandTarget::Ground(_)) => true,
            (CommandTarget::Entity(from), CommandTarget::Entity(to)) => is_unit(from) && is_unit(to) && units.binary_search(&to).is_err(),
            _ => false,
        };
        if !movable {
            return;
        }
    }
    if !crate::engine::api::command_source::okay_to_mess_with_army(lua, army) {
        return;
    }
    if kind == CommandKind::BuildMobile && lua.app_data_ref::<crate::engine::api::construction::Builds>().is_some_and(|b| b.started_commands().contains(&id)) {
        return;
    }
    let focus = {
        let mut c = lua.app_data_mut::<Commands>().expect("Commands not in app_data");
        c.set_target(id, target);
        c.get(id).and_then(|c| c.focus)
    };
    // A ferry order's beacon (its focus unit, made at the order's point,
    // `transport::ferry_tasks`) goes with its waypoint; units ordered onto
    // the beacon follow it there.
    if kind == CommandKind::Ferry
        && let (Some(beacon), CommandTarget::Ground(p)) = (focus, target)
        && crate::engine::api::ferry::is_beacon(lua, beacon) {
        // On the ground (or the water) there, as it was made: the drag's
        // point carries the height the interface picked.
        let y = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(p.y, |t| t.surface_at(p.x, p.z));
        entity::world(lua).set_position(beacon, crate::engine::sim::math::FxVec3 { y, ..p });
    }
}

/// Moho's `Sim::RemoveCommandFromUnitQueue` (MohoEngine.dll 0x10318990) for
/// each unit on order `id`, as the interface sends it: any kind of order, at
/// any place in the queue. Only an order of the sender's own army.
fn cancel_order(lua: &Lua, army: u32, id: crate::engine::sim::command::CommandId) {
    let own = {
        let w = entity::world(lua);
        lua.app_data_ref::<Commands>().is_some_and(|q| q.get(id).is_some_and(|c| c.units.iter().all(|&u| w.get(u).is_some_and(|e| e.army == Some(army)))))
    };
    if own && crate::engine::api::command_source::okay_to_mess_with_army(lua, army) {
        lua.app_data_mut::<Commands>().expect("Commands not in app_data").cancel(id);
    }
}

/// Moho's `Sim::LuaSimCallback`: `DoCallback(Func, Args, units)` from FAF's
/// `/lua/SimCallbacks.lua`. `units` are the sender's selection that are
/// still live units, whatever their army (FAF's callbacks check that with
/// `OkayToMessWithArmy`); nil when none were sent. A failing callback is
/// logged, not raised.
fn sim_callback(lua: &Lua, callback: &SimCallback, ids: &[EntityId]) -> LuaResult<()> {
    let units = if callback.with_selection && !ids.is_empty() {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let live: Vec<EntityId> = {
            let w = entity::world(lua);
            ids.into_iter().filter(|&id| w.get(id).is_some_and(|e| e.kind == EntityKind::Unit && !e.destroyed)).collect()
        };
        let t = lua.create_table_with_capacity(live.len(), 0)?;
        for id in live {
            if let Some(obj) = entity::object(lua, id)? {
                t.raw_push(obj)?;
            }
        }
        LuaValue::Table(t)
    } else {
        LuaValue::Nil
    };
    let args = callback.args.to_lua(lua)?;
    let result = (|| {
        let import: LuaFunction = lua.globals().get("import")?;
        let module: LuaTable = import.call(crate::engine::api::callbacks::SimCallbacks::PATH)?;
        crate::engine::api::callbacks::SimCallbacks::do_callback(&module, callback.func.as_str(), args, crate::lua_api::shapes::Loose::new(units))
    })();
    if let Err(e) = result {
        tracing::warn!(target: "lua", "Error running sim lua callback function '{}': {e}", callback.func);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_count() -> PlayerCommand {
        PlayerCommand {
            army: 1,
            kind: CommandKind::Stop,
            units: vec![7501],
            target: CommandTarget::None,
            queue: false,
            formation: None,
            facing: None,
            blueprint: None,
            count: 0,
            toggle: Some(crate::engine::sim::input::Toggle::BuildCount(1, -1)),
            script: None,
            callback: None,
            category: None,
            retarget: None,
            spawn: None,
        }
    }

    /// A command the player gives while the tick waits for the peers' turns
    /// goes out in the next turn: it never runs on this client alone (a
    /// desync: a 2026-10-27 internet game, a build count change at tick
    /// 12415 that only one client's replay held).
    #[test]
    fn input_given_while_waiting_for_peers_goes_in_the_next_turn() {
        let lua = Lua::new();
        register(&lua).unwrap();
        let (input, link) = crate::engine::sim::input::channel();
        set_link(&lua, link);
        let net = crate::net::core::NetCore::open(0, "us", "u1").unwrap();
        lua.set_app_data(crate::net::lockstep::Lockstep::new(net, 1, 0, Vec::new(), 1, 2));

        assert!(take_networked_input(&lua, 1));
        // Arrives while lockstep waits for the peers.
        input.send(build_count()).unwrap();
        take_due(&lua, 1, true);
        let local_only = lua.app_data_mut::<CommandStream>().unwrap().take_due(1_000);
        assert!(local_only.is_empty(), "scheduled without being sent: {local_only:?}");

        // The next tick's turn carries it.
        assert!(take_networked_input(&lua, 2));
        assert_eq!(lua.app_data_ref::<crate::net::lockstep::Lockstep>().unwrap().stats.commands_sent, 1);
        let sent = lua.app_data_mut::<CommandStream>().unwrap().take_due(1_000);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].command, build_count());
    }
}
