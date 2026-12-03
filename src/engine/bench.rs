//! `--bench`: a whole-game benchmark's measurements. `run_ticks` hands the
//! recorder each tick's wall time (the sim step only: not pacing, not
//! waiting for a consumer); at the end it prints a summary to stdout and,
//! when asked, writes it as JSON.
//!
//! The first `warmup` ticks (armies spawning, units getting into range) are
//! timed apart from the measured ones, so the two phases don't average into
//! one number. The final checksum says whether two runs played the same
//! game: timings only compare between runs with the same checksum.
//!
//! The process's CPU and memory are sampled after every tick too (`Usage`):
//! the CPU time since the last sample over the wall time (cores busy), the
//! resident memory and the Lua heap. Sampling is outside the timed tick.
//!
//! `--bench-graph` draws the per-tick values (ms, each stage's ms, the
//! entity count, cores busy and memory) as
//! a self-contained HTML page (`write_graph`, `bench_graph.html`).
//!
//! Wall time only, for the report: nothing here reaches sim state. Only a
//! `--bench` run has a recorder, so other runs pay nothing.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mlua::prelude::*;
use serde::Serialize;

use super::sim::entity::{EntityKind, EntityWorld};
use super::watchdog::{Phase, StageTimes};

/// The entity kinds `--bench` counts every tick. Destroyed entities stay in
/// the array until compaction (`EntityWorld::compact`), so they're counted
/// apart from the live ones.
const ENTITY_KINDS: [&str; 5] = ["Units", "Projectiles", "Props", "Other", "Destroyed"];

/// `ENTITY_KINDS` counts of `world`.
fn count_kinds(world: &EntityWorld) -> [u32; ENTITY_KINDS.len()] {
    let mut n = [0u32; ENTITY_KINDS.len()];
    for e in world.iter() {
        let i = match e.kind {
            _ if e.destroyed => 4,
            EntityKind::Unit => 0,
            EntityKind::Projectile => 1,
            EntityKind::Prop => 2,
            EntityKind::Shield | EntityKind::Script => 3,
        };
        n[i] += 1;
    }
    n
}

const MIB: f64 = 1024.0 * 1024.0;

/// The process's CPU time and resident memory, read through `sysinfo`
/// (refreshing only this process: a few microseconds a tick). Its CPU time
/// is to the millisecond, so a tick's share is noisy: the summary and the
/// graph sum it over many ticks.
struct Usage {
    sys: sysinfo::System,
    pid: sysinfo::Pid,
}

impl Usage {
    fn new() -> Option<Self> {
        let pid = sysinfo::get_current_pid().ok()?;
        Some(Self { sys: sysinfo::System::new(), pid })
    }

    /// The process's CPU time so far (ms, every thread) and resident memory (bytes).
    fn sample(&mut self) -> Option<(u64, u64)> {
        self.sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[self.pid]),
            false,
            sysinfo::ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        self.sys.process(self.pid).map(|p| (p.accumulated_cpu_time(), p.memory()))
    }
}

/// What `--bench` measures, set before the session starts.
pub struct Recorder {
    case: String,
    warmup: u64,
    /// The measured ticks asked for (the game can end sooner).
    ticks: u64,
    /// When the process started: startup is from here to the first tick.
    process_start: Instant,
    first_tick: Option<Instant>,
    warmup_samples: Vec<Duration>,
    samples: Vec<Duration>,
    /// The sim's tick number of each measured sample.
    first_measured_tick: u64,
    /// Stage totals when the warmup ended.
    stage_base: Option<[Duration; Phase::COUNT]>,
    entities_peak: usize,
    /// The entity count after every tick, warmup first.
    entities: Vec<u32>,
    /// The same, by `ENTITY_KINDS` (counted after the tick's time is taken).
    entity_kinds: [Vec<u32>; ENTITY_KINDS.len()],
    /// Stage totals before the running tick, and each stage's ms in every
    /// tick (indexed by `Phase`), warmup first.
    tick_base: Option<[Duration; Phase::COUNT]>,
    stage_ms: Vec<Vec<f32>>,
    usage: Option<Usage>,
    /// The last usage sample: when, and the CPU time then.
    last_usage: Option<(Instant, u64)>,
    /// Per tick, warmup first: the CPU ms and wall ms since the last sample
    /// (their ratio is cores busy), resident memory and the Lua heap (MiB).
    cpu_ms: Vec<u32>,
    wall_ms: Vec<f32>,
    rss_mb: Vec<f32>,
    lua_mb: Vec<f32>,
    out: Option<PathBuf>,
    graph: Option<PathBuf>,
    progress: bool,
}

