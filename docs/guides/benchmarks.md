# Benchmarks

## Criterion benches

`benches/engine.rs` holds the [criterion](https://github.com/bheisler/criterion.rs) benches for the hot paths: per-tick and per-unit sim code, and the startup pipeline.

```sh
cargo bench                          # every bench (release build; takes a while)
cargo bench -- scheduler             # only benches whose name contains "scheduler"
cargo bench -- 'sim/tick'            # a group, by its name prefix
FAF_REPO=/path/to/fa cargo bench     # FAF's Lua somewhere other than ../fa
```

The script and blueprint benches read FAF's Lua from `../fa` (or `FAF_REPO`), and a few read the game data beside the repo. Without them, those benches fail, naming the missing path.

Every bench function is listed in `criterion_group!` at the end of the file. Bench names start with their area (`scripts/compile Unit.lua`, `movement/...`, `sim/tick/1000 threads + sync`), and that name is what the filter matches.

### Comparing a change

Criterion compares each run with the previous one on the same machine (history in `target/criterion`). To compare a change properly, save a baseline from `develop` first:

```sh
git switch develop && cargo bench -- movement --save-baseline develop
git switch my-branch && cargo bench -- movement --baseline develop
```

Criterion then reports each bench's change and whether it's significant. Numbers only mean something against a baseline from the same machine. Keep the machine quiet while it runs (check `uptime`): a busy machine moves results by 10% or more, in both directions.

### Adding a bench

Add or extend a bench whenever you add or change per-tick, per-unit or startup code (see [CONTRIBUTING.md](../../CONTRIBUTING.md)), and add its function to `criterion_group!` at the end of `benches/engine.rs`. Don't bench one-off setters. `cargo check --benches` (part of the pre-merge checks) makes sure the benches still compile.

## Whole-game benchmark (`--bench`)

`--bench <case>` runs one of the stress tests headless as a benchmark: a fixed map, script, seed and length, then a summary on stdout:

```sh
cargo run --release -- --bench land                 # one case
cargo run --release -- --bench all                  # air, land, air-duel, ai in turn, then a table
cargo run --release -- --bench air --ticks 200      # fewer measured ticks
cargo run --release -- --bench land --bench-out a.json   # the summary as JSON too
cargo run --release -- --bench all --bench-graph b.html  # graphs of every case on one page
```

| Case | What |
|---|---|
| `air` | `air.lua` on `stress_63`: 63 armies of 1000 fighters, one dogfight |
| `land` | `land.lua` on `stress_63`: 63 armies of 1000 tanks and 10 experimentals |
| `air-duel` | `air_duel.lua` on Seton's Clutch: two armies of 10,000 fighters |
| `ai` | a 60-minute 4v4 of the base AI (FAF's default) on Seton's Clutch: a whole game's economy, building and fighting. With LOUD's init file it's LOUD's AI: `--init <LOUD init file> --vault <folder with maps/> --bench ai` (LOUD mounts no base-game maps itself, so the map comes from `--vault`, which this case keeps). `--map`, `--ai`, `--ai-cheat` and `--armies` run it on another map or with another AI (`--bench ai --map /maps/SCMP_030/scmp_030_scenario.lua --ai loud --ai-cheat 1.5`), still headless with the fixed seed and length; the report is then named after them (`ai scmp_030 loud cheat 1.5`) |

```
bench ai: 36000 ticks after 0 warmup, 17348 entities at most
  game      Seton's Clutch (/maps/SCMP_009/SCMP_009.scmap), 8 armies, 8 AIs (adaptive)
  ms/tick   mean 8.88  p50 9.09  p95 14.68  p99 20.22  worst 57.63 (tick 24199)
  stages    LuaThreads=4.15 Movement=2.31 Construction=0.91 Weapons=0.46 Intel=0.41 Projectiles=0.21 LuaGc=0.16 Threat=0.07
  process   2.44 cores busy (14% of 18 threads), memory at most 1082 MiB (Lua heap 325 MiB)
  time      startup 1.5 s, whole run 321.2 s
  checksum  5cd0ba4cf3c76ad5  (runs only compare when this matches)
  machine   Apple M5 Pro, 18 threads, 64 GB LPDDR5, GPU Apple M5 Pro, macOS 27.0.1 aarch64, build 0.3.1+311fb22b
```

- **Game**: the map's name and file, the players' armies (civilians left out) and how many are AIs, with their AI keys and LOUD's cheat multiplier (`--ai-cheat`). `--bench-out` has it as `game`, and the graph page shows it under the case's name.
- **Warmup** (the stress scripts): the first ticks (armies spawning, one a tick) are timed apart from the measured ones, so the two phases don't average into one number. `--ticks` sets only the measured ticks.
- **Checksum**: the sim state at the end. Two runs only compare when it matches: a different checksum means a different battle (a sim change, not just a speed change), and "faster" may only mean the units died sooner.
- **Worst ticks** are usually the sim's full Lua collection, every 100 ticks (`sim::gc::EVERY`).
- **Stages**: each tick stage's mean ms over the measured ticks (`watchdog::StageTimes`), slowest first.
- **Process**: the whole process's CPU time over the measured ticks' wall time, as cores busy (1.0 is one core flat out; the share is of the machine's threads), and the most resident memory and Lua heap seen after a tick. They're read through `sysinfo` after each tick, outside the timed part. CPU time is only to the millisecond, so it's only meaningful summed over many ticks. A low share with a slow tick means the time goes to serial work. The line is left out when the process can't be read. `--bench all`'s table has the cores and the most memory as columns.
- **Machine**: the CPU, its threads, the memory, the GPU, the OS and the build (`machine` in the JSON, with `ram_gb`, `ram_type`, `ram_mhz` and `gpu`). The memory's type and speed (`32 GB DDR4 3200 MHz`) come from the firmware on Windows and Linux, where Linux only lets root read them, and from `system_profiler` on macOS, where Apple silicon gives the type but no speed; what can't be read is left out. The GPU is the one the game would draw with (the bench draws nothing), left out on a machine without one. `src/hardware.rs`.
- The console shows only errors and a progress line; the log file (`--log`) has everything, including the usual `stage ms` lines.
- `--bench-out` adds every tick's ms (`tick_ms`), each stage's ms (`stage_ms`: `[stage, [ms...]]` for the stages that took any time) entity count (`entities`, and by kind in `entity_kinds`: live units, projectiles, props, other, and destroyed entities still in the array until compaction), the process's CPU ms and wall ms since the last tick's sample (`cpu_ms`, `wall_ms`: sum each over a stretch and divide for cores busy), and its resident memory and Lua heap in MiB (`rss_mb`, `lua_mb`), warmup first; `--bench all --bench-out` writes an array of every case's summary.
- `--bench-graph FILE.html` draws them: a self-contained page per run (`--bench all`: every case on one page) with the summary, ms per tick (warmup shaded, the p95 line), the same split by stage (stacked; the seven usually slowest stages each keep one colour, the rest are summed as Other) the entities stacked by kind (the grey sawtooth on top is destroyed entities awaiting compaction), cores busy (over at least 10 ticks a point; a dashed line at the machine's threads when the line gets that high) and memory (resident and Lua heap), all on one tick axis with one hover readout, and each stage's share. Long runs are drawn in buckets of whole GC periods (100 ticks for the AI game): each bucket's mean as the line, its fastest to slowest tick as the band. The page is `src/engine/bench_graph.html`.
- The stress tests are found in a download's `stress-tests/` folder or the repo's `dev/scenes/stress` (with `dev/vault`), in the working folder or beside the program. The cases' lengths are in `src/bench.rs`; the engine side is `src/engine/bench.rs`.

Compare builds as with criterion: the same case on the same quiet machine, before and after, ideally alternating.

## Whole-game runs

Criterion times one function at a time. For the cost of a whole game, run a headless game in release. Its log has a `stage ms` line every 1000 ticks with each sim stage's ms/tick, the worst tick and its stages, and the path searches:

```sh
cargo run --release -- --headless --no-audio --ticks 3000
grep "stage ms" game.log
```

- **Stress maps** (`dev/scenes/stress/`: thousands of units per army, head-on battles, a city of structures): commands in [running.md](running.md#stress-maps-manual).
- **Long AI games**: [running.md](running.md#long-ai-games-manual).
- **Where the time goes inside a tick or a frame**: Tracy ([running.md](running.md#profiling-with-tracy)).

Compare runs the same way as the benches: the same command on the same machine, before and after, ideally alternating the two builds.

Results recorded during development are in [docs/archive/benchmark-results.md](../archive/benchmark-results.md).
