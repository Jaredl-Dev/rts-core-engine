//! `GetPreference` / `SetPreference`: the player's settings (moho keeps them
//! in `Game.prefs`); dotted keys walk nested tables. `SavePreferences` asks
//! for the store to be written back ([`to_source`], the format moho writes:
//! one top-level assignment per table), which the renderer does
//! ([`crate::ui::UserVm::take_save_request`]).

use crate::engine::sim::lua_data::LuaData;
use mlua::prelude::*;

/// Loads a FAF `Game.prefs` (Lua source assigning top-level tables:
/// `profile`, `options`, ...) over the defaults, key by key.
pub fn load_file(lua: &Lua, source: &str) -> LuaResult<()> {
    let env = lua.create_table()?;
    let code = crate::engine::lua_translation::translate(source);
    let chunk = lua.load(code).set_name("=Game.prefs").set_environment(env.clone());
    chunk.exec()?;
    let set: LuaFunction = lua.globals().get("SetPreference")?;
    for pair in env.pairs::<String, LuaValue>() {
        let (k, v) = pair?;
        set.call::<()>((k, v))?;
    }
    migrate_profiles(lua)?;
    carry_over_cursor_lock(lua)
}

/// Moho's profiles are a list and `current` an index into it (what FAF's
/// and LOUD's `profile.lua` count and select by). Older prefs written by
/// this engine keyed them by name (`current = 'player'`): those profiles
/// move to the end of the list, by key, and `current` becomes the index of
/// the one it named.
fn migrate_profiles(lua: &Lua) -> LuaResult<()> {
    lua.load(
        r#"
        local profile = GetPreference('profile')
        if type(profile) ~= 'table' or type(profile.profiles) ~= 'table' then return end
        local list, named = {}, {}
        for k, v in pairs(profile.profiles) do
            if type(k) == 'number' then table.insert(list, k) else table.insert(named, k) end
        end
        if table.getn(named) == 0 and type(profile.current) ~= 'string' then return end
        table.sort(list)
        table.sort(named, function(a, b) return tostring(a) < tostring(b) end)
        local profiles, current = {}, nil
        for _, k in ipairs(list) do
            table.insert(profiles, profile.profiles[k])
            if k == profile.current then current = table.getn(profiles) end
        end
        for _, k in ipairs(named) do
            table.insert(profiles, profile.profiles[k])
            if k == profile.current then current = table.getn(profiles) end
        end
        profile.profiles = profiles
        profile.current = current or (table.getn(profiles) > 0 and 1 or nil)
        SetPreference('profile', profile)
        "#,
    )
    .set_name("=[engine prefs migration]")
    .exec()
}

/// The engine's two lock rows take the place of the original's Lock Fullscreen
/// Cursor To Window, whose On held the cursor in the menus too: in every
/// profile it carries over as Always, before the options' defaults are filled
/// in (FAF's `optionslogic.GetCurrent`).
fn carry_over_cursor_lock(lua: &Lua) -> LuaResult<()> {
    lua.load(
        r#"
        local profile = GetPreference('profile')
        if type(profile) ~= 'table' or type(profile.profiles) ~= 'table' then return end
        local changed = false
        for _, p in pairs(profile.profiles) do
            local options = type(p) == 'table' and p.options
            if type(options) == 'table' and options.lock_fullscreen_cursor_to_window == 1 and options.eng_lock_fullscreen_cursor == nil then
                options.eng_lock_fullscreen_cursor = 2
                changed = true
            end
        end
        if changed then SetPreference('profile', profile) end
        "#,
    )
    .set_name("=[engine prefs migration]")
    .exec()
}

/// Interface options [`import_faf`] leaves alone: the display, graphics
/// and API settings (FAF's options "video" group: the engine sets up its
/// own window and renderer) and `ui_scale` (the engine scales by the
/// window's own scale factor, or `--ui-scale`).
const NOT_IMPORTED: &[&str] = &[
    "primary_adapter",
    "secondary_adapter",
    "lock_fullscreen_cursor_to_window",
    "fidelity_presets",
    "render_skydome",
    "world_border",
    "fidelity",
    "shadow_quality",
    "shadow_resolution",
    "shadow_render_distance",
    "antialiasing",
    "texture_level",
    "level_of_detail",
    "frametime",
    "vsync",
    "bloom_render",
    "bloom_intensity",
    "graphics_api",
    "ui_scale",
];

