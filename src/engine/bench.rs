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
//! `--bench-graph` draws the per-tick values (ms, each stage's ms and the
//! entity count) as
//! a self-contained HTML page (`write_graph`, `bench_graph.html`).
//!
//! Wall time only, for the report: nothing here reaches sim state. Only a
//! `--bench` run has a recorder, so other runs pay nothing.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mlua::Lua;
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
    out: Option<PathBuf>,
    graph: Option<PathBuf>,
    progress: bool,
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
    pub machine: Machine,
    /// Every tick's ms, warmup first (JSON only: for plotting a run).
    pub tick_ms: Vec<f32>,
    /// The entity count after every tick, warmup first (as `tick_ms`).
    pub entities: Vec<u32>,
    /// The same by kind (`ENTITY_KINDS`, which add up to `entities`).
    pub entity_kinds: Vec<(String, Vec<u32>)>,
    /// Each stage's ms in every tick, warmup first (as `tick_ms`; to the
    /// microsecond), for the stages that took any time, in `Phase` order.
    pub stage_ms: Vec<(String, Vec<f32>)>,
}

#[derive(Serialize)]
pub struct Machine {
    pub build: String,
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub threads: usize,
}

impl Machine {
    fn this() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
        Self {
            build: concat!(env!("CARGO_PKG_VERSION"), "+", env!("RTS_BUILD_ID")).to_string(),
            os: sysinfo::System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_string()),
            arch: std::env::consts::ARCH.to_string(),
            cpu: sys.cpus().first().map_or_else(|| "unknown".to_string(), |c| c.brand().trim().to_string()),
            threads: std::thread::available_parallelism().map_or(0, |n| n.get()),
        }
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
            out,
            graph,
            progress: std::io::stderr().is_terminal(),
        }
    }

    /// Before tick `tick` runs.
    pub fn before(&mut self, tick: u64, lua: &Lua) {
        if self.first_tick.is_none() {
            self.first_tick = Some(Instant::now());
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
        if self.progress && tick % 20 == 0 {
            let (phase, done, of) = if tick <= self.warmup { ("warmup", tick, self.warmup) } else { ("measuring", tick - self.warmup, self.ticks) };
            eprint!("\r  {} {phase} {done}/{of}  {:.1} ms/tick  {entities} entities   ", self.case, ms(took));
        }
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
            machine: Machine::this(),
            tick_ms: self.warmup_samples.iter().chain(&self.samples).map(|d| to_us(ms(*d))).collect(),
            entities: self.entities,
            entity_kinds: ENTITY_KINDS.iter().zip(self.entity_kinds).map(|(k, s)| (k.to_string(), s)).collect(),
            stage_ms: self.stage_ms.into_iter().enumerate()
                .filter(|(_, s)| s.iter().any(|v| *v > 0.0))
                .map(|(i, s)| (format!("{:?}", Phase::at(i)), s))
                .collect(),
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
        format!(
            "bench {}: {} ticks after {} warmup{short}, {} entities at most\n\
             \x20 ms/tick   mean {:.2}  p50 {:.2}  p95 {:.2}  p99 {:.2}  worst {:.2} (tick {}){warmup}\n\
             \x20 stages    {stages}\n\
             \x20 time      startup {:.1} s, whole run {:.1} s\n\
             \x20 checksum  {}  (runs only compare when this matches)\n\
             \x20 machine   {}, {} threads, {} {}, build {}",
            self.case, self.ticks, self.warmup_ticks, self.entities_peak,
            self.mean_ms, self.p50_ms, self.p95_ms, self.p99_ms, self.worst_ms, self.worst_tick,
            self.startup_s, self.wall_s,
            self.checksum,
            m.cpu, m.threads, m.os, m.arch, m.build,
        )
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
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
        let report = serde_json::json!({ "case": "air</script>", "tick_ms": [1.5, 2.0], "entities": [10, 12], "stage_ms": [["Movement", [0.5, 0.75]]] });
        let html = graph_html(&serde_json::to_string(&[report]).unwrap());
        assert!(!html.contains("/*DATA*/"));
        assert!(html.contains(r#""tick_ms":[1.5,2.0]"#));
        assert!(html.contains(r#""entities":[10,12]"#));
        assert!(html.contains(r#""stage_ms":[["Movement",[0.5,0.75]]]"#));
        // Only the page's own closing tag.
        assert_eq!(html.matches("</script>").count(), include_str!("bench_graph.html").matches("</script>").count());
    }
}
