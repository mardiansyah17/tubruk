//! Editor-provided values for built-in servers, as their VS Code extensions do: `initialize`
//! options, the `workspace/configuration` tree, and initial notifications. The user's values always
//! win; the editor only fills in what is empty.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `initializationOptions` for server `name`. `package` = package folder downloaded by the editor
/// (`None` if the program comes from the user's PATH); `settings` = user settings tree; `servers` = folder
/// of servers downloaded by the editor.
pub(super) fn initialization_options(name: &str, user: Value, package: Option<&Path>, settings: &Value, root: &Path, servers: &Path) -> Value {
    let mut options = user;
    if name == "typescript" {
        // Like the VS Code default: the editor's bundled TypeScript, not the project's `node_modules`;
        // `typescript.tsdk` = "Use Workspace Version" (`lib` folder, relative to the project root).
        let tsdk = settings.pointer("/typescript/tsdk").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|p| root.join(p));
        let bundled = package.map(|p| p.join("node_modules").join("typescript").join("lib").join("tsserver.js"));
        if let Some(path) = tsdk.or(bundled) {
            set_default(&mut options, &["tsserver", "path"], json!(path));
        }
    }
    if name == "typescript" {
        add_vue_plugin(&mut options, servers);
    }
    if name == "ruff" {
        options = ruff_options(options, settings, root);
    }
    if matches!(name, "astro" | "mdx") {
        // The Volar server refuses to run without `typescript.tsdk`. Like its VS Code extension:
        // the user's `typescript.tsdk`, the project's TypeScript, then the TypeScript installed with the server.
        let user = settings.pointer("/typescript/tsdk").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|p| root.join(p));
        let lib = |dir: &Path| dir.join("node_modules").join("typescript").join("lib");
        let candidates = [user, Some(lib(root)), package.map(lib), Some(lib(&servers.join("typescript-language-server")))];
        if let Some(tsdk) = candidates.into_iter().flatten().find(|dir| dir.join("typescript.js").is_file()) {
            set_default(&mut options, &["typescript", "tsdk"], json!(tsdk));
        }
        set_default(&mut options, &["typescript", "enabled"], json!(true));
    }
    if name == "deno" {
        // The Deno VS Code extension sends the `deno.*` settings as `initialize` options.
        if let Some(user) = settings.get("deno").and_then(Value::as_object) {
            for (key, value) in user {
                set_default(&mut options, &[key.as_str()], value.clone());
            }
        }
        set_default(&mut options, &["enable"], json!(true));
    }
    options
}

/// Extra arguments for server `name` in project `root`, if the user hasn't written them in `args`. `package` =
/// package folder downloaded by the editor.
pub(super) fn arguments(name: &str, args: &[String], root: &Path, package: Option<&Path>) -> Vec<String> {
    // Downloaded jdtls: workspace (index, build) per project in the servers folder; jdtls from PATH
    // (wrapper) chooses its own.
    if name == "jdtls"
        && let Some(servers) = package.and_then(Path::parent)
        && !args.iter().any(|a| a == "-data")
    {
        return vec!["-data".into(), lsp::install::jdtls_data(servers, root).display().to_string()];
    }
    if name != "angular" || args.iter().any(|a| a.ends_with("ProbeLocations")) {
        return Vec::new();
    }
    // `typescript` and `@angular/language-service` are looked up in the project first (version follows the
    // project, like the VS Code extension), then in the server package.
    let probe = std::iter::once(root).chain(package).map(|p| p.display().to_string()).collect::<Vec<_>>().join(",");
    vec!["--tsProbeLocations".into(), probe.clone(), "--ngProbeLocations".into(), probe]
}

/// Package folder of the Vue server under the servers folder; its TypeScript plugin lives there too.
pub(super) const VUE_PACKAGE: &str = "vue-language-server";

