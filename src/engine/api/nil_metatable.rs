//! Moho gives `nil` a type metatable so indexing nil yields nil instead of
//! raising (`/lua/system/config.lua` calls `getmetatable(nil)`). FAF code relies
//! on this everywhere, e.g. `bp.Transport.DockingSlots` for units without a
//! `Transport` table.
//!
//! Luau supports per-type metatables for non-table types via the C API, so we
//! install `{ __index = {} }` on nil. The lookup only runs on the would-be-error
//! path, and an empty table (rather than a function) avoids a call per access.
//! Writes to nil, numbers and userdata still raise; booleans and functions keep
//! the fields written on them ([`field_metatable`]).
//!
//! The metatables themselves stay writable: FAF's `config.lua` (`metacleanup`)
//! gives each of nil, false, 0 and '' a metatable whose `__newindex` raises,
//! and Luau can't set a metatable on a readonly table. nil's `__index` table
//! is readonly, so nothing can make indexing nil yield a value.

use mlua::prelude::*;

/// `{ __index = <readonly empty table> }`.
fn index_to_nil(lua: &Lua) -> LuaResult<LuaTable> {
    let index = lua.create_table()?;
    index.set_readonly(true);
    let mt = lua.create_table()?;
    mt.raw_set("__index", index)?;
    Ok(mt)
}

