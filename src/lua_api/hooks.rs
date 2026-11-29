//! What the engine calls in the game's Lua by name, outside the typed
//! `callbacks!` list (`engine::api::callbacks`): globals (`SetupSession`),
//! functions of FAF's modules (`gamemain.OnBeat`) and methods it looks up on
//! a script object at the call site (`Control:HandleEvent`). The call sites
//! stay as they are (a `get` and a `call`, each with its own handling of a
//! missing function or an error); this is their description, for the API
//! browser: entry points on their own page, methods among their class's
//! callbacks.
//!
//! `tests/api_types.rs` checks that every entry's file still spells its
//! name, and that the by-name calls it can find in the source are listed
//! here, declared in `callbacks!`, or the engine calling its own API.

use serde_json::{Value, json};

/// Where the function is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// A global of the VM.
    Global,
    /// A function of the module at this path (`import(path).Name`).
    Module(&'static str),
    /// A method of a script object: the class as the definitions name it
    /// (`Control`, `Unit`).
    Class(&'static str),
}

/// One function the engine calls by name.
#[derive(Debug)]
pub struct Hook {
    /// `"sim"` or `"user"`.
    pub vm: &'static str,
    pub at: At,
    pub name: &'static str,
    /// (name, type as the Luau definitions spell it), without `self`.
    pub params: &'static [(&'static str, &'static str)],
    /// What the engine reads from the result; `""` when nothing.
    pub returns: &'static str,
    /// The engine raises when it is missing (else the call is skipped).
    pub required: bool,
    pub doc: &'static str,
    /// The file of the (main) call site, relative to the workspace root.
    pub file: &'static str,
}

impl Hook {
    /// `gamemain.OnBeat` for a module's function (the file's stem), else the name.
    pub fn label(&self) -> String {
        match self.at {
            At::Module(path) => format!("{}.{}", module_stem(path), self.name),
            _ => self.name.to_string(),
        }
    }

    /// As the API browser's data: a callback's shape, plus `returns`,
    /// `required` and, for a module's function, `module` and `label`.
    pub fn json(&self) -> Value {
        let params: Vec<Value> = self.params.iter().map(|(n, t)| json!({ "name": n, "type": t })).collect();
        let returns: Vec<&str> = if self.returns.is_empty() { Vec::new() } else { vec![self.returns] };
        let mut v = json!({
            "name": self.name,
            "doc": self.doc,
            "params": params,
            "returns": returns,
            "required": self.required,
            "src": { "file": self.file },
        });
        if let At::Module(path) = self.at {
            v["module"] = path.into();
        }
        v["label"] = self.label().into();
        v
    }
}

/// `/lua/ui/game/gamemain.lua` -> `gamemain`.
pub fn module_stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.split('.').next().unwrap_or(file)
}

/// The entry points of VM `vm`: globals first, then by module.
pub fn entry_points(vm: &str) -> Vec<&'static Hook> {
    let mut out: Vec<&Hook> = HOOKS.iter().filter(|h| h.vm == vm && !matches!(h.at, At::Class(_))).collect();
    out.sort_by_key(|h| (matches!(h.at, At::Module(_)), h.label()));
    out
}

/// The methods the engine calls on objects of `class` in VM `vm`.
pub fn on_class<'a>(vm: &'a str, class: &'a str) -> impl Iterator<Item = &'static Hook> + 'a {
    HOOKS.iter().filter(move |h| h.vm == vm && matches!(h.at, At::Class(c) if c == class))
}

include!("hooks_list.rs");
