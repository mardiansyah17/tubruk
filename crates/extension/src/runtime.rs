//! WASM runtime for extension commands.
//!
//! ABI v1 (no imports, no callbacks). The module exports:
//! - `memory`
//! - `alloc(len: i32) -> i32`: an area of `len` bytes for input from the host
//! - `run(cmd_ptr, cmd_len, ctx_ptr, ctx_len: i32) -> i64`: `cmd` is the command name (UTF-8),
//!   `ctx` is the [`Context`] JSON. The result is `ptr << 32 | len` pointing to a JSON array of
//!   [`Action`] in module memory.
//!
//! Each call uses a new instance, so a module keeps no state between commands.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use wasmtime::{Config, Engine, Instance, Module, Store, StoreLimits, StoreLimitsBuilder, Trap};

use crate::Extension;

/// Limit for `Context::text`; longer text is not sent (`text` becomes `None`).
pub const MAX_CONTEXT_TEXT: usize = 4 << 20;
/// Linear memory limit per instance.
const MEMORY_LIMIT: usize = 64 << 20;
/// Limit for the JSON result from a module.
const MAX_OUTPUT: usize = 16 << 20;
/// Compute budget per command, roughly one unit per WASM instruction (a tight loop runs out
/// in about 0.2 seconds).
const FUEL: u64 = 1_000_000_000;

/// Context sent to the module when a command runs (camelCase JSON).
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub command: String,
    /// Absolute path of the active document.
    pub path: Option<PathBuf>,
    /// Root folder of the project; base for relative paths in `openFile`.
    pub workspace: Option<PathBuf>,
    pub language_id: Option<String>,
    /// Text of the primary selection; empty if there is no selection.
    pub selection: String,
    /// Whole document text; filled by the host only if the command needs it.
    pub text: Option<String>,
    pub cursor: Cursor,
}

/// Cursor position, 0-based; column in characters.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Cursor {
    pub line: usize,
    pub column: usize,
}

/// Action requested by the module. JSON: `{"type": "replaceSelection", "text": "..."}`, etc.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    /// Replace the primary selection (or insert at the cursor if there is no selection).
    ReplaceSelection { text: String },
    /// Insert text at the cursor.
    InsertText { text: String },
    /// Show a notification.
    ShowMessage { message: String },
    /// Open a file. After [`Runtime::run`] this path is always absolute and already checked: a path
    /// relative to `Context::workspace` (without `..`), or exactly `Context::path`.
    OpenFile { path: PathBuf },
}

/// Shared WASM engine plus a cache of compiled modules (one per `main` file).
pub struct Runtime {
    engine: Engine,
    modules: Mutex<HashMap<PathBuf, Module>>,
    fuel: u64,
}

impl Runtime {
    pub fn new() -> Result<Self> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(|e| anyhow!("Failed to initialize the WASM runtime: {e}"))?;
        Ok(Self { engine, modules: Mutex::default(), fuel: FUEL })
    }

    /// Forget an extension's module from the cache (e.g. after the extension was updated on disk).
    pub fn forget(&self, ext: &Extension) {
        if let Some(Ok(path)) = ext.manifest.main.as_deref().map(|m| ext.resolve(m)) {
            self.modules.lock().unwrap().remove(&path);
        }
    }

    /// Run command `ctx.command` of `ext`. Blocks until the module finishes or its compute budget
    /// runs out, so call it from a background thread.
    pub fn run(&self, ext: &Extension, ctx: &Context) -> Result<Vec<Action>> {
        let id = ext.id();
        if !ext.manifest.contributes.commands.iter().any(|c| c.command == ctx.command) {
            bail!("Command `{}` is not registered by extension `{id}`", ctx.command);
        }
        let module = self.module(ext)?;
        let ctx_json = payload(ctx)?;

        let mut store = Store::new(&self.engine, limits());
        store.limiter(|limits| limits);
        store.set_fuel(self.fuel).map_err(|e| anyhow!("{e}"))?;
        let output = call(&mut store, &module, ctx.command.as_bytes(), &ctx_json).map_err(|e| {
            if matches!(e.downcast_ref::<Trap>(), Some(Trap::OutOfFuel)) {
                anyhow!("Extension `{id}` was stopped: compute limit exceeded (possibly an infinite loop)")
            } else {
                anyhow!("Extension `{id}` failed to run `{}`: {e:#}", ctx.command)
            }
        })?;
        let actions: Vec<Action> = serde_json::from_slice(&output)
            .with_context(|| format!("Output of extension `{id}` is not a valid JSON array of actions"))?;
        actions.into_iter().map(|a| check_action(a, ctx)).collect()
    }

    fn module(&self, ext: &Extension) -> Result<Module> {
        let main = ext.manifest.main.as_deref().ok_or_else(|| anyhow!("Extension `{}` has no `main`", ext.id()))?;
        let path = ext.resolve(main)?;
        let mut modules = self.modules.lock().unwrap();
        if let Some(module) = modules.get(&path) {
            return Ok(module.clone());
        }
        // `Module::new` accepts both `.wasm` binaries and `.wat` text.
        let bytes = std::fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        let module = Module::new(&self.engine, bytes)
            .map_err(|e| anyhow!("Invalid module {}: {e:#}", path.display()))?;
        if module.imports().next().is_some() {
            bail!("Module {} must not import anything (API v1 has no host functions)", path.display());
        }
        modules.insert(path, module.clone());
        Ok(module)
    }
}

