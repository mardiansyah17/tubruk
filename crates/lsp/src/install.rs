//! Download language servers that are not on PATH into a folder owned by the editor, like VS Code
//! extensions download their own servers: binaries from GitHub releases, npm packages, or
//! `go install` (needs Go). npm servers are installed and run with the editor's own Node.js
//! (bundled next to the exe, or downloaded to `<servers>/node/`), like VS Code using
//! Electron's built-in Node: independent of the user's Node, version, or PATH.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;

/// Where a language server comes from.
#[derive(Debug)]
pub enum Source {
    /// `owner/repo`: the latest release archive matching this OS and architecture.
    GitHub(&'static str),
    /// npm packages installed together; the program is in `node_modules/.bin`.
    Npm(&'static [&'static str]),
    /// Module for `go install`.
    Go(&'static str),
    /// jdtls: latest milestone release from download.eclipse.org, run directly with `java`
    /// (the `bin/jdtls` wrapper needs Python).
    Jdtls,
}

/// Servers the editor can install: (program, folder under the servers folder, source).
/// The program matches the program column of built-in servers in `settings`; a program replaced by the user
/// via `lsp.servers` doesn't match, so it isn't downloaded.
/// ponytail: servers needing .NET/Ruby/etc. (csharp-ls, ruby-lsp, ...) are not there yet; add
/// a `Source` variant when needed.
const PACKAGES: &[(&str, &str, Source)] = &[
    ("rust-analyzer", "rust-analyzer", Source::GitHub("rust-lang/rust-analyzer")),
    ("clangd", "clangd", Source::GitHub("clangd/clangd")),
    ("lua-language-server", "lua-language-server", Source::GitHub("LuaLS/lua-language-server")),
    ("marksman", "marksman", Source::GitHub("artempyanykh/marksman")),
    ("zls", "zls", Source::GitHub("zigtools/zls")),
    ("taplo", "taplo", Source::GitHub("tamasfe/taplo")),
    ("gopls", "gopls", Source::Go("golang.org/x/tools/gopls@latest")),
    ("jdtls", "jdtls", Source::Jdtls),
    // ponytail: TypeScript 7 (native) no longer ships the tsserver.js needed by
    // typescript-language-server, so it's pinned to 6. Upgrade: use TS 7's built-in LSP
    // (`tsc --lsp --stdio`) as the TS/JS server.
    ("typescript-language-server", "typescript-language-server", Source::Npm(&["typescript-language-server", "typescript@6"])),
    ("pyright-langserver", "pyright", Source::Npm(&["pyright"])),
    ("intelephense", "intelephense", Source::Npm(&["intelephense"])),
    ("vscode-html-language-server", "vscode-langservers-extracted", Source::Npm(&["vscode-langservers-extracted"])),
    ("vscode-css-language-server", "vscode-langservers-extracted", Source::Npm(&["vscode-langservers-extracted"])),
    ("vscode-json-language-server", "vscode-langservers-extracted", Source::Npm(&["vscode-langservers-extracted"])),
    ("vscode-eslint-language-server", "vscode-langservers-extracted", Source::Npm(&["vscode-langservers-extracted"])),
    ("yaml-language-server", "yaml-language-server", Source::Npm(&["yaml-language-server"])),
    ("svelteserver", "svelte-language-server", Source::Npm(&["svelte-language-server"])),
    ("bash-language-server", "bash-language-server", Source::Npm(&["bash-language-server"])),
    ("docker-langserver", "dockerfile-language-server", Source::Npm(&["dockerfile-language-server-nodejs"])),
    ("prisma-language-server", "prisma-language-server", Source::Npm(&["@prisma/language-server"])),
    ("graphql-lsp", "graphql-language-service-cli", Source::Npm(&["graphql-language-service-cli"])),
    // Native binary (GraalVM) from the VS Code XML extension releases, no Java.
    ("lemminx", "lemminx", Source::GitHub("redhat-developer/vscode-xml")),
    ("ruff", "ruff", Source::GitHub("astral-sh/ruff")),
    ("tailwindcss-language-server", "tailwindcss-language-server", Source::Npm(&["@tailwindcss/language-server"])),
    // Major pinned to 3: the `tsserver/request` protocol between the Vue server and its plugin is internal
    // and has changed between majors. The plugin is installed in the same folder so the versions match
    // (loaded by the TypeScript server, see `ui::workspace::server_config`).
    ("vue-language-server", "vue-language-server", Source::Npm(&["@vue/language-server@3", "@vue/typescript-plugin@3"])),
    // `typescript` and `@angular/language-service` come along as its dependencies; used if the project
    // doesn't have them (see the `--tsProbeLocations` argument in `ui::workspace::server_config`).
    ("ngserver", "angular-language-server", Source::Npm(&["@angular/language-server"])),
    // The Volar server (Astro, MDX) must be given `typescript.tsdk`; its TypeScript is installed next to it.
    ("astro-ls", "astro-language-server", Source::Npm(&["@astrojs/language-server", "typescript@6"])),
    ("mdx-language-server", "mdx-language-server", Source::Npm(&["@mdx-js/language-server", "typescript@6"])),
    // The server takes Stylelint itself from the project's `node_modules`.
    ("stylelint-language-server", "stylelint-language-server", Source::Npm(&["@stylelint/language-server"])),
];

/// Servers taken from the project's `node_modules`, never downloaded by the editor: (program, npm
/// package). The version follows the project, like their VS Code extensions.
const PROJECT_PACKAGES: &[(&str, &str)] = &[("biome", "@biomejs/biome")];

/// Command for program `command` from the `node_modules` of project `root`, run by the editor's
/// Node (in `servers`, or `node` on PATH). `None` if that program is not a project server or
/// its package is not installed yet.
pub fn project_command(root: &Path, servers: &Path, command: &str) -> Option<Command> {
    let (_, package) = PROJECT_PACKAGES.iter().find(|(c, _)| *c == command)?;
    let script = npm_bin(&root.join("node_modules").join(package), command)?;
    let node = node(servers).unwrap_or_else(|| PathBuf::from("node"));
    let mut command = platform::background_command(&node.to_string_lossy());
    command.arg(script);
    put_on_path(&mut command, &node);
    Some(command)
}

/// One installable server.
#[derive(Clone, Copy, Debug)]
pub struct Package {
    /// Name of the program looked up.
    pub command: &'static str,
    /// Folder name under the servers folder; shared by programs from the same package.
    pub dir: &'static str,
    source: &'static Source,
}

/// The real program behind the Flutter wrapper: `flutter/bin/dart(.bat)` →
/// `flutter/bin/cache/dart-sdk/bin/dart(.exe)`. The wrapper checks for SDK updates via cmd.exe and
/// PowerShell on every start: slow, may print to stdout (breaking LSP framing), and fails
/// if PATH exceeds cmd.exe's 8191 character limit (e.g. PATH from `cargo run`). The Dart VS Code
/// extension also calls `dart` from `cache` directly. `None` if `program` is not that
/// wrapper, or the SDK cache isn't downloaded yet (the wrapper downloads it, so it stays in use).
pub fn unwrap_sdk_program(program: &Path) -> Option<PathBuf> {
    if program.file_stem()? != "dart" {
        return None;
    }
    platform::find_program_in(&[program.parent()?.join("cache").join("dart-sdk").join("bin")], "dart")
}

/// Package for program `command` (e.g. `rust-analyzer`), if the editor can install it.
pub fn package(command: &str) -> Option<Package> {
    PACKAGES.iter().find(|(c, ..)| *c == command).map(|(command, dir, source)| Package { command, dir, source })
}

impl Package {
    /// Program already installed in `root` (the servers folder). npm servers count as not
    /// installed as long as the editor's Node.js is missing (old installs from the user's npm are reinstalled
    /// once).
    pub fn installed(&self, root: &Path) -> Option<PathBuf> {
        let dir = root.join(self.dir);
        match self.source {
            Source::Npm(_) => {
                node(root)?;
                platform::find_program_in(&[dir.join("node_modules").join(".bin")], self.command)
            }
            Source::Go(_) => platform::find_program_in(&[dir], self.command),
            Source::GitHub(_) => find_recursive(&dir, self.command, 4),
            Source::Jdtls => launcher_jar(&dir.join("plugins")),
        }
    }