/// Vue plugin loaded by tsserver (Vue 3 hybrid mode), so the TypeScript server serves `<script>` and
/// template expressions in `.vue`, and answers the Vue server's `tsserver/request`. Like the Vue VS Code
/// extension: always loaded (the plugin only works for the `vue` language), regardless of the root
/// `package.json`, because Vue projects often live in a subfolder (Laravel + Vue, monorepo). Added to the
/// user's `plugins`, not replacing them. The plugin only exists after the Vue server is downloaded; the
/// TypeScript server is restarted at that point.
fn add_vue_plugin(options: &mut Value, servers: &Path) {
    let location = servers.join(VUE_PACKAGE);
    if !location.join("node_modules").join("@vue").join("typescript-plugin").is_dir() {
        return;
    }
    let plugin = json!({"name": "@vue/typescript-plugin", "location": location, "languages": ["vue"]});
    if !options.is_object() {
        *options = json!({});
    }
    let plugins = options.as_object_mut().expect("just made an object").entry("plugins").or_insert_with(|| json!([]));
    if let Some(list) = plugins.as_array_mut()
        && !list.iter().any(|p| p["name"] == plugin["name"])
    {
        list.push(plugin);
    }
}

/// Ruff server options: the user's `ruff.*` settings under `settings`, and lint turned off if the project
/// doesn't configure Ruff, so its diagnostics don't duplicate pyright's. Formatting always.
fn ruff_options(mut options: Value, settings: &Value, root: &Path) -> Value {
    if let Some(user) = settings.get("ruff").filter(|v| v.is_object()) {
        set_default(&mut options, &["settings"], user.clone());
    }
    let configured = [".ruff.toml", "ruff.toml"].iter().any(|f| root.join(f).is_file())
        || std::fs::read_to_string(root.join("pyproject.toml")).is_ok_and(|t| t.lines().any(|l| l.trim().starts_with("[tool.ruff")));
    set_default(&mut options, &["settings", "lint", "enable"], json!(configured));
    options
}

/// `workspace/configuration` tree for server `name` in project `root`.
pub(super) fn configuration(name: &str, mut tree: Value, root: &Path) -> Value {
    match name {
        "pyright" => {
            if let Some(python) = python_path(&tree, root) {
                set_default(&mut tree, &["python", "pythonPath"], json!(python));
            }
        }
        // The JSON server disables validation if this key is missing (VS Code always sends it).
        "json" => set_default(&mut tree, &["json", "validate", "enable"], json!(true)),
        "eslint" => return eslint_settings(&tree, root),
        "deno" => set_default(&mut tree, &["deno", "enable"], json!(true)),
        // The server default is only `css`/`postcss`; this server only runs for CSS, SCSS, and Less.
        "stylelint" => set_default(&mut tree, &["stylelint", "validate"], json!(["css", "scss", "less", "postcss"])),
        _ => {}
    }
    tree
}

