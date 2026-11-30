//! The engine's own Lua modules that are an API (`src/lua_overrides/lua/...`,
//! mounted ahead of FAF's files: `/lua/ui/game/pip.lua`), for the API
//! browser: what a mod can `import` and use. Only the modules in
//! [`API_MODULES`] are listed: the engine's other Lua (the replay timeline)
//! is its own interface, not something mods call. Read from the Lua source, so the docs live beside
//! the code, in the annotations lua-language-server reads:
//!
//! - every top-level assignment or `function` that isn't `local` is the
//!   module's (`import` hands out all of them);
//! - the `---` lines just above one are its doc: plain lines are Markdown,
//!   `---@param name type # doc`, `---@return type [name] [# doc]` and
//!   `---@type type` give the types (spelled as the annotations do); a
//!   plain line after a tag continues that tag's doc;
//! - the `--` comment at the top of the file is the module's doc.
//!
//! The source is parsed with `full_moon` after `lua_translation`, as the game
//! runs it, so only real top-level statements count, whatever their layout.
//! `tests` checks that every `@param` names a parameter and that a function
//! documents all of its parameters or none.
//!
//! The engine's hooks of FAF's files (`engine_hook/`) aren't modules of
//! their own and are left out. The VM is the path's: `/lua/sim/` is the
//! sim's, `/lua/ui/` the interface's.

use full_moon::LuaVersion;
use full_moon::ast::{Expression, Parameter, Stmt};
use full_moon::node::Node;
use full_moon::tokenizer::{Token, TokenType};
use serde_json::{Value, json};

use super::hooks::module_stem;
use crate::engine::lua_translation::translate;
use crate::engine::{ENGINE_HOOK, LUA_OVERRIDES};

/// Where the override files live in the repository.
const SOURCE_DIR: &str = "src/lua_overrides";
/// Every engine module is new against the base game: none replaces a file
/// of FAF's (`tests` checks it against the FAF checkout).
const ORIGIN_NOTE: &str = "Not in the base game or FAF: a module the engine adds. A mod that imports it runs only here.";
/// A value's initial text is shown up to this many lines.
const MAX_VALUE_LINES: usize = 16;

/// One parameter or result.
#[derive(Debug, Default, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: String,
    pub doc: String,
}

/// A module's function.
#[derive(Debug, PartialEq)]
pub struct Function {
    /// `Show`, or `Table.Name` / `Table:Name` for a function of one of the
    /// module's tables.
    pub name: String,
    pub doc: String,
    pub params: Vec<Param>,
    pub returns: Vec<Param>,
    /// `---@param` names that aren't parameters of the function.
    pub unknown_params: Vec<String>,
    pub line: usize,
}

/// A module's value (a table of settings, a class).
#[derive(Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub doc: String,
    pub ty: String,
    /// Its initial value as written, when short.
    pub value: Option<String>,
    pub line: usize,
}

#[derive(Debug, Default, PartialEq)]
pub struct Module {
    pub doc: String,
    pub functions: Vec<Function>,
    pub fields: Vec<Field>,
}

/// The VM a module's path belongs to.
pub fn vm_of(path: &str) -> Option<&'static str> {
    if path.starts_with("/lua/sim/") {
        Some("sim")
    } else if path.starts_with("/lua/ui/") {
        Some("user")
    } else {
        None
    }
}

/// The engine modules made for mods to call, by path.
pub const API_MODULES: &[&str] = &["/lua/sim/pip.lua", "/lua/ui/game/pip.lua"];

/// The [`API_MODULES`]: (VM, path, source); a path of no VM is left out
/// (`tests` checks there are none).
pub fn engine_modules() -> impl Iterator<Item = (Option<&'static str>, &'static str, &'static str)> {
    LUA_OVERRIDES
        .iter()
        .filter(|(path, _)| !path.starts_with(ENGINE_HOOK) && API_MODULES.contains(path))
        .map(|(path, bytes)| (vm_of(path), *path, std::str::from_utf8(bytes).expect("engine Lua is UTF-8")))
}

/// A `---` doc block, as read so far.
#[derive(Default)]
struct DocBlock {
    text: Vec<String>,
    params: Vec<Param>,
    returns: Vec<Param>,
    ty: Option<String>,
    /// The tag a plain line continues.
    last: Option<Tag>,
}