    /// Toolchain requirements that can't be checked from PATH alone; `Err` holds a message for the user.
    /// Runs `java -version` for jdtls (once per server start).
    pub fn check(&self) -> std::result::Result<(), String> {
        match self.source {
            Source::Jdtls => jdtls_java().map(drop),
            _ => Ok(()),
        }
    }

    /// Command to run the program installed in `root`; `None` if not installed yet.
    /// npm servers are run directly by the editor's Node.js (script from `bin` in package.json),
    /// not via the `.bin` shim: the Windows shim looks up `node` via the process PATH/PATHEXT and fails
    /// if the environment inherited by the editor has no `node`. The editor's Node is also put at the
    /// front of PATH for the server's child processes.
    pub fn command(&self, root: &Path) -> Option<Command> {
        let exe = self.installed(root)?;
        if let Source::Jdtls = self.source {
            return Some(jdtls_command(&root.join(self.dir), &exe));
        }
        let Source::Npm(packages) = self.source else { return Some(platform::background_command(&exe.to_string_lossy())) };
        let node = node(root)?;
        let modules = root.join(self.dir).join("node_modules");
        let script = packages.iter().find_map(|p| npm_bin(&modules.join(npm_name(p)), self.command))?;
        let mut command = platform::background_command(&node.to_string_lossy());
        command.arg(script);
        put_on_path(&mut command, &node);
        Some(command)
    }