/// The map and the armies a run played (read from the sim's `ScenarioInfo`
/// when it ends).
#[derive(Serialize, Default)]
pub struct Game {
    /// The scenario's `name`, without a `<LOC ...>` tag ("Frostmill Ruins").
    pub map: String,
    /// The `.scmap` it plays on (`ScenarioInfo.map`).
    pub map_file: String,
    /// The players' armies (`ArmySetup`'s slots, civilians left out), and
    /// how many are AIs.
    pub armies: u32,
    pub ais: u32,
    /// The AIs' lobby keys, each once in army order ("loud").
    pub ai: Vec<String>,
    /// LOUD's AI cheat multipliers (the slots' `Mult`), each once.
    pub ai_cheat: Vec<String>,
}

impl Game {
    fn read(lua: &Lua) -> Self {
        Self::try_read(lua).unwrap_or_default()
    }

    fn try_read(lua: &Lua) -> LuaResult<Self> {
        let info: LuaTable = lua.globals().raw_get("ScenarioInfo")?;
        let name: String = info.get::<Option<String>>("name")?.unwrap_or_default();
        // `<LOC SCMP_030_Name>Frostmill Ruins`: the text after the tag.
        let map = match name.strip_prefix("<LOC").and_then(|r| r.split_once('>')) {
            Some((_, text)) => text.to_string(),
            None => name,
        };
        let mut game = Self { map, map_file: info.get::<Option<String>>("map")?.unwrap_or_default(), ..Self::default() };
        let Some(setup) = info.get::<Option<LuaTable>>("ArmySetup")? else { return Ok(game) };
        // In army order (`ArmyIndex`), not the table's.
        let mut slots: Vec<(i64, LuaTable)> = setup.pairs::<LuaValue, LuaTable>().filter_map(Result::ok).map(|(_, t)| (t.get::<Option<i64>>("ArmyIndex").ok().flatten().unwrap_or(0), t)).collect();
        slots.sort_by_key(|(i, _)| *i);
        let once = |v: &mut Vec<String>, s: String| if !s.is_empty() && !v.contains(&s) { v.push(s) };
        for (_, slot) in slots {
            // The map's civilian armies (neutral buildings) aren't players.
            if slot.get::<Option<bool>>("Civilian")?.unwrap_or(false) {
                continue;
            }
            game.armies += 1;
            if slot.get::<Option<bool>>("Human")?.unwrap_or(false) {
                continue;
            }
            game.ais += 1;
            once(&mut game.ai, slot.get::<Option<String>>("AIPersonality")?.unwrap_or_default());
            once(&mut game.ai_cheat, slot.get::<Option<LuaValue>>("Mult")?.map(|v| v.to_string().unwrap_or_default()).unwrap_or_default());
        }
        Ok(game)
    }

    /// "Frostmill Ruins (/maps/SCMP_030/SCMP_030.scmap), 8 armies, 8 AIs (loud, cheat 1.5)"
    fn text(&self) -> String {
        let mut what = self.ai.clone();
        if !self.ai_cheat.is_empty() {
            what.push(format!("cheat {}", self.ai_cheat.join("/")));
        }
        let what = if what.is_empty() { String::new() } else { format!(" ({})", what.join(", ")) };
        let file = if self.map_file.is_empty() { String::new() } else { format!(" ({})", self.map_file) };
        format!("{}{file}, {} armies, {} AIs{what}", self.map, self.armies, self.ais)
    }
}

