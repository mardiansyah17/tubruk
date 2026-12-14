//! Debug adapter registry per launch.json `type`, with overrides from `debug.adapters`.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use settings::{DebugAdapter, DebugTransport as Transport};

use crate::{Client, Events};

/// Built-in adapters: (type, program, arguments, transport). One type may have several
/// candidates; the first whose program is on PATH is used. `${port}` is replaced by a free port.
const BUILTIN: &[(&str, &str, &[&str], Transport)] = &[
    ("python", "python", &["-m", "debugpy.adapter"], Transport::Stdio),
    ("python", "python3", &["-m", "debugpy.adapter"], Transport::Stdio),
    ("debugpy", "python", &["-m", "debugpy.adapter"], Transport::Stdio),
    ("debugpy", "python3", &["-m", "debugpy.adapter"], Transport::Stdio),
    ("lldb-dap", "lldb-dap", &[], Transport::Stdio),
    ("lldb", "codelldb", &["--port", "${port}"], Transport::Tcp),
    ("lldb", "lldb-dap", &[], Transport::Stdio),
    ("gdb", "gdb", &["-i", "dap"], Transport::Stdio),
    ("cppdbg", "gdb", &["-i", "dap"], Transport::Stdio),
    ("go", "dlv", &["dap", "--listen", "127.0.0.1:${port}"], Transport::Tcp),
];

/// An adapter ready to run.
#[derive(Clone, Debug, PartialEq)]
pub struct AdapterCommand {
    pub command: String,
    pub args: Vec<String>,
    pub transport: Transport,
}

/// Adapter for `type_` from launch.json. `debug.adapters` entries take precedence; empty
/// fields are taken from the built-in adapter. The error carries a message for the user.
pub fn resolve_adapter(type_: &str, overrides: &BTreeMap<String, DebugAdapter>) -> Result<AdapterCommand> {
    resolve_with(type_, overrides, program_exists)
}

fn resolve_with(type_: &str, overrides: &BTreeMap<String, DebugAdapter>, exists: impl Fn(&str) -> bool) -> Result<AdapterCommand> {
    let candidates: Vec<_> = BUILTIN.iter().filter(|b| b.0 == type_).collect();
    let user = overrides.get(type_).cloned().unwrap_or_default();
    let builtin = match &user.command {
        // Command from the user: inherit the arguments of the candidate with the same program, if any.
        Some(command) => candidates.iter().find(|b| program_stem(command) == b.1).or(candidates.first()),
        None => candidates.iter().find(|b| exists(b.1)).or(candidates.first()),
    };
    let command = user.command.or_else(|| builtin.map(|b| b.1.to_string())).filter(|c| !c.is_empty());
    let Some(command) = command else {
        if matches!(type_, "node" | "pwa-node") {
            bail!(
                "The Node.js debug adapter (js-debug) is not bundled with the editor. Download js-debug-dap from \
                 github.com/microsoft/vscode-js-debug/releases, then configure it in settings.json: \
                 \"debug.adapters\": {{ \"{type_}\": {{ \"command\": \"node\", \"args\": \
                 [\"<js-debug folder>/src/dapDebugServer.js\", \"${{port}}\"], \"transport\": \"tcp\" }} }}"
            );
        }
        bail!(
            "No debug adapter for type \"{type_}\". Add one in settings.json: \
             \"debug.adapters\": {{ \"{type_}\": {{ \"command\": \"...\", \"args\": [] }} }}"
        );
    };
    let args = user.args.or_else(|| builtin.map(|b| b.2.iter().map(|a| a.to_string()).collect())).unwrap_or_default();
    let transport = user.transport.or(builtin.map(|b| b.3)).unwrap_or_default();
    Ok(AdapterCommand { command, args, transport })
}

impl AdapterCommand {
    /// `Err` carries install instructions if the adapter program isn't found.
    pub fn check(&self) -> Result<(), String> {
        if program_exists(&self.command) { Ok(()) } else { Err(self.install_hint()) }
    }

    /// Install instructions for this adapter; also useful when the adapter stops right away
    /// (e.g. Python is present but the debugpy module isn't installed).
    pub fn install_hint(&self) -> String {
        let command = &self.command;
        match program_stem(command).as_str() {
            "python" | "python3" => format!(
                "Python debugging requires debugpy. Install Python (make sure `{command}` is on PATH), then run \
                 `{command} -m pip install debugpy`."
            ),
            "codelldb" => "CodeLLDB not found. Download it from github.com/vadimcn/codelldb/releases, extract it, then \
                           add the `extension/adapter` folder to PATH. Alternatively, install LLVM and use type \"lldb-dap\"."
                .into(),
            "lldb-dap" => "lldb-dap not found. Install LLVM 18 or later (Windows: `winget install LLVM.LLVM`, \
                           macOS: `brew install llvm`, Linux: the `lldb` package), then make sure `lldb-dap` is on PATH."
                .into(),
            "gdb" => "gdb not found. Requires gdb 14 or later with DAP support (`gdb -i dap`): on Windows via \
                      MSYS2 (`pacman -S mingw-w64-ucrt-x86_64-gdb`), on Linux/macOS via your package manager."
                .into(),
            "dlv" => "Delve not found. Install it with `go install github.com/go-delve/delve/cmd/dlv@latest` \
                      and make sure the `go env GOPATH`/bin folder is on PATH."
                .into(),
            _ => format!("Debug adapter program `{command}` not found. Check \"debug.adapters\" in settings.json."),
        }
    }

