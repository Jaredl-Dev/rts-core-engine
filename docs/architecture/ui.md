# The interface (user layer)

Moho runs two Lua states: the sim, and the *user layer*, which runs FAF's interface scripts
(`/lua/userInit.lua`, `/lua/maui/*`, `/lua/ui/**`). We do the same, and FAF's interface Lua runs
unchanged. The engine side is `src/ui/` (the VM, controls, the user-layer API) plus the parts of
`src/render/` that draw and feed it.

```text
            snapshots (units, selection details, Sync, economy, fog)
  sim  ─────────────────────────────────────────────────────▶  UserVm (render thread)
 thread ◀─────────────────────────────────────────────────────   FAF's interface Lua
            player commands (orders, toggles, SimCallback)          │ draw list
                                                                    ▼
                                                                renderer
```

`ui::UserVm` lives on the render thread. It reads the sim only through snapshots and acts on it
only through player commands, so the interface can never touch sim state or break determinism. The
same rule as the renderer: [overview.md](overview.md).

## Lifecycle

**Front end.** A plain `cargo run` has no session. The engine mounts the files and runs
`src/ui/front_end.lua`: `uimain.SetupUI()`, then, the first time, FAF's startup movies
(`uimain.StartSplashScreen()`, `splash.lua`), which end with `EngineStartFrontEndUI`: the root
frames are cleared and FAF's main menu starts (`uimain.StartFrontEndUI()`). No movies under
`/gpgnet` (`front_end.lua`), `/nomovie` or the `movie.nologo` preference (`splash.lua`), in the
runs that script or measure the menu (`--screenshot`, `--ui-lua`, `--bench-window`), or on
returning from a match. `GetCurrentUIState()` is `'frontend'`.

**Lobby.** Skirmish opens FAF's `lobby.lua` on the engine's `CLobby` (`src/ui/lobby.lua`): a lobby
with no network. LAN and Direct Connect lobbies are networked ([networking.md](networking.md)).
`LaunchGame(config)` hands the configuration to the renderer (`UserVm::take_launch_request`), which
sends it to the engine thread and boots a fresh VM for the game, carrying the preferences over.
Moho switches Lua states the same way.