#[derive(Clone, Copy)]
enum Tag {
    Param,
    Return,
    Other,
}

/// `type rest` -> (`type`, `rest`), the type running to the first space
/// outside brackets (`fun(a: number)`, `table<string, number>`).
fn split_type(s: &str) -> (&str, &str) {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '<' | '{' | '[' => depth += 1,
            ')' | '>' | '}' | ']' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => return (&s[..i], s[i..].trim_start()),
            _ => {}
        }
    }
    (s, "")
}

/// A tag's trailing doc: `# doc` or `doc`.
fn tag_doc(s: &str) -> String {
    s.trim().trim_start_matches('#').trim().to_string()
}

impl DocBlock {
    fn line(&mut self, line: &str) {
        let line = line.strip_prefix(' ').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("@param") {
            let (name, rest) = rest.trim_start().split_once(char::is_whitespace).unwrap_or((rest.trim(), ""));
            let (ty, rest) = split_type(rest.trim_start());
            let (name, ty) = match name.strip_suffix('?') {
                Some(name) => (name, format!("{ty}?")),
                None => (name, ty.to_string()),
            };
            self.params.push(Param { name: name.into(), ty, doc: tag_doc(rest) });
            self.last = Some(Tag::Param);
        } else if let Some(rest) = line.strip_prefix("@return") {
            let (ty, rest) = split_type(rest.trim_start());
            let rest = rest.trim();
            // `name # doc`, `name doc`, or only `# doc`.
            let (name, doc) = if rest.starts_with('#') || rest.is_empty() {
                ("", tag_doc(rest))
            } else {
                let (name, doc) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                (name, tag_doc(doc))
            };
            self.returns.push(Param { name: name.into(), ty: ty.into(), doc });
            self.last = Some(Tag::Return);
        } else if let Some(rest) = line.strip_prefix("@type") {
            self.ty = Some(split_type(rest.trim_start()).0.to_string());
            self.last = Some(Tag::Other);
        } else if line.starts_with('@') {
            self.last = Some(Tag::Other);
        } else {
            let continued = match self.last {
                Some(Tag::Param) => self.params.last_mut(),
                Some(Tag::Return) => self.returns.last_mut(),
                Some(Tag::Other) => return,
                None => {
                    self.text.push(line.to_string());
                    return;
                }
            };
            if let Some(p) = continued {
                if !p.doc.is_empty() {
                    p.doc.push('\n');
                }
                p.doc.push_str(line);
            }
        }
    }

    fn doc(&self) -> String {
        self.text.join("\n").trim().to_string()
    }

    /// The tags' docs with their continuation lines dedented together.
    fn finish(&mut self) {
        for p in self.params.iter_mut().chain(self.returns.iter_mut()) {
            p.doc = dedent_continued(&p.doc);
        }
    }
}

/// `first\n   more\n     indented` -> `first\nmore\n  indented`: a
/// tag's own text, then the lines continuing it, keeping how they line up.
fn dedent_continued(doc: &str) -> String {
    let mut lines = doc.lines();
    let first = lines.next().unwrap_or_default();
    let rest: Vec<&str> = lines.collect();
    let indent = rest.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let mut out = vec![first.to_string()];
    out.extend(rest.iter().map(|l| l.get(indent..).unwrap_or_default().trim_end().to_string()));
    out.join("\n").trim().to_string()
}

/// `-- text` lines at the top of the file, as Markdown (`--` alone is a
/// paragraph break; text indented past `-- ` stays a code block).
fn header(source: &str) -> String {
    let mut out = Vec::new();
    for line in source.lines() {
        let Some(rest) = line.strip_prefix("--") else { break };
        if rest.starts_with('-') || rest.starts_with("[[") {
            break;
        }
        out.push(rest.strip_prefix(' ').unwrap_or(rest));
    }
    out.join("\n").trim().to_string()
}