/// Brings what the store lacks over from Forged Alliance's `Game.prefs`
/// (`faf_source`), never changing what it has: the current profile's key
/// bindings (`UserKeyMap` with its `UserKeyActions`, when the store's
/// profile has no key map of its own), each interface option of that
/// profile's `options` the store's profile lacks (not [`NOT_IMPORTED`]),
/// and the active mods (`active_mods`, when the store has none) that are
/// in `ui_mods`, the UI-only mods the engine can find (FAF's
/// `SessionInit.lua` then runs them; sim mods aren't taken). Returns what
/// it took (`UserKeyMap`, `options.tooltips`, `active_mods`, ...).
pub fn import_faf(lua: &Lua, faf_source: &str, ui_mods: &std::collections::BTreeSet<String>) -> LuaResult<Vec<String>> {
    let faf = lua.create_table()?;
    let code = crate::engine::lua_translation::translate(faf_source);
    lua.load(code).set_name("=Forged Alliance Game.prefs").set_environment(faf.clone()).exec()?;
    let mods = lua.create_table()?;
    for uid in ui_mods {
        mods.raw_set(uid.as_str(), true)?;
    }
    let skip = lua.create_table()?;
    for k in NOT_IMPORTED {
        skip.raw_set(*k, true)?;
    }
    lua.load(
        r#"
        local faf, uiMods, skip = ...
        local took = {}
        local function empty(t) return type(t) ~= 'table' or next(t) == nil end
        local function current(p)
            if type(p) ~= 'table' or type(p.profiles) ~= 'table' then return nil end
            local t = p.profiles[p.current] or p.profiles[tonumber(p.current) or 0]
            if type(t) == 'table' then return t end
        end
        local theirs = current(faf.profile)
        if theirs then
            local profile = GetPreference('profile')
            if type(profile) ~= 'table' then profile = {} end
            if type(profile.profiles) ~= 'table' then profile.profiles = {} end
            if type(profile.profiles[profile.current]) ~= 'table' then
                table.insert(profile.profiles, { Name = 'Player' })
                profile.current = table.getn(profile.profiles)
            end
            local mine = profile.profiles[profile.current]
            if empty(mine.UserKeyMap) and not empty(theirs.UserKeyMap) then
                mine.UserKeyMap = theirs.UserKeyMap
                table.insert(took, 'UserKeyMap')
                if not empty(theirs.UserKeyActions) then
                    if type(mine.UserKeyActions) ~= 'table' then mine.UserKeyActions = {} end
                    for k, v in pairs(theirs.UserKeyActions) do
                        if mine.UserKeyActions[k] == nil then mine.UserKeyActions[k] = v end
                    end
                    table.insert(took, 'UserKeyActions')
                end
            end
            if type(theirs.options) == 'table' then
                if type(mine.options) ~= 'table' then mine.options = {} end
                local names = {}
                for k, v in pairs(theirs.options) do
                    if type(k) == 'string' and mine.options[k] == nil and not skip[k] then
                        mine.options[k] = v
                        table.insert(names, k)
                    end
                end
                table.sort(names)
                for _, k in ipairs(names) do table.insert(took, 'options.' .. k) end
            end
            if table.getn(took) > 0 then SetPreference('profile', profile) end
        end
        if GetPreference('active_mods') == nil and type(faf.active_mods) == 'table' then
            local active, any = {}, false
            for uid, on in pairs(faf.active_mods) do
                if on and uiMods[uid] then active[uid] = true any = true end
            end
            if any then
                SetPreference('active_mods', active)
                table.insert(took, 'active_mods')
            end
        end
        return took
        "#,
    )
    .set_name("=[engine prefs import]")
    .call((faf, mods, skip))
}