/// The summary, as printed and as `--bench-out` writes it.
#[derive(Serialize)]
pub struct Report {
    pub case: String,
    pub warmup_ticks: u64,
    pub ticks_asked: u64,
    pub ticks: u64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub worst_ms: f64,
    pub worst_tick: u64,
    pub warmup_mean_ms: f64,
    /// Each stage's mean ms/tick over the measured ticks, slowest first.
    pub stages: Vec<(String, f64)>,
    pub startup_s: f64,
    pub wall_s: f64,
    pub checksum: String,
    pub entities_peak: usize,
    /// The process's mean cores busy over the measured ticks (CPU time over
    /// wall time, every thread: 1.0 is one core flat out).
    pub cpu_cores: f64,
    /// The most resident memory and Lua heap seen after a tick (MiB).
    pub rss_peak_mb: f64,
    pub lua_peak_mb: f64,
    pub machine: Machine,
    /// The map and who played it.
    pub game: Game,
    /// Every tick's ms, warmup first (JSON only: for plotting a run).
    pub tick_ms: Vec<f32>,
    /// The entity count after every tick, warmup first (as `tick_ms`).
    pub entities: Vec<u32>,
    /// The same by kind (`ENTITY_KINDS`, which add up to `entities`).
    pub entity_kinds: Vec<(String, Vec<u32>)>,
    /// Each stage's ms in every tick, warmup first (as `tick_ms`; to the
    /// microsecond), for the stages that took any time, in `Phase` order.
    pub stage_ms: Vec<(String, Vec<f32>)>,
    /// Per tick (as `tick_ms`): the process's CPU ms and wall ms since the
    /// last tick's sample (sum them over a stretch for cores busy), its
    /// resident memory and the Lua heap in MiB. Empty when unreadable.
    pub cpu_ms: Vec<u32>,
    pub wall_ms: Vec<f32>,
    pub rss_mb: Vec<f32>,
    pub lua_mb: Vec<f32>,
}

#[derive(Serialize)]
pub struct Machine {
    pub build: String,
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub threads: usize,
    /// Installed memory (GiB), and its type ("DDR4") and speed (MHz) where
    /// the machine tells (`hardware::ram`: not the speed on Apple silicon,
    /// neither on Linux unless root).
    pub ram_gb: f64,
    pub ram_type: Option<String>,
    pub ram_mhz: Option<u32>,
    /// The GPU the game would draw with (`hardware::gpu`; the bench itself
    /// draws nothing).
    pub gpu: Option<String>,
}

impl Machine {
    fn this() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
        sys.refresh_memory();
        let ram = crate::hardware::ram();
        Self {
            build: concat!(env!("CARGO_PKG_VERSION"), "+", env!("RTS_BUILD_ID")).to_string(),
            os: sysinfo::System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_string()),
            arch: std::env::consts::ARCH.to_string(),
            cpu: sys.cpus().first().map_or_else(|| "unknown".to_string(), |c| c.brand().trim().to_string()),
            threads: std::thread::available_parallelism().map_or(0, |n| n.get()),
            ram_gb: (sys.total_memory() as f64 / (1u64 << 30) as f64 * 10.0).round() / 10.0,
            ram_type: ram.kind,
            ram_mhz: ram.mhz,
            gpu: crate::hardware::gpu(),
        }
    }

    /// "64 GB LPDDR5", "32 GB DDR4 3200 MHz", "16 GB": the memory, with as
    /// much of its type and speed as is known.
    fn ram_text(&self) -> String {
        let mut text = format!("{} GB", self.ram_gb);
        if let Some(kind) = &self.ram_type {
            text += &format!(" {kind}");
        }
        if let Some(mhz) = self.ram_mhz {
            text += &format!(" {mhz} MHz");
        }
        text
    }
}

impl Recorder {
    /// `case` names the run in the report; `warmup` ticks then `ticks`
    /// measured ones; `out` is `--bench-out`'s file, `graph` `--bench-graph`'s.
    pub fn new(case: &str, warmup: u64, ticks: u64, process_start: Instant, out: Option<PathBuf>, graph: Option<PathBuf>) -> Self {
        Self {
            case: case.to_string(),
            warmup,
            ticks,
            process_start,
            first_tick: None,
            warmup_samples: Vec::with_capacity(warmup as usize),
            samples: Vec::with_capacity(ticks as usize),
            first_measured_tick: warmup + 1,
            stage_base: None,
            entities_peak: 0,
            entities: Vec::with_capacity((warmup + ticks) as usize),
            entity_kinds: std::array::from_fn(|_| Vec::with_capacity((warmup + ticks) as usize)),
            tick_base: None,
            stage_ms: (0..Phase::COUNT).map(|_| Vec::with_capacity((warmup + ticks) as usize)).collect(),
            usage: Usage::new(),
            last_usage: None,
            cpu_ms: Vec::with_capacity((warmup + ticks) as usize),
            wall_ms: Vec::with_capacity((warmup + ticks) as usize),
            rss_mb: Vec::with_capacity((warmup + ticks) as usize),
            lua_mb: Vec::with_capacity((warmup + ticks) as usize),
            out,
            graph,
            progress: std::io::stderr().is_terminal(),
        }
    }

