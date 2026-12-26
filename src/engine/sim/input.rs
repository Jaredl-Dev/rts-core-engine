//! Player commands: the only way input reaches the sim.
//!
//! The renderer (or a network peer, or a replay) never touches sim state.
//! It sends [`PlayerCommand`]s, which hold only sim values (entity ids,
//! fixed-point positions, whole degrees), so every peer decodes the same bits.
//! The [`CommandStream`] stamps each one with the tick it runs on (`now +
//! delay`, moho's lockstep input lag), and at the start of that tick the sim
//! applies everything due in `(tick, client, seq)` order. In multiplayer, a tick
//! may only run once every client's commands for it have arrived. The single
//! local client used here is the trivial case.
//!
//! Commands are also the replay format: [`encode`] / [`decode`] give one text
//! line per command, so a recorded game replays bit-identically headless.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender};

use crate::engine::sim::command::{CommandId, CommandKind, CommandTarget};
use crate::engine::sim::entity::EntityId;
use crate::engine::sim::lua_data::LuaData;
use crate::engine::sim::math::{Fx, FxVec3};

/// One order from a player to some of its army's units.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PlayerCommand {
    /// Army (1-based) giving the order; units of other armies are ignored.
    pub army: u32,
    /// `Stop` clears the units' queues and issues nothing.
    pub kind: CommandKind,
    pub units: Vec<EntityId>,
    pub target: CommandTarget,
    /// Shift-queued: append instead of replacing the units' orders.
    pub queue: bool,
    /// Formation for move-like orders to the ground (`formations.lua`
    /// function name); `None` = every unit heads for the point itself.
    pub formation: Option<String>,
    /// Final facing of a formation, whole degrees (0 = south, 90 = east);
    /// `None` faces the way they travel.
    pub facing: Option<i32>,
    /// Builds and upgrades: the blueprint id.
    pub blueprint: Option<String>,
    /// Factory builds: how many.
    pub count: u32,
    /// `TransportUnloadSpecificUnits`: the category expression of the cargo
    /// to let off (`None`: no filter). The interface sends none: it picks
    /// cargo by giving the order to the picked units too (`units`).
    pub category: Option<String>,
    /// A unit setting instead of an order (the order panel's toggles).
    pub toggle: Option<Toggle>,
    /// Script orders (`UNITCOMMAND_Script`, e.g. `TaskName = EnhanceTask`,
    /// `Enhancement = ...`): the order table (the task's `commandData`).
    pub script: Option<LuaData>,
    /// A `SimCallback` from the interface instead of an order: `units` is
    /// the sender's selection (when it asked for it), and nothing else is
    /// read.
    pub callback: Option<SimCallback>,
    /// Moves the queued command with this id to `target` instead of
    /// ordering anything (moho's `SetCommandTarget` / `SetCommandCells`:
    /// a waypoint or build site dragged in the command graph); nothing else
    /// is read.
    pub retarget: Option<CommandId>,
    /// The `CreateUnit` console command (the spawn menu): a unit of
    /// `blueprint` for this army (1-based) at the `target` ground point,
    /// instead of an order; nothing else is read. The sim makes it only with
    /// cheats on (moho's `Sim::CreateUnit` command).
    pub spawn: Option<u32>,
}

/// `SimCallback{Func = ..., Args = ...}`: runs `DoCallback(Func, Args,
/// units)` from FAF's `/lua/SimCallbacks.lua` in the sim.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SimCallback {
    pub func: String,
    pub args: LuaData,
    /// Pass the selection (`units`) on; else `DoCallback` gets nil.
    pub with_selection: bool,
}

impl SimCallback {
    /// The replay field: hex of `with_selection`, `func`, `args`.
    fn encode(&self) -> String {
        let mut bytes = vec![self.with_selection as u8];
        LuaData::string(&self.func).encode(&mut bytes);
        self.args.encode(&mut bytes);
        hex(&bytes)
    }