pub fn register(lua: &Lua) -> LuaResult<()> {
    let mt = index_to_nil(lua)?;
    // SAFETY: stack holds [mt]; push nil, copy mt, set it as nil's type
    // metatable (pops the copy), then exec_raw's StackGuard restores the stack.
    unsafe {
        lua.exec_raw::<()>(mt, |state| {
            mlua::ffi::lua_pushnil(state);
            mlua::ffi::lua_pushvalue(state, -2);
            mlua::ffi::lua_setmetatable(state, -2);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexing_nil_yields_nil() {
        let lua = Lua::new();
        register(&lua).unwrap();
        let v: LuaValue = lua
            .load("local bp = {} return bp.Transport.DockingSlots")
            .eval()
            .unwrap();
        assert!(v.is_nil());
    }

    #[test]
    fn writing_to_nil_still_errors() {
        let lua = Lua::new();
        register(&lua).unwrap();
        assert!(lua.load("local t = {} t.a.b = 1").exec().is_err());
    }

    /// Guards the vendored Luau patch (vendor/luau0-src/MOHO_PATCHES.md).
    #[test]
    fn mismatched_types_order_by_type() {
        let lua = Lua::new();
        // nil sorts first: `nil > 80` false, `nil < 80` true, `1 <= nil`
        // false, `80 > nil` true (FAF's GetTopmostWorldViewAt).
        let r: (bool, bool, bool, bool) = lua
            .load("local t = {} return t.x > 80, t.x < 80, 1 <= t.x, 80 > t.x")
            .eval()
            .unwrap();
        assert_eq!(r, (false, true, false, true));
        // Same-type values with no order still raise, as in moho.
        assert!(lua.load("local t = {} return t.x >= t.y").exec().is_err());
        assert!(lua.load("return true < false").exec().is_err());
        // boolean < number < string.
        let mixed: (bool, bool) = lua.load("return false > 0, 1 < 'a'").eval().unwrap();
        assert_eq!(mixed, (false, true));
        // Same-type comparisons are unchanged.
        let same: (bool, bool) = lua.load("return 1 < 2, 'a' < 'b'").eval().unwrap();
        assert_eq!(same, (true, true));
    }

    /// FAF's `config.lua` `metacleanup`, verbatim in behaviour: it must run
    /// on our type metatables and then block writes to them.
    #[test]
    fn faf_metacleanup_runs_and_blocks_writes() {
        let lua = Lua::new();
        register(&lua).unwrap();
        register_booleans(&lua).unwrap();
        register_number_metatable(&lua).unwrap();
        for v in ["nil", "false", "0", "''"] {
            lua.load(format!("setmetatable(getmetatable({v}), {{ __newindex = function() error('blocked', 2) end }})"))
                .exec()
                .unwrap();
        }
        for v in ["nil", "false", "0", "''"] {
            assert!(lua.load(format!("getmetatable({v}).x = 1")).exec().is_err(), "{v}");
        }
        assert!(lua.load("getmetatable(nil).__index.x = 1").exec().is_err());
        // Nor can a write get through the value itself.
        assert!(lua.load("local b = false b.x = 1").exec().is_err());
        // The sim's numbers index to nil, as moho's, but writes still raise.
        let v: LuaValue = lua.load("local n = 0 return n.x").eval().unwrap();
        assert!(v.is_nil());
        assert!(lua.load("local n = 0 n.x = 1").exec().is_err());
    }

    #[test]
    fn calling_nil_still_errors() {
        let lua = Lua::new();
        register(&lua).unwrap();
        assert!(lua.load("local t = {} t.missing()").exec().is_err());
    }
}

/// Numbers index to nil too (user layer): FAF's `LazyVar.Destroy` does
/// `val.Destroy` on whatever value the var holds, numbers included (text
/// controls' point sizes), which only works if indexing a number yields
/// nil. Inferred from that code; not yet checked for the sim state.
pub fn register_numbers(lua: &Lua) -> LuaResult<()> {
    set_number_metatable(lua, index_to_nil(lua)?)
}

/// The sim's numbers index to nil with a warning ([`index_warn`]).
/// `config.lua` needs `getmetatable(0)` to be a writable table.
pub fn register_number_metatable(lua: &Lua) -> LuaResult<()> {
    set_number_metatable(lua, index_warn_metatable(lua, "number")?)
}

/// A type metatable that keeps the fields written on the type's values in
/// `fields`, as moho's does (probe `probe_field_writes`). `getmetatable` gives
/// `fields` too, so FAF's `metacleanup` blocks new fields by giving it a
/// metatable.
fn field_metatable(lua: &Lua, fields: &LuaTable) -> LuaResult<LuaTable> {
    let mt = lua.create_table()?;
    for key in ["__index", "__newindex", "__metatable"] {
        mt.raw_set(key, fields)?;
    }
    Ok(mt)
}

/// Functions keep the fields written on them, in one table for them all
/// ([`field_metatable`]), and index to nil with a warning ([`index_warn`])
/// otherwise, both layers. The military overlay's filter list does
/// `bg.MouseClickFunc.OnDestroy = ...` (`multifunction.lua`). Moho keeps a
/// second table for its C functions; Luau has one function type, so ours
/// share the script functions'.
pub fn register_functions(lua: &Lua) -> LuaResult<()> {
    let fields = lua.create_table()?;
    // A field never written still warns.
    fields.set_metatable(Some(index_warn_metatable(lua, "function")?));
    let mt = field_metatable(lua, &fields)?;
    let f = lua.create_function(|_, ()| Ok(()))?;
    // SAFETY: stack holds [f, mt]; setting f's metatable sets the function
    // type's (Luau keeps one per non-table, non-userdata type) and pops mt.
    unsafe {
        lua.exec_raw::<()>((f, mt), |state| {
            mlua::ffi::lua_setmetatable(state, -2);
        })
    }
}

/// Call sites already warned about, so a hot loop logs once.
#[derive(Default)]
struct IndexWarnings(std::collections::BTreeSet<String>);

/// Moho's LuaPlus yields nil when a number, function or userdata is indexed
/// (real-game probe: `(5).Foo`, `(5)[1]`, `print.Foo` and a platoon's
/// `_c_object.Dead` are all nil; writes on numbers and userdata still raise).
/// Ours does too, but logs it once per call site, as it is nearly always a
/// script bug (RNGAI's `Economy.BuildCostEnergy.BuildCostMass`). Only runs on
/// the path that would otherwise raise. `what` is the indexed value's type.
fn index_warn(lua: &Lua, what: &str, key: &LuaValue) -> LuaResult<LuaValue> {
    let site = lua
        .inspect_stack(1)
        .map(|d| format!("{}:{}", d.source().short_src.as_deref().unwrap_or("?"), d.curr_line()))
        .unwrap_or_else(|| "?".to_owned());
    if lua.app_data_ref::<IndexWarnings>().is_none() {
        lua.set_app_data(IndexWarnings::default());
    }
    let new = lua.app_data_mut::<IndexWarnings>().is_some_and(|mut w| w.0.insert(site.clone()));
    if new {
        let key = match key {
            LuaValue::String(s) => format!("'{}'", s.to_string_lossy()),
            other => other.to_string().unwrap_or_else(|_| other.type_name().to_owned()),
        };
        tracing::warn!(target: "lua", "{site}: indexed a {what} with {key}; yields nil, as in moho");
    }
    Ok(LuaValue::Nil)
}

/// `{ __index = index_warn }`, for values of type `what`.
fn index_warn_metatable(lua: &Lua, what: &'static str) -> LuaResult<LuaTable> {
    let mt = lua.create_table()?;
    mt.raw_set(
        "__index",
        lua.create_function(move |lua, (_, key): (LuaValue, LuaValue)| index_warn(lua, what, &key))?,
    )?;
    Ok(mt)
}

/// Gives a userdata type moho's indexing ([`index_warn`]); every handle type
/// calls it from `add_methods`.
pub fn add_nil_index<T, M: LuaUserDataMethods<T>>(methods: &mut M) {
    methods.add_meta_function(LuaMetaMethod::Index, |lua, (_, key): (LuaValue, LuaValue)| index_warn(lua, "userdata", &key));
}

fn set_number_metatable(lua: &Lua, mt: LuaTable) -> LuaResult<()> {
    // SAFETY: as `register`, with a number as the type's representative.
    unsafe {
        lua.exec_raw::<()>(mt, |state| {
            mlua::ffi::lua_pushnumber(state, 0.0);
            mlua::ffi::lua_pushvalue(state, -2);
            mlua::ffi::lua_setmetatable(state, -2);
        })
    }
}

/// Booleans keep the fields written on them, in one table for `true` and
/// `false` ([`field_metatable`]), and index to nil otherwise (both layers), as in
/// moho's LuaPlus. The base game's `commandmode.lua` and `diplomacy.lua` write
/// on `false`; FAF's `campaignmanager.lua` does `GetNextOperation(...).opID`
/// where that returns `false` before any operation is finished (the operation
/// list of the campaign screen). FAF's `config.lua` blocks the writes.
pub fn register_booleans(lua: &Lua) -> LuaResult<()> {
    let mt = field_metatable(lua, &lua.create_table()?)?;
    // SAFETY: as `register`, with a boolean as the type's representative.
    unsafe {
        lua.exec_raw::<()>(mt, |state| {
            mlua::ffi::lua_pushboolean(state, 0);
            mlua::ffi::lua_pushvalue(state, -2);
            mlua::ffi::lua_setmetatable(state, -2);
        })
    }
}

#[cfg(test)]
mod index_warn_tests {
    use mlua::prelude::*;

    #[test]
    fn numbers_functions_and_userdata_index_to_nil() {
        struct Handle;
        impl LuaUserData for Handle {
            fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
                super::add_nil_index(m)
            }
        }
        let lua = Lua::new();
        super::register_number_metatable(&lua).unwrap();
        super::register_functions(&lua).unwrap();
        lua.globals().set("h", Handle).unwrap();
        // RNGAI's shapes: a blueprint number's field, a platoon walk.
        let r: (LuaValue, LuaValue, LuaValue, LuaValue) = lua
            .load("local e = { E = 5 } return e.E.BuildCostMass, e.E[1], print.Foo, h.Dead")
            .eval()
            .unwrap();
        assert!(r.0.is_nil() && r.1.is_nil() && r.2.is_nil() && r.3.is_nil());
        assert!(lua.load("local n = 5 n.Foo = 1").exec().is_err());
        assert!(lua.load("local n = 5 n.Foo()").exec().is_err());
    }

    #[test]
    fn a_field_written_on_a_function_is_read_back_by_another() {
        let lua = Lua::new();
        super::register_functions(&lua).unwrap();
        // The game's `multifunction.lua` writes `bg.MouseClickFunc.OnDestroy`.
        let kept: i64 = lua.load("local f, g = function() end, function() return 1 end f.OnDestroy = 1 return g.OnDestroy").eval().unwrap();
        assert_eq!(kept, 1);
    }
}

#[cfg(test)]
mod boolean_tests {
    #[test]
    fn a_field_written_on_a_boolean_is_read_back_by_both() {
        let lua = mlua::Lua::new();
        super::register_booleans(&lua).unwrap();
        let v: mlua::Value = lua.load("local f = function() return false end return f().opID").eval().unwrap();
        assert!(v.is_nil());
        // The original's `commandmode.lua` does this with `modeData` false.
        let both: (i64, i64) = lua.load("local b = false b.isCancel = 1 return b.isCancel, (true).isCancel").eval().unwrap();
        assert_eq!(both, (1, 1));
    }
}