    /// Download and install into `root`, then return the program path. Blocks (network and
    /// processes); call from a background thread. `log` receives steps and installer tool output
    /// line by line while running (possibly from another thread).
    pub fn install(&self, root: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<PathBuf> {
        install_dir(root, self.dir, |tmp| self.install_into(root, tmp, log))?;
        self.installed(root).ok_or_else(|| anyhow!("{} not found after installing", self.command))
    }

    fn install_into(&self, root: &Path, dir: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<()> {
        match self.source {
            Source::GitHub(repo) => {
                log(&format!("Fetching latest release of {repo}"));
                let url = format!("https://api.github.com/repos/{repo}/releases?per_page=10");
                let releases: Value = serde_json::from_slice(&platform::http_get(&url)?).context("invalid GitHub response")?;
                let (name, url) = latest_asset(&releases, std::env::consts::OS, std::env::consts::ARCH)
                    .ok_or_else(|| anyhow!("no release of {repo} for {}-{}", std::env::consts::OS, std::env::consts::ARCH))?;
                log(&format!("Downloading {url}"));
                let lower = name.to_ascii_lowercase();
                if archive(&lower) {
                    download_archive(&url, &name, dir, log)?;
                } else {
                    let bytes = platform::http_get(&url)?;
                    if lower.ends_with(".gz") {
                        log(&format!("Extracting {name}"));
                        self.unpack_gzip_binary(&bytes, dir).with_context(|| format!("cannot extract {name}"))?;
                    } else {
                        std::fs::write(dir.join(format!("{}{}", self.command, std::env::consts::EXE_SUFFIX)), bytes)?;
                    }
                }
                if find_recursive(dir, self.command, 4).is_none() {
                    rename_suffixed(dir, self.command)?;
                }
                ensure!(find_recursive(dir, self.command, 4).is_some(), "{} not found in {name}", self.command);
            }
            Source::Npm(packages) => {
                let node = ensure_node(root, log)?;
                let cli = npm_cli(&node).ok_or_else(|| anyhow!("npm not found next to {}", node.display()))?;
                let mut npm = platform::background_command(&node.to_string_lossy());
                npm.arg(cli).args(NPM_INSTALL).arg(dir).args(*packages);
                put_on_path(&mut npm, &node);
                log(&format!("npm install {}", packages.join(" ")));
                run(npm, "npm", "Node.js", log)?;
            }
            Source::Go(module) => {
                let mut go = platform::background_command("go");
                go.args(["install", module]).env("GOBIN", dir);
                log(&format!("go install {module}"));
                run(go, "go", "Go", log)?;
            }
            Source::Jdtls => {
                log(&format!("Fetching jdtls milestones from {JDTLS_MILESTONES}"));
                let listing = String::from_utf8_lossy(&platform::http_get(JDTLS_MILESTONES)?).into_owned();
                let version = latest_milestone(&listing).ok_or_else(|| anyhow!("no jdtls milestone found"))?;
                let base = format!("{JDTLS_MILESTONES}{version}/");
                let name = String::from_utf8_lossy(&platform::http_get(&format!("{base}latest.txt"))?).trim().to_string();
                ensure!(archive(&name) && !name.contains(['/', '\\']), "unexpected jdtls archive name {name:?}");
                log(&format!("Downloading {base}{name}"));
                download_archive(&format!("{base}{name}"), &name, dir, log)?;
                ensure!(launcher_jar(&dir.join("plugins")).is_some(), "jdtls launcher not found in {name}");
            }
        }
        Ok(())
    }

    /// A standalone gzip stream (e.g. rust-analyzer on macOS) has no tar entries or executable bit.
    fn unpack_gzip_binary(&self, bytes: &[u8], dir: &Path) -> Result<()> {
        let exe = dir.join(format!("{}{}", self.command, std::env::consts::EXE_SUFFIX));
        let mut file = platform::create_executable(&exe)?;
        std::io::copy(&mut flate2::read::GzDecoder::new(bytes), &mut file)?;
        Ok(())
    }
}

/// jdtls milestone release listing: one folder per version, containing `latest.txt` (archive name).
const JDTLS_MILESTONES: &str = "https://download.eclipse.org/jdtls/milestones/";
/// Minimum Java version for jdtls (milestone 1.64: the Eclipse bundle requires `osgi.ee JavaSE 25`;
/// the `bin/jdtls.py` wrapper still says 21, which is stale).
/// ponytail: fixed number; bump it again when jdtls raises its requirement. Upgrade: read
/// `Require-Capability` from the manifest of the `plugins/` jars after download.
const JDTLS_JAVA: u32 = 25;

/// Latest version from the milestone listing (`href='/jdtls/milestones/1.64.0'`).
fn latest_milestone(listing: &str) -> Option<String> {
    let parse = |v: &str| v.split('.').map(|n| n.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    listing
        .split("milestones/")
        .skip(1)
        .filter_map(|rest| {
            let version: &str = &rest[..rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len())];
            let version = version.trim_end_matches('.');
            Some((parse(version).filter(|v| v.len() >= 2)?, version.to_string()))
        })
        .max()
        .map(|(_, v)| v)
}

/// Equinox launcher jar in jdtls's `plugins` folder (`org.eclipse.equinox.launcher_<version>.jar`, not
/// the platform-specific launcher `org.eclipse.equinox.launcher.win32...`).
fn launcher_jar(plugins: &Path) -> Option<PathBuf> {
    std::fs::read_dir(plugins).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("org.eclipse.equinox.launcher_") && n.ends_with(".jar"))
    })
}

/// jdtls configuration folder for `os`/`arch` (`std::env::consts` values).
fn jdtls_config(os: &str, arch: &str) -> &'static str {
    match (os, arch) {
        ("windows", _) => "config_win",
        ("macos", "aarch64") => "config_mac_arm",
        ("macos", _) => "config_mac",
        (_, "aarch64") => "config_linux_arm",
        _ => "config_linux",
    }
}

/// `java -jar` of the jdtls launcher in folder `dir`. `-data` (per project) is added by the caller, see
/// `jdtls_data`.
fn jdtls_command(dir: &Path, launcher: &Path) -> Command {
    let java = jdtls_java().unwrap_or_else(|_| PathBuf::from("java"));
    let mut command = platform::background_command(&java.to_string_lossy());
    command
        .args([
            "-Declipse.application=org.eclipse.jdt.ls.core.id1",
            "-Dosgi.bundles.defaultStartLevel=4",
            "-Declipse.product=org.eclipse.jdt.ls.core.product",
            "-Xmx1G",
            "--add-modules=ALL-SYSTEM",
            "--add-opens",
            "java.base/java.util=ALL-UNNAMED",
            "--add-opens",
            "java.base/java.lang=ALL-UNNAMED",
            "-jar",
        ])
        .arg(launcher)
        .arg("-configuration")
        .arg(dir.join(jdtls_config(std::env::consts::OS, std::env::consts::ARCH)));
    command
}