/// The `---` lines right above a statement, from its first token's leading
/// trivia: back to a blank line or any other comment.
fn doc_block(leading: &[&Token]) -> DocBlock {
    let mut lines = Vec::new();
    let mut newlines = 0;
    for t in leading.iter().rev() {
        match t.token_type() {
            TokenType::Whitespace { characters } => {
                newlines += characters.matches('\n').count();
                if newlines > 1 {
                    break;
                }
            }
            TokenType::SingleLineComment { comment } if comment.starts_with('-') => {
                lines.push(comment[1..].to_string());
                newlines = 0;
            }
            _ => break,
        }
    }
    let mut block = DocBlock::default();
    for line in lines.iter().rev() {
        block.line(line);
    }
    block.finish();
    block
}

/// A value's type from its expression, when no `---@type` gives it.
fn infer_type(e: &Expression) -> &'static str {
    match e {
        Expression::TableConstructor(_) => "table",
        Expression::String(_) | Expression::InterpolatedString(_) => "string",
        Expression::Number(_) => "number",
        Expression::UnaryOperator { expression, .. } if matches!(**expression, Expression::Number(_)) => "number",
        Expression::Symbol(t) if matches!(t.token().to_string().as_str(), "true" | "false") => "boolean",
        Expression::Function(_) => "function",
        Expression::FunctionCall(c) if bare(c).starts_with("Class") => "class",
        _ => "any",
    }
}

