mod bitwise;
mod forin;
mod hash_comment;
mod lexscan;
mod long_bracket;
mod neq;
mod numeral;
mod prealloc;
mod vararg;

#[cfg(test)]
mod actual_fa_files_tests;

/// Translates SupCom Lua source to valid Luau before execution.
///
/// SupCom runs a custom Lua 5.0 interpreter with extensions beyond standard Lua.
/// Scan of the FA/FAF codebase (30k+ files) found these syntax extensions:
///
/// | Extension          | SupCom | Standard Lua 5.4 | Luau |
/// |--------------------|--------|------------------|------|
/// | `!=`               | ✓      | `~=` only        | ✗ (rewritten to `~=`)         |
/// | `# comment`        | ✓      | shebang line 1   | ✗ (rewritten to `--`)         |
/// | `continue`         | ✓      | ✗                | ✓ (native)                    |
/// | `{&N &M}`          | ✓      | ✗                | ✗ (stripped to `{}`)          |
/// | `&` `\|` `<<` `>>` | ✓      | ✓ (5.3+)         | ✗ (rewritten to `bit32.*`)    |
/// | `for k,v in t` (table) | ✓ (5.0)| ✗           | ✗ (`__forin(t)` → `next, t`) |
/// | implicit `arg`     | ✓ (5.0)| ✗                | ✗ (`local arg = table.pack(...)`) |
/// | nested `[[ [[ ]] ]]` | ✓ (5.0)| ✗              | ✗ (levelled `[=[ ]=]`)        |
/// | `1then` (numeral + name) | ✓ (5.0)| ✗          | ✗ (split to `1 then`)         |
/// | `0.5..'x'` (fraction + concat) | ✓ (5.0)| ✗    | ✗ (split to `0.5 ..'x'`)      |
///
/// The bitwise pass parses with `full_moon` configured for Lua 5.3 **and** Luau
/// at once, so `continue` and bitwise operators coexist without any masking.
/// A leading UTF-8 BOM (rejected by `full_moon` and the Luau loader) is stripped
/// first; line-leading `#` comments are converted to `--` by [`hash_comment`].
///
/// Add a new submodule here if additional SupCom quirks surface.
pub fn translate(source: &str) -> String {
    let s = strip_bom(source);
    let s = long_bracket::rewrite(s);
    let s = hash_comment::rewrite(&s);
    let s = numeral::rewrite(&s);
    let s = neq::rewrite(&s);
    let s = prealloc::strip(&s);
    let s = bitwise::rewrite(&s);
    let s = vararg::rewrite(&s);
    forin::rewrite(&s)
}

/// The start of a precompiled Lua chunk (`luac` output). Moho loads these
/// as well as source, and some vault mods ship them (ReUI's releases do).
const PRECOMPILED: &[u8] = b"\x1bLua";

/// The VFS transform for `.lua` and `.bp` files: the file's bytes,
/// translated to Luau by [`translate`].
///
/// A precompiled chunk is moho's Lua 5.0 bytecode, which Luau can't run
/// and which would be garbage to the translation. It becomes a script that
/// raises a Lua error naming the problem, so only the code that loads it fails
/// (as a broken script would), not the game.
pub fn translate_bytes(bytes: &[u8]) -> Vec<u8> {
    if bytes.starts_with(PRECOMPILED) {
        tracing::warn!("lua_translation: precompiled Lua bytecode isn't supported yet; the script will raise an error when run");
        return b"error(\"precompiled Lua bytecode isn't supported yet: this file must be Lua source\", 0)".to_vec();
    }
    translate(&String::from_utf8_lossy(bytes)).into_bytes()
}

/// Parses `source` as Lua 5.3 + Luau for a rewrite pass named `pass`. On
/// a parse error, or a panic inside `full_moon` (it unwraps some lexer
/// errors: an `@` followed by a byte it can't lex), it logs a warning and
/// returns `None`, and the pass leaves the source unchanged.
fn parse(source: &str, pass: &str) -> Option<full_moon::ast::Ast> {
    let version = full_moon::LuaVersion::lua53().with_luau();
    match crate::diagnostics::catch_panic(|| full_moon::parse_fallible(source, version)) {
        Ok(result) if result.errors().is_empty() => Some(result.into_ast()),
        Ok(result) => {
            // Byte positions are unreliable after an error, so the pass
            // leaves the source untouched rather than risk corrupting it.
            tracing::warn!(
                "lua_translation: full_moon parse failed during {pass} rewrite \
                 ({} error(s)); leaving source unchanged: {}",
                result.errors().len(),
                result.errors().first().map(|e| e.to_string()).unwrap_or_default(),
            );
            None
        }
        Err(panic) => {
            tracing::warn!("lua_translation: full_moon panicked during {pass} rewrite; leaving source unchanged: {panic}");
            None
        }
    }
}