    fn decode(hex: &str) -> Result<Self, String> {
        let bytes = unhex(hex)?;
        let (&flag, mut rest) = bytes.split_first().ok_or("empty callback")?;
        let LuaData::String(func) = LuaData::decode(&mut rest)? else { return Err("callback without a function name".into()) };
        let args = LuaData::decode(&mut rest)?;
        Ok(SimCallback { func: String::from_utf8_lossy(&func).into_owned(), args, with_selection: flag != 0 })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(hex: &str) -> Result<Vec<u8>, String> {
    (0..hex.len()).step_by(2).map(|i| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()).ok_or_else(|| format!("bad hex `{hex}`"))).collect()
}

/// A setting a player changes on units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Toggle {
    /// 0 return fire, 1 hold fire, 2 hold ground.
    FireState(i32),
    Paused(bool),
    /// `RULEUTC_*` toggle bit and its new state.
    ScriptBit(u8, bool),
    /// Factories re-queue what they finish (`ProcessInfo('SetRepeatQueue')`).
    RepeatQueue(bool),
    /// The interface found no free (`true`: all busy) air staging for a
    /// dock order: the army's brain plays the VO.
    StagingVo(bool),
    /// `IncreaseBuildCountInQueue` / `DecreaseBuildCountInQueue`: the
    /// factory queue entry (1-based) and how many more (or fewer).
    BuildCount(u16, i32),
    /// Auto construction / assist (`SetAutoMode`: silos build missiles
    /// unordered).
    AutoMode(bool),
    /// Submarines surface on their own (`SetAutoSurfaceMode`).
    AutoSurfaceMode(bool),
    /// Not a unit setting: the sender asks for game speed `step` (moho's
    /// `SimControl::percent_of`, 0 normal). It travels and applies like an
    /// order, so every client changes speed at the same tick, in the same
    /// order (`net::lockstep::apply_game_speed`).
    GameSpeed(i32),
    /// Not a unit setting: order `id` is taken off every unit that has it,
    /// wherever it stands in their queues (the interface's Shift+Ctrl+right
    /// click on its waypoint). The command's `units` aren't read.
    CancelOrder(CommandId),
}

/// A command and when it runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Scheduled {
    pub tick: u64,
    /// The command source that sent it (0-based: human armies' players in
    /// army order, then observers); `GetCurrentCommandSource` (1-based)
    /// while it applies.
    pub client: u32,
    /// Per-client sequence number (keeps a client's same-tick order).
    pub seq: u32,
    pub command: PlayerCommand,
}

/// Ticks between a command being sent and it running (lockstep input lag:
/// time for it to reach every peer).
pub const INPUT_DELAY: u64 = 1;

/// Commands waiting for their tick (app data).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct CommandStream {
    pending: BTreeMap<(u64, u32, u32), PlayerCommand>,
}

impl CommandStream {
    pub fn schedule(&mut self, s: Scheduled) {
        self.pending.insert((s.tick, s.client, s.seq), s.command);
    }