**Loading.** While a match loads (from the menu or a lobby, on restart, or loading a save), every
sound stops (the menu's music too), and the interface that launched it gets new root frames and
runs `src/ui/loading.lua`: `SetupUI`, FAF's world UI provider and its `StartLoadingDialog` (the
faction's loading movie, with `WorldIsLoading()` true). `--session` and command-line replays have no
earlier interface, so the game's own shows it once `init()` is done. A replay seek shows none. The
dialog takes no input. The game interface boots on the render thread, so the movie holds its last
frame while that runs.

**Game.** `UserVm::new` registers the engine globals, then a stub for every global FAF declares in
`/engine/User.lua` and `/engine/Core.lua`, then the implemented ones (`ui::user_api`, `ui::prefs`,
`ui::controls`). `init()` loads blueprints and runs `/lua/userInit.lua`. Once the session's armies
and units are in a frame, `start_hud()` (`src/ui/hud.lua`) starts the game interface as moho does:
`UserSync.lua`, `uimain.SetupUI()`, FAF's world UI provider, `StopLoadingDialog()` (the faction's
picture, which fades) and `CreateGameInterface(false)` (FAF's whole `gamemain.CreateUI`).

Restarting or leaving a session: [replays.md](replays.md#recordings). Saving and loading games
(`InternalSaveGame`, `LoadSavedGame`): [replays.md](replays.md#save-games).
Closing a session (restart, loading a save, returning to the menu, a replay seek) stops every
sound, as moho's session teardown does (`World::silence`).

**Without a window** (`--headless-with-ui`), `render::headless_ui` boots it the same way and runs it in
lockstep with the sim, a tick behind it: one beat and one frame per tick
([running.md](../guides/running.md#headless)).

## Controls, layout and drawing

`InternalCreateFrame/Group/Bitmap/Text/...` (`ui::controls`) make a native control for the Lua object
FAF's class just built: a `_c_object` handle, the layout LazyVars (`Left Top Right Bottom Width
Height Depth`), then `OnInit`.

- **FAF's Lua does all the layout** (`LayoutHelpers`, LazyVar relations). The engine keeps each
  control's rectangle and depth and re-reads them only when they go dirty: a watcher LazyVar per
  control queues it, and the stale ones are read in one Luau call. A control FAF never laid out isn't
  drawn.
- **Drawing** (`render/ui.rs`): each frame the visible controls become a draw list of quads and text,
  back to front by `Depth` then tree order. As in SupCom, UI textures and glyphs share one atlas, so
  the interface is a few draw calls; images over 512 px get their own texture. Movies are a quad on
  their own pipeline ([rendering.md](rendering.md#movies-in-the-interface-renderuirs-shadersuiwesl-fs_movie)).
- **Display density:** the interface works in logical pixels, as the base game at the window's size.
  The window's scale factor divides the screen size and mouse positions it sees and multiplies its
  draw list, snapped to whole pixels. FAF's `ui_scale` option works on top. While the engine's
  stats bar shows, the interface's screen stops above it (`frame.rs` `interface_height`), so FAF's
  bottom-row controls (the construction panel's pause button) aren't under it; `--screenshot`
  runs keep the whole window.
- **Heads:** one root frame per head (`GetFrame(n)`). Each head draws its own frame's controls and
  the mouse only reaches the head it's on ([rendering.md](rendering.md#the-second-head-statesecondhead-framesecond_frame)).

## Input

**Mouse** (`ui::controls::mouse`). The topmost hit-testable control under the cursor gets
`HandleEvent`, bubbling to its parents until one returns true. While there is an input capture
(`AddInputCapture`, FAF's `MakeInputModal`), only the capture and its children are searched and
the capture gets the event when none of them is under the cursor, as in moho: a modal dialog takes
its clicks even under a deeper control, and the world gets none. Over a world view (or no control) the
input belongs to the world and goes on to the renderer's selection and orders (`render/player.rs`);
over any other control the world never sees it. Every press first goes to FAF's
`uimain.OnMouseButtonPress` (popups close on a click outside them).

**Keys** go to the engine's hotkeys first: Ctrl+Shift+P (the ping grid), and, where 1, 2 or a
blocking focus below would keep it, a chord that types nothing (Ctrl or Alt held, or a function key)
bound to `Dump_Frame` (the screenshot key; FAF blocks key bindings there). Else they go to the first
of these that takes them:

1. an `Edit` with the focus (typed text, editing keys, Enter / Esc callbacks);
2. the newest input capture (`AddInputCapture`: FAF's modal dialogs);
3. the control holding the keyboard focus (`AcquireKeyboardFocus`). There is one holder, as in
   moho: a new taker replaces it, and when the holder abandons the focus nobody has it (the focus
   doesn't return to the previous holder);
4. the key map: the player's bindings (FAF's preset, or their own from `Game.prefs`), looked up by
   FAF's key names and run as console commands (`UserVm::console`). Most run in the interface's Lua
   (`UI_SelectByCategory` too, so FAF's smart select reads the new selection on its next line); a few
   (`UI_TrackUnit`, `UI_ExpandCurrentSelection`, ...) run in the engine (`render/console.rs`).
   On Windows keys are named by the layout's virtual key, as moho does, so a FAF `Game.prefs`
   binding works on any layout; elsewhere by their position on a US layout.

While an edit has the focus, the renderer's own keys (game speed, camera) stand down.

## Seeing the sim

**Units.** The interface sees units as `UserUnit`s (`src/ui/units.lua`), one Lua object per entity
id. Their methods read the latest snapshot (blueprint, army, health, position, work progress) and the
blueprints. Each beat the interface is handed the snapshots themselves (`ui::UiWorld`), not a list of
units: a unit's data is made when Lua asks (`GetUnitById`, the selection queries, `GetArmyAvatars`),
and a held unit's basics are written again the first time Lua reads them in a later beat (their
`stamp`), so a beat costs what the interface touches, not the number of units. The beat only drops
held units that are gone, and updates now the few with details (the construction panel's factory).
Selected units also get their details (`snapshot::UnitDetail`: queue, economy, fire state, script bits, build restrictions, stats), so FAF's panels answer from the sim. A detail's tables are
only rebuilt when that part changed, so a big selection doesn't make thousands of tables a beat.

**Selection.** When the renderer's selection changes, `UserVm::set_selection` runs FAF's
`gamemain.OnSelectionChanged`, so the unit view, orders and construction panels follow it. Details
arrive a beat after the selection, so the interface re-runs it when they do. The re-runs the engine
makes on its own (selected units lost, their command data changed) are paced by their cost
(`render::frame::SelectionPacing`): FAF's callback takes ~80 ms for 10k units, and a battle kills
selected units every beat. Lost units leave `GetSelectedUnits` at once. Selecting from the
interface (`SelectUnits`, `UISelectionByCategory`) is synchronous as in moho: `GetSelectedUnits()`
and selection orders see it on the next line. The renderer keeps one selection in the order things
happen: it adopts the interface's before each input event (a group key then a right click in one
frame orders the group), after the events and after the interface's frame, and tells the interface
of a click's selection at once (dropping any request older than it), so a hotkey later in the frame
acts on it.

**Sync.** At the end of each beat the sim copies its `Sync` table (`engine::sync`; engine objects
become entity ids) into the next snapshot. The renderer gives each copy to the interface in order and
FAF's `OnSync` (`/lua/UserSync.lua`) runs, so unit data, printed text, scores and alerts flow as FAF
expects.

**Beats and frames.** Each new tick, `UserVm::beat` moves `GameTick`, updates the economy and runs
FAF's `gamemain.OnBeat`. Each frame, `UserVm::frame` runs user threads and `OnFrame` (in a window, with the wall time since the interface's last frame, however long, as moho; the camera's step is limited to 0.1 s); building the draw list then calls `OnRenderWorld(delta)` of each world view with `SetCustomRender(true)`, whose `UI_Draw*` shapes go with that view to the renderer (`ui/world_draw.rs`).

**Engine statistics.** `__EngineStats` is moho's statistics tree (`{Name, Type, Value, Children}`
nodes under `Root`; the shape of a real dump is at the top of FAF's `/lua/system/performance.lua`).
Ours holds only the nodes FAF and mods read, each updated in place only when its value changes
(`ui::engine_stats`): `Frame` / `FPS`, `EntityCount` (`Unit`, `Projectile`, `Prop`, `Shield`, `Other`:
the sim's live entities, carried in the snapshot as `EngineCounts`), `Camera` / `Cursor` (`Position`
on the terrain or the water above it, `Elevation`: the terrain under it, the sea floor over water),
`Heap` (`Committed`, `Total`, `InUse`: all the process's resident memory) and some `Instance Counts`. The rest of moho's tree (render, sound,
sync, blips, task and script-object counts) is left out on purpose: either nothing reads it or ours
has no count with the same meaning. A reader that searches by name finds nothing for those nodes.

**Fog of war.** The interface only sees what the renderer's frame holds, which is the view army's
fog-of-war snapshot ([rendering.md](rendering.md#fog-of-war)). Undetected enemies aren't in it at
all, and radar blips are drawn but left out of the interface's unit data, so nothing in FAF's Lua can
identify them.

## Acting on the sim

Everything the interface does to the game becomes a player command, applied by the sim a tick later
like any other input, and recorded in replays ([sim.md](sim.md)).

- **Orders.** FAF's `Issue*` globals queue orders, which the renderer turns into player commands
  (`UserVm::take_orders`, `ui::command_kind`). Orders that need a target arm FAF's command mode, and
  the next left click on the world gives them (`PlayerControl::issue_mode`).
- **Queues ahead of the sim** (`ui/predicted.rs`): moho's `UserUnit` queue has an order the moment it
  is given; ours comes with a later snapshot, and with none while the game is paused. So builds,
  upgrades, script orders, what replaces them and the panel's build count edits are replayed over the
  sim's queue until a snapshot's `local_acked` covers each: `GetCommandQueue`, the build queue
  (`SetCurrentFactoryForQueueDisplay`: a factory's builds and an engineer's structures) and
  `OnQueueChanged` go by the result. Never sim state.
- **Unit settings** (`SetFireState`, `SetPaused`, `ToggleScriptBit`) are commands carrying a
  `Toggle`, applied through each unit's own Lua methods, so FAF's callbacks run.
- **`SimCallback({Func, Args})`** (pings, diplomacy, give units, the cheat menu, ...) converts `Args`
  to plain data when called and is sent in order with the orders.
- **Questions the renderer can't answer** (can a structure go here?) go to the sim as a
  `DebugRequest` and come back in a later snapshot, e.g. the build ghost's green / red
  ([rendering.md](rendering.md)). A click doesn't wait for that answer (until it comes, the spot's
  last answer stands), so rules the interface can test itself from the snapshot are tested there at
  once: a deposit-bound structure (extractor, hydrocarbon plant) off every deposit is red and isn't
  ordered (`frame.rs` `off_deposit`), and so is a structure whose build skirt overlaps one its army
  has queued (`queued_in_way`), counting orders the sim hasn't been given yet.
- **Cancelling an order**: Shift+Ctrl+right click on its waypoint, in any mode, takes it off every
  unit that has it (`Toggle::CancelOrder`). One still on its way, as any given while the game is
  paused is, is taken back instead (`OrderSender::withdraw`).

The player bot (`--player-bot`, `ui::player_bot`) is interface Lua too, and plays only through the
above ([running.md](../guides/running.md#player-bot)). It looks at its build ghosts with
`__engine_placement`: the renderer (`frame.rs` `GhostChecks`, windowed and headless) adds the spots it
asks about to the placement query after the cursor's own, and hands the answers back a beat later.

The engine also calls FAF's user-layer hooks, as moho does: `commandmode.OnCommandIssued` for every
order, `gamemain.OnPause` / `OnResume`, `gamemain.OnQueueChanged`, `commandgraph.OnCommandGraphShow`,
`uimain.OnApplicationResize`. Callbacks moho makes that we don't yet: #3.

## Cameras and world views

Each shown world view is a draw item with its rectangle and camera name. The scene draws each view's
camera into its rectangle, so FAF's split view works; with no interface the main camera fills the
window. Picks, box select, orders and rollover go through the view under the cursor
(`World::view_at`).

FAF's camera API (`GetCamera(name)`, `src/ui/camera.lua`) reads the renderer's cameras each frame and
queues moves (`MoveTo`, `SnapTo`, `SetZoom`, `TrackEntities`, `UIZoomTo`, ...), which the renderer
applies (`UserVm::take_camera_requests`). Timed moves ease from the current view; panning by hand
ends a move or a track. A move's point is taken whole (its height too) and, after every camera
update, the look-at point rests where the view line through it meets the terrain or the water
(`Camera::rest_on`), so the asked point stays in the middle of the view. The camera's own maths follows the retail exe
([verifying-against-the-binary.md](../research/verifying-against-the-binary.md#confirmed)).

The minimap (`isMiniMap`) has no camera of its own yet: it always shows the whole map, a left click
or drag on it moves the main camera to that point of the map (inside its black bars), and
`GetCamera('MiniMap')` reads the main camera. What it draws: [rendering.md](rendering.md#minimap).

Picture-in-picture popups: [pip.md](pip.md). The replay timeline: [replays.md](replays.md#the-timeline).

## Preferences

`GetPreference` / `SetPreference` keep the player's settings (options, key bindings, window
positions, profiles) in one store (`ui::prefs`). Tables go in and come out as **copies**, as moho's
do: FAF's options code relies on it to spot what changed.

At start it loads the first file that exists (`install::choose_prefs`):

1. `--prefs <file>`;
2. `dev/Game.prefs` in a source checkout, if you make one (it isn't committed);
3. the engine's own `Game.prefs` beside `settings.ini` (`install::config_dir`);
4. on Windows, Forged Alliance's own (`%LOCALAPPDATA%\Gas Powered Games\Supreme Commander Forged
   Alliance\Game.prefs`), so a FAF player keeps their options and hotkeys. It's only ever read.

Once the engine has its own file, Forged Alliance's is still read at each windowed start
(`install::Prefs::import`, `ui::prefs::import_faf_file`), so FAF hotkeys set up after the first
run, or before an engine version that didn't import them, come over. Only what ours lacks is
taken, and nothing in ours changes:

- the current profile's key bindings (`UserKeyMap` with its `UserKeyActions`), when our current
  profile has no key map of its own (none, or empty);
- each option in that profile's `options` that ours doesn't have, except the display and
  graphics ones (FAF's "video" group: adapters, fidelity, shadows, vsync, ...) and `ui_scale`
  (the engine scales by the window's scale factor or `--ui-scale`);
- `active_mods`, when ours has none: only the UI-only mods found in the `--vault` folder's `mods/`.
  FAF's `SessionInit.lua` (`mods.lua` `GetUiMods`) then runs them in game. Sim mods are left out:
  they change the game for every player, and may not run on the engine yet.

The file is written back only when something came over, and the log says what
(`imported Forged Alliance preferences`).

`SavePreferences` and the game ending (however it ends: the window closed, the interface's Exit, a
`--ticks` run done) write the store back in moho's format to the file it came from (or the
engine's own). FAF's key bindings dialog only sets preferences, so its bindings are kept that way. `--screenshot` runs read and write nothing unless given `--prefs`, so
screenshots look the same on every machine.

## Adding to the interface

Run FAF's interface and look for what's missing:

- Unimplemented user-layer globals and methods (from FAF's `/engine/User*.lua`) **warn once and return
  nil**, so the interface builds around them. `grep WARN game.log` lists the ones hit. The open list:
  #2.
- `UI_DOSCRIPT=/lua/ui/<file>.lua cargo test --test ui debug_doscript -- --ignored --nocapture`
  imports one interface file and prints why it fails.
- `--ui-lua "<code>"` runs Lua in the interface once it's up. With `--screenshot`, it captures a
  dialog: `--ui-lua "import('/lua/ui/dialogs/options.lua').CreateDialog(GetFrame(0))"`.

Implement the API in `ui::user_api` (globals) or on the control in `ui::controls`, with the typed
macros ([lua-api-types.md](../guides/lua-api-types.md)). Take behaviour from the binary over FAF's
annotations ([verifying-against-the-binary.md](../research/verifying-against-the-binary.md)).

A `WorldMesh` lives as long as its script object: its id is in a `ui::gc_handle::GcHandle` on the
object, and the ids its `Collected` queue returns are dropped before using the meshes. A `UserDecal`
is the other way round: the engine keeps its script object until `Destroy`, because FAF holds its
cursor rings only in weak-valued `TrashBag`s while they are shown.

`tests/ui.rs` checks that userInit boots, FAF's layout places controls where it says, the
economy bar shows the economy after a beat, and FAF's key bindings dialog lists, rebinds (kept
across a restart) and resets to its presets.