/// Strips a leading UTF-8 BOM, which `full_moon` and the Luau loader both reject.
fn strip_bom(source: &str) -> &str {
    source.strip_prefix('\u{feff}').unwrap_or(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `full_moon` 2.2 unwraps the lexer's error after an `@` (a Luau
    /// attribute) followed by a byte it can't lex. A precompiled chunk read
    /// as text has such bytes; it took the game down from the main thread.
    #[test]
    fn parse_survives_full_moon_panic() {
        assert!(parse("local a = f() @ \\", "test").is_none());
        assert!(parse("@ $", "test").is_none());
        assert!(parse("local a = 1 | 2", "test").is_some());
        // Through a pass that parses: the source comes back unchanged.
        assert_eq!(bitwise::rewrite("x = a | b @ $"), "x = a | b @ $");
    }

    /// A precompiled chunk (the header of ReUI's shipped `loader.lua`:
    /// moho's Lua 5.0, 4-byte float numbers) isn't translated; it becomes a
    /// script that raises an error saying why.
    #[test]
    fn precompiled_chunk_raises_an_error_when_run() {
        let mut chunk = b"\x1bLua\x05\x01\x01\x04\x04\x04\x06\x08\x09\x09\x04\x3b\xaf\xef\x4b".to_vec();
        chunk.extend_from_slice(b"\x36\0\0\0@D:/x/loader.lua\0\0\0\0\0\0\0 \xac\0\0");
        let script = translate_bytes(&chunk);
        let lua = mlua::Lua::new();
        let err = lua.load(&script[..]).exec().unwrap_err().to_string();
        assert!(err.contains("precompiled Lua bytecode isn't supported yet"), "{err}");
        // Source is still translated as before.
        assert_eq!(translate_bytes(b"if a != b then end"), b"if a ~= b then end");
    }

    #[test]
    fn strip_bom_removes_leading_bom_only() {
        assert_eq!(strip_bom("\u{feff}local x = 1"), "local x = 1");
        assert_eq!(strip_bom("local x = 1"), "local x = 1");
        // A `#` line is NOT dropped here — hash_comment converts it to `--`.
        assert_eq!(strip_bom("# header\nx = 1"), "# header\nx = 1");
    }

    /// A BOM-prefixed `#` header still becomes a comment: BOM is stripped, then
    /// hash_comment converts the now-line-leading `#`.
    #[test]
    fn bom_then_hash_header_translates() {
        assert_eq!(
            translate("\u{feff}# autogenerated\nlocal x = 1"),
            "-- autogenerated\nlocal x = 1"
        );
    }

    /// End-to-end: a translated bitwise expression must actually run under the
    /// Luau VM (i.e. `bit32.*` exists and the rewrite is semantically correct).
    #[test]
    fn translated_bitwise_executes_under_luau() {
        let src = translate("function f(op, b) return (op & 0x1f) | (b << 5) end");
        let lua = mlua::Lua::new();
        lua.load(&src).exec().expect("translated chunk should load and run");
        let f: mlua::Function = lua.globals().get("f").unwrap();
        let result: i64 = f.call((5i64, 2i64)).unwrap();
        assert_eq!(result, (5 & 0x1f) | (2 << 5)); // 5 | 64 = 69
    }

    /// `continue` must survive translation and execute natively in Luau.
    #[test]
    fn translated_continue_executes_under_luau() {
        let src = translate(
            "function sum_odd(n)\n\
             \tlocal s = 0\n\
             \tfor i = 1, n do\n\
             \t\tif i & 1 == 0 then continue end\n\
             \t\ts = s + i\n\
             \tend\n\
             \treturn s\n\
             end",
        );
        let lua = mlua::Lua::new();
        lua.load(&src).exec().expect("translated chunk should load and run");
        let f: mlua::Function = lua.globals().get("sum_odd").unwrap();
        let result: i64 = f.call(6i64).unwrap();
        assert_eq!(result, 1 + 3 + 5);
    }
}