/// jdtls `-data` folder for project `project`: one per project under the servers folder, its name
/// stable for the same root (FNV-1a of the path, not `DefaultHasher` which can change between Rust versions).
pub fn jdtls_data(servers: &Path, project: &Path) -> PathBuf {
    let hash = project.to_string_lossy().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    let name = project.file_name().map_or("root".into(), |n| n.to_string_lossy().replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_', "_"));
    servers.join("jdtls-data").join(format!("{name}-{hash:016x}"))
}

/// Toolchain program `name` for the `requires` check: `java` from `JAVA_HOME` first, others from PATH.
pub fn toolchain_program(name: &str) -> Option<PathBuf> {
    match name {
        "java" => java_candidates().into_iter().next(),
        _ => platform::find_program(name),
    }
}

/// `java` in `JAVA_HOME/bin`, then on PATH.
fn java_candidates() -> Vec<PathBuf> {
    let home = std::env::var_os("JAVA_HOME").and_then(|h| platform::find_program_in(&[PathBuf::from(h).join("bin")], "java"));
    home.into_iter().chain(platform::find_program("java")).collect()
}

/// `java` for jdtls: the first one (`JAVA_HOME`, then PATH) with at least version `JDTLS_JAVA`,
/// so an old `JAVA_HOME` doesn't hide a new JDK on PATH. `Err` holds a message for the user.
fn jdtls_java() -> std::result::Result<PathBuf, String> {
    let mut found = None;
    for java in java_candidates() {
        let output = platform::background_command(&java.to_string_lossy()).arg("-version").output();
        let version = output.ok().and_then(|o| java_major(&String::from_utf8_lossy(&o.stderr)));
        if version.is_some_and(|v| v >= JDTLS_JAVA) {
            return Ok(java);
        }
        found = found.max(version);
    }
    let found = found.map_or("none".into(), |v| v.to_string());
    Err(format!("jdtls needs Java {JDTLS_JAVA} or newer (found {found}). Set JAVA_HOME or update your JDK."))
}

/// Major version from the output of `java -version` (written to stderr): `"1.8.0_292"` → 8,
/// `"17.0.2"` → 17, `"21"` → 21.
fn java_major(output: &str) -> Option<u32> {
    let mut parts = output.split('"').nth(1)?.split(['.', '_', '-', '+']);
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 { parts.next()?.parse().ok() } else { Some(first) }
}

/// `npm install` arguments before the target folder. `--ignore-scripts`: package install scripts
/// (e.g. intelephense's `protobufjs` postinstall) are not needed by servers and run
/// third-party code; VS Code never runs them either.
const NPM_INSTALL: &[&str] = &["install", "--no-fund", "--no-audit", "--ignore-scripts", "--prefix"];

/// The editor's Node.js folder: next to the exe (bundled with the release, see `release.sh`) or
/// under the servers folder (downloaded, for builds that are just the exe).
const NODE_DIR: &str = "node";
/// Two npm servers installed at the same time must not download Node.js twice into the same
/// temporary folder.
static NODE_LOCK: Mutex<()> = Mutex::new(());

/// The editor's `node`: the one bundled next to the exe (`Contents/Resources` in the macOS bundle), then the
/// one downloaded to `root` (the servers folder). Windows: `node/node-vX-win-x64/node.exe`; macOS/Linux:
/// `node/node-vX-.../bin/node`. Also used to run the project's Prettier.
pub fn node(root: &Path) -> Option<PathBuf> {
    let bundled = platform::resources_dir();
    bundled.iter().map(PathBuf::as_path).chain([root]).find_map(|dir| find_recursive(&dir.join(NODE_DIR), "node", 2))
}

/// The editor's `node`; downloaded to `root` first if the release doesn't bundle it.
fn ensure_node(root: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<PathBuf> {
    let _lock = NODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match node(root) {
        Some(node) => Ok(node),
        None => install_node(root, log),
    }
}

/// Download the latest Node.js LTS from nodejs.org into `dir/node` (replacing old contents) and
/// return the `node` path. Also used by `release.sh` (via xtask) to bundle it.
pub fn install_node(dir: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<PathBuf> {
    log("Fetching Node.js release index");
    let index: Value =
        serde_json::from_slice(&platform::http_get("https://nodejs.org/dist/index.json")?).context("invalid Node.js release index")?;
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let (name, url) = node_asset(&index, os, arch).ok_or_else(|| anyhow!("no Node.js release for {os}-{arch}"))?;
    log(&format!("Downloading Node.js {url}"));
    install_dir(dir, NODE_DIR, |tmp| download_archive(&url, &name, tmp, log))?;
    find_recursive(&dir.join(NODE_DIR), "node", 2).ok_or_else(|| anyhow!("node not found in {name}"))
}

/// Archive (name, url) of the latest Node.js LTS for `os`/`arch` (`std::env::consts` values) from
/// `https://nodejs.org/dist/index.json` (newest first; `lts` holds the release name or `false`).
fn node_asset(index: &Value, os: &str, arch: &str) -> Option<(String, String)> {
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let (platform, file, ext) = match os {
        "windows" => ("win", format!("win-{arch}-zip"), "zip"),
        "macos" => ("darwin", format!("osx-{arch}-tar"), "tar.gz"),
        "linux" => ("linux", format!("linux-{arch}"), "tar.xz"),
        _ => return None,
    };
    let release = index.as_array()?.iter().find(|r| {
        r["lts"].is_string() && r["files"].as_array().is_some_and(|files| files.iter().any(|f| f == file.as_str()))
    })?;
    let version = release["version"].as_str()?;
    let name = format!("node-{version}-{platform}-{arch}.{ext}");
    let url = format!("https://nodejs.org/dist/{version}/{name}");
    Some((name, url))
}

/// The `npm-cli.js` shipped in the Node.js distribution where `node` lives.
fn npm_cli(node: &Path) -> Option<PathBuf> {
    let bin = node.parent()?;
    [bin.join("node_modules"), bin.parent()?.join("lib").join("node_modules")]
        .into_iter()
        .map(|modules| modules.join("npm").join("bin").join("npm-cli.js"))
        .find(|cli| cli.is_file())
}

/// Package name without version: `typescript@6` → `typescript`, `@scope/x@1` → `@scope/x`.
fn npm_name(spec: &str) -> &str {
    match spec[1..].find('@') {
        Some(i) => &spec[..i + 1],
        None => spec,
    }
}

/// Script of program `command` from the `bin` field of package.json in package folder `dir` (a string for
/// one program named like the package, or a map of name → path).
fn npm_bin(dir: &Path, command: &str) -> Option<PathBuf> {
    let manifest: Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    let bin = match &manifest["bin"] {
        Value::String(path) if manifest["name"].as_str().is_some_and(|n| n.rsplit('/').next() == Some(command)) => path.as_str(),
        bin => bin[command].as_str()?,
    };
    Some(dir.join(bin)).filter(|p| p.is_file())
}

/// Put folder `node` at the front of `command`'s PATH.
fn put_on_path(command: &mut Command, node: &Path) {
    let Some(dir) = node.parent() else { return };
    let rest = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    if let Ok(path) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest)) {
        command.env("PATH", path);
    }
}

/// Fill `root/dir` via `fill` in a temporary folder then rename it, so an installation that fails
/// midway doesn't leave half-finished contents.
fn install_dir(root: &Path, dir: &str, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dest = root.join(dir);
    let tmp = root.join(format!("{dir}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    if let Err(e) = fill(&tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&tmp, &dest).with_context(|| format!("cannot move {dir} to {}", dest.display()))
}

/// Download archive `name` from `url` and extract it to `dir`.
fn download_archive(url: &str, name: &str, dir: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<()> {
    let file = dir.join(name);
    std::fs::write(&file, platform::http_get(url)?)?;
    log(&format!("Extracting {name}"));
    platform::extract(&file, dir)?;
    std::fs::remove_file(&file)?;
    Ok(())
}

/// Run an installer tool; its stdout and stderr are forwarded to `log` line by line while
/// running. The error message says what must be installed if the tool is missing.
fn run(mut command: Command, tool: &str, needs: &str, log: &(dyn Fn(&str) + Sync)) -> Result<()> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("{tool} not found; install {needs} first"),
        other => other?,
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let forward = |line: &String| if !line.trim().is_empty() { log(line) };
    // stdout is read by another thread so one pipe doesn't fill up while the other is awaited.
    let errors: Vec<String> = std::thread::scope(|s| {
        s.spawn(|| stdout.into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)).for_each(|l| forward(&l)));
        stderr.into_iter().flat_map(|e| BufReader::new(e).lines().map_while(Result::ok)).inspect(forward).collect()
    });
    if !child.wait()?.success() {
        let tail: Vec<&str> = errors.iter().rev().map(String::as_str).filter(|l| !l.trim().is_empty()).take(3).collect();
        bail!("{tool} failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" | "));
    }
    Ok(())
}

/// Program `command` in `dir` or its subfolders (up to depth `depth`).
fn find_recursive(dir: &Path, command: &str, depth: usize) -> Option<PathBuf> {
    if let Some(found) = platform::find_program_in(&[dir.to_path_buf()], command) {
        return Some(found);
    }
    if depth == 0 {
        return None;
    }
    std::fs::read_dir(dir).ok()?.flatten().filter(|e| e.path().is_dir()).find_map(|e| find_recursive(&e.path(), command, depth - 1))
}

/// Binaries whose name carries a platform suffix (`lemminx-win32.exe`) are renamed to the
/// program name so `find_program_in` finds them.
fn rename_suffixed(dir: &Path, command: &str) -> Result<()> {
    let prefix = format!("{command}-");
    let found = std::fs::read_dir(dir)?.flatten().map(|e| e.path()).find(|p| {
        p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with(&prefix))
    });
    if let Some(found) = found {
        std::fs::rename(found, dir.join(format!("{command}{}", std::env::consts::EXE_SUFFIX)))?;
    }
    Ok(())
}

fn archive(name: &str) -> bool {
    [".zip", ".tar.gz", ".tgz", ".tar.xz"].iter().any(|ext| name.ends_with(ext))
}

const OS_TOKENS: &[(&str, &[&str])] =
    &[("windows", &["windows", "win", "win32", "win64"]), ("macos", &["macos", "darwin", "apple", "osx", "mac"]), ("linux", &["linux"])];
const ARCH_TOKENS: &[(&str, &[&str])] = &[("x86_64", &["x86_64", "x64", "amd64", "win64"]), ("aarch64", &["aarch64", "aarch_64", "arm64"])];
/// Other architectures that appear in asset names; assets with these tokens are skipped.
const OTHER_ARCH: &[&str] = &["x86", "i686", "i386", "386", "ia32", "arm", "armv7", "armhf", "riscv64", "ppc64le", "s390x", "loongarch64"];

/// Asset (name, url) from the latest stable release that has an asset for `os`/`arch`.
fn latest_asset(releases: &Value, os: &str, arch: &str) -> Option<(String, String)> {
    releases.as_array()?.iter().filter(|r| r["prerelease"] != true && r["draft"] != true).find_map(|r| {
        let assets = r["assets"].as_array()?;
        let name = pick_asset(assets.iter().filter_map(|a| a["name"].as_str()), os, arch)?;
        let asset = assets.iter().find(|a| a["name"] == name)?;
        Some((name.to_string(), asset["browser_download_url"].as_str()?.to_string()))
    })
}

/// Asset name matching `os`/`arch` (`std::env::consts` values). Names are split on `-`
/// and `.`; the asset must mention this OS (or be a `.exe` on Windows) and not mention another
/// architecture. Assets without an architecture count as x86_64 (run via emulation on ARM).
/// Prefer explicit architecture matches, then archives over standalone gzip, then the shortest
/// name (the main build, not variants like `taplo-full` or `clangd_indexing_tools`).
fn pick_asset<'a>(names: impl Iterator<Item = &'a str>, os: &str, arch: &str) -> Option<&'a str> {
    let os_tokens = OS_TOKENS.iter().find(|(o, _)| *o == os).map_or(&[][..], |(_, t)| t);
    let arch_tokens = ARCH_TOKENS.iter().find(|(a, _)| *a == arch).map_or(&[][..], |(_, t)| t);
    names
        .filter_map(|name| {
            let lower = name.to_ascii_lowercase();
            let raw_exe = os == "windows" && lower.ends_with(".exe");
            let is_archive = archive(&lower);
            let gzip_binary = !is_archive && lower.ends_with(".gz");
            if !is_archive && !gzip_binary && !raw_exe {
                return None;
            }
            let tokens: Vec<&str> = lower.split(['-', '.']).collect();
            if !raw_exe && !tokens.iter().any(|t| os_tokens.contains(t)) {
                return None;
            }
            let mentions_other = tokens.iter().any(|t| {
                !arch_tokens.contains(t) && (OTHER_ARCH.contains(t) || ARCH_TOKENS.iter().any(|(_, list)| list.contains(t)))
            });
            if mentions_other {
                return None;
            }
            let explicit = tokens.iter().any(|t| arch_tokens.contains(t));
            Some((!explicit, gzip_binary, name.len(), name))
        })
        .min()
        .map(|(.., name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_asset_for_platform() {
        let pick = |names: &[&'static str], os, arch| pick_asset(names.iter().copied(), os, arch);
        let ra = [
            "rust-analyzer-aarch64-apple-darwin.gz",
            "rust-analyzer-aarch64-apple-darwin.gz.sha256",
            "rust-analyzer-darwin-arm64.vsix",
            "rust-analyzer-aarch64-pc-windows-msvc.zip",
            "rust-analyzer-i686-pc-windows-msvc.zip",
            "rust-analyzer-win32-x64.vsix",
            "rust-analyzer-x86_64-apple-darwin.gz",
            "rust-analyzer-x86_64-pc-windows-msvc.gz",
            "rust-analyzer-x86_64-pc-windows-msvc.zip",
        ];
        assert_eq!(pick(&ra, "windows", "x86_64"), Some("rust-analyzer-x86_64-pc-windows-msvc.zip"));
        assert_eq!(pick(&ra, "windows", "aarch64"), Some("rust-analyzer-aarch64-pc-windows-msvc.zip"));
        assert_eq!(pick(&ra, "macos", "aarch64"), Some("rust-analyzer-aarch64-apple-darwin.gz"));
        assert_eq!(pick(&ra, "macos", "x86_64"), Some("rust-analyzer-x86_64-apple-darwin.gz"));
        let clangd = ["clangd-debug-symbols-windows-23.1.0.7z", "clangd_indexing_tools-windows-23.1.0.zip", "clangd-windows-23.1.0.zip"];
        assert_eq!(pick(&clangd, "windows", "aarch64"), Some("clangd-windows-23.1.0.zip"), "no architecture counts as x64");
        let lua = ["lua-language-server-3.19.2-darwin-arm64.tar.gz", "lua-language-server-3.19.2-win32-ia32.zip", "lua-language-server-3.19.2-win32-x64.zip"];
        assert_eq!(pick(&lua, "windows", "x86_64"), Some("lua-language-server-3.19.2-win32-x64.zip"));
        assert_eq!(pick(&lua, "macos", "aarch64"), Some("lua-language-server-3.19.2-darwin-arm64.tar.gz"));
        let zls = ["zls-x86-windows.zip", "zls-x86_64-windows.zip.minisig", "zls-x86_64-windows.zip"];
        assert_eq!(pick(&zls, "windows", "x86_64"), Some("zls-x86_64-windows.zip"));
        let marksman = ["marksman-linux-x64", "marksman-macos", "marksman.exe"];
        assert_eq!(pick(&marksman, "windows", "x86_64"), Some("marksman.exe"));
        assert_eq!(pick(&marksman, "linux", "x86_64"), None, "raw binaries are .exe only");
        assert_eq!(pick(&["taplo-full-windows-x86_64.zip", "taplo-windows-x86_64.zip"], "windows", "x86_64"), Some("taplo-windows-x86_64.zip"));
        let ruff = ["ruff-aarch64-pc-windows-msvc.zip", "ruff-i686-pc-windows-msvc.zip", "ruff-x86_64-pc-windows-msvc.zip", "ruff-x86_64-unknown-linux-gnu.tar.gz", "ruff-x86_64-unknown-linux-musl.tar.gz", "ruff-installer.ps1", "source.tar.gz"];
        assert_eq!(pick(&ruff, "windows", "x86_64"), Some("ruff-x86_64-pc-windows-msvc.zip"));
        assert_eq!(pick(&ruff, "linux", "x86_64"), Some("ruff-x86_64-unknown-linux-gnu.tar.gz"));
        let lemminx = ["lemminx-linux-aarch_64.zip", "lemminx-linux-x86_64.zip", "lemminx-osx-aarch_64.zip", "lemminx-win32.sha256", "lemminx-win32.zip"];
        assert_eq!(pick(&lemminx, "windows", "x86_64"), Some("lemminx-win32.zip"));
        assert_eq!(pick(&lemminx, "linux", "x86_64"), Some("lemminx-linux-x86_64.zip"));
        assert_eq!(pick(&lemminx, "linux", "aarch64"), Some("lemminx-linux-aarch_64.zip"));
        assert_eq!(pick(&lemminx, "macos", "aarch64"), Some("lemminx-osx-aarch_64.zip"));
    }

    #[test]
    fn installs_gzip_binary_and_preserves_previous_install_on_error() {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!("lsp-gzip-{}", std::process::id()));
        let package = package("rust-analyzer").unwrap();
        let install = |bytes: &[u8]| install_dir(&root, package.dir, |dir| package.unpack_gzip_binary(bytes, dir));
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(b"server").unwrap();
        let bytes = gzip.finish().unwrap();
        install(&bytes).unwrap();
        assert!(install(&bytes[..bytes.len() - 1]).is_err(), "truncated stream");
        assert_eq!(std::fs::read(package.installed(&root).unwrap()).unwrap(), b"server");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn jdtls_layout_and_java_version() {
        let listing = "<a href='/jdtls/milestones/1.9.0'>1.9.0</a><a href='/jdtls/milestones/1.64.0'>1.64.0</a><a href='/jdtls/milestones/'>up</a>";
        assert_eq!(latest_milestone(listing).as_deref(), Some("1.64.0"), "numeric order, not text");
        let plugins = std::env::temp_dir().join(format!("jdtls-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("org.eclipse.equinox.launcher.win32.win32.x86_64_1.3.200.jar"), "").unwrap();
        assert_eq!(launcher_jar(&plugins), None, "the platform-specific launcher is not the main jar");
        std::fs::write(plugins.join("org.eclipse.equinox.launcher_1.8.0.v2026.jar"), "").unwrap();
        assert_eq!(launcher_jar(&plugins), Some(plugins.join("org.eclipse.equinox.launcher_1.8.0.v2026.jar")));
        std::fs::remove_dir_all(&plugins).unwrap();
        assert_eq!(jdtls_config("windows", "x86_64"), "config_win");
        assert_eq!(jdtls_config("macos", "aarch64"), "config_mac_arm");
        assert_eq!(jdtls_config("linux", "x86_64"), "config_linux");
        assert_eq!(java_major("java version \"1.8.0_292\"\nJava(TM) SE Runtime"), Some(8));
        assert_eq!(java_major("openjdk version \"17.0.2\" 2022-01-18\nOpenJDK Runtime"), Some(17));
        assert_eq!(java_major("openjdk version \"21\" 2023-09-19"), Some(21));
        assert_eq!(java_major("Error: could not find java.dll"), None);
        let servers = Path::new("/servers");
        let a = jdtls_data(servers, Path::new("/code/my app"));
        assert_eq!(a, jdtls_data(servers, Path::new("/code/my app")), "stable for the same root");
        assert_ne!(a, jdtls_data(servers, Path::new("/other/my app")), "different root, different folder");
        assert!(a.starts_with(servers.join("jdtls-data")) && a.file_name().unwrap().to_string_lossy().starts_with("my_app-"));
    }

    #[test]
    fn renames_binary_with_platform_suffix() {
        let dir = std::env::temp_dir().join(format!("rename-suffixed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("lemminx-win32{}", std::env::consts::EXE_SUFFIX)), "").unwrap();
        rename_suffixed(&dir, "lemminx").unwrap();
        assert!(platform::find_program_in(std::slice::from_ref(&dir), "lemminx").is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn skips_prereleases() {
        let asset = |name: &str| json!({"name": name, "browser_download_url": format!("https://x/{name}")});
        let releases = json!([
            {"prerelease": true, "assets": [asset("clangd-windows-snapshot.zip")]},
            {"prerelease": false, "assets": [asset("clangd-mac-23.zip")]},
            {"prerelease": false, "assets": [asset("clangd-windows-22.zip"), asset("clangd-linux-22.zip")]},
        ]);
        let (name, url) = latest_asset(&releases, "windows", "x86_64").unwrap();
        assert_eq!((name.as_str(), url.as_str()), ("clangd-windows-22.zip", "https://x/clangd-windows-22.zip"));
    }

    #[test]
    fn packages_are_unique() {
        for (i, (command, ..)) in PACKAGES.iter().enumerate() {
            assert!(!PACKAGES[..i].iter().any(|(c, ..)| c == command), "{command} duplicated");
        }
        assert_eq!(package("rust-analyzer").unwrap().dir, "rust-analyzer");
        assert!(package("C:/tools/rust-analyzer.exe").is_none(), "the user's custom program is not downloaded");
    }

    #[test]
    fn installed_finds_program_in_subfolder() {
        let root = std::env::temp_dir().join(format!("lsp-install-{}", std::process::id()));
        let bin = root.join("lua-language-server").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let lua = package("lua-language-server").unwrap();
        assert_eq!(lua.installed(&root), None);
        let exe = bin.join(format!("lua-language-server{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, "").unwrap();
        // The extension may differ in case (`.EXE` from PATHEXT); what matters is the same file.
        assert!(lua.installed(&root).is_some_and(|p| p.is_file() && p.parent() == Some(bin.as_path())));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn picks_node_lts_archive() {
        let index = json!([
            {"version": "v27.0.0", "lts": false, "files": ["win-x64-zip", "osx-arm64-tar", "linux-x64"]},
            {"version": "v26.14.0", "lts": "Lithium", "files": ["win-arm64-zip", "osx-arm64-tar", "linux-x64"]},
            {"version": "v24.22.3", "lts": "Krypton", "files": ["win-x64-zip", "osx-x64-tar"]},
        ]);
        let pick = |os, arch| node_asset(&index, os, arch);
        assert_eq!(
            pick("windows", "x86_64"),
            Some(("node-v24.22.3-win-x64.zip".into(), "https://nodejs.org/dist/v24.22.3/node-v24.22.3-win-x64.zip".into())),
            "non-LTS skipped; LTS without an archive for this platform too"
        );
        assert_eq!(pick("macos", "aarch64").unwrap().0, "node-v26.14.0-darwin-arm64.tar.gz");
        assert_eq!(pick("linux", "x86_64").unwrap().0, "node-v26.14.0-linux-x64.tar.xz");
        assert_eq!(pick("linux", "riscv64"), None);
    }

    #[test]
    fn run_streams_output_and_reports_failure() {
        let lines = Mutex::new(Vec::new());
        let log = |l: &str| lines.lock().unwrap().push(l.to_string());
        let mut ok = Command::new("rustc");
        ok.arg("--version");
        run(ok, "rustc", "Rust", &log).unwrap();
        assert!(lines.lock().unwrap().iter().any(|l| l.starts_with("rustc ")), "stdout forwarded to log");
        let mut bad = Command::new("rustc");
        bad.arg("--no-such-flag");
        let e = run(bad, "rustc", "Rust", &log).unwrap_err().to_string();
        assert!(e.starts_with("rustc failed:") && e.contains("no-such-flag"), "{e}");
        assert!(lines.lock().unwrap().iter().any(|l| l.contains("no-such-flag")), "stderr forwarded too");
    }

    #[test]
    fn npm_skips_install_scripts() {
        assert!(NPM_INSTALL.contains(&"--ignore-scripts"), "package postinstall needs `node` on PATH and isn't needed by servers");
        assert_eq!(NPM_INSTALL.last(), Some(&"--prefix"), "target folder follows");
    }

    #[test]
    fn npm_server_needs_editor_node() {
        let root = std::env::temp_dir().join(format!("lsp-install-npm-{}", std::process::id()));
        let bin = root.join("intelephense").join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(if cfg!(windows) { "intelephense.cmd" } else { "intelephense" }), "").unwrap();
        let intelephense = package("intelephense").unwrap();
        assert_eq!(intelephense.installed(&root), None, "installed by the user's npm: reinstall with the editor's node");
        // Windows archive layout (node.exe + node_modules/npm) and Unix (bin/node + lib/node_modules/npm).
        let (exe_dir, modules) = if cfg!(windows) { ("node-v1-win-x64", "node_modules") } else { ("node-v1-linux-x64/bin", "lib/node_modules") };
        let exe_dir = root.join("node").join(exe_dir);
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join(format!("node{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, "").unwrap();
        assert!(intelephense.installed(&root).is_some());
        let found = node(&root).unwrap();
        assert_eq!(found.parent(), Some(exe_dir.as_path()));
        let top = if cfg!(windows) { exe_dir.clone() } else { exe_dir.parent().unwrap().to_path_buf() };
        let cli = top.join(modules).join("npm").join("bin");
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::write(cli.join("npm-cli.js"), "").unwrap();
        assert_eq!(npm_cli(&found), Some(cli.join("npm-cli.js")));
        let package = root.join("intelephense").join("node_modules").join("intelephense");
        std::fs::create_dir_all(package.join("lib")).unwrap();
        std::fs::write(package.join("lib").join("intelephense.js"), "").unwrap();
        std::fs::write(package.join("package.json"), r#"{"name":"intelephense","bin":{"intelephense":"./lib/intelephense.js"}}"#).unwrap();
        let command = intelephense.command(&root).unwrap();
        assert_eq!(Path::new(command.get_program()), found.as_path(), "run by the editor's node, not a shim");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [package.join("./lib/intelephense.js").as_os_str()]);
        let path = command.get_envs().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).and_then(|(_, v)| v).unwrap();
        assert_eq!(std::env::split_paths(path).next(), Some(exe_dir.clone()), "editor's node at the front of PATH");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unwraps_flutter_dart_wrapper() {
        let root = std::env::temp_dir().join(format!("lsp-install-dart-{}", std::process::id()));
        let bin = root.join("flutter").join("bin");
        let sdk_bin = bin.join("cache").join("dart-sdk").join("bin");
        std::fs::create_dir_all(&sdk_bin).unwrap();
        let (wrapper, real) = if cfg!(windows) { ("dart.bat", "dart.exe") } else { ("dart", "dart") };
        std::fs::write(bin.join(wrapper), "").unwrap();
        assert_eq!(unwrap_sdk_program(&bin.join(wrapper)), None, "cache not downloaded yet: wrapper stays in use");
        std::fs::write(sdk_bin.join(real), "").unwrap();
        // The extension from PATHEXT may differ in case (`dart.EXE`); what matters is the same file.
        let found = unwrap_sdk_program(&bin.join(wrapper)).unwrap();
        assert!(found.parent() == Some(sdk_bin.as_path()) && found.to_string_lossy().eq_ignore_ascii_case(&sdk_bin.join(real).to_string_lossy()));
        assert_eq!(unwrap_sdk_program(&bin.join("flutter.bat")), None, "dart only");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Real Node.js + npm server from the network (~30 MB): `cargo test -p lsp -- --ignored`.
    #[test]
    #[ignore]
    fn installs_npm_server_with_own_node() {
        let root = std::env::temp_dir().join(format!("lsp-install-node-{}", std::process::id()));
        let exe = package("intelephense").unwrap().install(&root, &|_| {}).unwrap();
        assert!(exe.is_file() && node(&root).is_some_and(|n| n.starts_with(&root)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Real jdtls (~50 MB, needs Java 25+): `cargo test -p lsp -- --ignored`.
    #[test]
    #[ignore]
    fn installs_jdtls() {
        let root = std::env::temp_dir().join(format!("lsp-install-jdtls-{}", std::process::id()));
        let jdtls = package("jdtls").unwrap();
        let jar = jdtls.install(&root, &|_| {}).unwrap();
        assert!(jar.is_file());
        jdtls.check().unwrap();
        let command = jdtls.command(&root).unwrap();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.iter().any(|a| a.ends_with(jdtls_config(std::env::consts::OS, std::env::consts::ARCH))), "{args:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Real installation from the network: `cargo test -p lsp -- --ignored`.
    #[test]
    #[ignore]
    fn installs_rust_analyzer() {
        let root = std::env::temp_dir().join(format!("lsp-install-ra-{}", std::process::id()));
        let ra = package("rust-analyzer").unwrap();
        ra.install(&root, &|line| println!("{line}")).unwrap();
        let output = ra.command(&root).unwrap().arg("--version").output().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.starts_with(b"rust-analyzer "), "{output:?}");
    }

    /// Real installation from the network: `cargo test -p lsp -- --ignored`.
    #[test]
    #[ignore]
    fn installs_from_github() {
        let root = std::env::temp_dir().join(format!("lsp-install-net-{}", std::process::id()));
        let exe = package("marksman").unwrap().install(&root, &|_| {}).unwrap();
        assert!(exe.is_file());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
