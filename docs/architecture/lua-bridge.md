# Lua Bridge

## Runtime
`mlua` with Luau feature.

SupCom ran its own Lua 5.0, with syntax of its own. We run Luau, so every script is translated from SupCom Lua to Luau before it's compiled ([Translation](#translation-supcom-lua-to-luau)), and every script reaches the VM through one loading path ([Loading scripts](#loading-scripts)).

## Loading scripts

All game Lua (FAF's, the base game's, mods', maps') is loaded the same way, through `doscript` / `dofile` (`src/engine/api/dofile_or_script.rs`):

```
VFS file ──▶ hooks appended ──▶ translated ──▶ compiled ──▶ lua.load(bytecode)
             (moho's script      (VFS transform  (ScriptCache:   (optionally in
              hooks, then the     for `.lua`,     Luau bytecode   an `env` table)
              session's mods)     cached)         per path)
```

1. **Read and hook** (`Vfs::read_processed`): the file at the top mount, with moho's script hooks appended (each hook folder's file of the same path runs after it, in the same chunk), plus a session's mod hooks (`engine::mods::ModHooks`).
2. **Translate**: a VFS transform registered for `.lua` (`build_game_files` in `src/engine/mod.rs`) runs [`lua_translation::translate`](#translation-supcom-lua-to-luau) once per file (a [precompiled chunk](#precompiled-chunks) is decompiled first). The VFS caches the result, so it's shared by every session in the process.
3. **Compile** (`ScriptCache`, `src/engine/lua/script_cache.rs`): Luau bytecode per path. At startup a background thread translates and compiles every `.lua` / `.bp` in parallel on rayon, in the order Lua will ask for them. On a miss, the VM compiles inline. Compiling is deterministic, so if both race they produce the same bytes.
4. **Load**: `lua.load(bytecode)`, bound to `env` if one is given. The chunk then runs from a tiny Luau wrapper, not from Rust, so script errors stay plain Lua values, and nested `doscript`s don't stack Rust frames or hold the VFS lock.

A file that's missing raises `Unable to find file <path>`, as the real `doscript` does (so FAF's `import` of a missing module raises `Error importing`). One that doesn't compile is skipped with a warning, as moho's `SCR_LuaDoFileConcat` does: FAF's map scan relies on that.

**The rule: never `lua.load` game source yourself.** Go through `doscript` (or `ScriptCache`), or the script misses the translation, the hooks, the mod hooks and the cache. Lua that isn't in the VFS translates itself before loading: the init file and the init VM's `dofile` (real files), `Game.prefs` (`ui/prefs.rs`), the console's `ui_lua` and `--ui-lua` (`ui::run_source`), and `--script` files (`engine/session.rs`). A `--script` file is therefore game Lua, like a probe's body shared with the real game: `#` starts a comment (use `table.getn`) and `^` is XOR (use `math.pow`); the test `repo_scripts_are_game_lua` holds the repo's scenes, audits, scenario tests and probe bodies to it. Engine-written Lua (the chunks in `src/`) is plain Luau and isn't translated.

`.bp` files go through the same path but have no translation transform: FAF's blueprints use no SupCom-only syntax. A mod's blueprint that did would fail to compile.

### `import`
`import(path)` is FAF's own Lua (`/lua/system/import.lua`), built on our `doscript(path, env)`. It makes a module table whose metatable falls back to `_G`, runs the file in it, and caches it. Each module gets its own environment, so its globals don't leak into `_G`. Every caller gets the **same** table, which class inheritance depends on.

A unit, projectile or prop whose script module is missing, fails to load or doesn't define its class gets the base `Unit`, `Projectile` or `Prop` instead, with a warning, as in moho (`entity::blueprint_script_class`). A mod's broken hook then makes a plain unit that can still be killed, not an entity without a script object.

### Reloading changed files
`--enable-disk-watch` (the game's `/EnableDiskWatch`) watches the VFS's folder mounts (`src/engine/disk_watch.rs`). When a file already in the VFS changes, its cached source and bytecode are dropped and it joins a change log. Each consumer reads the log from its own cursor:
- **Scripts**: each VM calls every function in its `__diskwatch` table with the lowercase VFS path. FAF's `import.lua` registers `dirty_module` there: it runs the module's `__moduleinfo.OnDirty`, then removes it and every module that imported it from `__modules`, so the next `import` runs the new file (and `OnReload` gets the new module). A changed hook file reloads the script it hooks.
- **Blueprints**: a changed `.bp` goes to the VM's `ReloadBlueprint` (FAF's `Blueprints.lua`), which re-runs the file and the mod pipeline on that blueprint alone and registers it again. The new fields are merged into the table registered before, which keeps its ordinal and identity, so a field the new file leaves out keeps its old value, as FAF documents for moho. Then unit defaults and `categories` are rebuilt, and the sim's per-blueprint caches are cleared (footprints, skirts, buildable sets, projectile templates, effect lifetimes). Each such cache registers itself as a `DerivedCache` beside its type (`derived_cache!`, `src/engine/api/blueprints.rs`); a new one must, and must be added to the test `every_derived_cache_is_rebuilt_on_reload`. Units already out keep what the sim copied into them when they were made; new ones get the new blueprint.
- **Models and textures**: the renderer reloads any model whose mesh or textures changed, and any animation clip, when next drawn. It also reloads emitter, trail and beam blueprints and their textures for new effects, and interface textures.