/// `a.b.c`: a name a module's value can be reached by (not `t[k]`, `f().x`).
fn is_path(s: &str) -> bool {
    !s.is_empty() && s.split('.').all(|part| {
        let mut chars = part.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A node's text without its comments and spacing (`M.Field`).
fn bare(node: &impl Node) -> String {
    node.tokens().map(|t| t.token().to_string()).collect()
}

fn line_of(node: &impl Node) -> usize {
    node.start_position().map_or(0, |p| p.line())
}

/// Reads a module's source (see the module doc). It is parsed as the game
/// runs it, after `lua_translation` (which keeps every line where it was),
/// so SupCom's syntax parses; a value's text is the original's.
pub fn parse(source: &str) -> Result<Module, String> {
    let translated = translate(source);
    if translated.lines().count() != source.lines().count() {
        return Err("lua_translation moved lines".into());
    }
    let result = full_moon::parse_fallible(&translated, LuaVersion::lua53().with_luau());
    if let Some(e) = result.errors().first() {
        return Err(e.to_string());
    }
    let original: Vec<&str> = source.lines().collect();
    let mut module = Module { doc: header(source), ..Module::default() };
    for stmt in result.ast().nodes().stmts() {
        match stmt {
            Stmt::FunctionDeclaration(f) => {
                let mut block = doc_block(&stmt.surrounding_trivia().0);
                let name = f.name();
                let mut full = name.names().iter().map(|t| t.token().to_string()).collect::<Vec<_>>().join(".");
                if let Some(method) = name.method_name() {
                    full = format!("{full}:{}", method.token());
                }
                let params = f
                    .body()
                    .parameters()
                    .iter()
                    .map(|p| {
                        let a = match p {
                            Parameter::Name(t) => t.token().to_string(),
                            _ => "...".to_string(),
                        };
                        let named = block.params.iter().position(|p| p.name == a).map(|i| block.params.remove(i));
                        named.unwrap_or(Param { name: a, ty: "any".into(), doc: String::new() })
                    })
                    .collect();
                // What's left names no parameter.
                let unknown = block.params.iter().map(|p| p.name.clone()).collect();
                module.functions.push(Function { name: full, doc: block.doc(), params, returns: block.returns, unknown_params: unknown, line: line_of(stmt) });
            }
            Stmt::Assignment(a) => {
                let block = doc_block(&stmt.surrounding_trivia().0);
                let vars: Vec<String> = a.variables().iter().map(bare).collect();
                let exprs: Vec<&Expression> = a.expressions().iter().collect();
                let (start, end) = (line_of(stmt), stmt.end_position().map_or(0, |p| p.line()));
                for (i, name) in vars.iter().enumerate() {
                    if !is_path(name) {
                        continue;
                    }
                    // Its text as written, when it's the statement's only value and short.
                    let value = (vars.len() == 1 && start >= 1 && end >= start && end - start < MAX_VALUE_LINES)
                        .then(|| original[start - 1..end].join("\n").trim().to_string());
                    let ty = block.ty.clone().unwrap_or_else(|| exprs.get(i).map_or("any", |e| infer_type(e)).into());
                    module.fields.push(Field { name: name.clone(), doc: block.doc(), ty, value, line: start });
                }
            }
            _ => {}
        }
    }
    Ok(module)
}


fn param_json(p: &Param) -> Value {
    let mut v = json!({ "name": p.name, "type": p.ty });
    if !p.doc.is_empty() {
        v["doc"] = p.doc.clone().into();
    }
    v
}

/// VM `vm`'s modules as the API browser's data: per module its `path`,
/// `name` (the file's stem), `doc`, `functions` (the shape of the page's
/// functions, a parameter's or result's `doc` included) and `fields`.
pub fn json(vm: &str) -> Vec<Value> {
    let mut out: Vec<Value> = engine_modules()
        .filter(|(v, ..)| *v == Some(vm))
        .map(|(_, path, source)| {
            let file = format!("{SOURCE_DIR}{path}");
            let m = parse(source).unwrap_or_else(|e| panic!("{path}: {e}"));
            let functions: Vec<Value> = m
                .functions
                .iter()
                .map(|f| {
                    json!({
                        "name": f.name,
                        "doc": f.doc,
                        "status": "implemented",
                        "params": f.params.iter().map(param_json).collect::<Vec<_>>(),
                        "returns": f.returns.iter().map(|r| r.ty.clone()).collect::<Vec<_>>(),
                        "returns_doc": f.returns.iter().map(param_json).collect::<Vec<_>>(),
                        "src": { "file": file, "line": f.line },
                    })
                })
                .collect();
            let fields: Vec<Value> = m
                .fields
                .iter()
                .map(|f| json!({ "name": f.name, "doc": f.doc, "type": f.ty, "value": f.value, "src": { "file": file, "line": f.line } }))
                .collect();
            json!({
                "path": path,
                "name": module_stem(path),
                "doc": m.doc,
                "origin": "new",
                "origin_note": ORIGIN_NOTE,
                "src": { "file": file },
                "functions": functions,
                "fields": fields,
            })
        })
        .collect();
    out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn reads_functions_values_and_docs() {
        let m = parse(
            "-- The module.\n--\n--     import('/x.lua')\n\nlocal Hidden = 1\n\n--- Settings.\n---@type table<string, number>\nKinds = {\n    a = 1,\n}\n\
             Plain = 'x'\n\n--- Opens one.\n---@param params table   # what to show\n---  zoom?  distance\n---@param n? number\n---@return Window? popup # the popup\n\
             function Show(params, n)\n    local inner = 1\n    Inner = 2\nend\n\nlocal function private() end\n\
             --[[\nNotThis = 1\n]]\nfunction Thing:Method() end\n",
        )
        .unwrap();
        assert_eq!(m.doc, "The module.\n\n    import('/x.lua')");
        let names: Vec<&str> = m.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Kinds", "Plain"]);
        assert_eq!(m.fields[0].ty, "table<string, number>");
        assert_eq!(m.fields[0].doc, "Settings.");
        assert_eq!(m.fields[0].value.as_deref(), Some("Kinds = {\n    a = 1,\n}"));
        assert_eq!((m.fields[1].ty.as_str(), m.fields[1].line), ("string", 12));
        let fns: Vec<&str> = m.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(fns, ["Show", "Thing:Method"]);
        let show = &m.functions[0];
        assert_eq!(show.doc, "Opens one.");
        assert_eq!(show.params[0], Param { name: "params".into(), ty: "table".into(), doc: "what to show\nzoom?  distance".into() });
        assert_eq!(show.params[1], Param { name: "n".into(), ty: "number?".into(), doc: String::new() });
        assert_eq!(show.returns, [Param { name: "popup".into(), ty: "Window?".into(), doc: "the popup".into() }]);
        assert!(show.unknown_params.is_empty());
    }

    /// What a line reader got wrong: a signature over several lines, `[[`
    /// in a string, a body at column 0, `M.x = ...`, a `@param` naming no
    /// parameter, a blank line between the doc and the function, SupCom's
    /// own syntax (`!=`, `#` comments).
    #[test]
    fn reads_what_lines_would_not() {
        let m = parse(
            "-- M.\n\nM = {}\nX = '[['\n--- Doc.\n---@param a number\n---@param typo string\nfunction Wrapped(a,\n    b)\nif a != b then\nInside = 1\nend\nend\n\
             M.Field = 2 # a SupCom comment\n--- Not Late's.\n\nfunction Late() end\n",
        )
        .unwrap();
        let fields: Vec<(&str, usize)> = m.fields.iter().map(|f| (f.name.as_str(), f.line)).collect();
        assert_eq!(fields, [("M", 3), ("X", 4), ("M.Field", 14)]);
        let w = &m.functions[0];
        assert_eq!((w.name.as_str(), w.line), ("Wrapped", 8));
        assert_eq!(w.params.iter().map(|p| (p.name.as_str(), p.ty.as_str())).collect::<Vec<_>>(), [("a", "number"), ("b", "any")]);
        assert_eq!(w.unknown_params, ["typo"]);
        assert_eq!((m.functions[1].name.as_str(), m.functions[1].doc.as_str()), ("Late", ""));
    }

    /// Every engine module belongs to a VM, no two of a VM share a name (the
    /// page's links use it), and everything they expose has a doc.
    #[test]
    fn engine_modules_are_documented() {
        let mut names = BTreeSet::new();
        let mut undocumented = Vec::new();
        for (vm, path, source) in engine_modules() {
            let vm = vm.unwrap_or_else(|| panic!("{path}: neither /lua/sim/ nor /lua/ui/"));
            assert!(names.insert((vm, module_stem(path))), "two {vm} modules named {}", module_stem(path));
            let m = parse(source).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(!m.doc.is_empty(), "{path}: no header comment");
            for f in &m.functions {
                let named = f.params.iter().filter(|p| p.ty != "any" || !p.doc.is_empty()).count();
                if !f.unknown_params.is_empty() {
                    undocumented.push(format!("{path} {}: @param {} names no parameter", f.name, f.unknown_params.join(", ")));
                } else if named > 0 && named < f.params.len() {
                    undocumented.push(format!("{path} {}: some parameters have a @param, not all", f.name));
                }
            }
            let docs = m.functions.iter().map(|f| (&f.name, &f.doc)).chain(m.fields.iter().map(|f| (&f.name, &f.doc)));
            undocumented.extend(docs.filter(|(_, d)| d.is_empty()).map(|(n, _)| format!("{path} {n}")));
        }
        assert!(undocumented.is_empty(), "no `---` doc, or a @param that doesn't match:\n{}", undocumented.join("\n"));
    }

    /// The modules are marked new: FAF (and so the base game, whose Lua FAF's
    /// checkout holds) has no file at any of their paths. A module that
    /// replaces one of FAF's files would be changed, not new.
    #[test]
    fn engine_modules_are_not_in_faf() {
        let faf = std::path::Path::new("../fa");
        if !crate::test_data::require("engine_modules_are_not_in_faf", &[faf.join("lua")]) {
            return;
        }
        let in_faf: Vec<&str> = engine_modules().map(|(_, path, _)| path).filter(|path| faf.join(path.trim_start_matches('/')).exists()).collect();
        assert!(in_faf.is_empty(), "FAF has these files, so they aren't new (mark them changed): {in_faf:?}");
    }

    /// Every [`API_MODULES`] path is one of the engine's own modules.
    #[test]
    fn api_modules_exist() {
        let found: Vec<&str> = engine_modules().map(|(_, path, _)| path).collect();
        for path in API_MODULES {
            assert!(found.contains(path), "{path} is in API_MODULES but isn't an engine module (LUA_OVERRIDES, outside {ENGINE_HOOK})");
        }
    }

    #[test]
    fn pip_modules_are_listed() {
        let names = |vm: &str| -> Vec<String> {
            let pip = json(vm).into_iter().find(|m| m["name"] == "pip").expect("pip");
            ["functions", "fields"].iter().flat_map(|k| pip[k].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()).collect()
        };
        assert_eq!(names("sim"), ["Request"]);
        let user = names("user");
        for n in ["Show", "Close", "Popups", "SetSlots", "OnClick", "OnRequests", "Reasons", "Anchor", "Textures"] {
            assert!(user.contains(&n.to_string()), "{n} in {user:?}");
        }
    }
}