    /// Before tick `tick` runs.
    pub fn before(&mut self, tick: u64, lua: &Lua) {
        if self.first_tick.is_none() {
            let now = Instant::now();
            self.first_tick = Some(now);
            self.last_usage = self.usage.as_mut().and_then(Usage::sample).map(|(cpu, _)| (now, cpu));
        }
        self.tick_base = lua.app_data_ref::<StageTimes>().map(|t| t.run_totals());
        if tick == self.first_measured_tick {
            self.stage_base = self.tick_base;
        }
    }

    /// After tick `tick`, which took `took`.
    pub fn after(&mut self, tick: u64, took: Duration, lua: &Lua) {
        if tick <= self.warmup {
            self.warmup_samples.push(took);
        } else {
            self.samples.push(took);
        }
        let (entities, kinds) = lua.app_data_ref::<EntityWorld>().map_or((0, [0; ENTITY_KINDS.len()]), |w| (w.len(), count_kinds(&w)));
        for (series, n) in self.entity_kinds.iter_mut().zip(kinds) {
            series.push(n);
        }
        self.entities_peak = self.entities_peak.max(entities);
        self.entities.push(u32::try_from(entities).unwrap_or(u32::MAX));
        if let (Some(base), Some(end)) = (self.tick_base, lua.app_data_ref::<StageTimes>().map(|t| t.run_totals())) {
            for (i, series) in self.stage_ms.iter_mut().enumerate() {
                series.push(to_us(ms(end[i].saturating_sub(base[i]))));
            }
        }
        self.sample_usage(lua);
        if self.progress && tick % 20 == 0 {
            let (phase, done, of) = if tick <= self.warmup { ("warmup", tick, self.warmup) } else { ("measuring", tick - self.warmup, self.ticks) };
            eprint!("\r  {} {phase} {done}/{of}  {:.1} ms/tick  {entities} entities   ", self.case, ms(took));
        }
    }

    /// The process's CPU and memory after a tick.
    fn sample_usage(&mut self, lua: &Lua) {
        let (Some(usage), Some((then, cpu_then))) = (self.usage.as_mut(), self.last_usage) else { return };
        let Some((cpu, rss)) = usage.sample() else { return };
        let now = Instant::now();
        self.cpu_ms.push(u32::try_from(cpu.saturating_sub(cpu_then)).unwrap_or(u32::MAX));
        self.wall_ms.push(to_us(ms(now - then)));
        self.rss_mb.push(mb(rss as f64));
        self.lua_mb.push(mb(lua.used_memory() as f64));
        self.last_usage = Some((now, cpu));
    }

