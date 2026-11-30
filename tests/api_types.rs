//! The generated Lua API definitions (`cargo run -- --dump-api <dir>`:
//! `{sim,user}.d.luau` for Luau, `{sim,user}.lua` for EmmyLua). They aren't
//! checked in: generate them locally (`docs/api/` is ignored by git).

use std::collections::BTreeMap;

use rts_core_engine::lua_api::{ApiRegistry, CallbackBlock, EntryBlock, LuaTy, Scope, SignatureBlock, dump, emit, hooks, inventory, origin};

/// Generation works and is stable: the same files, byte for byte, every
/// time (registration order and `HashMap`s must not leak into the output).
#[test]
fn generated_definitions_are_deterministic() {
    let a = dump::generate(None).expect("generate");
    let b = dump::generate(None).expect("generate again");
    let names: Vec<&str> = a.iter().map(|(n, _)| n.as_str()).collect();
    for want in ["sim.d.luau", "user.d.luau", "sim.lua", "user.lua", "api.json", "index.html"] {
        assert!(names.contains(&want), "missing {want}: {names:?}");
    }
    for ((name, x), (_, y)) in a.iter().zip(&b) {
        assert!(!x.is_empty(), "{name} is empty");
        assert_eq!(x, y, "{name} differs between two runs");
    }
}

/// A callback declared in two `callbacks!` blocks must have one signature.
#[test]
fn callbacks_are_declared_consistently() {
    let mut seen: BTreeMap<(&str, &str), Vec<LuaTy>> = BTreeMap::new();
    let mut clashes = Vec::new();
    for block in inventory::iter::<CallbackBlock> {
        for c in block.callbacks {
            let types = (c.args)();
            match seen.get(&(block.class, c.name)) {
                Some(t) if *t != types => clashes.push(format!("{}:{} declared as {t:?} and {types:?}", block.class, c.name)),
                _ => {
                    seen.insert((block.class, c.name), types);
                }
            }
        }
    }
    assert!(clashes.is_empty(), "{}", clashes.join("\n"));
}

/// The generated `.d.luau` files (written to a temp dir) load in Luau's own analyzer and type-check
/// real uses. Needs `luau-lsp` (github.com/JohnnyMorganz/luau-lsp releases):
/// `LUAU_LSP=/path/to/luau-lsp cargo nextest run --test api_types --run-ignored all`.
#[test]
#[ignore = "needs luau-lsp (set LUAU_LSP)"]
fn definitions_type_check() {
    let lsp = std::env::var("LUAU_LSP").unwrap_or_else(|_| "luau-lsp".into());
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-types");
    dump::write(&dir, None).expect("generate");
    let dir = dir.display();
    for vm in ["sim", "user"] {
        let out = std::process::Command::new(&lsp)
            .args(["analyze", "--platform=standard", &format!("--definitions=@moho={dir}/{vm}.d.luau"), &format!("tests/luau/{vm}_usage.luau")])
            .output()
            .unwrap_or_else(|e| panic!("running {lsp}: {e}"));
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let problems: Vec<&str> = text.lines().filter(|l| !l.starts_with("[INFO]")).collect();
        assert!(out.status.success() && problems.is_empty(), "{vm}.d.luau:\n{}", problems.join("\n"));
    }
}