    /// Run the adapter (for TCP: pick a free port, fill in `${port}`, then connect).
    pub fn start(&self, cwd: Option<&Path>) -> Result<(Client, Events)> {
        let port = match self.transport {
            Transport::Tcp => free_port()?,
            Transport::Stdio => 0,
        };
        let mut command = platform::background_command(&self.command);
        command.args(self.args.iter().map(|a| a.replace("${port}", &port.to_string())));
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        match self.transport {
            Transport::Stdio => Client::spawn_stdio(command)
                .map_err(|e| anyhow!("Failed to start debug adapter `{}`: {e}. {}", self.command, self.install_hint())),
            Transport::Tcp => Client::spawn_tcp(command, port, Duration::from_secs(10)),
        }
    }
}

// ponytail: the free port is picked then released before the adapter uses it; another process could
// grab it in between (rare). Upgrade: read the port from the adapter's output.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Program name without folder and extension, lowercased (`C:\x\Python.EXE` → `python`). `\` also
/// counts as a folder separator on every OS, so Windows paths in shared settings stay readable.
fn program_stem(command: &str) -> String {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    Path::new(name).file_stem().map_or_else(|| name.to_string(), |s| s.to_string_lossy().to_lowercase())
}

/// The program exists, per the same lookup rules as when the adapter is run
/// (`platform::background_command`).
pub fn program_exists(program: &str) -> bool {
    platform::find_program(program).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(type_: &str, settings: &str, installed: &[&str]) -> Result<AdapterCommand> {
        let s: settings::Settings = settings::parse_jsonc(settings).unwrap();
        resolve_with(type_, &s.debug_adapters, |p| installed.contains(&p))
    }

    #[test]
    fn builtin_adapters_follow_what_is_installed() {
        let py = resolve("python", "{}", &["python3"]).unwrap();
        assert_eq!((py.command.as_str(), py.args.join(" ")), ("python3", "-m debugpy.adapter".into()));
        assert_eq!(resolve("python", "{}", &[]).unwrap().command, "python", "none present: first candidate");

        let lldb = resolve("lldb", "{}", &["codelldb", "lldb-dap"]).unwrap();
        assert_eq!((lldb.command.as_str(), lldb.transport), ("codelldb", Transport::Tcp));
        assert_eq!(lldb.args, ["--port", "${port}"]);
        let lldb = resolve("lldb", "{}", &["lldb-dap"]).unwrap();
        assert_eq!((lldb.command.as_str(), lldb.transport), ("lldb-dap", Transport::Stdio));

        assert_eq!(resolve("cppdbg", "{}", &[]).unwrap().args, ["-i", "dap"]);
        let go = resolve("go", "{}", &[]).unwrap();
        assert_eq!((go.transport, go.args[2].as_str()), (Transport::Tcp, "127.0.0.1:${port}"));
    }

    #[test]
    fn user_settings_override_builtins() {
        let s = r#"{"debug.adapters": {
            "python": {"command": "C:/py/python.exe"},
            "lldb": {"command": "/opt/llvm/bin/lldb-dap"},
            "pwa-node": {"command": "node", "args": ["dap.js", "${port}"], "transport": "tcp"},
            "gdb": {"command": ""},
        }}"#;
        let py = resolve("python", s, &[]).unwrap();
        assert_eq!((py.command.as_str(), py.args.len()), ("C:/py/python.exe", 2), "built-in arguments inherited");
        let lldb = resolve("lldb", s, &["codelldb"]).unwrap();
        assert_eq!((lldb.transport, lldb.args.len()), (Transport::Stdio, 0), "inherits the lldb-dap candidate, not codelldb");
        let node = resolve("pwa-node", s, &[]).unwrap();
        assert_eq!((node.command.as_str(), node.transport), ("node", Transport::Tcp));
        assert!(resolve("gdb", s, &["gdb"]).is_err(), "empty command disables the adapter");
    }

    #[test]
    fn missing_adapters_explain_what_to_do() {
        let node = resolve("node", "{}", &["node"]).unwrap_err().to_string();
        assert!(node.contains("js-debug") && node.contains("debug.adapters"), "{node}");
        assert!(resolve("ruby", "{}", &[]).unwrap_err().to_string().contains("\"ruby\""));

        let dlv = resolve("go", "{}", &[]).unwrap();
        assert!(dlv.install_hint().contains("go install"));
        let missing = AdapterCommand { command: "nonexistent-adapter".into(), args: vec![], transport: Transport::Stdio };
        assert!(missing.check().unwrap_err().contains("nonexistent-adapter"));
        assert!(missing.start(None).is_err());
        assert_eq!(program_stem(r"C:\x\Python.EXE"), "python");
    }

    #[test]
    fn program_lookup_uses_path() {
        let exe = std::env::current_exe().unwrap();
        assert!(program_exists(&exe.to_string_lossy()), "full path");
        assert!(!program_exists("surely-nonexistent-program-123"));
        assert!(free_port().unwrap() > 0);
    }
}