The interface is told every frame, the sim before each tick (but not in a networked game, where it would desync), and the renderer with each snapshot. A sim reload marks the game's recording, which then won't load ([replays.md](replays.md#recordings)). `tests/disk_watch.rs` edits a mod's files under a running game. Not reloaded: files inside archives, files added after startup, the map (terrain, decals), strategic icons, sounds, and the sim's copies of skeletons and clips (bone positions).

## Translation: SupCom Lua to Luau

`src/engine/lua_translation/`, one module per difference, run in this order by `translate()`:

| SupCom Lua | Luau | Pass |
|---|---|---|
| A UTF-8 BOM at the start | rejected | stripped (`strip_bom`) |
| nested long brackets: `[[a [[b]] c]]`, `--[[ a [[ b ]] c ]]` (5.0 nests them) | ends at the first `]]` | a nesting bracket gets a level, `[=[ ... ]=]` (`long_bracket.rs`) |
| `# comment` (line start or after code) | `#` is the length operator | `#` → `--` (`hash_comment.rs`) |
| `1then`: a numeral with a name or keyword straight after it (5.0's lexer stops at the end of the numeral) | one malformed number | a space is inserted, `1 then` (`numeral.rs`; hex literals, names like `a1then`, strings and comments untouched) |
| `a != b` | only `~=` | `!=` → `~=` (`neq.rs`; a plain text replace, so it would also change a `!=` inside a string. FAF has none) |
| `{&N &M}` (table pre-size hints) | not valid | stripped to `{}` (`prealloc.rs`) |
| `&`, `\|`, `~`, `<<`, `>>`; on a non-number they call the metamethod `__band`, `__bor`, `__pow`, `__bshl`, `__bshr` (LuaPlus_1081.dll's event table; UMT pipes queries with `__bor`) | no bitwise operators | `__bit_and`, `__bit_or`, `__bit_xor`, `__bit_shl`, `__bit_shr`, `__bit_not` (`bitwise.rs`, parsed with `full_moon` as Lua 5.3 + Luau), shims in `lua50_aliases.lua` that give numbers to `bit32` and dispatch metamethods otherwise |
| `a ^ b` is XOR (moho's patch; power is `math.pow`). FAF's `x ^ 0` truncates | power | `__bit_xor(a, b)` (`bitwise.rs`), keeping `^`'s precedence (above unary minus) |
| implicit `arg` table in `function(...)` | no such local | `local arg = table.pack(...)`, only where `arg` is used (`vararg.rs`) |
| `for k, v in t do` over a table (5.0) | calls the table if it has `__call` (FAF classes do) | `for k, v in __forin(t)`, which iterates tables with `next` (`forin.rs`) |
| `ipairs` as a value (`for _, v in ipairs, t do`, `local f = ipairs`): 5.0's `ipairs` is its own generator, and `ipairs(t, i)` steps | ignores the index, so the loop never ends | value uses of the global → `__ipairs50`, the 5.0 function (`ipairs50.rs`, shim in `lua50_aliases.lua`). Calls, fields and aliases (`local ipairs = ipairs`) keep the builtin and its fast loops; a file that declares its own `ipairs` is left alone. None in FAF |
| `continue` | native | unchanged |

`lexscan.rs` holds the byte-level scanners the passes share, so none of them rewrites text inside strings or comments.

To add one: write a new pass module, add it to `translate()`, and test it against real FAF files (`actual_fa_files_tests.rs`). The other Lua 5.0 differences are runtime ones, not syntax: see [Moho VM semantics we replicate](#moho-vm-semantics-we-replicate).

### Precompiled chunks

Some vault mods ship `.lua` files as moho's precompiled Lua 5.0 bytecode (ReUI's releases do). Moho's loader runs them; Luau can't. So `translate_bytes`, the VFS transform, decompiles a chunk that starts with `\x1bLua` back to Lua source (`src/engine/lua_translation/lua50/`) and translates that like any other file. The script then goes through the same loading path as source: hooks, imports, the script cache and the debugger work as before.

- **Format** (`undump.rs`): stock 5.0's `lundump` layout with moho's sizes: 4-byte `int`, `size_t` and instructions, and 4-byte `float` numbers. The header has one byte more than stock 5.0 (`05 01 01` where stock has the version `0x50` and the endianness); every chunk seen has the same header, which is matched exactly. Anything else is rejected.
- **Opcodes** (`opcode.rs`): moho's VM has 39, not 35: `BAND`, `BOR`, `BSHL` and `BSHR` sit between `DIV` and `POW`, which renumbers everything after them (the binary's opcode-name table). `POW` is printed as `^`, which the bitwise pass turns into XOR, as moho runs it.
- **Decompiling** (`structure.rs`): it reads the code as 5.0's compiler wrote it. Locals, their scopes and names come from the debug info; temporaries become nested expressions; conditional jumps reduce to `and` / `or` trees; `if` / `while` / `repeat` / `for` / `break` / `continue` are matched by their jump patterns (including 5.0's threading of a jump that lands on a `JMP` through to that jump's target). A local scope that ends early gets a `do ... end`, which also keeps 5.0's `repeat` scoping (the body's locals aren't seen by `until`). Each statement is printed on the line its first instruction came from, where that's still ahead, so error lines point near the right place.
- **Fallback** (`dispatch.rs`): a function that doesn't match (or has no debug info) is lowered to a `while` loop over a pc instead, with a warning in the log: registers as locals, a captured register as a box that `CLOSE` replaces, so closures keep Lua's semantics.
- A chunk that can't be read becomes a script that raises `precompiled Lua chunk can't be decompiled: ...`, so only the code that loads it fails.
- As in moho, bytes after the chunk are ignored: a script hook appended to a precompiled file doesn't run.

The output is checked by compiling it back with Lua 5.0.3's `luac`, patched for moho's layout (the header, `float` numbers, the four extra opcodes): for every function the structured path handles it gives the original bytecode, line info aside. `lua50/testdata/` has chunks built that way with their sources; the tests run each decompiled (and each forced through the fallback) against its source. `LUA50_SAMPLES=<folder>` adds a test over every chunk in a folder of mods.

## Coroutine scheduler
FAF uses `ForkThread` / `WaitSeconds` extensively. Key design:
- `ForkThread(fn, ...)` pushes to a `pending_fork` queue; picked up at end of tick
- `WaitSeconds(n)` yields with a resume tick target
- Sim waits are moho's (`Scheduler::wait`, measured in the real game): `coroutine.yield(n)` (FAF's sim `WaitTicks`) wakes `floor(n) - 1` ticks later, at least 1; below 1 it runs again at once, before any other thread; a bare yield, or one of a non-number or a negative count, ends the thread (`CLuaTask::Execute`). `ResumeThread` also cuts a `WaitTicks` short: the thread runs this tick if the pass hasn't reached it yet, else next tick (`Scheduler::resume`). FAF's `WaitSeconds(n)` is `WaitTicks(n * 10 + 1)`, so `n` seconds. The interface VM's yields still wait `max(n, 1)` frames (unmeasured)
- Scheduler: `BinaryHeap` (sleeping by tick) + `VecDeque` (ready to run)
- Run `drain_ready_queue()` each tick, then `wake_sleeping_tasks(current_tick)`
- Collect pending forks **after each resume** so children are visible same tick

## Native → Lua callbacks
- Rust systems produce `SimEvent` variants (OnDamaged, OnKilled, OnCreate, OnImpact...)
- Events are drained **after all Rust systems finish** — end of tick phase
- Callbacks are **synchronous** — Lua runs inline, blocks until done
- Per-entity callback tables stored in Lua registry: `__entity_callbacks[entity_id][method_name]`

```rust
// Drain events after systems, before next tick
for event in world.drain_events() {
    callbacks.dispatch(event)?;
}
coroutine_scheduler.tick(current_tick);
```

## Table pre-allocation
For known-shape game objects, use `create_table_with_capacity(0, n)` on Rust side.
On Lua side, always use constructor literals with all keys defined — compiler pre-sizes the hash part.

## Type checking
Luau types are static analysis only — VM does not enforce at runtime. Use `luau-analyze` as an optional pre-load step (dev/CI only). Gate behind env var `FAF_TYPECHECK=1`.

## Moho VM semantics we replicate
| Behaviour | Where |
|-----------|-------|
| Indexing `nil` yields `nil` (writes/calls still raise) | `api/nil_metatable.rs` — per-type metatable on nil |
| Indexing a boolean, number, function or userdata yields `nil` too; ours logs a warning once per call site for numbers, functions and userdata, as that is nearly always a script bug. Writes to numbers and userdata raise; a field written on a boolean or a function is kept, for every value of that type (FAF's `config.lua` locks booleans) | `api/nil_metatable.rs` (`register_booleans`, `register_number_metatable`, `register_functions`, `add_nil_index` on every handle type) |
| `VDist3` reads a `nil` vector as `{0, 0, 0}` (`VDist3Sq` and `VDist2` raise) | `lua/shims/vector_math.lua` |
| Ordering comparisons with `nil` or mismatched types are `false` | patched Luau, `vendor/luau0-src/MOHO_PATCHES.md` |
| Implicit vararg `arg` table | `lua_translation/vararg.rs` |
| `math.mod`, `math.pow`, `string.gfind`, `table.setn` | `lua/shims/lua50_aliases.lua` |