/// `workspace/configuration` tree of the ESLint server: the server requests an empty section and reads
/// settings already processed by its VS Code extension (a different shape from the user's `eslint.*` keys), and
/// errors if a required key is missing. Defaults taken from the ESLint VS Code extension.
/// ponytail: `eslint.validate`, `eslint.probe`, and `eslint.workingDirectories` (per language/folder)
/// are not read yet; ESLint is only for JS/TS with the working directory from the config location.
fn eslint_settings(tree: &Value, root: &Path) -> Value {
    let user = &tree["eslint"];
    let get = |path: &str, default: Value| user.pointer(path).filter(|v| !v.is_null()).cloned().unwrap_or(default);
    let mut settings = json!({
        "validate": if user["enable"] == false { "off" } else { "on" },
        "packageManager": get("/packageManager", json!("npm")),
        "useESLintClass": get("/useESLintClass", json!(false)),
        "experimental": {"useFlatConfig": get("/experimental/useFlatConfig", json!(false))},
        "codeAction": {
            "disableRuleComment": get("/codeAction/disableRuleComment", json!({"enable": true, "location": "separateLine", "commentStyle": "line"})),
            "showDocumentation": get("/codeAction/showDocumentation", json!({"enable": true})),
        },
        "codeActionOnSave": {"enable": true, "mode": get("/codeActionsOnSave/mode", json!("all"))},
        "format": get("/format/enable", json!(false)),
        "quiet": get("/quiet", json!(false)),
        "onIgnoredFiles": get("/onIgnoredFiles", json!("off")),
        "options": get("/options", json!({})),
        "rulesCustomizations": get("/rules/customizations", json!([])),
        "run": get("/run", json!("onType")),
        "problems": {"shortenToSingleLine": get("/problems/shortenToSingleLine", json!(false))},
        "nodePath": get("/nodePath", Value::Null),
        "workspaceFolder": {"uri": lsp::path_to_uri(root), "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()},
    });
    // No value = auto-detected by the server; `null` is not the same as absent.
    if let Some(flat) = user.get("useFlatConfig").filter(|v| v.is_boolean()) {
        settings["useFlatConfig"] = flat.clone();
    }
    if let Some(rules) = user.pointer("/codeActionsOnSave/rules").filter(|v| v.is_array()) {
        settings["codeActionOnSave"]["rules"] = rules.clone();
    }
    settings
}

/// `didChangeWatchedFiles` patterns registered by the client itself (`registerOptions` format), for
/// servers that don't register them: their VS Code extension uses `synchronize.fileEvents`.
/// Without this Intelephense doesn't know about files changed outside the editor (git, agent) and
/// reports new methods/classes as undefined.
pub(super) fn client_watchers(name: &str) -> Value {
    match name {
        "intelephense" => json!({"watchers": [{"globPattern": "**/*.{php,phtml,inc}"}, {"globPattern": "**/composer.{json,lock}"}]}),
        _ => Value::Null,
    }
}

/// Notifications sent as soon as server `name` starts (held by the client until `initialized`).
pub(super) fn startup_notifications(name: &str, tree: &Value) -> Vec<(&'static str, Value)> {
    if name != "json" {
        return Vec::new();
    }
    // The JSON server only reads settings from `didChangeConfiguration` (it doesn't request them via
    // `workspace/configuration`), so the user's `json.schemas` are sent up front.
    let mut out = vec![("workspace/didChangeConfiguration", json!({"settings": tree}))];
    // ponytail: `json.schemaDownload.enable: false` only turns off the editor's built-in schemas; URLs
    // in the user's `json.schemas` are still downloaded by the server. Upgrade: `handledSchemaProtocols: ["file"]`
    // and answer `vscode/content` ourselves.
    if tree.pointer("/json/schemaDownload/enable") != Some(&json!(false)) {
        let schemas: Vec<Value> = JSON_SCHEMAS.iter().map(|(files, uri)| json!({"fileMatch": files, "uri": uri})).collect();
        // Wrapped in another array: vscode-jsonrpc unpacks array params as positional arguments,
        // so a list without the wrapper is read as just its first entry.
        out.push(("json/schemaAssociations", json!([schemas])));
    }
    out
}

/// Built-in schemas for common config files (`fileMatch` patterns are matched by the server as
/// `**/<pattern>`), like the `jsonValidation` of VS Code's built-in extensions.
const JSON_SCHEMAS: &[(&[&str], &str)] = &[
    (&["package.json"], "https://json.schemastore.org/package.json"),
    (&["tsconfig.json", "tsconfig.*.json"], "https://json.schemastore.org/tsconfig.json"),
    (&["jsconfig.json", "jsconfig.*.json"], "https://json.schemastore.org/jsconfig.json"),
    (&["composer.json"], "https://getcomposer.org/schema.json"),
    (&[".eslintrc", ".eslintrc.json"], "https://json.schemastore.org/eslintrc.json"),
    (&[".prettierrc", ".prettierrc.json"], "https://json.schemastore.org/prettierrc.json"),
    (&[".babelrc", ".babelrc.json", "babel.config.json"], "https://json.schemastore.org/babelrc.json"),
    (&["lerna.json"], "https://json.schemastore.org/lerna.json"),
    (&["deno.json", "deno.jsonc"], "https://raw.githubusercontent.com/denoland/deno/main/cli/schemas/config-file.v1.json"),
];

/// Interpreter for pyright: the user's `python.defaultInterpreterPath`, then a venv in the project root.
/// `None` if the user has already set `python.pythonPath`, or the project's pyright config already picks
/// its own venv (pyright reads it directly).
fn python_path(tree: &Value, root: &Path) -> Option<PathBuf> {
    if tree.pointer("/python/pythonPath").is_some() {
        return None;
    }
    if let Some(path) = tree.pointer("/python/defaultInterpreterPath").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Some(root.join(path.replace("${workspaceFolder}", &root.to_string_lossy())));
    }
    if pyright_config_sets_venv(root) {
        return None;
    }
    // ponytail: only a venv in the project root; conda and poetry venvs outside the project need
    // `python.defaultInterpreterPath`.
    [".venv", "venv", "env"].iter().find_map(|d| platform::venv_python(&root.join(d)))
}