/// Context as JSON; document text exceeding [`MAX_CONTEXT_TEXT`] is dropped.
fn payload(ctx: &Context) -> Result<Vec<u8>> {
    let mut ctx = ctx.clone();
    if ctx.text.as_ref().is_some_and(|t| t.len() > MAX_CONTEXT_TEXT) {
        ctx.text = None;
    }
    Ok(serde_json::to_vec(&ctx)?)
}

fn limits() -> StoreLimits {
    StoreLimitsBuilder::new().memory_size(MEMORY_LIMIT).instances(1).memories(1).tables(4).table_elements(10_000).build()
}

/// Instantiate, copy the input into module memory, call `run`, then copy the result out.
fn call(store: &mut Store<StoreLimits>, module: &Module, cmd: &[u8], ctx: &[u8]) -> wasmtime::Result<Vec<u8>> {
    let instance = Instance::new(&mut *store, module, &[])?;
    let memory = instance
        .get_memory(&mut *store, "memory")
        .ok_or_else(|| wasmtime::format_err!("Module does not export `memory`"))?;
    let alloc = instance.get_typed_func::<u32, u32>(&mut *store, "alloc")?;
    let run = instance.get_typed_func::<(u32, u32, u32, u32), u64>(&mut *store, "run")?;
    let mut write = |bytes: &[u8]| -> wasmtime::Result<(u32, u32)> {
        let len = u32::try_from(bytes.len())?;
        let ptr = alloc.call(&mut *store, len)?;
        memory.write(&mut *store, ptr as usize, bytes)?;
        Ok((ptr, len))
    };
    let (cmd_ptr, cmd_len) = write(cmd)?;
    let (ctx_ptr, ctx_len) = write(ctx)?;
    let packed = run.call(&mut *store, (cmd_ptr, cmd_len, ctx_ptr, ctx_len))?;
    let (ptr, len) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
    if len > MAX_OUTPUT {
        wasmtime::bail!("Output of {len} bytes exceeds the {MAX_OUTPUT}-byte limit");
    }
    let data = memory.data(&*store).get(ptr..ptr.saturating_add(len));
    Ok(data.ok_or_else(|| wasmtime::format_err!("Output points outside module memory"))?.to_vec())
}