/// [`import_faf`] on files: the engine's own `Game.prefs` (`own`) takes
/// what it lacks from Forged Alliance's (`faf`) and is written back when
/// anything came over. Nothing happens unless both exist. Returns what it
/// took.
pub fn import_faf_file(own: &std::path::Path, faf: &std::path::Path, ui_mods: &std::collections::BTreeSet<String>) -> Result<Vec<String>, String> {
    if !own.is_file() || !faf.is_file() {
        return Ok(Vec::new());
    }
    let read = |p: &std::path::Path| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{}: {e}", p.display()));
    let lua = Lua::new();
    register(&lua).map_err(|e| e.to_string())?;
    load_file(&lua, &read(own)?).map_err(|e| format!("{}: {e}", own.display()))?;
    let took = import_faf(&lua, &read(faf)?, ui_mods).map_err(|e| format!("{}: {e}", faf.display()))?;
    if !took.is_empty() {
        let store = LuaData::from_lua(&LuaValue::Table(lua.named_registry_value("user.prefs").map_err(|e| e.to_string())?));
        save_file(own, &store).map_err(|e| format!("{}: {e}", own.display()))?;
    }
    Ok(took)
}

/// The UI-only mods in a vault's `mods/` folder (each folder's
/// `mod_info.lua` with `ui_only = true`), by uid: the mods of Forged
/// Alliance's `active_mods` [`import_faf`] may take.
pub fn ui_mods_in(vault: &std::path::Path) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let Ok(dirs) = std::fs::read_dir(vault.join("mods")) else { return out };
    let lua = Lua::new();
    for dir in dirs.flatten() {
        let Ok(bytes) = std::fs::read(dir.path().join("mod_info.lua")) else { continue };
        let Ok(env) = lua.create_table() else { continue };
        let code = crate::engine::lua_translation::translate(&String::from_utf8_lossy(&bytes));
        if lua.load(code).set_name("=mod_info.lua").set_environment(env.clone()).exec().is_err() {
            continue;
        }
        if env.raw_get::<Option<bool>>("ui_only").ok().flatten() == Some(true)
            && let Ok(Some(uid)) = env.raw_get::<Option<String>>("uid") {
            out.insert(uid);
        }
    }
    out
}

pub fn register(lua: &Lua) -> LuaResult<()> {
    let store = lua.create_table()?;
    lua.set_named_registry_value("user.prefs", store)?;
    lua.load(
        r#"
        local store = ...
        -- Moho hands out (and keeps) copies: a caller editing what it got
        -- doesn't change the store until it sets it back, which
        -- optionslogic's SetCurrent relies on to see what changed.
        local function copy(v)
            if type(v) ~= 'table' then return v end
            local t = {}
            for k, x in pairs(v) do t[copy(k)] = copy(x) end
            return t
        end
        -- A path segment that is a number names an array slot when the
        -- table has one there: FAF's profiles are a list, read as
        -- `'profile.profiles.' .. current` with `current` an index.
        local function slot(t, p)
            local n = tonumber(p)
            if t[p] == nil and n ~= nil and t[n] ~= nil then return n end
            return p
        end
        local function walk(key, create)
            local t = store
            local parts = {}
            for part in string.gmatch(key, '[^%.]+') do table.insert(parts, part) end
            for i = 1, table.getn(parts) - 1 do
                local p = slot(t, parts[i])
                if type(t[p]) ~= 'table' then
                    if not create then return nil end
                    t[p] = {}
                end
                t = t[p]
            end
            local last = parts[table.getn(parts)]
            return t, last and slot(t, last)
        end
        function GetPreference(key, default)
            local t, last = walk(key, false)
            if t == nil or last == nil then return default end
            local v = t[last]
            if v == nil then return default end
            return copy(v)
        end
        function SetPreference(key, value)
            local t, last = walk(key, true)
            if t and last then t[last] = copy(value) end
        end
        function SavePreferences() rawset(_G, '__engine_save_prefs', true) end
        -- A fresh player profile, as a new install has: the minimap on.
        -- Profiles are a list and `current` an index, as in moho.
        SetPreference('profile', { current = 1, profiles = { { Name = 'Player', stratview = true } } })
        "#,
    )
    .set_name("=[engine prefs]")
    .call::<()>(lua.named_registry_value::<LuaTable>("user.prefs")?)
}

/// The preferences as a `Game.prefs` file: each top-level key assigned its
/// value, nested tables indented by tab, keys in [`LuaData`]'s order
/// (numbers, then strings) so the same store always writes the same file.
/// Values that can't be written back (functions, userdata) are left out.
pub fn to_source(prefs: &LuaData) -> Vec<u8> {
    let mut out = Vec::new();
    let LuaData::Table(fields) = prefs else { return out };
    for (k, v) in fields {
        let LuaData::String(name) = k else { continue };
        if !is_identifier(name) || matches!(v, LuaData::Nil) {
            continue;
        }
        out.extend_from_slice(name);
        out.extend_from_slice(b" = ");
        write_value(&mut out, v, 0);
        out.extend_from_slice(b"\n");
    }
    out
}

