//! Editor extensions (API v1): a folder containing `extension.json`, optionally with a WASM module.
//!
//! Static contributions (themes, language servers) are read straight from the manifest. Commands are run
//! by [`Runtime`] in a WASM sandbox without WASI: the module only receives a JSON context and
//! returns a JSON list of [`Action`]s, with no file, network, or process access.

mod runtime;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;

pub use runtime::{Action, Context, Cursor, MAX_CONTEXT_TEXT, Runtime};

/// Extension API version supported by this host.
pub const API_VERSION: u32 = 1;
/// Manifest file name inside the extension folder.
pub const MANIFEST_FILE: &str = "extension.json";

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub api: u32,
    /// `.wasm` or `.wat` module, relative to the extension folder. Required if there are commands.
    #[serde(default)]
    pub main: Option<String>,
    #[serde(default)]
    pub contributes: Contributes,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Contributes {
    pub commands: Vec<CommandContribution>,
    /// Path of a VS Code-format theme file, relative to the extension folder.
    pub themes: Vec<String>,
    pub language_servers: BTreeMap<String, LanguageServerContribution>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CommandContribution {
    pub command: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LanguageServerContribution {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// File extensions (without the dot).
    pub extensions: Vec<String>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = settings::parse_jsonc(text).context("Invalid extension.json")?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<()> {
        let id_ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c);
        if self.id.is_empty() || !self.id.chars().all(id_ok) {
            bail!("Invalid extension id `{}`: only lowercase letters, digits, '-', '_', and '.' are allowed", self.id);
        }
        if self.name.trim().is_empty() {
            bail!("Extension `{}`: `name` must not be empty", self.id);
        }
        if self.version.trim().is_empty() {
            bail!("Extension `{}`: `version` must not be empty", self.id);
        }
        if self.api != API_VERSION {
            bail!("Extension `{}`: api {} is not supported (supported: {API_VERSION})", self.id, self.api);
        }
        if let Some(main) = &self.main {
            check_relative(main)?;
            if !(main.ends_with(".wasm") || main.ends_with(".wat")) {
                bail!("Extension `{}`: `main` must be a .wasm or .wat file, not `{main}`", self.id);
            }
        }
        let c = &self.contributes;
        if !c.commands.is_empty() && self.main.is_none() {
            bail!("Extension `{}` contributes commands but has no `main`", self.id);
        }
        for (i, cmd) in c.commands.iter().enumerate() {
            if cmd.command.trim().is_empty() || cmd.title.trim().is_empty() {
                bail!("Extension `{}`: command #{} requires `command` and `title`", self.id, i + 1);
            }
            if c.commands[..i].iter().any(|other| other.command == cmd.command) {
                bail!("Extension `{}`: command `{}` is registered twice", self.id, cmd.command);
            }
        }
        for theme in &c.themes {
            check_relative(theme)?;
        }
        for (name, server) in &c.language_servers {
            if server.command.trim().is_empty() || server.extensions.is_empty() {
                bail!("Extension `{}`: language server `{name}` requires `command` and `extensions`", self.id);
            }
        }
        Ok(())
    }
}

/// Reject absolute paths and paths that climb out of the folder (`..`).
fn check_relative(path: &str) -> Result<()> {
    let ok = !path.is_empty()
        && Path::new(path).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !ok {
        bail!("Path `{path}` must be relative and inside the extension folder");
    }
    Ok(())
}

/// An extension loaded from disk.
#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    /// Extension folder.
    pub dir: PathBuf,
    pub manifest: Manifest,
}

impl Extension {
    /// Load `dir/extension.json`.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        let manifest = Manifest::parse(&text).with_context(|| format!("In {}", path.display()))?;
        Ok(Self { dir: dir.to_path_buf(), manifest })
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// Absolute path for `rel` inside the extension folder. Rejected if it leaves the folder, including
    /// via symlinks. The file must already exist.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf> {
        check_relative(rel)?;
        let path = self.dir.join(rel);
        let real = path.canonicalize().with_context(|| format!("File {} not found", path.display()))?;
        let root = self.dir.canonicalize()?;
        if !real.starts_with(&root) {
            bail!("Path `{rel}` is outside the folder of extension `{}`", self.id());
        }
        Ok(real)
    }

    /// Contributed themes, one result per `contributes.themes` entry.
    pub fn themes(&self) -> Vec<Result<theme::Theme>> {
        let load = |rel: &String| theme::Theme::load(&self.resolve(rel)?);
        self.manifest.contributes.themes.iter().map(load).collect()
    }

    /// Contributed language servers, for `Settings::extension_lsp_servers` (checked after
    /// the user's `lsp.servers` entries, so user settings still win).
    pub fn language_servers(&self) -> BTreeMap<String, settings::LanguageServer> {
        let servers = &self.manifest.contributes.language_servers;
        let to_setting = |s: &LanguageServerContribution| settings::LanguageServer {
            command: Some(s.command.clone()),
            args: Some(s.args.clone()),
            extensions: Some(s.extensions.clone()),
            ..Default::default()
        };
        servers.iter().map(|(name, s)| (name.clone(), to_setting(s))).collect()
    }
}