/// Check the actions from the module; `openFile` paths are made absolute.
fn check_action(action: Action, ctx: &Context) -> Result<Action> {
    let Action::OpenFile { path } = action else { return Ok(action) };
    if path.is_absolute() {
        if ctx.path.as_deref() == Some(path.as_path()) {
            return Ok(Action::OpenFile { path });
        }
        bail!("openFile: absolute path {} was not provided by the editor", path.display());
    }
    let inside = path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    match &ctx.workspace {
        // Folders are rejected: opening a folder means replacing the project, not opening a tab.
        Some(root) if inside && root.join(&path).is_dir() => bail!("openFile: {} is a folder, not a file", path.display()),
        Some(root) if inside && path != Path::new("") => Ok(Action::OpenFile { path: root.join(path) }),
        Some(_) => bail!("openFile: path {} is outside the project folder", path.display()),
        None => bail!("openFile: relative path {} requires an open project folder", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello_ext, temp_dir};

    fn ctx(command: &str, selection: &str) -> Context {
        Context { command: command.into(), selection: selection.into(), ..Context::default() }
    }

    /// Temporary extension with a single command `t.run` from WAT text.
    fn wat_ext(name: &str, wat: &str) -> Extension {
        let dir = temp_dir(name);
        std::fs::write(dir.join("main.wat"), wat).unwrap();
        let manifest = r#"{ "id": "t", "name": "T", "version": "0", "api": 1, "main": "main.wat",
            "contributes": { "commands": [{ "command": "t.run", "title": "Run" }] } }"#;
        std::fs::write(dir.join(crate::MANIFEST_FILE), manifest).unwrap();
        Extension::load(&dir).unwrap()
    }

    const ALLOC: &str = r#"(memory (export "memory") 1)
        (func (export "alloc") (param i32) (result i32) i32.const 1024)"#;

    #[test]
    fn hello_ext_commands_produce_actions() {
        let rt = Runtime::new().unwrap();
        let ext = hello_ext();
        let upper = rt.run(&ext, &ctx("helloExt.upperCase", "hello \"world\"\n\u{e9}-xyz")).unwrap();
        assert_eq!(upper, vec![Action::ReplaceSelection { text: "HELLO \"WORLD\"\n\u{e9}-XYZ".into() }]);
        let count = rt.run(&ext, &ctx("helloExt.countChars", "a\u{e9}\"\n\u{1}b")).unwrap();
        assert_eq!(count, vec![Action::ShowMessage { message: "Selection contains 6 characters".into() }]);
        let empty = rt.run(&ext, &ctx("helloExt.countChars", "")).unwrap();
        assert_eq!(empty, vec![Action::ShowMessage { message: "Selection contains 0 characters".into() }]);
        let one = rt.run(&ext, &ctx("helloExt.countChars", "\u{e9}")).unwrap();
        assert_eq!(one, vec![Action::ShowMessage { message: "Selection contains 1 character".into() }]);
        // The module is cached: later calls use the same compiled result.
        assert_eq!(rt.modules.lock().unwrap().len(), 1);
        let err = rt.run(&ext, &ctx("helloExt.missing", "")).unwrap_err();
        assert!(err.to_string().contains("is not registered"));
    }

    #[test]
    fn infinite_loop_is_stopped_by_fuel() {
        let ext = wat_ext("loop", &format!(
            r#"(module {ALLOC} (func (export "run") (param i32 i32 i32 i32) (result i64) (loop $l (br $l)) unreachable))"#
        ));
        let rt = Runtime { fuel: 10_000_000, ..Runtime::new().unwrap() };
        let err = rt.run(&ext, &ctx("t.run", "")).unwrap_err();
        assert!(err.to_string().contains("compute limit"), "{err:#}");
    }

    #[test]
    fn broken_json_gives_clear_error() {
        let ext = wat_ext("json", &format!(
            r#"(module {ALLOC} (data (i32.const 0) "{{not a json")
                (func (export "run") (param i32 i32 i32 i32) (result i64) i64.const 11))"#
        ));
        let err = Runtime::new().unwrap().run(&ext, &ctx("t.run", "")).unwrap_err();
        assert!(err.to_string().contains("not a valid JSON array of actions"), "{err:#}");
    }

    #[test]
    fn sandbox_limits() {
        let rt = Runtime::new().unwrap();
        // Initial memory of 128 MiB exceeds the 64 MiB limit.
        let big = wat_ext("mem", r#"(module (memory (export "memory") 2048)
            (func (export "alloc") (param i32) (result i32) i32.const 0)
            (func (export "run") (param i32 i32 i32 i32) (result i64) i64.const 0))"#);
        assert!(rt.run(&big, &ctx("t.run", "")).unwrap_err().to_string().contains("memory limits"));
        // No host functions can be imported (no WASI).
        let import = wat_ext("import", r#"(module (import "wasi_snapshot_preview1" "fd_write" (func)))"#);
        assert!(rt.run(&import, &ctx("t.run", "")).unwrap_err().to_string().contains("must not import"));
        // Result outside memory.
        let oob = wat_ext("oob", &format!(
            r#"(module {ALLOC} (func (export "run") (param i32 i32 i32 i32) (result i64) i64.const 0x1000000000010))"#
        ));
        assert!(format!("{:#}", rt.run(&oob, &ctx("t.run", "")).unwrap_err()).contains("outside module memory"));
    }

    #[test]
    fn open_file_paths_are_checked() {
        let doc = std::env::temp_dir().join("doc.txt");
        let root = std::env::temp_dir().join("project");
        let c = Context { path: Some(doc.clone()), workspace: Some(root.clone()), ..Context::default() };
        let open = |p: &Path| check_action(Action::OpenFile { path: p.to_path_buf() }, &c);
        assert_eq!(open(Path::new("src/main.rs")).unwrap(), Action::OpenFile { path: root.join("src/main.rs") });
        assert_eq!(open(&doc).unwrap(), Action::OpenFile { path: doc.clone() });
        assert!(open(Path::new("../outside.rs")).is_err());
        assert!(open(&std::env::temp_dir().join("other.txt")).is_err());
        let no_root = Context { workspace: None, ..c.clone() };
        assert!(check_action(Action::OpenFile { path: "a.rs".into() }, &no_root).is_err());
        let real_root = Context { workspace: Some(std::env::temp_dir()), ..c.clone() };
        for dir in [".", "./."] {
            let err = check_action(Action::OpenFile { path: dir.into() }, &real_root).unwrap_err();
            assert!(err.to_string().contains("folder"), "{err}");
        }
        let msg = Action::ShowMessage { message: "x".into() };
        assert_eq!(check_action(msg.clone(), &c).unwrap(), msg);
    }

    #[test]
    fn large_text_is_not_sent() {
        let mut c = ctx("x", "ab");
        c.text = Some("x".repeat(MAX_CONTEXT_TEXT + 1));
        let json: serde_json::Value = serde_json::from_slice(&payload(&c).unwrap()).unwrap();
        assert!(json["text"].is_null());
        c.text = Some("contents".into());
        let json: serde_json::Value = serde_json::from_slice(&payload(&c).unwrap()).unwrap();
        assert_eq!(json["text"], "contents");
        assert_eq!(json["languageId"], serde_json::Value::Null);
        assert_eq!(json["cursor"]["line"], 0);
    }
}