    /// The run ended (all its ticks, or the game ended): the summary.
    pub fn finish(self, checksum: u64, lua: &Lua) -> Report {
        if self.progress {
            eprint!("\r{:80}\r", "");
        }
        let now = Instant::now();
        let first_tick = self.first_tick.unwrap_or(now);
        let stages = match (self.stage_base, lua.app_data_ref::<StageTimes>().map(|t| t.run_totals())) {
            (Some(base), Some(end)) if !self.samples.is_empty() => {
                let n = self.samples.len() as f64;
                let mut rows: Vec<(String, f64)> = (0..Phase::COUNT)
                    .map(|i| (format!("{:?}", Phase::at(i)), ms(end[i].saturating_sub(base[i])) / n))
                    .filter(|r| r.1 > 0.0005)
                    .collect();
                rows.sort_by(|a, b| b.1.total_cmp(&a.1));
                rows
            }
            _ => Vec::new(),
        };
        let mut sorted = self.samples.clone();
        sorted.sort();
        let pct = |p: f64| sorted.get(((sorted.len() as f64 * p).ceil() as usize).saturating_sub(1)).map_or(0.0, |d| ms(*d));
        let (worst_i, worst) = self.samples.iter().enumerate().max_by_key(|s| *s.1).map_or((0, Duration::ZERO), |(i, d)| (i, *d));
        let mean = |s: &[Duration]| if s.is_empty() { 0.0 } else { ms(s.iter().sum()) / s.len() as f64 };
        // Cores busy over the measured ticks (all of them when the usage
        // samples are short: one went unread).
        let measured = if self.cpu_ms.len() == self.warmup_samples.len() + self.samples.len() { self.warmup_samples.len() } else { 0 };
        let cpu: f64 = self.cpu_ms[measured.min(self.cpu_ms.len())..].iter().map(|v| f64::from(*v)).sum();
        let wall: f64 = self.wall_ms[measured.min(self.wall_ms.len())..].iter().map(|v| f64::from(*v)).sum();
        let peak = |s: &[f32]| s.iter().fold(0.0f64, |a, v| a.max(f64::from(*v)));
        let report = Report {
            case: self.case,
            warmup_ticks: self.warmup_samples.len() as u64,
            ticks_asked: self.ticks,
            ticks: self.samples.len() as u64,
            mean_ms: mean(&self.samples),
            p50_ms: pct(0.50),
            p95_ms: pct(0.95),
            p99_ms: pct(0.99),
            worst_ms: ms(worst),
            worst_tick: self.first_measured_tick + worst_i as u64,
            warmup_mean_ms: mean(&self.warmup_samples),
            stages,
            startup_s: (first_tick - self.process_start).as_secs_f64(),
            wall_s: (now - self.process_start).as_secs_f64(),
            checksum: format!("{checksum:016x}"),
            entities_peak: self.entities_peak,
            cpu_cores: if wall > 0.0 { cpu / wall } else { 0.0 },
            rss_peak_mb: peak(&self.rss_mb),
            lua_peak_mb: peak(&self.lua_mb),
            machine: Machine::this(),
            game: Game::read(lua),
            tick_ms: self.warmup_samples.iter().chain(&self.samples).map(|d| to_us(ms(*d))).collect(),
            entities: self.entities,
            entity_kinds: ENTITY_KINDS.iter().zip(self.entity_kinds).map(|(k, s)| (k.to_string(), s)).collect(),
            stage_ms: self.stage_ms.into_iter().enumerate()
                .filter(|(_, s)| s.iter().any(|v| *v > 0.0))
                .map(|(i, s)| (format!("{:?}", Phase::at(i)), s))
                .collect(),
            cpu_ms: self.cpu_ms,
            wall_ms: self.wall_ms,
            rss_mb: self.rss_mb,
            lua_mb: self.lua_mb,
        };
        println!("{}", report.text());
        if let Some(path) = &self.out {
            match serde_json::to_string_pretty(&report) {
                Ok(json) => match std::fs::write(path, json + "\n") {
                    Ok(()) => tracing::info!(path = %path.display(), "bench: wrote the summary"),
                    Err(e) => tracing::error!("--bench-out {}: {e}", path.display()),
                },
                Err(e) => tracing::error!("--bench-out: {e}"),
            }
        }
        if let Some(path) = &self.graph {
            // The report's own JSON (a `Value` would widen every f32 to f64's
            // digits).
            match serde_json::to_string(&report).map_err(std::io::Error::from).and_then(|json| write_graph_json(path, &format!("[{json}]"))) {
                Ok(()) => tracing::info!(path = %path.display(), "bench: wrote the graph"),
                Err(e) => tracing::error!("--bench-graph {}: {e}", path.display()),
            }
        }
        report
    }
}

/// Writes `reports` (`Report`s as JSON: one case, or `--bench all`'s every
/// case) as one HTML page graphing each case's ms per tick and entity
/// count. The page is self-contained: the data is inside it.
pub fn write_graph(path: &std::path::Path, reports: &[serde_json::Value]) -> std::io::Result<()> {
    write_graph_json(path, &serde_json::to_string(reports)?)
}

/// `write_graph` from the reports' JSON array.
fn write_graph_json(path: &std::path::Path, reports: &str) -> std::io::Result<()> {
    std::fs::write(path, graph_html(reports))
}

fn graph_html(reports: &str) -> String {
    // Inside a <script> element: `</` must not end it.
    include_str!("bench_graph.html").replace("/*DATA*/[]", &reports.replace("</", "<\\/"))
}