/// Result of scanning the extensions folder.
#[derive(Debug, Default)]
pub struct Discovery {
    /// Sorted by folder name.
    pub extensions: Vec<Extension>,
    /// Folders that failed to load with their reasons (to show to the user).
    pub errors: Vec<(PathBuf, anyhow::Error)>,
}

/// Load every subfolder of `dir` containing `extension.json`. A missing folder means
/// no extensions yet. Ids already used by an earlier extension are rejected.
pub fn discover(dir: &Path) -> Discovery {
    let mut found = Discovery::default();
    let Ok(entries) = std::fs::read_dir(dir) else { return found };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join(MANIFEST_FILE).is_file()).collect();
    dirs.sort();
    for path in dirs {
        let loaded = Extension::load(&path).and_then(|ext| {
            match found.extensions.iter().find(|e| e.id() == ext.id()) {
                Some(other) => Err(anyhow!("Id `{}` is already used by {}", ext.id(), other.dir.display())),
                None => Ok(ext),
            }
        });
        match loaded {
            Ok(ext) => found.extensions.push(ext),
            Err(err) => found.errors.push((path, err)),
        }
    }
    found
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Example folder at the repo root.
    pub fn hello_ext() -> Extension {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/examples/hello-ext");
        Extension::load(&dir).unwrap()
    }

    /// A clean temporary folder.
    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("extension-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(extra: &str) -> String {
        format!(r#"{{ "id": "a.b", "name": "A", "version": "1.0.0", "api": 1 {extra} }}"#)
    }

    #[test]
    fn valid_manifest() {
        let m = Manifest::parse(&manifest(
            r#", // comments allowed
            "main": "x.wat",
            "contributes": {
                "commands": [{ "command": "a.run", "title": "Run" }],
                "themes": ["themes/t.json"],
                "languageServers": { "zig": { "command": "zls", "extensions": ["zig"] } }
            }"#,
        ))
        .unwrap();
        assert_eq!(m.contributes.commands[0].command, "a.run");
        assert_eq!(m.contributes.language_servers["zig"].args, Vec::<String>::new());
        assert!(Manifest::parse(&manifest("")).unwrap().contributes.commands.is_empty());
    }

    #[test]
    fn invalid_manifests_are_rejected() {
        let err = |text: String| Manifest::parse(&text).unwrap_err().to_string();
        assert!(err(manifest("").replace("\"api\": 1", "\"api\": 2")).contains("api 2 is not supported"));
        assert!(err(manifest("").replace("a.b", "A B")).contains("Invalid extension id"));
        assert!(err(manifest(r#", "main": "x.js""#)).contains(".wasm or .wat"));
        assert!(err(manifest(r#", "contributes": { "commands": [{ "command": "x", "title": "X" }] }"#)).contains("`main`"));
        let dup = r#", "main": "m.wat", "contributes": { "commands": [
            { "command": "x", "title": "X" }, { "command": "x", "title": "Y" }] }"#;
        assert!(err(manifest(dup)).contains("registered twice"));
        let server = r#", "contributes": { "languageServers": { "s": { "command": "", "extensions": ["a"] } } }"#;
        assert!(err(manifest(server)).contains("language server `s`"));
        assert!(Manifest::parse(r#"{ "id": "a" }"#).is_err());
    }

    #[test]
    fn path_traversal_is_rejected() {
        for bad in ["../x.json", "a/../../x.json", "/etc/passwd", ""] {
            assert!(check_relative(bad).is_err(), "{bad}");
        }
        let err = Manifest::parse(&manifest(r#", "contributes": { "themes": ["../outside.json"] }"#)).unwrap_err();
        assert!(err.to_string().contains("inside the extension folder"));
        assert!(Manifest::parse(&manifest(r#", "main": "../m.wasm""#)).is_err());

        let ext = hello_ext();
        assert!(ext.resolve("../../Cargo.toml").is_err());
        assert!(ext.resolve("extension.json").is_ok());
    }

    #[test]
    fn hello_ext_static_contributions() {
        let ext = hello_ext();
        assert_eq!(ext.id(), "hello-ext");
        let themes = ext.themes();
        assert_eq!(themes.len(), 1);
        let theme = themes.into_iter().next().unwrap().unwrap();
        assert_eq!(theme.name, "Hello Dusk");
        assert_ne!(theme.color("editor.background"), theme::Theme::default_dark().color("editor.background"));
        let servers = ext.language_servers();
        assert_eq!(servers["hello-ls"].command.as_deref(), Some("hello-language-server"));
        assert_eq!(servers["hello-ls"].extensions, Some(vec!["hello".to_string()]));
    }

    #[test]
    fn discover_collects_extensions_and_errors() {
        let dir = temp_dir("discover");
        let write = |name: &str, text: &str| {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join(MANIFEST_FILE), text).unwrap();
        };
        write("1-ok", &manifest(""));
        write("2-dup", &manifest(""));
        write("3-broken", "{");
        std::fs::create_dir_all(dir.join("4-not-an-extension")).unwrap();
        let found = discover(&dir);
        assert_eq!(found.extensions.len(), 1);
        assert_eq!(found.errors.len(), 2);
        assert!(format!("{:#}", found.errors[0].1).contains("already used"));
        assert!(discover(&dir.join("missing")).extensions.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
