//! The engine's own Lua modules (`src/lua_overrides/lua/...`, mounted ahead
//! of FAF's files: `/lua/ui/game/pip.lua`), for the API browser: what a mod
//! can `import` and use. Read from the Lua source, so the docs live beside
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
//! The engine's hooks of FAF's files (`engine_hook/`) aren't modules of
//! their own and are left out. The VM is the path's: `/lua/sim/` is the
//! sim's, `/lua/ui/` the interface's.

use serde_json::{Value, json};

use super::hooks::module_stem;
use crate::engine::{ENGINE_HOOK, LUA_OVERRIDES};

/// Where the override files live in the repository.
const SOURCE_DIR: &str = "src/lua_overrides";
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

/// The engine's modules: (VM, path, source); a path of no VM is left out
/// (`tests` checks there are none).
pub fn engine_modules() -> impl Iterator<Item = (Option<&'static str>, &'static str, &'static str)> {
    LUA_OVERRIDES
        .iter()
        .filter(|(path, _)| !path.starts_with(ENGINE_HOOK))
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

/// A long bracket opened and not closed on this line (`[[`, `--[==[`): the
/// text that closes it.
fn opens_long(line: &str) -> Option<String> {
    let start = line.find('[')?;
    let rest = &line[start + 1..];
    let eq = rest.chars().take_while(|&c| c == '=').count();
    if !rest[eq..].starts_with('[') {
        return None;
    }
    let close = format!("]{}]", "=".repeat(eq));
    (!rest[eq + 1..].contains(&close)).then_some(close)
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A value's type from its initial text, when no `---@type` gives it.
fn infer_type(rhs: &str) -> &'static str {
    let rhs = rhs.trim();
    match rhs.chars().next() {
        Some('{') => "table",
        Some('"' | '\'') => "string",
        Some(c) if c.is_ascii_digit() || c == '-' => "number",
        _ if rhs == "true" || rhs == "false" => "boolean",
        _ if rhs.starts_with("function") => "function",
        _ if rhs.starts_with("Class") || rhs.starts_with("ClassUI") || rhs.starts_with("ClassSimple") => "class",
        _ => "any",
    }
}

/// Reads a module's source (see the module doc).
pub fn parse(source: &str) -> Module {
    let lines: Vec<&str> = source.lines().collect();
    let mut module = Module { doc: header(source), ..Module::default() };
    let mut doc: Option<DocBlock> = None;
    let mut long: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let at = i + 1;
        i += 1;
        if let Some(close) = &long {
            if line.contains(close.as_str()) {
                long = None;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("---") {
            doc.get_or_insert_with(DocBlock::default).line(rest);
            continue;
        }
        let mut block = doc.take().unwrap_or_default();
        block.finish();
        long = opens_long(line);
        // Only statements at the top level: indented lines are inside one.
        if line.starts_with(char::is_whitespace) || line.starts_with("--") || line.starts_with("local ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("function ") {
            let Some((name, rest)) = rest.split_once('(') else { continue };
            let name = name.trim();
            let args = rest.split_once(')').map_or(rest, |(a, _)| a);
            let params = args
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(|a| {
                    let named = block.params.iter().find(|p| p.name == a);
                    Param {
                        name: a.into(),
                        ty: named.map_or_else(|| "any".into(), |p| p.ty.clone()),
                        doc: named.map(|p| p.doc.clone()).unwrap_or_default(),
                    }
                })
                .collect();
            module.functions.push(Function { name: name.into(), doc: block.doc(), params, returns: block.returns, line: at });
        } else if let Some((name, rhs)) = line.split_once('=') {
            let name = name.trim();
            if !is_ident(name) || rhs.starts_with('=') {
                continue;
            }
            let rhs = rhs.trim();
            // A table written over several lines: up to its `}` at the top level.
            let value = if rhs.ends_with('{') {
                let end = lines[at..].iter().position(|l| l.starts_with('}'));
                end.filter(|n| n + 2 <= MAX_VALUE_LINES).map(|n| {
                    let mut text = vec![line.to_string()];
                    text.extend(lines[at..=at + n].iter().map(|l| l.to_string()));
                    text.join("\n")
                })
            } else {
                Some(line.to_string())
            };
            let ty = block.ty.clone().unwrap_or_else(|| infer_type(rhs).into());
            module.fields.push(Field { name: name.into(), doc: block.doc(), ty, value, line: at });
        }
    }
    module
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
            let m = parse(source);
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
            json!({ "path": path, "name": module_stem(path), "doc": m.doc, "src": { "file": file }, "functions": functions, "fields": fields })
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
        );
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
            let m = parse(source);
            assert!(!m.doc.is_empty(), "{path}: no header comment");
            let docs = m.functions.iter().map(|f| (&f.name, &f.doc)).chain(m.fields.iter().map(|f| (&f.name, &f.doc)));
            undocumented.extend(docs.filter(|(_, d)| d.is_empty()).map(|(n, _)| format!("{path} {n}")));
        }
        assert!(undocumented.is_empty(), "no `---` doc:\n{}", undocumented.join("\n"));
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