    /// Everything due by `tick`, in `(tick, client, seq)` order. Late
    /// commands (stamped for a tick already run, e.g. a replay starting
    /// mid-game) run now rather than never.
    pub fn take_due(&mut self, tick: u64) -> Vec<Scheduled> {
        let later = self.pending.split_off(&(tick + 1, 0, 0));
        let due = std::mem::replace(&mut self.pending, later);
        due.into_iter().map(|((tick, client, seq), command)| Scheduled { tick, client, seq, command }).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// The sim's end of the local client's input channel (app data). Not sim
/// state: never saved or checksummed.
///
/// It also counts what it has taken off the channel, and the tick each lot
/// was scheduled for, so snapshots can tell the renderer how many of the
/// commands it sent have had their tick run ([`Self::acked`]): applied, or
/// refused, or dropped (a replay's viewer). The renderer counts its sends
/// the same way ([`OrderSender::sent`]), so it knows exactly when a command
/// it is drawing ahead of the sim is in a snapshot (or never will be).
pub struct InputLink {
    rx: Receiver<PlayerCommand>,
    moves: std::sync::Arc<std::sync::Mutex<Moves>>,
    next_seq: u32,
    /// Commands taken off the channel so far.
    received: u64,
    /// (tick, commands taken by then): the first `count` commands run on
    /// `tick` or before, oldest first.
    scheduled: std::collections::VecDeque<(u64, u64)>,
    /// Commands whose tick has run.
    acked: u64,
}

impl InputLink {
    /// The next command received, unless `limit` commands have been taken
    /// already (in lockstep with a headless interface: the rest answer a
    /// snapshot the sim hasn't waited for, `snapshot::consumer_commands`).
    fn next(&mut self, limit: Option<u64>) -> Option<PlayerCommand> {
        if limit.is_some_and(|l| self.received >= l) {
            return None;
        }
        let mut moves = self.moves.lock().unwrap_or_else(|e| e.into_inner());
        let mut command = self.rx.try_recv().ok()?;
        self.received += 1;
        moves.taken = self.received;
        if let Some(target) = moves.targets.remove(&self.received) {
            command.target = target;
        }
        if moves.withdrawn.remove(&self.received) {
            // (It still counts as a command, and still replaces the orders
            // it would have.)
            command.units.retain(|_| !command.queue);
            (command.kind, command.target, command.blueprint, command.formation, command.facing) = (super::command::CommandKind::Stop, CommandTarget::None, None, None, None);
        }
        Some(command)
    }

    /// Everything received since the last call, up to `limit` taken in all
    /// (a networked game stamps them itself: `net::lockstep`, then
    /// [`Self::mark_scheduled`]).
    pub fn drain(&mut self, limit: Option<u64>) -> Vec<PlayerCommand> {
        std::iter::from_fn(|| self.next(limit)).collect()
    }

    /// Everything taken so far runs on `tick` (lockstep sent it as that
    /// tick's turn).
    pub fn mark_scheduled(&mut self, tick: u64) {
        if self.scheduled.back().is_none_or(|&(_, n)| n < self.received) {
            self.scheduled.push_back((tick, self.received));
        }
    }

    /// How many commands have had their tick run once tick `done` has
    /// (input numbering: `player_input::tick`'s `now`).
    pub fn acked(&mut self, done: u64) -> u64 {
        while let Some(&(tick, n)) = self.scheduled.front() {
            if tick > done {
                break;
            }
            self.acked = n;
            self.scheduled.pop_front();
        }
        self.acked
    }

    /// Stamps everything received since the last tick (up to `limit` taken
    /// in all) for `now + delay`, as sent by command source `client`, into
    /// `stream`: those `keep` passes (the rest are dropped, and count as run
    /// on that tick).
    pub fn drain_into(&mut self, stream: &mut CommandStream, now: u64, client: u32, limit: Option<u64>, keep: impl Fn(&PlayerCommand) -> bool) {
        while let Some(command) = self.next(limit) {
            if !keep(&command) {
                continue;
            }
            stream.schedule(Scheduled { tick: now + INPUT_DELAY, client, seq: self.next_seq, command });
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        self.mark_scheduled(now + INPUT_DELAY);
    }
}

/// Orders still in the channel whose target the player has changed since
/// ([`OrderSender::amend`]), by number: changed as the sim's end takes them,
/// before they are stamped, sent to anyone or recorded.
#[derive(Debug, Default)]
struct Moves {
    /// Commands the [`InputLink`] has taken: too late for those.
    taken: u64,
    targets: BTreeMap<u64, CommandTarget>,
    /// Commands taken back ([`OrderSender::withdraw`]).
    withdrawn: std::collections::BTreeSet<u64>,
}

/// The renderer's end of the local client's input channel: counts what it
/// sends (the [`InputLink`] counts what it takes, in the same order).
#[derive(Clone, Debug)]
pub struct OrderSender {
    tx: Sender<PlayerCommand>,
    sent: std::sync::Arc<std::sync::atomic::AtomicU64>,
    moves: std::sync::Arc<std::sync::Mutex<Moves>>,
}

impl OrderSender {
    /// Sends `command`; `Err` when the sim's end is gone (the command with
    /// it, uncounted).
    pub fn send(&self, command: PlayerCommand) -> Result<(), Disconnected> {
        self.tx.send(command).map_err(|_| Disconnected)?;
        self.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Commands sent so far: a command is acknowledged by a snapshot once
    /// its `local_acked` reaches this count taken just after sending it.
    pub fn sent(&self) -> u64 {
        self.sent.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Commands `numbers` (the first sent is 1) go to `target` instead: an
    /// order dragged elsewhere before the sim has taken it, as any given
    /// while the game is paused is. False, and nothing changed, once the sim
    /// has: it is one of its orders then, moved by a command of its own
    /// ([`PlayerCommand::retarget`]).
    pub fn amend(&self, numbers: std::ops::RangeInclusive<u64>, target: CommandTarget) -> bool {
        let mut moves = self.moves.lock().unwrap_or_else(|e| e.into_inner());
        if *numbers.start() <= moves.taken {
            return false;
        }
        moves.targets.extend(numbers.map(|n| (n, target)));
        true
    }

    /// Orders `numbers` are taken back before the sim has them, as any
    /// cancelled while the game is paused is: a queued one does nothing, any
    /// other only clears the orders it was to replace. False, and nothing
    /// changed, once the sim has taken them ([`Toggle::CancelOrder`] then).
    pub fn withdraw(&self, numbers: std::ops::RangeInclusive<u64>) -> bool {
        let mut moves = self.moves.lock().unwrap_or_else(|e| e.into_inner());
        if *numbers.start() <= moves.taken {
            return false;
        }
        moves.withdrawn.extend(numbers);
        true
    }
}

impl From<Sender<PlayerCommand>> for OrderSender {
    fn from(tx: Sender<PlayerCommand>) -> Self {
        Self { tx, sent: Default::default(), moves: Default::default() }
    }
}

/// The sim's end of the input channel is gone.
#[derive(Debug)]
pub struct Disconnected;

/// A connected (sender for the renderer, link for the sim) pair.
pub fn channel() -> (OrderSender, InputLink) {
    let (tx, rx) = std::sync::mpsc::channel();
    let moves = std::sync::Arc::<std::sync::Mutex<Moves>>::default();
    (OrderSender { tx, sent: Default::default(), moves: moves.clone() }, InputLink { rx, moves, next_seq: 0, received: 0, scheduled: Default::default(), acked: 0 })
}

/// Records applied commands as replay lines (`--record`, the default
/// recording, the FAF client's live stream).
pub struct Recorder(pub std::io::BufWriter<crate::engine::replay::ReplayOut>);

/// One replay line: `tick client seq army kind queue formation facing target
/// units blueprint count toggle script callback category retarget spawn` (`-` for none;
/// positions as raw fixed-point bits, so they replay exactly; a callback as
/// hex bytes; a category expression percent-encoded, as it may hold spaces).
/// Lines without the trailing fields (older recordings) still read.
pub fn encode(s: &Scheduled) -> String {
    let c = &s.command;
    let target = match c.target {
        CommandTarget::None => "-".to_string(),
        CommandTarget::Entity(id) => format!("e{id}"),
        CommandTarget::Ground(p) => format!("g{},{},{}", p.x.to_bits(), p.y.to_bits(), p.z.to_bits()),
    };
    let units: Vec<String> = c.units.iter().map(|u| u.to_string()).collect();
    format!(
        "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
        s.tick,
        s.client,
        s.seq,
        c.army,
        c.kind as u8,
        c.queue as u8,
        encode_text(c.formation.as_deref()),
        c.facing.map_or("-".to_string(), |f| f.to_string()),
        target,
        if units.is_empty() { "-".to_string() } else { units.join(",") },
        encode_text(c.blueprint.as_deref()),
        c.count,
        match c.toggle {
            None => "-".to_string(),
            Some(Toggle::FireState(s)) => format!("f{s}"),
            Some(Toggle::Paused(p)) => format!("p{}", p as u8),
            Some(Toggle::ScriptBit(b, on)) => format!("s{b}:{}", on as u8),
            Some(Toggle::RepeatQueue(on)) => format!("r{}", on as u8),
            Some(Toggle::StagingVo(busy)) => format!("v{}", busy as u8),
            Some(Toggle::BuildCount(i, d)) => format!("q{i}:{d}"),
            Some(Toggle::AutoMode(on)) => format!("a{}", on as u8),
            Some(Toggle::AutoSurfaceMode(on)) => format!("u{}", on as u8),
            Some(Toggle::GameSpeed(step)) => format!("w{step}"),
            Some(Toggle::CancelOrder(id)) => format!("c{id}"),
        },
        c.script.as_ref().map_or("-".to_string(), |d| {
            let mut bytes = Vec::new();
            d.encode(&mut bytes);
            hex(&bytes)
        }),
        c.callback.as_ref().map_or("-".to_string(), SimCallback::encode),
        encode_text(c.category.as_deref()),
        c.retarget.map_or("-".to_string(), |id| id.to_string()),
        c.spawn.map_or("-".to_string(), |army| army.to_string()),
    )
}

/// A text field (formation, blueprint, category expression): `-` for
/// none, `%` for empty, else [`escape`]d.
fn encode_text(text: Option<&str>) -> String {
    match text {
        None => "-".to_string(),
        Some("") => "%".to_string(),
        Some("-") => "%2D".to_string(),
        Some(t) => escape(t),
    }
}

/// `t` with whitespace, `%`, `;` and `=` as `%XX` per UTF-8 byte: replay
/// lines split on whitespace, script pairs on `;` and `=`, and every client
/// must read back exactly what the sender meant.
fn escape(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        if c.is_whitespace() || c.is_control() || matches!(c, '%' | ';' | '=') {
            let mut bytes = [0; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn decode_text(field: Option<&str>) -> Result<Option<String>, String> {
    match field {
        None | Some("-") => Ok(None),
        Some(e) => unescape(e).map(Some),
    }
}

fn unescape(e: &str) -> Result<String, String> {
    if e == "%" {
        return Ok(String::new());
    }
    let mut out = Vec::with_capacity(e.len());
    let mut bytes = e.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex: Vec<u8> = bytes.by_ref().take(2).collect();
            let hex = String::from_utf8_lossy(&hex);
            out.push(u8::from_str_radix(&hex, 16).map_err(|_| format!("bad escape `%{hex}`"))?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|e| format!("bad text: {e}"))
}

/// Parses an [`encode`]d line.
pub fn decode(line: &str) -> Result<Scheduled, String> {
    let f: Vec<&str> = line.split_whitespace().collect();
    let (fields, extra) = match f.len() {
        10 => (&f[..10], None),
        12..=18 => (&f[..10], Some((f[10], f[11]))),
        n => return Err(format!("expected 10 or 12 to 18 fields, got {n}: `{line}`")),
    };
    let [toggle, script, callback, category, retarget, spawn] = std::array::from_fn(|i| f.get(12 + i).copied());
    let callback = match callback {
        None | Some("-") => None,
        Some(hex) => Some(SimCallback::decode(hex)?),
    };
    let script = match script {
        None | Some("-") => None,
        // Older recordings: `key=value;...` pairs of text (hex has no `=`).
        Some(s) if s.contains('=') => {
            let mut fields = s
                .split(';')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| Ok((LuaData::string(&unescape(k)?), LuaData::string(&unescape(v)?))))
                .collect::<Result<Vec<_>, String>>()?;
            fields.sort_by(|a, b| crate::engine::sim::lua_data::key_order(&a.0, &b.0));
            Some(LuaData::Table(fields))
        }
        Some(s) => Some(LuaData::decode(&mut unhex(s)?.as_slice())?),
    };
    let toggle = match toggle {
        None | Some("-") => None,
        Some(t) => Some(match (t.as_bytes().first(), &t[1..]) {
            (Some(b'f'), v) => Toggle::FireState(v.parse().map_err(|e| format!("`{t}`: {e}"))?),
            (Some(b'p'), v) => Toggle::Paused(v == "1"),
            (Some(b'r'), v) => Toggle::RepeatQueue(v == "1"),
            (Some(b'v'), v) => Toggle::StagingVo(v == "1"),
            (Some(b'a'), v) => Toggle::AutoMode(v == "1"),
            (Some(b'u'), v) => Toggle::AutoSurfaceMode(v == "1"),
            (Some(b'c'), v) => Toggle::CancelOrder(v.parse().map_err(|e| format!("`{t}`: {e}"))?),
            (Some(b'w'), v) => Toggle::GameSpeed(v.parse().map_err(|e| format!("`{t}`: {e}"))?),
            (Some(b'q'), v) => {
                let (i, d) = v.split_once(':').ok_or_else(|| format!("bad toggle `{t}`"))?;
                Toggle::BuildCount(i.parse().map_err(|e| format!("`{t}`: {e}"))?, d.parse().map_err(|e| format!("`{t}`: {e}"))?)
            }
            (Some(b's'), v) => {
                let (b, on) = v.split_once(':').ok_or_else(|| format!("bad toggle `{t}`"))?;
                Toggle::ScriptBit(b.parse().map_err(|e| format!("`{t}`: {e}"))?, on == "1")
            }
            _ => return Err(format!("bad toggle `{t}`")),
        }),
    };
    let [tick, client, seq, army, kind, queue, formation, facing, target, units] = fields[..] else { unreachable!() };
    let num = |s: &str| s.parse::<i64>().map_err(|e| format!("`{s}`: {e}"));
    let kind = CommandKind::from_u8(num(kind)? as u8).ok_or_else(|| format!("unknown command kind {kind}"))?;
    let target = match target {
        "-" => CommandTarget::None,
        t if t.starts_with('e') => CommandTarget::Entity(num(&t[1..])? as EntityId),
        t if t.starts_with('g') => {
            let v: Vec<i64> = t[1..].split(',').map(num).collect::<Result<_, _>>()?;
            let [x, y, z] = v[..] else { return Err(format!("bad position `{t}`")) };
            CommandTarget::Ground(FxVec3 { x: Fx::from_bits(x), y: Fx::from_bits(y), z: Fx::from_bits(z) })
        }
        t => return Err(format!("bad target `{t}`")),
    };
    let units = match units {
        "-" => Vec::new(),
        u => u.split(',').map(|x| num(x).map(|v| v as EntityId)).collect::<Result<_, _>>()?,
    };
    Ok(Scheduled {
        tick: num(tick)? as u64,
        client: num(client)? as u32,
        seq: num(seq)? as u32,
        command: PlayerCommand {
            army: num(army)? as u32,
            kind,
            units,
            target,
            queue: queue == "1",
            formation: decode_text(Some(formation))?,
            facing: if facing == "-" { None } else { Some(num(facing)? as i32) },
            blueprint: decode_text(extra.map(|(b, _)| b))?,
            count: match extra {
                Some((_, c)) => num(c)? as u32,
                None => 0,
            },
            toggle,
            script,
            callback,
            category: decode_text(category)?,
            retarget: match retarget {
                None | Some("-") => None,
                Some(id) => Some(num(id)? as CommandId),
            },
            spawn: match spawn {
                None | Some("-") => None,
                Some(army) => Some(num(army)? as u32),
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script order's table of text fields (given in key order).
    fn strings(fields: &[(&str, &str)]) -> LuaData {
        LuaData::Table(fields.iter().map(|(k, v)| (LuaData::string(k), LuaData::string(v))).collect())
    }

    /// The renderer's sends and the link's takes count alike: a command
    /// sent before tick `now` is drained into `now + INPUT_DELAY`, and only
    /// once that tick has run is it acknowledged, kept or (a replay's
    /// viewer's) dropped. Nothing ticks while paused: nothing is acked.
    #[test]
    fn local_commands_are_acked_once_their_tick_runs() {
        let (tx, mut link) = channel();
        let mut stream = CommandStream::default();
        tx.send(cmd(1)).unwrap();
        tx.send(cmd(1)).unwrap();
        assert_eq!(tx.sent(), 2);
        assert_eq!(link.acked(100), 0, "not taken yet (a paused game)");
        link.drain_into(&mut stream, 5, 0, None, |_| true);
        assert_eq!(link.acked(5), 0, "runs on 6");
        assert_eq!(link.acked(6), 2);
        // A replay drops the viewer's: acked on the tick they'd have run.
        tx.send(cmd(1)).unwrap();
        link.drain_into(&mut stream, 6, 0, None, |_| false);
        assert_eq!((link.acked(6), link.acked(7)), (2, 3));
        // Networked: held, then sent as tick 12's turn.
        tx.send(cmd(1)).unwrap();
        assert_eq!(link.drain(None).len(), 1);
        assert_eq!(link.acked(11), 3, "held back: not scheduled yet");
        link.mark_scheduled(12);
        assert_eq!((link.acked(11), link.acked(12)), (3, 4));
    }

    /// An order still in the channel (a paused game's) goes where it was
    /// dragged to since; one the sim has taken doesn't.
    #[test]
    fn an_order_not_yet_taken_can_be_moved() {
        let (tx, mut link) = channel();
        tx.send(cmd(1)).unwrap();
        assert_eq!(link.drain(None).len(), 1);
        for _ in 0..3 {
            tx.send(cmd(1)).unwrap();
        }
        let to = |x: i32| CommandTarget::Ground(FxVec3 { x: Fx::from_num(x), ..FxVec3::default() });
        assert!(!tx.amend(1..=2, to(1)), "the first is taken");
        assert!(tx.amend(2..=3, to(2)) && tx.amend(3..=3, to(3)));
        let taken: Vec<CommandTarget> = link.drain(None).into_iter().map(|c| c.target).collect();
        assert_eq!(taken, [to(2), to(3), cmd(1).target]);
        assert!(!tx.amend(4..=4, to(4)));
    }

    /// One taken back does nothing if it was queued, else only clears what
    /// it was to replace; both still count as commands.
    #[test]
    fn an_order_not_yet_taken_can_be_withdrawn() {
        let (tx, mut link) = channel();
        for queue in [true, false, true] {
            tx.send(PlayerCommand { queue, ..cmd(1) }).unwrap();
        }
        assert!(tx.withdraw(1..=1) && tx.withdraw(2..=2));
        let taken = link.drain(None);
        assert!(!tx.withdraw(3..=3), "taken");
        assert!(taken[0].units.is_empty());
        assert_eq!((taken[1].kind, &taken[1].units, taken[1].queue), (CommandKind::Stop, &cmd(1).units, false));
        assert_eq!(taken[2], PlayerCommand { queue: true, ..cmd(1) });
    }

    /// In lockstep with a headless interface the sim takes only the
    /// commands it was told of; later ones wait for a later tick.
    #[test]
    fn a_limit_holds_back_commands_past_it() {
        let (tx, mut link) = channel();
        let mut stream = CommandStream::default();
        for _ in 0..3 {
            tx.send(cmd(1)).unwrap();
        }
        link.drain_into(&mut stream, 5, 0, Some(2), |_| true);
        assert_eq!(stream.take_due(6).len(), 2);
        link.drain_into(&mut stream, 6, 0, Some(2), |_| true);
        assert!(stream.is_empty(), "the third is past the limit");
        link.drain_into(&mut stream, 7, 0, Some(3), |_| true);
        assert_eq!(stream.take_due(8).len(), 1);
    }

    fn cmd(army: u32) -> PlayerCommand {
        PlayerCommand {
            army,
            kind: CommandKind::Move,
            units: vec![4, 9],
            target: CommandTarget::Ground(FxVec3 { x: Fx::from_num(410.25), y: Fx::from_num(-3), z: Fx::from_bits(0x1234_5678_9abc) }),
            queue: true,
            formation: Some("AttackFormation".into()),
            facing: Some(-90),
            blueprint: None,
            count: 0,
            toggle: None,
            script: None,
            callback: None,
            category: None,
            retarget: None,
            spawn: None,
        }
    }

    #[test]
    fn replay_lines_round_trip_exactly() {
        for c in [
            cmd(1),
            PlayerCommand { kind: CommandKind::Attack, target: CommandTarget::Entity(77), formation: None, facing: None, queue: false, ..cmd(2) },
            // A held right button's formation placements.
            PlayerCommand { kind: CommandKind::FormMove, formation: Some("GrowthFormation".into()), facing: Some(-179), ..cmd(1) },
            PlayerCommand { kind: CommandKind::FormAggressiveMove, formation: Some("AttackFormation".into()), facing: Some(180), queue: false, ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, target: CommandTarget::None, units: vec![], ..cmd(3) },
            PlayerCommand { kind: CommandKind::BuildFactory, target: CommandTarget::None, blueprint: Some("uel0101".into()), count: 5, ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::ScriptBit(3, true)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::FireState(2)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::Paused(true)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::AutoMode(true)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::AutoSurfaceMode(false)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, toggle: Some(Toggle::BuildCount(2, -5)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, units: vec![], toggle: Some(Toggle::GameSpeed(-3)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, units: vec![], toggle: Some(Toggle::GameSpeed(4)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, units: vec![], toggle: Some(Toggle::CancelOrder(4123)), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, units: vec![], target: CommandTarget::Ground(FxVec3 { x: Fx::from_num(3), y: Fx::ZERO, z: Fx::from_num(-7) }), retarget: Some(41), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Script, script: Some(strings(&[("Enhancement", "AdvancedEngineering"), ("TaskName", "EnhanceTask")])), ..cmd(1) },
            // A targeted script order (`VerifyScriptCommand`'s table).
            PlayerCommand {
                kind: CommandKind::Script,
                script: Some(LuaData::Table(vec![
                    (LuaData::string("Location"), LuaData::Table(vec![(LuaData::number(1.0), LuaData::number(12.5)), (LuaData::number(2.0), LuaData::number(0.1))])),
                    (LuaData::string("TaskName"), LuaData::string("TargetLocation")),
                    (LuaData::string("UserValidated"), LuaData::Bool(true)),
                ])),
                ..cmd(1)
            },
            PlayerCommand {
                kind: CommandKind::Stop,
                callback: Some(SimCallback {
                    func: "SpawnPing".into(),
                    args: LuaData::Table(vec![(LuaData::string("Name"), LuaData::string("a ping; with spaces")), (LuaData::string("X"), LuaData::number(0.1))]),
                    with_selection: true,
                }),
                ..cmd(1)
            },
            // Text a peer must read back exactly (a mod's names).
            PlayerCommand {
                kind: CommandKind::Script,
                script: Some(strings(&[("", "-"), ("Enhancement", "Shield Upgrade;x=1 50%"), ("Name", "tab\there é")])),
                ..cmd(1)
            },
            PlayerCommand { kind: CommandKind::FormMove, formation: Some("Attack Formation".into()), blueprint: Some("".into()), ..cmd(1) },
            PlayerCommand { kind: CommandKind::FormMove, formation: Some("-".into()), blueprint: Some("%".into()), ..cmd(1) },
            PlayerCommand { kind: CommandKind::Stop, units: vec![], blueprint: Some("uel0201".into()), spawn: Some(3), ..cmd(1) },
        ] {
            let s = Scheduled { tick: 12, client: 1, seq: 3, command: c };
            let line = encode(&s);
            assert_eq!(line.split_whitespace().count(), 18, "{line}");
            assert_eq!(decode(&line).unwrap(), s);
        }
        assert!(decode("1 2 3").is_err());
        // Older recordings (no blueprint / count) still read.
        let old = decode("12 1 3 1 2 1 - - e5 4,9").unwrap();
        assert_eq!((old.command.blueprint, old.command.count), (None, 0));
        // A category expression with spaces and a literal `%` survives the
        // whitespace-split line exactly.
        let cat = PlayerCommand { kind: CommandKind::TransportUnloadSpecificUnits, category: Some("TECH1 * LAND 100%".into()), ..cmd(1) };
        let s = Scheduled { tick: 12, client: 1, seq: 3, command: cat };
        let line = encode(&s);
        assert_eq!(line.split_whitespace().count(), 18, "{line}");
        assert_eq!(decode(&line).unwrap(), s);
        assert!(decode("12 1 3 1 25 0 - - e5 4,9 - 0 - - - TECH1%20*%20LAND").unwrap().command.category == Some("TECH1 * LAND".into()));
        assert!(decode("12 1 3 1 2 1 - - e5 4,9").unwrap().command.category.is_none(), "older lines have no category");
        assert_eq!(
            decode("12 1 3 1 23 0 - - - 4 - 0 - TaskName=EnhanceTask;Enhancement=Shield%20Upgrade").unwrap().command.script,
            Some(strings(&[("Enhancement", "Shield Upgrade"), ("TaskName", "EnhanceTask")])),
            "older lines hold a script order as text pairs"
        );
        assert!(decode("12 1 3 1 2 1 - - e5 4,9 - 0 - - - %zz").is_err(), "a bad escape fails");
        assert!(decode("12 1 3 1 2 1 - - e5 4,9 - 0 - - - -").unwrap().command.retarget.is_none(), "older lines move no command");
        assert!(decode("12 1 3 1 2 1 - - e5 4,9 - 0 - - - - -").unwrap().command.spawn.is_none(), "older lines spawn nothing");
    }

    #[test]
    fn due_commands_come_out_in_tick_client_seq_order() {
        let mut s = CommandStream::default();
        for (tick, client, seq) in [(5, 1, 0), (3, 1, 1), (3, 0, 7), (3, 1, 0), (9, 0, 0)] {
            s.schedule(Scheduled { tick, client, seq, command: cmd(client + 1) });
        }
        let due: Vec<_> = s.take_due(5).iter().map(|d| (d.tick, d.client, d.seq)).collect();
        assert_eq!(due, vec![(3, 0, 7), (3, 1, 0), (3, 1, 1), (5, 1, 0)]);
        assert!(s.take_due(8).is_empty());
        assert_eq!(s.take_due(9).len(), 1);
        assert!(s.is_empty());
    }

    #[test]
    fn link_stamps_commands_with_the_input_delay() {
        let (tx, mut link) = channel();
        tx.send(cmd(1)).unwrap();
        tx.send(cmd(2)).unwrap();
        let mut s = CommandStream::default();
        link.drain_into(&mut s, 10, 2, None, |_| true);
        assert!(s.take_due(10).is_empty(), "not before the delay");
        let due = s.take_due(10 + INPUT_DELAY);
        assert_eq!(due.iter().map(|d| (d.client, d.seq, d.command.army)).collect::<Vec<_>>(), vec![(2, 0, 1), (2, 1, 2)]);
    }
}
