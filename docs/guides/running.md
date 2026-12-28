# Running the engine

Every command runs from the repo root. The engine uses the sibling checkouts `../fa` (FAF's Lua) and
`../Supreme Commander Forged Alliance` (the game data) when they're there. Otherwise it looks for the
FAF Lua the tests cached, the FAF client, and Steam and GOG installs, or takes `--fa <DIR>` /
`--game-dir <DIR>` ([packaging.md](packaging.md)). It logs to `game.log`, and the window's **Logs**
panel shows the same lines.

Without `../fa`, the pinned copy the tests cached comes before an installed FAF client, so `cargo run`
plays the version the tests and goldens use. Until a test has cached it, an installed FAF client is
used, which can be another version ([testing.md](testing.md#game-data)).

`cargo run -- --help` lists every option. A mistyped option is an error with a suggestion, never
silently ignored.

Tests have their own guide: [testing.md](testing.md).

## Quick start

```sh
cargo run                                   # the main menu
cargo run -- --game-type base               # on the base game's Lua (the campaign); also faf, faf-coop-campaigns, loud
cargo run -- --session                      # straight into a skirmish: Seton's Clutch, AIs, 1x speed
cargo run -q -- --headless --ticks 400      # 40 game seconds with no window, as fast as possible
grep -n ERROR game.log                      # the first error
cargo test                                  # every test
```

## Build profiles

| Profile | Command | Use |
|---|---|---|
| `dev` | `cargo run` | Day-to-day work. Our crate at opt-level 1 with full debug info; dependencies optimised (opt-level 3, no debug info). Quick rebuilds |
| `test` | `cargo test` | The test suites, at opt-level 3 so the heavy ones run fast |
| `release` | `cargo run --release` | Long runs, censuses, benches and Tracy. No LTO and incremental, so still quick to rebuild |
| `dist` | `cargo build --profile dist` | Shipping builds: thin LTO, one codegen unit. Slow to build; binary in `target/dist/` |
| `dev-cranelift` | `cargo run --profile dev-cranelift` | Debug builds with the Cranelift backend; `cargo watch-cranelift` rebuilds and runs on save |

Timings shown in a `dev` build (ms/tick, frame times) are debug numbers: measure in `release`.
`Cargo.toml` has a commented `debug = "line-tables-only"` for our crate in `dev`: slightly faster
rebuilds, but no local variables in the debugger.

**Faster linking on Apple silicon.** Homebrew's `ld64.lld` links noticeably faster than the default
linker. `brew install lld`, then add this to your own `~/.cargo/config.toml` (not the repo's, which
would break machines without it):

```toml
[target.aarch64-apple-darwin]
linker = "/opt/homebrew/bin/ld64.lld"
rustflags = ["-C", "linker-flavor=ld64.lld"]
```

## Windowed

```sh
cargo run                                   # the main menu (FAF's front end; no session yet)
cargo run -- --session                      # skip the menu: default skirmish, Seton's Clutch, adaptive AIs, 1x speed
cargo run -- --session --speed max          # sim as fast as it can go
cargo run -- --session --speed 4            # 4x (any multiplier: 0.25, 0.5, 2, 16, ...)
cargo run -- --script dev/scenes/fight.lua         # plus a staged 2v2 tank fight in mid-map
cargo run -- --overlay paths,ranges         # start with debug overlays on
cargo run -- --player 1                     # play army 1 (human slot with its ACU); the other army is the AI
cargo run -- --player 1 --record my.rtsreplay  # ... recorded to my.rtsreplay (every windowed game is recorded anyway)
cargo run -- --replay replays/Player/2026-10-11_08-30-05_scmp_009.rtsreplay   # watch a recorded game
cargo run -- --vault ../faf-vault --map /maps/monument_valley_63/monument_valley_63_scenario.lua --auto-teams north-south --player 1
                                            # 63-army showcase, north against south (63: the engine's army limit;
                                            # FAF's lobby has 16 slots)
cargo run -- --auto-teams left-right        # teams by start position, as FAF's lobby AutoTeams option:
                                            # north-south (tvsb), left-right (lvsr), odd-even (pvsi); replaces --teams
```

A plain `cargo run` opens FAF's main menu after the logo and intro movies, as the real game starts
(Esc, Enter, Space or a click skips to the intro, then to the menu; the game's `/nomovie` leaves
them out). From there, Skirmish opens FAF's
lobby, and LAN / Direct Connect play over the network
([networking.md](../architecture/networking.md)); FAF's online services aren't supported.
`--session` skips the menu and starts the game the options describe. Any session option (`--map`,
`--armies`, `--script`, `--player`, `--replay`, ...) and `--headless` imply `--session`. The window
opens at 1024×768, SupCom's minimum resolution.

Without `--player` you watch the AIs, but you can still select and order any army's units: a
session started without a lobby has cheats on. An observer in a lobby game without cheats only
watches, as in moho: the sim refuses any command for an army the sending client doesn't play. As in
the real game, clicking an army's line in the score board shows the game as that army (its fog of
war, economy and commanders; its units can be selected but take no orders), and the Observer line
goes back to every army. A player in a live game keeps their own army's view (cheats aside).

### Controls

| Input | Action |
|---|---|
| WASD / arrow keys / the window's edges (Ctrl: 4x faster), middle-drag | pan |
| Alt-Tab, or a pop-up such as Options | free the cursor, which a game holds in the window (the Lock ... Cursor To Window options) |
| mouse wheel | an eased zoom, in toward the cursor and out about the middle of the view; straight down when zoomed out, tilting to 40 degrees close in (moho's camera curve) |
| left-click / left-drag | select a unit / box-select (shift adds; click empty ground to clear) |
| double-click | every unit of that type (and army) on screen |
| right-click | order by what's under the cursor: attack an enemy, reclaim a prop (engineers), repair a damaged / guard an own unit, else move |
| hold right (half a second), then let go | place a formation (moho's): the units' yellow ghosts show at their slots round the press point, all facing the formation's way (their strategic icons instead when zoomed out past the meshes); move the mouse to turn it, left-click while holding to switch between `AttackFormation` (wide, shallow) and `GrowthFormation` (narrower, deeper), kept for the next one; letting go moves the selection there in that layout (Alt: attack-move). A quicker release is a plain right-click |
| shift + order | queue it after the current orders |
| alt + right-click, or `T` then click | attack-move (on an enemy: attack it; on a tree or rock: the ground there; selected factories take it as their rally) |
| `P` then click | patrol |
| `H` | stop |
| ctrl/cmd + 0-9, 0-9 (twice: centre camera), shift + 0-9 | set / recall / add to a control group |
| Esc | cancel an armed order, else clear the selection |
| `+` / `-` | game speed up / down (0.25x … 16x, max; the keys step one at a time with no upper limit, max is step +77; FAF's clock shows the step asked for and the actual speed as measured) |
| Pause (FAF's key map), or the bottom bar's pause | pause / resume |

With FAF's interface up, its own key map and panels work as in the real game
([ui.md](../architecture/ui.md)).

### Debug windows and the status bar

**Ctrl+`** shows and hides the debug windows (plain ` opens moho's console):

- **Overlays**: unit paths, weapon ranges, the nav grid per layer (impassable cells red), and the threat map as one army sees it.
- **Selected**: the first selected unit's state.
- **Logs** and **VFS**: the log and the mounted game files.

The status bar along the bottom is one line of fixed-width readouts (`src/render/status_bar.rs`):
pause and game speed; FPS, the time a frame took to make (the slowest of main thread, render thread and GPU; not the gap between frames) and what limits it (`cpu`, `gpu` or `vsync`); sim ms/tick,
its p99, ticks/s now and `max`, the ticks/s the
sim's typical tick cost allows; game time and tick; entity counts. Hover a readout for the detail:
the CPU / render / GPU split, memory, draw calls and a frame-time graph; p50 and a tick-cost graph.
On a narrow window the readouts that don't fit wrap onto a second line (entities first). `copy` puts a one-line summary for bug
reports on the clipboard. The ⏷ at its right end hides the bar; ⏶ in the bottom-right corner brings it back.

The `net` readout shows the worst round trip and our input delay in a lobby or a game (`offline`
outside one), and flags `shaped` (conditions on, below), `DESYNC` and `waiting on <player>`. It's
always there, in every build, so conditions can be set before hosting or joining. Click `net` for the network
panel: each peer's path, ping, p99, input delay and max speed, and **conditions**: latency, jitter,
loss and spikes on this client's packets, each way, with presets (LAN, Wi-Fi, intercontinental,
awful, moon: ~2.6 s round trip). They apply at once to UDP and iroh alike and aren't saved (`src/net/conditioner.rs`).

### Test scenes

Scripts in `dev/scenes/` that set up something to look at, run by hand: `visual/` (rendering and
effects checks), `play/` (demos to play), `ui/` (interface cases), `watch/` (added to a game to log
as it plays: the census, units left under the map) and `stress/` (big battles for profiling), with
the standard skirmish `fight.lua` at the top. Scripts written as tests live in `tests/scenarios/`
instead. Most need `--no-ai` and a `--camera` (the commands below include them):

| Command | Shows |
|---|---|
| `cargo run -- --no-ai --map /maps/SCMP_040/SCMP_040_scenario.lua --script dev/scenes/visual/all_units.lua --camera 250,250,660` | every unit in the game, in rows by blueprint prefix, all on hold fire. Set `ALL_UNITS_FILTER` (a pattern on the id, e.g. `'^xs'`) to place some |
| `cargo run -- --no-ai --player 1 --script dev/scenes/play/air_demo.lua --camera 744,192,337` | every aircraft, for you to fly, against an enemy range that respawns. `AUTO = true` in the file flies them for you |
| `cargo run -- --no-ai --script dev/scenes/visual/effect_meshes.lua --camera 300,620,264` | a strategic missile per faction landing, and artillery on shields |
| `cargo run -- --no-ai --script dev/scenes/visual/graphics_showcase.lua --camera 415,598,66` | each faction's power and shield generators |
| `cargo run -- --no-ai --script dev/scenes/visual/particle_cases.lua --camera 370,545,35` | units firing, one effect case per row |
| `cargo run -- --no-ai --script dev/scenes/visual/all_emitters.lua --camera 383,560,132` | every emitter blueprint in a grid (index logged as `EMITTER` lines) |
| `cargo run -- --fa <nomads init> --no-ai --script dev/scenes/visual/nomads_army_colours.lua --camera 405,605,60` | Nomads units of four armies fighting: beams, trails and muzzle flashes in each army's colour (needs the Nomads featured mod) |
| `cargo run -- --no-ai --script dev/scenes/visual/icon_cases.lua --camera 400,600,330` | strategic icons over four armies' units (ids logged as `ICONCASE` lines, for `--select`) |
| `cargo run -- --no-ai --script dev/scenes/visual/icon_air.lua --camera 405,608,308` | aircraft between the icon zoom and the mesh's last LOD |
| `cargo run -- --no-ai --script dev/scenes/visual/decal_cases.lua --camera 380,580,66` | decal LOD cutoffs: rows of scorches at three LOD settings; zoom out |

## Headless

Headless runs never open a window and never build render snapshots. They run as fast as they can
unless given a `--speed`.

```sh
cargo run -q -- --headless                  # session set-up only (0 ticks)
cargo run -q -- --headless --ticks 400      # 400 ticks (40 game seconds)
cargo run -q -- --headless --ticks 3000 --script dev/scenes/fight.lua
```

Every 1000 ticks, and at the end of a `--ticks` run, the log gets:

- a `progress` line: ms/tick, entity count, the sim checksum;
- a `stage ms` line: each sim stage's ms/tick, slowest first, plus the slowest tick's own breakdown
  and the path searches. The Lua garbage collection (every 100 ticks) is its own stage, `LuaGc`.

`--headless-snapshots` builds every tick's render snapshot (and the user layer's `Sync` copy), as a
window would, and drops it, so the `Snapshot` and `Sync` stages can be timed without a window.

`--headless-with-ui` (implies `--headless`; no window, GPU or audio) also runs FAF's interface Lua on
those snapshots (`src/render/headless_ui.rs`). Its orders and `SimCallback`s go to the sim as a
window's do. An all-AI game sends some: the nuke launch ping (`SpawnSpecialPing`) is one. Interface
errors are logged as they are with a window, and each callback sent is logged
(`grep "interface SimCallback"`). The interface runs one beat and one 0.1 s frame per tick, one
tick behind the sim: while the sim runs tick N + 1 the interface handles tick N, and the sim waits
for it only before N + 2, where its replies run. So the interface costs the sim no time when it is
the faster of the two, and two runs of a game give the same checksums. A windowed run is paced by frames, so its commands can land on other ticks and its
checksums can differ. Not run: cameras, picks, the draw list, sounds. `--ui-lua` and `--record`
work.

**Stall watchdog.** If no tick completes for `--stall-timeout` seconds (default 30; `0` turns it
off), the engine logs `ERROR ... sim stalled` with the tick and the stage. If Lua is spinning, it
also logs the Lua traceback and errors out of that script, and the sim carries on. A headless run
still stuck 10 s later exits with code 3, so a hung background run ends. `grep -E "sim stalled|progress" game.log`
shows both.

## Player bot

`--player-bot` lets a bot play this client's army through the interface, as a person would: for
soak tests of the interface APIs, for networked play-tests with no one at the keyboard, and as a
sparring partner.

```sh
cargo run --release -- --player-bot --armies 2 --no-audio            # windowed, against FAF's AI
cargo run --release -- --headless --player-bot --armies 2 --ticks 9000 --player-bot-seed 7
cargo run --release -- --headless --player-bot my_bot.lua --ticks 3000  # your own script
# a 1v1 against FAF's AI, to a result
cargo run --release -- --headless --player-bot --armies 2 --map /maps/scmp_013/scmp_013_scenario.lua --victory demoralization --ticks 36000
```

The bot runs in the interface's Lua, so a headless run gets the interface (`--headless` with
`--player-bot` is `--headless-with-ui`). It is two scripts (`src/ui/player_bot/`), loaded as any
interface script given to the engine is (`ui::load_source`):

- **`core.lua`:** the world model, the actions, the scheduler and the bot's random numbers. It
  returns its module.
- **`skirmish.lua`:** the built-in mode, a sparring partner that plays to win. It is run with the
  core as its `...`. A script given as `--player-bot FILE` replaces it and gets the core the same
  way (`local Core = ...`).

**Fair play.** It reads only what the interface shows a player:

- its own units (`GetArmyAvatars`, `UISelectionByCategory` / `GetSelectedUnits`, `UserUnit` methods);
- other armies' units and radar blips as the map and minimap show them under fog of war
  (`__engine_sightings`: units seen now, remembered structures, blips without an army or blueprint);
- the economy (`GetEconomyTotals`), the deposits (`GetDepositsAroundPoint`) and the map's start spots;
- the build ghost's green or red (`__engine_placement`), answered by the sim a snapshot later, as
  the cursor's ghost is.

It acts only through player commands:

- `IssueBlueprintCommandToUnits` (factory queues) and `IssueBlueprintCommandToUnit` (upgrades);
- `IssueUnitCommand` (moves and attack-moves);
- build mode's click on the ground for structures (`__engine_build_click`, snapped as the click is).

The three `__engine_` functions are engine extensions: moho's interface has those things only as
pictures and mouse clicks. Its orders are recorded and cross a networked game's lockstep like anyone's.

**Pacing.** A decision pass runs every second of game time, with at most 8 orders. It is a
coroutine resumed once per interface beat. It yields after each small step (about 40 units,
sightings or threat cells looked at), so no beat runs a whole pass. Every 30 passes the log gets a
`player bot: tick ...` summary (economy, units, what it knows of the enemy, builds, attacks) and a
`player bot: cost` line (the bot's wall-clock time per beat: mean, worst, beats over 1 ms and over 4 ms).

**What skirmish does each pass:**

- **Looks.** It surveys its own units. It remembers enemy units seen, by id, with where and when:
  mobile units for 90 s, and structures until the map stops showing them. It also remembers blips
  briefly. From that memory it builds a threat map of 32-unit cells (land, air, anti-air and the
  value of structures). Each unit is weighted by how recently it was seen, so the map fades.
- **Builds.** First a land factory. Then extractors on the nearest free deposits, the commander
  staying within 60 units of home. Power goes ahead of demand: it compares a smoothed energy
  request with income plus the generators on their way, and caps the count by the base's size.
  More factories come as the mass income can feed them (an air factory from the third, or once
  enemy air is seen). It looks at the ghost of each spot before clicking. A red ghost, or a build
  that didn't start, is left alone for a while.
- **Makes units.** Engineers, a land scout, then tanks, artillery and anti-air. The anti-air share
  grows with the enemy air it has seen, and the air factory makes interceptors against it, plus
  air scouts. Once the economy carries it, it upgrades land factories and extractors to tech 2.
- **Scouts.** It sends scouts to the enemy start spots it hasn't looked at for 2 minutes, else to
  a random deposit.
- **Fights.** There is no per-unit micro: orders go to the army as a whole.
  - If fresh enemy threat is near the base or an extractor, the whole army attack-moves there.
  - Otherwise it picks the weakest worthwhile target it knows: a cell of enemy structures,
    preferring outlying extractors and expansions to the base, scored by value against the threat
    about it. With nothing known, the target is the enemy start spot.
  - It goes when its army is worth at least 300 mass and 6 units, and outweighs the target's
    threat 1.5 to 1.
  - It pulls back home when the threat about the army outweighs it 1.3 to 1. It then regroups for
    45 s, unless its army grows by a third first.

| Flag | Meaning | Default |
|---|---|---|
| `--player-bot [FILE]` | let the bot play; `FILE`: an interface Lua script to run instead of the built-in one | off |
| `--player-bot-seed <n>` | the bot's own random seed (its choices only, never the sim's) | a new one each run, logged as `player bot starting seed=` |
| `--player-bot-seats all` | dev only, `--headless` local games: a bot for every army (see below) | off |

In a local game it plays army 1 unless given `--player`. In a networked game each client's bot plays
that client's army ([networking.md](../architecture/networking.md#headless-test-games)). Not done:
assisting and reclaiming (the interface gives those by a click on a unit). A headless interface sees
the world as its army's player does (fog of war), as a window's does.

**Every seat** (`--player-bot-seats all`) is for timing a game of player traffic alone: every army
is a player seat (no AI; commanders as usual), each played by a bot of its own in one headless
interface. Record it, then time the replay, which holds only player commands:

```sh
cargo run --release -- --headless --vault dev/vault --armies 0 --map /maps/stress_63/stress_63_scenario.lua \
    --player-bot --player-bot-seats all --victory sandbox --ticks 18000 --record seats.rtsreplay
cargo run --release -- --headless --replay seats.rtsreplay --ticks 18000
```

- **Each bot is its own.** Each army gets its own copy of the core and the mode (its own state;
  its seed is `--player-bot-seed` plus the army), named `player bot (army N)` in the log.
- **Each sees and commands only its own army.** The interface is an observer, and around each
  seat's step the engine acts as that army (`UserVm::act_as`): the focus army, so `GetFocusArmy`,
  the selection, `GetArmyAvatars` and the build ghosts (`__engine_placement`, kept per army) are
  its own, and `GetEconomyTotals` is its economy. Its orders go out as that army's player commands,
  and the sim drops any unit of another army. `__engine_sightings` reads the army's own view of
  the others from the sim (`Snapshot::sightings`, asked for the seats that ran, so it is ready by
  their next turn, a few ticks old): the fog of war and remembered structures by the same rules
  as a player's map (`snapshot/fog.rs`), each army with its own memory, never the observer's world.
- **Pacing.** Each beat runs the next 16 seats in turn (`player_bot::SEATS_PER_BEAT`), and a
  seat's step does as much more work as the beats it waits (4 times with 63 seats), so a decision
  pass still starts every 10 ticks at most, and takes a few turns: about one every 1 to 2 s.
- **Log.** Every 300 ticks a `player bot seats:` line: units, seats, the seats' wall-clock ms per
  beat (mean and worst, overall and for the last 300 beats) and the commands sent.
- `stress_63` has no mass deposits, so its bots live on their commanders' income. Any map works
  (`--armies 0` takes every start spot).

Against FAF's AI (`adaptive`) on Winter Duel (`/maps/scmp_013/scmp_013_scenario.lua`,
`--victory demoralization`), bot seeds 1 to 6, the skirmish mode won 2 of 6 and lasted 7,500 to
23,700 ticks. The bot before it lost all 6 by tick 4,600.

## Screenshots

**In game:** Ctrl-F (FAF's `cap_frame` key action, the console command `Dump_Frame [folder]`) saves
the game's picture as a PNG: the world and the interface, without the debug windows or the stats
bar. It goes into `screenshots/` (in a source checkout; otherwise `screenshots` in the engine's
settings folder, beside `replays`), or `folder` when given, named `<UTC time>_<map>.png` (`_2`,
`_3`... when two land in the same second). The file is written on a thread of its own, so the game
doesn't stall; once it's there a local `System: Screenshot saved: <name>` line shows in the chat
feed (red if it failed). Moho saved a `.bmp` and asked for a
folder instead ([verifying-against-the-binary.md](../research/verifying-against-the-binary.md)).

**In the menus and the lobby** (which have no chat feed) the confirmation, or why it failed, shows
in the top-left corner for two seconds and fades. It is drawn after the frame is copied out, so it is
in no screenshot.

The key bound to `Dump_Frame` also works with a modal dialog up or a text box focused, where FAF
blocks key bindings, if the chord types nothing (Ctrl or Alt held, or a function key). Every other
key still goes to the dialog or text box.

**From the command line:**
The renderer saves its own frame, so no screen-recording permission is needed. It opens the window,
waits for the tick, writes a PNG and exits. The sim holds at that tick until the frame is captured,
so the shot is exactly that tick, even at `--speed max`. A hidden window (behind others, another
desktop, display asleep) renders offscreen, so this works anyway.

```sh
# whole map at tick 300
cargo run -- --session --screenshot shot.png --screenshot-tick 300

# the UEF base at 2 minutes, with paths and weapon ranges, ACU (entity 0) selected
cargo run -- --screenshot base.png --screenshot-tick 1200 --camera 668,350,154 --overlay paths,ranges --select 0

# land nav grid / threat map as seen by army 1
cargo run -- --screenshot nav.png --screenshot-tick 20 --overlay nav=land
cargo run -- --screenshot threat.png --screenshot-tick 600 --overlay threat=1

# a dialog in the interface
cargo run -- --screenshot menu.png --ui-lua "<Lua that opens it>"
```

In the main menu (no session), `--screenshot-tick` counts interface time (10 = 1 s) and is at least
6 s, so the menu's opening animations have finished.

`--ui-lua` code can use the mouse: `ConExecute('dev_mouse X Y')` moves it to a window point
(physical pixels, as `--cursor`) and `ConExecute('dev_click X Y')` left-clicks there, through the
same path as a real click (the interface first, then the world).
`ConExecute('dev_close_second_head')` closes the second head as its window's close button does.

## Losing the graphics device

A driver reset loses the graphics device mid-game; the renderer then makes everything on it again
([rendering.md](../architecture/rendering.md#a-lost-graphics-device-renderrecoveryrs)). Dev
triggers destroy the device instead, which leaves it as a reset does, on any platform:

- `RTS_DEV_LOSE_DEVICE=<tick>[,<tick>...]`: the device is lost as the world reaches each tick.
  A tick with `:oom` (`200:oom`) loses it as a device out of video memory is lost: the next one
  uses less (texture detail and the shadow map a step lower, for the run).
- `ConExecute('dev_lose_device')` (from `--ui-lua`, or the interface's console): lost now
  (`dev_lose_device oom`: as out of memory).
- `RTS_DEV_REBUILD_FAILS=<n>[:oom]`: the first `n` tries at a new device fail, to see the pauses
  between tries (`:oom`: each fails as out of memory, and steps the memory use down too).

On Windows a real reset can be forced: `dxcap -forcetdr` from an elevated prompt (`dxcap` comes
with the Graphics Tools optional feature) resets the driver under every running game.

To check a change to the renderer's start-up or to what a scene keeps, save the same tick with and
without losses and compare the two pictures (they differ only where the scene is animated: shields,
particles, water):

```sh
cargo run -- --no-audio --no-ai --script dev/scenes/visual/graphics_showcase.lua --camera 410,600,60 \
  --screenshot base.png --screenshot-tick 500
RTS_DEV_LOSE_DEVICE=200,350 cargo run -- --no-audio --no-ai --script dev/scenes/visual/graphics_showcase.lua \
  --camera 410,600,60 --screenshot lost.png --screenshot-tick 500
grep -n "graphics rebuild\|device is lost" game.log
```

The log's `graphics rebuild: done ms=` is the time making the device and the empty scene took
(`main_thread_ms=`: the part the main thread was held for), and `drawing again since_lost_ms=` how
long the picture stood still. Add `--second-head windowed` to
take the second head through it too.

## Replays

Every windowed game is recorded unless you pass `--no-record`. Recordings go to
`replays/<profile>/` (in the working directory for a source checkout, else in the settings folder:
[packaging.md](packaging.md)). A lobby game is recorded under the current profile, a `--session`
game under `Player`. Each file is named by its start time (UTC) and map, e.g.
`2026-10-11_08-30-05_scmp_009.rtsreplay`. The newest 100 default-named recordings per profile are
kept; renamed ones are never deleted.

```sh
cargo run -- --replay replays/Player/2026-10-11_08-30-05_scmp_009.rtsreplay   # watch it
cargo run -- --headless --replay <file> --ticks 3000                          # replay headless
```

The main menu's **Replay** dialog lists and plays them too. The sim is deterministic, so the same
build plays the same game. A replay from another build is warned about and may play differently,
and a map from a vault needs the same `--vault`. File format and internals:
[replays.md](../architecture/replays.md#recordings).

## Save games

The in-game **Save** dialog and the quick save key write a save game to
`savegames/<profile>/<name>.rtssave` (`.rtscampaignsave` for a campaign operation; in the working
directory for a source checkout, else in the settings folder). The **Load** dialog (main menu or in
game) loads one. From the command line:

```sh
cargo run -- --load savegames/Player/QuickSave.rtssave                       # play on from a save
cargo run -- --headless-with-ui --load <file> --ticks 600                     # 600 more ticks, headless
```

A save holds its session, so `--load` needs no `--map` and ignores one; the init file (`--fa`),
`--vault` and game data must be as when it was saved, and only the build that saved it loads it.
A game carried on from a save isn't recorded. Format and internals:
[replays.md](../architecture/replays.md#save-games).

## Options

`cargo run -- --help` has the full list. The ones you'll use most:

### Session

| Flag | Meaning | Default |
|---|---|---|
| `--map <scenario path>` | VFS path of a `_scenario.lua` | `/maps/scmp_009/scmp_009_scenario.lua` |
| `--armies <n>` | AI armies filled from the start spots (0 = every spot) | 0 |
| `--teams <n>` | teams by start spot, alternating as FAF's lobby does (2 = odd against even); 0 or 1 = free for all | 2 |
| `--auto-teams <layout>` | teams by start position: `north-south`, `left-right`, `odd-even`; replaces `--teams` | off |
| `--seed <n>` | sim random seed | 0 |
| `--ticks <n>` | ticks to run, then stop. A window runs them at `--speed` and then closes | windowed: forever |
| `--speed <x\|max>` | game speed. A window defaults to 1; a headless run goes flat out unless given this | 1 / max |
| `--script <file.lua>` | a Lua file from disk, run in the sim after `BeginSession` | none |
| `--player <army>` | the army you play: a human slot with its commander | none (observer) |
| `--no-ai` | no AI and no starting commanders (a `--script` drives the units) | off |
| `--model-viewer`, `--viewer-unit <blueprint>` | the [model viewer](#model-viewer): one unit on show, and the unit it starts with | off |
| `--ai <[N=]KEY>` | the AI the armies get, by lobby key (repeatable): `KEY` for every AI army, `N=KEY` for army N. E.g. `--ai RNGStandard --ai 1=easy --ai 2=adaptive`: slot 1 runs easy, slot 2 adaptive, and every other AI slot RNGStandard. An AI mod's keys need its `--mod`. `--ai list` stops with the keys there are (the game's lobby list plus the session's mods' `CustomAIs_v2`); an unknown key does too. Ignored with a lobby launch; recorded in the replay | FAF: `adaptive`; other game code: its lobby's first |
| `--faction <[N=]KEY>` | the faction the armies play, by its key in the game's `/lua/factions.lua` (repeatable): `KEY` for every army, `N=KEY` for army N. E.g. `--faction uef --faction 2=cybran`. A faction a mod adds counts too (Nomads: `nomads`). `--faction list` stops with the keys there are; an unknown key does too. Ignored with a lobby launch; recorded in the replay | one of each of the first four in turn |
| `--prebuilt` | FAF's PrebuiltUnits option: each army starts with a small base | off |
| `--fog <none\|explored\|unexplored>` | the FogOfWar option | explored |
| `--victory <condition>` | the Victory option: `sandbox` (never ends), `demoralization`, `domination`, `eradication`, `decapitation` | sandbox |
| `--difficulty <1-3>` | the Difficulty option: 1 easy, 2 normal, 3 hard (campaign operations read it; recorded in the replay) | 2 |
| `--mod <uid>` | run a mod as if the lobby had it on (repeatable; recorded in the replay) | none |
| `--vault <dir>` | mount a FAF vault folder's `maps/` and `mods/` (either may be missing: a folder with only `mods/` works), e.g. `--vault ../faf-vault` | none |
| `--log <file>` | log file; give runs in parallel separate files | `game.log` |
| `--record <file>` / `--no-record` | record to this file / don't record | windowed: `replays/` |
| `--replay <file>` | play a recording (headless too; `--ticks` still applies) | off |
| `--load <file>` | play on from a save game (headless too; `--ticks` runs that many more) | off |
| `--stall-timeout <secs>` | seconds without a tick before the watchdog reports a stall; 0 = off | 30 |
| `--tracy-level <1-3>` | how much a `--features tracy` build sends to Tracy: [levels](#profiling-with-tracy) | 1 |
| `--lua-debug [port]` | serve the Lua debugger (Debug Adapter Protocol) on `127.0.0.1:port` for VS Code: [debugging-lua.md](debugging-lua.md) | off; 4711 |
| `--lua-debug-wait` | with `--lua-debug` (implied): run no Lua until the debugger has attached | off |
| `--enable-disk-watch` | reload game files edited on disk while the game runs: scripts, blueprints, models, textures (the game's `/EnableDiskWatch`, for modding): [lua-bridge.md](../architecture/lua-bridge.md#reloading-changed-files) | off |

The run-ahead process for replay seeking uses `--keyframes-out`, `--keyframe-every`, `--background`
and `--parent-pid` ([replays.md](../architecture/replays.md)). Networked games use `--net-host`,
`--net-join` and friends ([networking.md](../architecture/networking.md#running)). The FAF client's
launch uses `--gpgnet` and `--save-replay` (moho's `/gpgnet`, `/savereplay`), and reads its other
switches through `GetCommandLineArg` ([networking.md](../architecture/networking.md#the-faf-client-gpgnet)).

### Window

| Flag | Meaning |
|---|---|
| `--camera x,z,zoom` | initial camera: look-at point and zoom (the ground across the window's longer side, as moho's `GetZoom`) |
| `--overlay <list>` | comma list of `paths`, `ranges`, `nav=land\|hover\|naval\|amph`, `threat=<army>`, `fog=<army>` |
| `--select <ids>` | entities selected at start (their orders show as the command graph) |
| `--screenshot <png>`, `--screenshot-tick <n>` | save one frame at that tick (default 50), then exit |
| `--ui-lua <code>` | Lua run in the interface once it's up (open a dialog for a screenshot) |
| `--cursor X,Y` | where the cursor starts, in physical pixels; screenshot what hovering shows |
| `--hold-shift` | Shift counts as held (screenshot queued orders, reclaim labels; the interface's `IsKeyDown('Shift')` too) |
| `--prefs <file>` | the `Game.prefs` to read and save ([ui.md](../architecture/ui.md#preferences)). Screenshot runs use none unless given this |
| `--window-size WxH` | the window's size in pixels, whatever the display (profile at another machine's resolution) |
| `--ui-scale N` | the interface's scale (pixels per interface pixel), whatever the display's: `--ui-scale 1 --window-size 2560x1440` draws as a 2560x1440 screen at scale 1 does, for comparing screenshots with the real game's |
| `--second-head <windowed\|offscreen\|w,h,hz>` | FAF's second head: a second window, drawn offscreen, or borderless on another monitor |
| `--bench-window` | with `--bench`: run the case in this window and record each head's FPS and frame time, resolution and the graphics settings ([benchmarks.md](benchmarks.md#whole-game-benchmark---bench)) |
| `--no-aa` | start with anti-aliasing off |
| `--vsync on\|off` | vsync on or off, whatever the profile (or a `--bench-window` run, which turns it off) says; the Video options can still change it |
| `--gpu-backend auto\|vulkan\|dx12\|metal` | the graphics API to draw through, of the ones the build has (Windows: Vulkan and DX12); over `WGPU_BACKEND`. See "The graphics backend" below |
| `--gpu-passes` | log each render pass's GPU time every 120 frames ([rendering.md](../architecture/rendering.md#gpu-time-per-pass---gpu-passes)) |
| `--no-audio` | no sound output (use it for test runs); headless runs never open a device |
| `--audio-dump <wav>` | write the first 20 s of the mix to a WAV ([audio.md](../architecture/audio.md)) |
| `--vfs-dump [file]` | write every mounted game file path to `file` (default `vfs_dump.txt`) |

### Exit codes

`0` success; `2` the engine failed to start (bad `--map`, a Lua error during set-up, game data not
found); `3` the stall watchdog ended a headless run.

## Performance

How to run the criterion benches and compare a change: [benchmarks.md](benchmarks.md). For a whole
game, the `stage ms` lines in a headless run's log (above) show where tick time goes.

### Profiling with Tracy

Build with the `tracy` feature and open the [Tracy](https://github.com/wolfpld/tracy) GUI. The crates
are pinned to protocol 0.13.1, which Homebrew's `tracy` ships.

```sh
brew install tracy          # once; the GUI is `tracy-profiler`
tracy-profiler &            # connect to "rts-core-engine" when it appears
cargo run --release --features tracy -- --session --speed max
```

It shows:

- a frame mark per rendered frame, and a "sim tick" mark per tick ("head 2 frame" for the second head);
- spans for every sim stage (`Economy`, `Movement`, `LuaThreads`, ...) inside `sim tick`, and for the
  render frame (`receive snapshots`, `prepare scene`, `ui`, `submit`, `present`);
- every log event that passes the log filter as a message: TRACE for our own targets, WARN for
  every other crate. Unfiltered, a window's wgpu and naga TRACE logs (millions of messages) took more
  than the link to the profiler can carry: the threads that log the most (sim, render) fell
  further and further behind, so their zones seemed to stop a few seconds into a capture;
- on GPUs with timestamp queries, a "wgpu" track timing the `scene pass` and `ui pass`;
- model loading (`load model`, `upload models`) and a "memory MB" plot of resident memory.

Without the feature the hooks compile to nothing.

`--tracy-level N` sets how much goes to Tracy, so one build serves all levels:

| Level | Adds |
|-------|------|
| 1 (default) | The spans and plots above. |
| 2 | A zone per engine function Lua calls, named as Lua knows it (`Unit:GetPosition`), and per script callback, by method (`OnDamage`). |
| 3 | A zone per Lua thread resume inside `LuaThreads`, named by where the thread's function was defined (`/lua/ai/gridrecon.lua:204`), and the `prof_plot!` counters. |

Statistics then ranks engine functions and scripts by time. Below level 2 Lua calls the bare
functions, so a level costs nothing until it's on. On the RNGAI 4v4 benchmark, 6000 ticks cost
4-7% more tick time at any level and capture to about 10 / 60 / 65 MB at levels 1 / 2 / 3. Late
game calls far more: 32000 ticks at level 3 cost 6% (9% late on), saved 690 MB and took
`tracy-capture` 4.7 GB of memory.

```sh
cargo build --release --features tracy
./target/release/rts-core-engine --headless --ticks 3000 --tracy-level 3 &
sleep 5; tracy-capture -o lua.tracy -f      # save a trace from a headless run
```

Start the game first, then the recorder: a `tracy-capture` already waiting when the game starts
fails with "disconnected during the initial connection handshake". The client keeps everything from
the start of the process until a recorder connects, so nothing is lost; but with no recorder at
all it keeps growing (about 1.5 GB per 6000 ticks at level 2), so don't leave a level 2 or 3 game
running without one. `TRACY_PORT=<n>` on the game and `tracy-capture -p <n>` keep a capture away
from another profiled process on the default port.

Totals for a window of ticks, or the change between two builds' traces of the same game:

```sh
dev/bench/tracy_window.py 29000 32000 a.tracy [b.tracy] > window.csv
```

It counts the zones that start in the window (tick n is the n-th `sim tick` zone) from
`tracy-csvexport -u`: calls and total time per zone name, children included (no self time).
On the 32000-tick level-3 trace it takes a minute and 7 GB. In the GUI,
Statistics' "Limit range" does the same for a selected range.

### Stress maps (manual)

`dev/scenes/stress/gen_stress_map.py <n>` writes an `n`-army scenario on SCMP_030 into
`dev/vault/maps/stress_<n>/` (16 and 63 are checked in; 63 armies is the engine's limit).
`dev/scenes/stress/stress.lua` spawns 1000 land units per army (`StressPerArmy` overrides it) and sends
everyone to the centre:

```sh
cargo build --release --features tracy   # or without the feature
tracy-capture -o stress_16.tracy -f &    # optional: saves a trace when the run ends
./target/release/rts-core-engine --headless --vault dev/vault --no-ai --armies 0 \
    --map /maps/stress_16/stress_16_scenario.lua --script dev/scenes/stress/stress.lua --ticks 1200
```

`air.lua`, `land.lua` and `air_duel.lua` also run as benchmarks with a summary: `--bench air|land|air-duel|all` ([benchmarks.md](benchmarks.md#whole-game-benchmark---bench)).

The other scripts in `dev/scenes/stress/` (each one's header has its command line):

| Script | What |
|---|---|
| `land.lua` | free-for-all on `stress_63`: 1000 tanks and 10 experimentals per army, all attack-moving on the centre |
| `air.lua` | the same with fighters: one huge dogfight |
| `headon.lua` | two armies of 2000 moving straight at each other |
| `city.lua` | two armies of 1000 crossing a city of ~14k structures |
| `front.lua` | 1v1 on any map with `ARMY_1` / `ARMY_2` starts (`--armies 2`), e.g. Thawing Glacier (`X1MP_008`) or Emerald Crater (`SCMP_004`): 25k land units a side spread over each half of the map, both sides attack-moving across the middle in lanes (`StressOrders = 'unit'`: an order per unit). `--camera 512,512,1900` shows a whole 20 km map |
| `crossing.lua` | on any map with start markers: every army crosses to the farthest start |
| `survival_defence.lua` | on a survival map from a vault (`--player 1 --armies 1`): a ring of heavily buffed defences round the player's start, so the game runs to its end with nobody playing; logs a `SURVDEF` line every 30 game seconds |

```sh
cargo run --release -- --no-audio --vault dev/vault --no-ai --armies 0 --player 1 \
    --map /maps/stress_63/stress_63_scenario.lua --script dev/scenes/stress/land.lua
```

### Long AI games (manual)

`dev/scenes/watch/census.lua` logs each AI's units, economy and commander enhancements every 5 game minutes. A
30-minute game runs in well under a minute in release:

```sh
cargo build --release
./target/release/rts-core-engine --headless --ticks 18000 --script dev/scenes/watch/census.lua --log census.log
grep -E "CENSUS|ACUENH" census.log
grep -E "WARN lua|ERROR" census.log | grep -v "Overriding\|Preferences\|AI DEBUG" | sort | uniq -c | sort -rn
```

### Small machines

The engine sizes its thread pools from the core count (`rts_core_engine::threads::cores`). Rayon's
global pool (one worker per core) runs the sim's stages and background loading; the render pool (a
third of the cores, 2-6) prepares frames at a higher priority; the sim, audio, network and watchdog
each have their own thread. `RTS_CORES=n` sizes the pools for `n` cores. To see a small machine's
start-up on a big one, size for it and keep the other cores busy:

```sh
for i in $(seq 1 14); do (while :; do :; done) & done   # 18 hardware threads -> about 4 left
RTS_CORES=4 /usr/bin/time -p ./target/release/rts-core-engine --headless
kill $(jobs -p)
```

## LOUD

LOUD (github.com/LOUD-Project/Git-LOUD) isn't an FAF mod. It replaces the base game's Lua and data,
and it is launched with its own init file, given with `--init` (another name for `--fa`, which takes a
folder or an init file):

```sh
# the short way: LOUD found in the game folder (a release's LOUD/ or a Git-LOUD/ checkout),
# the game folder mounted as the vault
cargo run -- --game-type loud
# the long way: Git-LOUD checked out as <FA>/Git-LOUD (its README's layout): its dev init file
cargo run -- --init "<FA>/Git-LOUD/bin/SupComDataPath.lua" --game-dir "<FA>" --vault "<FA>"
# a headless game: 8 LOUD AIs on Seton's Clutch
cargo run -- --init "<FA>/Git-LOUD/bin/SupComDataPath.lua" --game-dir "<FA>" --vault "<FA>" \
    --headless --map /maps/scmp_009/scmp_009_scenario.lua --ticks 3000
```

- `<FA>` is the Forged Alliance folder. LOUD's init files mount the base game's data from two folders
  above their own (`InitFileDir .. '\..\..\gamedata\...'`). A LOUD release uses `bin/LoudDataPath.lua`
  the same way.
- Init files are written for Windows. The engine takes their backslash paths and wildcards anywhere
  in a file name (`BrewLAN-StrategicIcons*.scd`) on every platform, mounting matches in
  case-insensitive name order (`api::io::expand_disk_glob`).
- **Maps:** the dev init file mounts LOUD's maps from the release's `LOUD/maps`, which a Git-LOUD
  checkout doesn't have. `--vault <FA>` mounts the base game's `maps/<name>` at `/maps/<name>`.
  LOUD's skirmish lobby opens on `LastScenario` (else LOUD's own default map, Blasted_20); with
  only the base game's maps, pick one in the lobby.
- **Packs** (BlackOps, Total Mayhem, BrewLAN, 4D, Wyvern, LOUD Unit Additions, ...) are mods under
  `/mods`. LOUD's lobby runs the ones the profile selected in its mod manager
  (`/lua/mods.lua` `GetSelectedMods`: the `active_mods` preference, empty on a new profile), so
  `--session` runs none, as a new profile does. Add a pack with `--mod <uid>`; the uid is in the
  pack's `mod_info.lua`, e.g. LOUD Unit Additions `fffffffe-6e98-4864-9599-4133236eea7a`, BlackOps
  Unleashed `9e8ea941-c306-4751-b367-a11000000502`, Total Mayhem `62e2j64a-53a2-y6sg-32h5-146as555a18u3`.

What runs differently on game code that isn't FAF's (`engine::game_code::GameCode`: FAF has
`/lua/version.lua`, LOUD has `/lua/loudutilities.lua`):

| | FAF | LOUD | other (base game) |
|---|---|---|---|
| The engine's hooks (`/engine_hook`: PiP, replay timeline, 63-slot lobby, the campaign Launch button's pointer to `--game-type base` / `faf-coop-campaigns`) | on | off | off |
| Option setters run when an interface starts | sound and video | all (moho's `OPTIONS_Apply`) | all |
| `--session`: options the code's lobby defaults (`lobbyoptions.lua`, `/lua/CustomOptions`) | no | yes | yes |
| `--session`: the AI, when the code's lobby list has no 'adaptive' | - | its first ('loud') | its first |
| `--session`: LOUD's slot fields (`PlayerCount`, `WheelColor`, `Mult`, `ACT`) | no | yes | no |

LOUD's AI cheats by a multiplier per slot (its lobby's AI Cheat Multiplier, the slot's `Mult`: 1.0 doesn't
cheat, higher values give more resources, build rate and vision). `--ai-cheat 1.5` sets it for every AI
slot; it's saved with the replay.

LOUD's AI logs a lot when asked: set `ScenarioInfo.EngineerDialog`, `PriorityDialog`,
`DisplayFactoryBuilds`, `PlatoonDialog` or `InstanceDialog` to `true` in a `--script`.

## Campaign

FAF turns the campaign off, so the Forged Alliance campaign runs on the retail game's own Lua: its
`bin/SupComDataPath.lua` init file. A `--map` whose scenario is `type = 'campaign'` is set up as
the retail front end's `SetupCampaignSession` does: the first army (`Player`) is yours, every
other army is the operation's (scripted, no AI personality), and the options are the campaign's
(`Difficulty`, `FACampaignFaction`). `--faction` picks your faction (default UEF), `--difficulty`
the difficulty.

```sh
# the main menu on the retail Lua: Campaign there launches operations
cargo run -- --game-type base
# the first operation, on hard, as Aeon (--game-type base is short for
# --fa "<FA>/bin/SupComDataPath.lua" with the game folder found as usual)
cargo run -- --game-type base \
  --map /maps/X1CA_001/X1CA_001_scenario.lua --difficulty 3 --faction aeon
```

The operations are `/maps/X1CA_001/X1CA_001_scenario.lua` to `X1CA_006`, and the tutorial
`/maps/X1CA_TUT/x1ca_tut_scenario.lua`. The first operation asks for your faction in a dialog
after its opening. The cinematics wait on the interface (camera moves, movies), so a headless
run needs `--headless-with-ui` to get past them; the faction dialog and the tutorial's tasks need a
player (or a `--script` answering them: `import('/lua/ScenarioFramework.lua').OnFactionSelect({
Faction = 'uef' })`).

### Co-op (FAF's)

FAF plays the operations as co-op instead: its co-op mod's maps (`type = 'campaign_coop'`), picked
in the skirmish lobby. `--game-type faf-coop-campaigns` runs the FAF client's `bin/init_coop.lua`
([packaging.md](packaging.md)). A `--map` of a co-op map is set up as the co-op lobby launches
one (fa-coop's `LobbyComm.LaunchGame` hook): you at `Player1` (`--faction`), every army that
isn't a `Player` one scripted by the operation, the other `Player` armies left out.

```sh
cargo run -- --game-type faf-coop-campaigns --map /maps/x1ca_coop_001/x1ca_coop_001_scenario.lua
```

Without a FAF client, the same files from source: clone `FAForever/fa-coop` and
`FAForever/faf-coop-maps`, and make a stand-in client folder with `fa_path.lua` (`fa_path`, and
`custom_vault_path` = a folder whose `maps` is the maps checkout), `bin/init_faf.lua` (any), and
`bin/init_coop.lua` = fa-coop's, with `locationOfRepositoryCoop` set to the fa-coop checkout and
`locationOfRepository` to a FAF checkout written in parentheses (`= ('<path>')`: a plain quoted
path is rewritten to the init file's own checkout). Then `RTS_FA=<that folder>`. The original
game's operations (`SCCA_Coop_*`, 16 of them) are scmap version 53, which the decoder doesn't
read yet.

## Model viewer

The model viewer is a session with no AI and no commanders and two windows (the game's own, in its
skin): **Units** on the left to pick a unit, and **Model Viewer** on the right to put it through
its states and switch the graphics settings live. Both are pinned to the screen's sides, each
with the game's side tab at the edge that slides it away and back. It is a real session, so firing, shields and death-to-wreck are the unit's own
script. Open it from the main menu (**Extras > Model Viewer**) or with `--model-viewer`; leave it
as any game, through the game's menu. Opened from the menu it runs the sim mods selected in the
profile (the Mods Manager's `active_mods`, installed ones only), as a lobby game with them would,
besides any `--mod`; from the command line it runs only the `--mod`s.

```sh
cargo run -- --model-viewer                       # pick a unit in the panel
cargo run -- --model-viewer --viewer-unit uel0303 # start with one
cargo run -- --model-viewer --fa "<FA>/bin/SupComDataPath.lua" --game-dir "<FA>"   # on the base game's data
```

- **Unit**: a row of faction icons (the game's `factions.lua`, so a mod's faction too), then a
  scrolling grid of the picked faction's unit icons, each kind under its name (Air, Land, Naval,
  Structures, Other, and last the units with no icon), by tech level in a kind. FAF's upgrade
  presets of the support commanders are left out, but for Rambo. Hovering an icon names the unit;
  clicking one puts it on show, replacing the last.
- **Terrain**: where the unit stands. By default land or sea by the unit (ships, submarines,
  structures built only on water and aircraft with anti-navy weapons go to the open water nearest
  army 1's start; the rest to the start). Or pick Land or Sea.
- **State**: Move (a patrol loop), Fire, Shield on or off, Depth (on the surface or submerged, for a
  unit that can dive: a submarine, the Seraphim destroyer), Stun, Kill (its death, then its wreck),
  Respawn. Fire gives the unit targets of army 2 that take no damage, for each kind its weapons
  shoot at: a power generator on the ground (a frigate at sea), a transport kept flying for
  anti-air, a frigate for anti-navy. One weapon of a kind gets one target (the ground one to the
  unit's east, the air one to its west), two get one on each side, more get one on each diagonal (a
  Fatboy's turrets, a battleship's guns: diagonals, since a turret that takes the primary weapon's
  target can't turn to one dead ahead or astern). Each stands past every such weapon's minimum range
  and within every one's reach, and the unit's army is given sight of it, so the unit fires from
  where it stands; an aircraft is sent at its target, since it attacks by flying at it. A target
  stands at most a hundred past the minimum range and on the map (the other way where the edge is
  nearer), so a Mavor's (reach 4000) is in view; its turret turns at 3 degrees a second, so its
  first shot comes about half a minute after Fire. A unit that shoots down tactical missiles (a
  TMD) gets an army 2 tactical missile launcher to its north, kept loaded and firing at the ground
  just past it, so its missiles fly into the defence's reach. Wrecks
  are cleared when another unit is put on show. Build has the unit built as in a game, in
  about ten seconds, by a factory or an engineer of its faction (found from the blueprints'
  `BuildableCategory`), so the build effects and its look while unfinished are the game's; Pause
  build holds it part-built.
- **Graphics**: the look (`eng_GraphicsLook`), Fidelity, Shadow Fidelity, Texture Detail
  (`ren_MipSkipLevels`) and bloom, as the console commands the options send; and Detail, every mesh at one level of detail whatever the camera's
  distance (`eng_ForceLOD auto|0|1|...`; a mesh with fewer levels draws its last). It goes back to
  by-distance when the session ends.
- **Camera and time**: Follow the unit (the camera goes to it at once, fitted to its box, and looks
  at the unit's own height: a ship on the water, an aircraft in the air; it stays on the unit while
  its missiles fly, `eng_CameraFollowsProjectiles false`), Pause. Space and the mouse orbit the
  camera about the unit at any zoom, and it stays where it's left (`cam_Free on`).
- **Interface**: the game's own interface (economy, score, orders, map) is hidden while the viewer
  is open, with the function its cinematics use (`HideGameUI`); the button brings it back.
- **Exit**: back to the main menu (`ExitGame`).
- **Screenshot**: the frame without the viewer's windows, tabs and the unit's health bars, into the
  game's screenshots folder (`Dump_Frame`, as Ctrl-F); the chat names the file.

The menu entry is written into the main menu's script as it is read (`engine/model_viewer.rs`: its
menu tables are function locals, out of a hook's reach) and calls the engine's `LaunchModelViewer()`.
Both halves of the viewer are Lua built into the engine, written against what FAF's, LOUD's and the base game's
Lua share: the panel `/lua/ui/game/modelviewer.lua` and the sim half `/lua/sim/modelviewer.lua`,
which answers the panel's `SimCallback`s (`ViewerSpawn`, `ViewerFire`, ...) and reports the unit on
show in `Sync.ModelViewer`. A `--ui-lua` script can send the callbacks too, or click the panel
with `dev_click`, for scripted screenshots. A viewer session isn't recorded.

## Comparing against the real game

`dev/probes/` holds a kit for running the same script in the real game and diffing the logs:
[verifying-against-the-binary.md](../research/verifying-against-the-binary.md).

The weapon audit and the other audits: [audits.md](audits.md).

### Narrowing down a graphics driver's fault

For a picture that is wrong on a machine we can't reach (meshes missing on one GPU's driver), these
take one part of the entity passes (`docs/architecture/rendering.md`, "The entity table and the
frame's compute") out of a frame; the log's `graphics debug switches` line names the ones set.

- `RTS_GFX_DEBUG=rest-pose`: no instance reads the bone palette, so every mesh draws in its rest
  pose. Units that appear with it: the pose pass (`pose.wesl`) or the palette read is at fault.
- `RTS_GFX_DEBUG=no-cull`: every mesh is listed at its first level of detail wherever it is (no
  frustum, LOD cutoff or cell grid). Both: `RTS_GFX_DEBUG=rest-pose,no-cull`.
- `WGPU_VALIDATION_INDIRECT_CALL=0` or `=1` (wgpu's own): indirect draws without or with wgpu's
  validation pass over their arguments. Unset, it is on except on Qualcomm's Vulkan driver (which
  draws nothing through it); DX12 always validates, it needs the pass. The log's `graphics` line
  says which (`indirect_validation=`).
- `RTS_DX12_SHADERS=compile` (DX12): every shader compiled by DXC at run time, not taken from the
  precompiled `dx12-shaders.bin` (below).

- `--gpu-backend dx12` (Windows): another graphics API and another driver altogether (below).

### The graphics backend (`--gpu-backend`)

`--gpu-backend auto|vulkan|dx12|metal` picks the graphics API the renderer draws through
(`src/hardware.rs`); a backend the build doesn't have is an error that lists the ones it has.

| Platform | Backends in the build | `auto` |
|---|---|---|
| Windows | `vulkan`, `dx12` | Vulkan; DX12 on a machine with no Vulkan adapter |
| Linux | `vulkan` | Vulkan |
| macOS | `metal` | Metal |

The flag wins over wgpu's `WGPU_BACKEND` environment variable, which wins over `auto`. The log's
`graphics gpu=... backend=... asked=...` line says what was picked and why. The choice is a start-up
one: it isn't in `Game.prefs` or the Video options (the device is made before the profile is read).

```sh
rts-core-engine.exe --gpu-backend dx12
```

DX12 compiles shaders with the `dxcompiler.dll` beside the exe (the Windows packages ship DXC
v1.10.2611; v1.8.2502 or later, from Microsoft's DirectXShaderCompiler releases), else with the
system's FXC, which takes about 10 s more to start; `WGPU_DX12_COMPILER=fxc|dxc` forces one (`dxc`:
the DLL search, `PATH` included). The `graphics` line's `dx12_compiler=` says which. A `cargo run`
build has none beside it: copy the DLL into `target/<profile>/`.

The Windows packages also ship the engine's DX12 shaders precompiled (`dx12-shaders.bin` beside the
exe), so DX12 starts about as fast as Vulkan; the `graphics` line's `dx12_shaders=` says whether
they're used (or why not), and a later `DX12 shaders so far` line counts the pipeline stages taken
from the file and compiled at run time (mods' mesh shaders, anything the file doesn't match; each
such pipeline is logged). `RTS_DX12_SHADERS=compile` compiles every shader at run time instead, as
does `WGPU_DEBUG=1` (wgpu's debug compile). To make the file for a build of your own:
`rts-core-engine.exe --precompile-dx12-shaders <dxc.exe> <dir>\dx12-shaders.bin`, with `dxc.exe`
from the same DXC release (`dev/package/package-windows.ps1` does it). See
`docs/architecture/rendering.md`, "Device requirements" and "DX12's shader compiler", for what DX12
needs of the renderer.