/// `pyrightconfig.json` or `[tool.pyright]` in `pyproject.toml` sets `venv`.
fn pyright_config_sets_venv(root: &Path) -> bool {
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
    read("pyrightconfig.json").contains("\"venv\"") || pyproject_sets_venv(&read("pyproject.toml"))
}

fn pyproject_sets_venv(toml: &str) -> bool {
    let mut in_pyright = false;
    toml.lines().map(str::trim).any(|line| {
        if line.starts_with('[') {
            in_pyright = line == "[tool.pyright]";
            return false;
        }
        in_pyright && line.split('=').next().is_some_and(|k| k.trim() == "venv")
    })
}

/// Set `path` in `value` (objects created if missing) only if it has no value yet.
fn set_default(value: &mut Value, path: &[&str], default: Value) {
    let Some((last, parents)) = path.split_last() else { return };
    let mut node = value;
    for key in parents {
        if !node.is_object() {
            *node = json!({});
        }
        node = node.as_object_mut().expect("just made an object").entry(*key).or_insert(Value::Null);
    }
    if !node.is_object() {
        *node = json!({});
    }
    node.as_object_mut().expect("just made an object").entry(*last).or_insert(default);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typescript_loads_the_vue_plugin_once_downloaded() {
        let base = std::env::temp_dir().join(format!("server-config-vue-{}", std::process::id()));
        let (root, servers) = (base.join("app"), base.join("servers"));
        let plugin = servers.join(VUE_PACKAGE).join("node_modules").join("@vue").join("typescript-plugin");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let options = |user: Value| initialization_options("typescript", user, None, &json!({}), &root, &servers);
        // A root without package.json (Vue project in a subfolder) still loads the plugin.
        assert_eq!(options(Value::Null)["plugins"][0]["name"], "@vue/typescript-plugin");
        let user = json!({"plugins": [{"name": "typescript-styled-plugin", "location": "/x"}]});
        let with = options(user);
        assert_eq!(with["plugins"][0]["name"], "typescript-styled-plugin", "user plugins are kept");
        assert_eq!(with["plugins"][1], json!({"name": "@vue/typescript-plugin", "location": servers.join(VUE_PACKAGE), "languages": ["vue"]}));
        std::fs::remove_dir_all(&plugin).unwrap();
        assert_eq!(options(Value::Null), Value::Null, "plugin not downloaded yet");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn ruff_lints_only_configured_projects() {
        let root = std::env::temp_dir().join(format!("server-config-ruff-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let servers = Path::new("/servers");
        let options = |settings: &Value| initialization_options("ruff", Value::Null, None, settings, &root, servers);
        assert_eq!(options(&json!({}))["settings"]["lint"]["enable"], false);
        assert_eq!(options(&json!({"ruff": {"lineLength": 100}}))["settings"]["lineLength"], 100, "user settings are passed on");
        std::fs::write(root.join("pyproject.toml"), "[project]\nname = 'x'\n\n[tool.ruff.lint]\nselect = ['E']\n").unwrap();
        assert_eq!(options(&json!({}))["settings"]["lint"]["enable"], true);
        assert_eq!(options(&json!({"ruff": {"lint": {"enable": false}}}))["settings"]["lint"]["enable"], false, "the user's choice wins");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn phase_g_servers_get_their_options() {
        let base = std::env::temp_dir().join(format!("server-config-g-{}", std::process::id()));
        let (root, servers) = (base.join("app"), base.join("servers"));
        let package = servers.join("astro-language-server");
        let lib = |dir: &Path| dir.join("node_modules").join("typescript").join("lib");
        for dir in [lib(&root), lib(&package)] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("typescript.js"), "").unwrap();
        }
        let astro = |settings: &Value| initialization_options("astro", Value::Null, Some(&package), settings, &root, &servers);
        assert_eq!(astro(&json!({}))["typescript"]["tsdk"], json!(lib(&root)), "the project's TypeScript first");
        std::fs::remove_dir_all(root.join("node_modules")).unwrap();
        assert_eq!(astro(&json!({}))["typescript"]["tsdk"], json!(lib(&package)), "then the one installed with the server");
        assert_eq!(initialization_options("mdx", Value::Null, Some(&package), &json!({}), &root, &servers)["typescript"]["enabled"], true);

        let deno = initialization_options("deno", Value::Null, None, &json!({"deno": {"lint": false}}), &root, &servers);
        assert_eq!((&deno["enable"], &deno["lint"]), (&json!(true), &json!(false)));
        assert_eq!(configuration("stylelint", json!({}), &root)["stylelint"]["validate"], json!(["css", "scss", "less", "postcss"]));

        let probe = format!("{},{}", root.display(), package.display());
        assert_eq!(arguments("angular", &[], &root, Some(&package)), ["--tsProbeLocations", &probe, "--ngProbeLocations", &probe]);
        assert!(arguments("angular", &["--ngProbeLocations".into(), "/x".into()], &root, None).is_empty(), "user arguments win");
        assert!(arguments("html", &[], &root, None).is_empty());
        let jdtls = arguments("jdtls", &[], &root, Some(&servers.join("jdtls")));
        assert_eq!(jdtls, ["-data".to_string(), lsp::install::jdtls_data(&servers, &root).display().to_string()]);
        assert!(arguments("jdtls", &[], &root, None).is_empty(), "jdtls from PATH picks -data itself");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn eslint_gets_complete_settings() {
        let root = Path::new("/w/app");
        let tree = json!({"eslint": {"run": "onSave", "validate": ["javascript"], "useFlatConfig": true}, "editor": {"tabSize": 2}});
        let s = configuration("eslint", tree, root);
        assert_eq!(s["validate"], "on", "the VS Code array is not passed on as is");
        assert_eq!(s["run"], "onSave", "the user's value wins");
        assert_eq!(s["useFlatConfig"], true);
        assert_eq!(s["codeAction"]["disableRuleComment"]["location"], "separateLine");
        assert_eq!(s["workspaceFolder"]["uri"], json!(lsp::path_to_uri(root)));
        assert!(s.get("editor").is_none(), "ESLint settings only");
        let off = configuration("eslint", json!({"eslint": {"enable": false}}), root);
        assert_eq!(off["validate"], "off");
        assert!(off.get("useFlatConfig").is_none(), "no value: auto-detect");
    }

    #[test]
    fn typescript_uses_bundled_tsserver_unless_user_chooses() {
        let root = Path::new("/w/app");
        let package = Path::new("/servers/typescript-language-server");
        let bundled = json!(package.join("node_modules").join("typescript").join("lib").join("tsserver.js"));
        let options = initialization_options("typescript", json!({"preferences": {"quotePreference": "single"}}), Some(package), &json!({}), root, Path::new("/servers"));
        assert_eq!(options["tsserver"]["path"], bundled);
        assert_eq!(options["preferences"]["quotePreference"], "single", "user options are kept");

        let tsdk = json!({"typescript": {"tsdk": "node_modules/typescript/lib"}});
        let options = initialization_options("typescript", Value::Null, Some(package), &tsdk, root, Path::new("/servers"));
        assert_eq!(options["tsserver"]["path"], json!(root.join("node_modules/typescript/lib")), "typescript.tsdk wins");

        let user = json!({"tsserver": {"path": "/x/tsserver.js"}});
        assert_eq!(initialization_options("typescript", user.clone(), Some(package), &json!({}), root, Path::new("/servers")), user);
        assert_eq!(initialization_options("typescript", Value::Null, None, &json!({}), root, Path::new("/servers")), Value::Null, "a server from PATH is left unchanged");
        assert_eq!(initialization_options("pyright", Value::Null, Some(package), &json!({}), root, Path::new("/servers")), Value::Null);
    }

    #[test]
    fn pyright_gets_project_venv_without_overriding_user() {
        let root = std::env::temp_dir().join(format!("server-config-venv-{}", std::process::id()));
        let venv = root.join(".venv");
        let python = if cfg!(windows) { venv.join("Scripts").join("python.exe") } else { venv.join("bin").join("python") };
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = x").unwrap();

        let tree = configuration("pyright", json!({"python": {"analysis": {"typeCheckingMode": "strict"}}}), &root);
        assert_eq!(tree["python"]["pythonPath"], json!(python));
        assert_eq!(tree["python"]["analysis"]["typeCheckingMode"], "strict");

        let user = json!({"python": {"pythonPath": "/usr/bin/python3"}});
        assert_eq!(configuration("pyright", user.clone(), &root), user, "the user's pythonPath wins");
        let tree = configuration("pyright", json!({"python": {"defaultInterpreterPath": "${workspaceFolder}/env2/python"}}), &root);
        assert_eq!(tree["python"]["pythonPath"], json!(root.join(format!("{}/env2/python", root.to_string_lossy()))));

        std::fs::write(root.join("pyproject.toml"), "[tool.pyright]\nvenvPath = \".\"\nvenv = \".venv\"\n").unwrap();
        assert_eq!(configuration("pyright", json!({}), &root), json!({}), "the project's pyright config picks its own venv");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn pyproject_venv_only_counts_inside_tool_pyright() {
        assert!(pyproject_sets_venv("[tool.pyright]\nvenv = \"x\""));
        assert!(!pyproject_sets_venv("[tool.pyright]\nvenvPath = \".\""));
        assert!(!pyproject_sets_venv("[tool.poetry]\nvenv = \"x\"\n[tool.pyright]\nstrict = []"));
    }

    #[test]
    fn json_server_gets_settings_and_schemas_at_start() {
        let tree = configuration("json", json!({"json": {"schemas": [{"fileMatch": ["a.json"], "url": "./a.schema.json"}]}}), Path::new("/w"));
        assert_eq!(tree["json"]["validate"]["enable"], true);
        assert_eq!(configuration("json", json!({"json": {"validate": {"enable": false}}}), Path::new("/w"))["json"]["validate"]["enable"], false);

        let notes = startup_notifications("json", &tree);
        assert_eq!(notes[0], ("workspace/didChangeConfiguration", json!({"settings": tree})));
        let (method, schemas) = &notes[1];
        assert_eq!(*method, "json/schemaAssociations");
        assert!(schemas[0].as_array().unwrap().iter().any(|s| s["fileMatch"][0] == "package.json" && s["uri"].as_str().unwrap().starts_with("https://")));

        let off = json!({"json": {"schemaDownload": {"enable": false}}});
        assert_eq!(startup_notifications("json", &off).len(), 1, "schema download turned off by the user");
        assert!(startup_notifications("typescript", &tree).is_empty());
    }
}