fn write_value(out: &mut Vec<u8>, v: &LuaData, depth: usize) {
    match v {
        LuaData::Nil => out.extend_from_slice(b"nil"),
        LuaData::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        LuaData::Number(bits) => write_number(out, f64::from_bits(*bits)),
        LuaData::String(s) => write_string(out, s),
        LuaData::Table(fields) => {
            if fields.iter().all(|(_, v)| matches!(v, LuaData::Nil)) {
                out.extend_from_slice(b"{}");
                return;
            }
            out.extend_from_slice(b"{\n");
            for (k, v) in fields.iter().filter(|(_, v)| !matches!(v, LuaData::Nil)) {
                out.extend(std::iter::repeat_n(b'\t', depth + 1));
                match k {
                    LuaData::String(name) if is_identifier(name) => out.extend_from_slice(name),
                    _ => {
                        out.push(b'[');
                        write_value(out, k, depth + 1);
                        out.push(b']');
                    }
                }
                out.extend_from_slice(b" = ");
                write_value(out, v, depth + 1);
                out.extend_from_slice(b",\n");
            }
            out.extend(std::iter::repeat_n(b'\t', depth));
            out.push(b'}');
        }
    }
}

/// Integers as integers; other numbers as the shortest text that reads
/// back to the same value (non-finite ones as expressions Lua evaluates).
fn write_number(out: &mut Vec<u8>, n: f64) {
    let text = if n.is_nan() {
        "(0/0)".to_owned()
    } else if n.is_infinite() {
        if n > 0.0 { "math.huge".to_owned() } else { "-math.huge".to_owned() }
    } else if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n:?}")
    };
    out.extend_from_slice(text.as_bytes());
}

fn write_string(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for &c in s {
        match c {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            c if c < 0x20 || c == 0x7f => out.extend_from_slice(format!("\\{c:03}").as_bytes()),
            c => out.push(c),
        }
    }
    out.push(b'"');
}

/// A name Lua reads as a bare key (`name = ...`): not a keyword.
fn is_identifier(s: &[u8]) -> bool {
    const KEYWORDS: &[&[u8]] = &[
        b"and", b"break", b"continue", b"do", b"else", b"elseif", b"end", b"false", b"for", b"function", b"if", b"in", b"local", b"nil", b"not", b"or", b"repeat", b"return",
        b"then", b"true", b"until", b"while",
    ];
    matches!(s.first(), Some(c) if c.is_ascii_alphabetic() || *c == b'_') && s.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') && !KEYWORDS.contains(&s)
}