impl Report {
    /// The printed summary.
    pub fn text(&self) -> String {
        let m = &self.machine;
        let short = if self.ticks < self.ticks_asked { format!(" (the game ended after {} of {})", self.ticks, self.ticks_asked) } else { String::new() };
        let stages = self.stages.iter().take(8).map(|(s, v)| format!("{s}={v:.2}")).collect::<Vec<_>>().join(" ");
        let warmup = if self.warmup_ticks > 0 { format!("\n  warmup    mean {:.2} ms/tick", self.warmup_mean_ms) } else { String::new() };
        let process = if self.rss_peak_mb > 0.0 {
            let share = if m.threads > 0 { format!(" ({:.0}% of {} threads)", 100.0 * self.cpu_cores / m.threads as f64, m.threads) } else { String::new() };
            format!("\n  process   {:.2} cores busy{share}, memory at most {:.0} MiB (Lua heap {:.0} MiB)", self.cpu_cores, self.rss_peak_mb, self.lua_peak_mb)
        } else {
            String::new()
        };
        format!(
            "bench {}: {} ticks after {} warmup{short}, {} entities at most\n\
             \x20 game      {}\n\
             \x20 ms/tick   mean {:.2}  p50 {:.2}  p95 {:.2}  p99 {:.2}  worst {:.2} (tick {}){warmup}\n\
             \x20 stages    {stages}{process}\n\
             \x20 time      startup {:.1} s, whole run {:.1} s\n\
             \x20 checksum  {}  (runs only compare when this matches)\n\
             \x20 machine   {}, {} threads, {}, {}{} {}, build {}",
            self.case, self.ticks, self.warmup_ticks, self.entities_peak,
            self.game.text(),
            self.mean_ms, self.p50_ms, self.p95_ms, self.p99_ms, self.worst_ms, self.worst_tick,
            self.startup_s, self.wall_s,
            self.checksum,
            m.cpu, m.threads, m.ram_text(), m.gpu.as_ref().map_or_else(String::new, |g| format!("GPU {g}, ")), m.os, m.arch, m.build,
        )
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Bytes to MiB, to a tenth.
fn mb(bytes: f64) -> f32 {
    ((bytes / MIB * 10.0).round() / 10.0) as f32
}

/// `ms` to the microsecond, for the per-tick series (shorter JSON).
fn to_us(ms: f64) -> f32 {
    ((ms * 1000.0).round() / 1000.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_kinds_cover_every_entity() {
        use crate::engine::api::blueprints::BlueprintKind;
        use crate::engine::sim::math::{FxQuat, FxVec3};
        let mut w = EntityWorld::default();
        let ids: Vec<_> = [EntityKind::Unit, EntityKind::Unit, EntityKind::Projectile, EntityKind::Prop, EntityKind::Script]
            .map(|kind| w.spawn(kind, BlueprintKind::Unit, String::new(), None, FxVec3::default(), FxQuat::IDENTITY))
            .into();
        assert_eq!(count_kinds(&w), [2, 1, 1, 1, 0]);
        // A destroyed unit counts as destroyed until compaction removes it.
        w.destroy(ids[0]);
        assert_eq!(count_kinds(&w), [1, 1, 1, 1, 1]);
    }

    #[test]
    fn the_graph_carries_the_data_inside_its_script() {
        let report = serde_json::json!({ "case": "air</script>", "tick_ms": [1.5, 2.0], "entities": [10, 12], "stage_ms": [["Movement", [0.5, 0.75]]], "cpu_ms": [3, 4], "rss_mb": [512.5, 520.0] });
        let html = graph_html(&serde_json::to_string(&[report]).unwrap());
        assert!(!html.contains("/*DATA*/"));
        assert!(html.contains(r#""tick_ms":[1.5,2.0]"#));
        assert!(html.contains(r#""entities":[10,12]"#));
        assert!(html.contains(r#""stage_ms":[["Movement",[0.5,0.75]]]"#));
        assert!(html.contains(r#""cpu_ms":[3,4]"#));
        assert!(html.contains(r#""rss_mb":[512.5,520.0]"#));
        // Only the page's own closing tag.
        assert_eq!(html.matches("</script>").count(), include_str!("bench_graph.html").matches("</script>").count());
    }
}