/// Every declared signature (`signatures!`) is used: it names a function
/// registered without types in one of the VMs. One that isn't is stale (the
/// function was implemented with typed arguments, renamed or removed):
/// delete it. And no function is declared twice.
#[test]
fn declared_signatures_are_used_once() {
    let sim = dump::sim_vm().expect("sim vm");
    let user = dump::user_vm().expect("user vm");
    let regs = [sim.app_data_ref::<ApiRegistry>().expect("sim registry"), user.lua().app_data_ref::<ApiRegistry>().expect("user registry")];
    let mut seen = BTreeMap::new();
    let mut problems = Vec::new();
    for block in inventory::iter::<SignatureBlock> {
        let scope = if block.class.is_empty() { Scope::Global } else { Scope::Class(block.class.into()) };
        for sig in block.sigs {
            if seen.insert((block.class, sig.name), ()).is_some() {
                problems.push(format!("{}:{} declared twice", block.class, sig.name));
            }
            let used = regs.iter().any(|reg| reg.functions().into_iter().any(|f| f.scope == scope && f.name == sig.name && emit::takes_declared(f, &emit::registered(f))));
            if !used {
                problems.push(format!("{}{} has a declared signature but no untyped registration (implemented? delete it from signatures.rs)", if block.class.is_empty() { String::new() } else { format!("{}:", block.class) }, sig.name));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// `api.json` (the API browser's data) has both VMs, and every function,
/// callback and type says where it is declared: a file in this repo and a
/// line in it, so the browser's source links land somewhere.
#[test]
fn api_json_points_at_real_source_lines() {
    let files = dump::generate(None).expect("generate");
    let json = &files.iter().find(|(n, _)| n == "api.json").expect("api.json").1;
    let data: serde_json::Value = serde_json::from_str(json).expect("valid JSON");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut lines: BTreeMap<String, usize> = BTreeMap::new();
    let mut problems = Vec::new();
    let mut check = |what: String, item: &serde_json::Value| {
        // What the engine calls by name (`hooks`) gives its file only.
        if item["src"]["line"].is_null() && item["required"].is_boolean() && item["src"]["file"].as_str().is_some_and(|f| root.join(f).is_file()) {
            return;
        }
        let (Some(file), Some(line)) = (item["src"]["file"].as_str(), item["src"]["line"].as_u64()) else {
            return problems.push(format!("{what}: no src"));
        };
        let count = *lines.entry(file.to_string()).or_insert_with(|| std::fs::read_to_string(root.join(file)).map_or(0, |t| t.lines().count()));
        if line == 0 || line as usize > count {
            problems.push(format!("{what}: {file}:{line} isn't a line of that file"));
        }
    };
    let vms = data["vms"].as_array().expect("vms");
    assert_eq!(vms.iter().map(|v| v["name"].as_str().unwrap_or_default()).collect::<Vec<_>>(), ["sim", "user"]);
    let mut functions = 0;
    for vm in vms {
        let name = vm["name"].as_str().unwrap_or_default();
        for class in vm["classes"].as_array().expect("classes") {
            for f in class["methods"].as_array().into_iter().chain(class["callbacks"].as_array()).flatten() {
                functions += 1;
                check(format!("{name} {}:{}", class["name"], f["name"]), f);
            }
        }
        for table in vm["tables"].as_array().expect("tables") {
            for f in table["functions"].as_array().into_iter().flatten() {
                functions += 1;
                check(format!("{name} {}.{}", table["name"], f["name"]), f);
            }
        }
        for module in vm["modules"].as_array().expect("modules") {
            for f in module["functions"].as_array().into_iter().chain(module["fields"].as_array()).flatten() {
                functions += 1;
                check(format!("{name} {}.{}", module["name"], f["name"]), f);
            }
        }
        for f in vm["globals"].as_array().into_iter().chain(vm["types"].as_array()).flatten() {
            functions += 1;
            check(format!("{name} {}", f["name"]), f);
        }
    }
    assert!(functions > 1000, "only {functions} entries");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Every `origin::MARKS` entry (new / changed against the base game) names a
/// function its VM registers, once: a renamed or removed function must not
/// leave its mark behind.
#[test]
fn marks_name_registered_functions() {
    let sim = dump::sim_vm().expect("sim vm");
    let user = dump::user_vm().expect("user vm");
    let labels = |lua: &mlua::Lua| -> Vec<String> {
        let reg = lua.app_data_ref::<ApiRegistry>().expect("registry");
        reg.functions().into_iter().map(|f| origin::label(&f.scope, &f.name)).collect()
    };
    let vms = [("sim", labels(&sim)), ("user", labels(user.lua()))];
    let mut problems = Vec::new();
    for (i, m) in origin::MARKS.iter().enumerate() {
        for (vm, labels) in &vms {
            if (m.vm.is_empty() || m.vm == *vm) && !labels.iter().any(|l| l == m.name) {
                problems.push(format!("`{}` isn't registered in the {vm} VM", m.name));
            }
        }
        if !["", "sim", "user"].contains(&m.vm) {
            problems.push(format!("`{}`: unknown VM `{}`", m.name, m.vm));
        }
        if origin::MARKS[..i].iter().any(|o| o.name == m.name && (o.vm == m.vm || o.vm.is_empty() || m.vm.is_empty())) {
            problems.push(format!("`{}` is marked twice", m.name));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The engine's source, without its tests: (path from the workspace root, text).
fn engine_sources() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    walkdir::WalkDir::new(root.join("src"))
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            if rel.ends_with("tests.rs") || rel.starts_with("src/lua_api/") || rel.contains("/tests/") {
                return None;
            }
            Some((rel, std::fs::read_to_string(e.path()).ok()?))
        })
        .collect()
}

/// Every `hooks::HOOKS` entry (what the engine calls by name) is in a real
/// VM, once, in a file that still spells its name, and a method's class is
/// one the API browser shows.
#[test]
fn hooks_name_their_call_sites() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = dump::generate(None).expect("generate");
    let json = &files.iter().find(|(n, _)| n == "api.json").expect("api.json").1;
    let data: serde_json::Value = serde_json::from_str(json).expect("valid JSON");
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for h in hooks::HOOKS {
        let what = format!("{} {:?} {}", h.vm, h.at, h.name);
        if !seen.insert(what.clone()) {
            problems.push(format!("{what}: listed twice"));
        }
        let Some(vm) = data["vms"].as_array().into_iter().flatten().find(|v| v["name"] == h.vm) else {
            problems.push(format!("{what}: unknown VM"));
            continue;
        };
        match std::fs::read_to_string(root.join(h.file)) {
            // Rust spells it as a string, Lua (a file's or a chunk's in Rust) as a call.
            Ok(text) if text.contains(h.name) => {}
            Ok(_) => problems.push(format!("{what}: {} no longer spells `{}`", h.file, h.name)),
            Err(e) => problems.push(format!("{what}: {}: {e}", h.file)),
        }
        if let hooks::At::Class(class) = h.at {
            let listed = vm["classes"].as_array().into_iter().flatten().filter(|c| c["name"] == class).flat_map(|c| c["callbacks"].as_array().into_iter().flatten()).filter(|c| c["name"] == h.name).count();
            match listed {
                1 => {}
                0 => problems.push(format!("{what}: the {} VM has no class `{class}`", h.vm)),
                _ => problems.push(format!("{what}: also declared in `callbacks!`")),
            }
        }
        if h.doc.is_empty() {
            problems.push(format!("{what}: no doc"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Functions the engine fetches by a literal name and may call
/// (`get::<LuaFunction>("Name")`, `hook(lua, id, "Name", ..)`) are listed in
/// `hooks::HOOKS`, declared in `callbacks!`, part of the engine's own API,
/// or one of Lua's own.
#[test]
fn by_name_calls_are_listed() {
    /// Lua's library, and module members the engine itself provides.
    const OWN: &[&str] = &["import", "tostring", "yield", "running", "isyieldable", "close", "Create", "get", "change_language", "no_exit", "step"];
    let sim = dump::sim_vm().expect("sim vm");
    let user = dump::user_vm().expect("user vm");
    let mut known: std::collections::BTreeSet<String> = OWN.iter().map(|s| s.to_string()).collect();
    for lua in [&sim, user.lua()] {
        let reg = lua.app_data_ref::<ApiRegistry>().expect("registry");
        known.extend(reg.fns.iter().map(|f| f.name.to_string()));
        known.extend(lua.globals().pairs::<String, mlua::Value>().filter_map(Result::ok).map(|(k, _)| k));
    }
    known.extend(inventory::iter::<CallbackBlock>.into_iter().flat_map(|b| b.callbacks.iter().map(|c| c.name.to_string())));
    known.extend(inventory::iter::<EntryBlock>.into_iter().flat_map(|b| b.callbacks.iter().map(|c| c.name.to_string())));
    known.extend(hooks::HOOKS.iter().map(|h| h.name.to_string()));
    const FETCHES: &[&str] = &["get::<Option<LuaFunction>>(\"", "get::<LuaFunction>(\"", "hook(lua, id, \"", "hook(lua, p, \""];
    let mut missing = Vec::new();
    for (file, text) in engine_sources() {
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for pat in FETCHES {
                for (at, _) in line.match_indices(pat) {
                    let name: String = line[at + pat.len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    if !name.is_empty() && !name.starts_with("__") && !known.contains(&name) {
                        missing.push(format!("{file}:{}: \"{name}\"", n + 1));
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "called by name, and not in `hooks::HOOKS` (src/lua_api/hooks_list.rs):\n{}", missing.join("\n"));
}