/// Writes `prefs` to `path`: a temporary file beside it first, then renamed
/// over it, so a crash mid-write leaves the old file whole.
pub fn save_file(path: &std::path::Path, prefs: &LuaData) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("prefs.tmp");
    std::fs::write(&tmp, to_source(prefs))?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store written out and read back is the same store (moho's format:
    /// nested tables, list entries, keys that need brackets, escapes).
    #[test]
    fn prefs_round_trip_through_the_file() {
        let lua = Lua::new();
        register(&lua).unwrap();
        lua.load(
            r#"
            SetPreference('options', { ui_scale = 1.25, tooltips = false, uvd_format = 'full', tooltip_delay = 0.1 })
            SetPreference('UserKeyMap', { ['Shift-E'] = 'shift_reclaim', ['1'] = 'group1' })
            SetPreference('Windows.Debug', { x = 10, list = { 'a', "b\"q\n", 3 } })
            SetPreference('end_key', { ['end'] = 1 })
            "#,
        )
        .exec()
        .unwrap();
        let store = |lua: &Lua| LuaData::from_lua(&LuaValue::Table(lua.named_registry_value("user.prefs").unwrap()));
        let before = store(&lua);
        let text = to_source(&before);
        let again = Lua::new();
        register(&again).unwrap();
        load_file(&again, std::str::from_utf8(&text).unwrap()).unwrap();
        assert_eq!(store(&again), before, "{}", String::from_utf8_lossy(&text));
        assert_eq!(to_source(&store(&again)), text, "the same store writes the same file");
    }

    /// Forged Alliance's key bindings, interface options and UI mods come
    /// over into a store without them, and nothing the store has changes:
    /// its own key map, options it sets, its mods; display options and
    /// sim mods stay behind. A second import takes nothing.
    #[test]
    fn imports_what_ours_lacks_from_faf_prefs() {
        let dir = std::env::temp_dir().join(format!("rts-prefs-import-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mods/hud/")).unwrap();
        std::fs::create_dir_all(dir.join("mods/units/")).unwrap();
        std::fs::write(dir.join("mods/hud/mod_info.lua"), "name = 'HUD'\nuid = 'hud-1'\nui_only = true\n").unwrap();
        std::fs::write(dir.join("mods/units/mod_info.lua"), "name = 'Units'\nuid = 'units-1'\nui_only = false\n").unwrap();
        let ui_mods = ui_mods_in(&dir);
        assert_eq!(ui_mods.iter().map(String::as_str).collect::<Vec<_>>(), ["hud-1"]);
        let faf = dir.join("faf.prefs");
        std::fs::write(
            &faf,
            r#"
            profile = {
                current = 2,
                profiles = {
                    { Name = 'Old', UserKeyMap = { ['A'] = 'old' } },
                    {
                        Name = 'Them',
                        UserKeyMap = { ['Q'] = 'my_action', ['Shift-Q'] = 'shift_my_action' },
                        UserKeyActions = { my_action = { action = 'UI_Lua print(1)', category = 'user' } },
                        options = { tooltips = false, econ_warnings = false, primary_adapter = '1920,1080,60', ui_scale = 1.25 },
                    },
                },
            }
            active_mods = { ['hud-1'] = true, ['units-1'] = true, ['gone-1'] = true }
            "#,
        )
        .unwrap();
        let read = |p: &std::path::Path| {
            let lua = Lua::new();
            register(&lua).unwrap();
            load_file(&lua, &std::fs::read_to_string(p).unwrap()).unwrap();
            lua
        };
        // Ours without a key map: everything harmless comes over.
        let fresh = dir.join("fresh.prefs");
        std::fs::write(&fresh, "profile = { current = 1, profiles = { { Name = 'Player', stratview = true, options = { tooltips = true } } } }\n").unwrap();
        let took = import_faf_file(&fresh, &faf, &ui_mods).unwrap();
        assert_eq!(took, ["UserKeyMap", "UserKeyActions", "options.econ_warnings", "active_mods"]);
        let got: String = read(&fresh)
            .load(
                r#"
                local p = GetPreference('profile.profiles.1')
                local mods = {}
                for uid in GetPreference('active_mods') do table.insert(mods, uid) end
                return table.concat({ p.Name, tostring(p.stratview), p.UserKeyMap['Q'], p.UserKeyActions.my_action.action, tostring(p.options.tooltips),
                    tostring(p.options.econ_warnings), tostring(p.options.primary_adapter), tostring(p.options.ui_scale), table.concat(mods, ',') }, ' ')
                "#,
            )
            .eval()
            .unwrap();
        assert_eq!(got, "Player true my_action UI_Lua print(1) true false nil nil hud-1");
        assert!(import_faf_file(&fresh, &faf, &ui_mods).unwrap().is_empty(), "nothing left to take");
        // Ours with its own key map and mods: only the option it lacks.
        let own = dir.join("own.prefs");
        let text = "profile = { current = 1, profiles = { { Name = 'Player', UserKeyMap = { ['W'] = 'mine' }, options = { tooltips = true, econ_warnings = true } } } }\nactive_mods = {}\n";
        std::fs::write(&own, text).unwrap();
        assert!(import_faf_file(&own, &faf, &ui_mods).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&own).unwrap(), text, "untouched");
        // No FAF file: nothing.
        assert!(import_faf_file(&own, &dir.join("missing.prefs"), &ui_mods).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_preferences_asks_for_a_save() {
        let lua = Lua::new();
        register(&lua).unwrap();
        assert_eq!(lua.globals().raw_get::<Option<bool>>("__engine_save_prefs").unwrap(), None);
        lua.load("SavePreferences()").exec().unwrap();
        assert_eq!(lua.globals().raw_get::<Option<bool>>("__engine_save_prefs").unwrap(), Some(true));
    }
}
