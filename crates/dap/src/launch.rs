//! VS Code format `launch.json`: configuration list, variable substitution, and new templates.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// One `configurations` entry. Unknown fields are kept in `extra` and passed
/// as is to the adapter.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct LaunchConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub type_: String,
    /// `launch` or `attach`.
    #[serde(default = "default_request")]
    pub request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `null` removes the environment variable (like VS Code).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Option<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_request() -> String {
    "launch".into()
}

#[derive(Default, Deserialize)]
struct LaunchFile {
    #[serde(default)]
    configurations: Vec<LaunchConfig>,
}

/// Values for `${...}` variables.
#[derive(Clone, Debug, Default)]
pub struct Variables {
    pub workspace_folder: PathBuf,
    /// The file currently active in the editor (for `${file}` and its derivatives).
    pub file: Option<PathBuf>,
}

impl Variables {
    /// `Ok(None)`: unknown variable, left as is.
    fn get(&self, name: &str) -> Result<Option<String>> {
        let lossy = |p: &Path| p.to_string_lossy().into_owned();
        let os = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let file = || match &self.file {
            Some(f) => Ok(f.as_path()),
            None => bail!("`${{{name}}}` in launch.json requires an open file"),
        };
        Ok(Some(match name {
            "workspaceFolder" | "workspaceRoot" => lossy(&self.workspace_folder),
            "workspaceFolderBasename" => os(self.workspace_folder.file_name()),
            "file" => lossy(file()?),
            "fileBasename" => os(file()?.file_name()),
            "fileBasenameNoExtension" => os(file()?.file_stem()),
            "fileExtname" => file()?.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
            "fileDirname" => file()?.parent().map(lossy).unwrap_or_default(),
            "relativeFile" => lossy(file()?.strip_prefix(&self.workspace_folder).unwrap_or(file()?)),
            "pathSeparator" => std::path::MAIN_SEPARATOR_STR.into(),
            // Missing environment variables become an empty string (like VS Code).
            _ => match name.strip_prefix("env:") {
                Some(var) => std::env::var(var).unwrap_or_default(),
                None => return Ok(None),
            },
        }))
    }

    /// Replace all known `${...}` in `text`.
    pub fn substitute(&self, text: &str) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let Some(len) = rest[start..].find('}') else {
                out.push_str(&rest[start..]);
                return Ok(out);
            };
            let whole = &rest[start..start + len + 1];
            match self.get(&whole[2..whole.len() - 1])? {
                Some(value) => out.push_str(&value),
                None => out.push_str(whole),
            }
            rest = &rest[start + len + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn substitute_value(&self, value: &mut Value) -> Result<()> {
        match value {
            Value::String(s) => *s = self.substitute(s)?,
            Value::Array(items) => items.iter_mut().try_for_each(|v| self.substitute_value(v))?,
            Value::Object(map) => map.values_mut().try_for_each(|v| self.substitute_value(v))?,
            _ => {}
        }
        Ok(())
    }
}

impl LaunchConfig {
    /// Configuration ready to send: properties specific to this OS (`"windows": {...}`, `"osx"`,
    /// `"linux"`) override the common ones, then all variables in all strings are replaced.
    pub fn resolve(&self, vars: &Variables) -> Result<LaunchConfig> {
        let mut value = self.to_arguments();
        let map = value.as_object_mut().expect("LaunchConfig is always an object");
        let os_specific = map.remove(platform::SETTINGS_OS);
        for os in ["windows", "osx", "linux"] {
            map.remove(os);
        }
        if let Some(Value::Object(overrides)) = os_specific {
            map.extend(overrides);
        }
        vars.substitute_value(&mut value)?;
        Ok(serde_json::from_value(value)?)
    }

    /// Arguments of the `launch`/`attach` request: the whole configuration as a JSON object.
    pub fn to_arguments(&self) -> Value {
        serde_json::to_value(self).expect("LaunchConfig can always be serialized")
    }
}

// ponytail: `compounds`, `inputs` (`${input:x}`), and `preLaunchTask` are ignored.
pub fn parse_launch_json(text: &str) -> Result<Vec<LaunchConfig>> {
    Ok(settings::parse_jsonc::<LaunchFile>(text)?.configurations)
}

/// `.vscode/launch.json` in the project folder.
pub fn launch_json_path(workspace: &Path) -> PathBuf {
    workspace.join(".vscode").join("launch.json")
}

/// Configurations from `.vscode/launch.json`; a missing file = empty list.
pub fn load_launch_json(workspace: &Path) -> Result<Vec<LaunchConfig>> {
    Ok(settings::load::<LaunchFile>(&launch_json_path(workspace))?.configurations)
}

/// Content of a new `launch.json`. The configuration is chosen from the extension of `file` (the active file); if none
/// matches, all examples are included.
pub fn launch_template(file: Option<&Path>) -> String {
    let ext = file.and_then(Path::extension).map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let exe = std::env::consts::EXE_SUFFIX;
    let all: [(&[&str], Value); 4] = [
        (
            &["py", "pyw"],
            json!({
                "name": "Python: Current File",
                "type": "python",
                "request": "launch",
                "program": "${file}",
                "cwd": "${workspaceFolder}",
                "console": "internalConsole"
            }),
        ),
        (
            &["rs"],
            json!({
                "name": "Rust: Debug",
                "type": "lldb",
                "request": "launch",
                "program": format!("${{workspaceFolder}}/target/debug/${{workspaceFolderBasename}}{exe}"),
                "args": [],
                "cwd": "${workspaceFolder}"
            }),
        ),
        (
            &["c", "h", "cc", "cpp", "cxx", "hpp"],
            json!({
                "name": "C/C++: gdb",
                "type": "gdb",
                "request": "launch",
                "program": format!("${{fileDirname}}/${{fileBasenameNoExtension}}{exe}"),
                "args": [],
                "cwd": "${workspaceFolder}"
            }),
        ),
        (
            &["go"],
            json!({
                "name": "Go: Package",
                "type": "go",
                "request": "launch",
                "mode": "debug",
                "program": "${fileDirname}"
            }),
        ),
    ];
    let picked: Vec<&Value> = all.iter().filter(|(exts, _)| exts.contains(&ext.as_str())).map(|(_, c)| c).collect();
    let configs = if picked.is_empty() { all.iter().map(|(_, c)| c).collect() } else { picked };
    let configs = serde_json::to_string_pretty(&configs).expect("JSON").replace('\n', "\n  ");
    format!(
        "{{\n  // Debug configurations (VS Code format). Variables such as ${{file}} and ${{workspaceFolder}}\n  \
         // are substituted when the session starts. The adapter for each \"type\" can be configured via\n  \
         // \"debug.adapters\" in settings.json.\n  \"version\": \"0.2.0\",\n  \"configurations\": {configs}\n}}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Variables {
        let root = PathBuf::from("proj").join("app");
        Variables { file: Some(root.join("src").join("main.py")), workspace_folder: root }
    }

    #[test]
    fn parses_configurations_and_keeps_extra_fields() {
        let configs = parse_launch_json(
            r#"{
                // comment
                "version": "0.2.0",
                "configurations": [
                    {"name": "A", "type": "python", "program": "${file}", "justMyCode": false,
                     "env": {"X": "1", "REMOVE": null},},
                    {"name": "B", "type": "go", "request": "attach", "processId": 42},
                ],
            }"#,
        )
        .unwrap();
        assert_eq!(configs.len(), 2);
        assert_eq!((configs[0].request.as_str(), configs[0].env["REMOVE"].as_deref()), ("launch", None));
        let args = configs[0].to_arguments();
        assert_eq!((args["justMyCode"].clone(), args["type"].clone()), (json!(false), json!("python")));
        assert!(args.get("args").is_none() && args.get("cwd").is_none(), "empty fields are not sent");
        assert_eq!(configs[1].extra["processId"], 42);
        assert!(parse_launch_json(r#"{"configurations": [{"type": "go"}]}"#).is_err(), "name is required");
        assert!(load_launch_json(Path::new("nonexistent-folder")).unwrap().is_empty());
    }

    #[test]
    fn substitutes_variables() {
        let v = vars();
        let sep = std::path::MAIN_SEPARATOR;
        let s = |t: &str| v.substitute(t).unwrap();
        assert_eq!(s("${workspaceFolder}/x"), format!("proj{sep}app/x"));
        assert_eq!(s("${workspaceFolderBasename}"), "app");
        assert_eq!(s("${fileBasename}|${fileBasenameNoExtension}|${fileExtname}"), "main.py|main|.py");
        assert_eq!(s("${fileDirname}"), format!("proj{sep}app{sep}src"));
        assert_eq!(s("${relativeFile}"), format!("src{sep}main.py"));
        assert_eq!(s("${env:PATH}"), std::env::var("PATH").unwrap());
        assert_eq!(s("${env:NONEXISTENT_VARIABLE_123}"), "");
        assert_eq!(s("${input:pick} ${unknownVar} ${unclosed"), "${input:pick} ${unknownVar} ${unclosed");
        let no_file = Variables { file: None, ..v.clone() };
        assert!(no_file.substitute("${file}").unwrap_err().to_string().contains("${file}"));
        assert_eq!(no_file.substitute("${workspaceFolderBasename}").unwrap(), "app");
    }

    #[test]
    fn resolve_substitutes_everywhere_and_applies_os_overrides() {
        let os = platform::SETTINGS_OS;
        let other = if os == "linux" { "osx" } else { "linux" };
        let config = &parse_launch_json(&format!(
            r#"{{"configurations": [{{
                "name": "A", "type": "lldb", "program": "${{workspaceFolder}}/a",
                "args": ["${{fileBasename}}"], "env": {{"F": "${{fileBasenameNoExtension}}"}},
                "nested": {{"list": ["${{workspaceFolderBasename}}"]}},
                "{os}": {{"program": "os-specific"}}, "{other}": {{"program": "wrong"}}
            }}]}}"#
        ))
        .unwrap()[0];
        let r = config.resolve(&vars()).unwrap();
        assert_eq!(r.program.as_deref(), Some("os-specific"));
        assert_eq!((r.args[0].as_str(), r.env["F"].as_deref()), ("main.py", Some("main")));
        assert_eq!(r.extra["nested"]["list"][0], "app");
        assert!(!r.extra.contains_key(os) && !r.extra.contains_key(other));
    }

    #[test]
    fn template_parses_and_matches_file_type() {
        let py = parse_launch_json(&launch_template(Some(Path::new("a.py")))).unwrap();
        assert_eq!(py.len(), 1);
        assert_eq!((py[0].type_.as_str(), py[0].extra["console"].as_str()), ("python", Some("internalConsole")));
        assert_eq!(parse_launch_json(&launch_template(Some(Path::new("main.go")))).unwrap()[0].type_, "go");
        let all = parse_launch_json(&launch_template(None)).unwrap();
        assert_eq!(all.iter().map(|c| c.type_.as_str()).collect::<Vec<_>>(), ["python", "lldb", "gdb", "go"]);
        let rust = all[1].resolve(&vars()).unwrap();
        assert!(rust.program.unwrap().contains(&format!("target/debug/app{}", std::env::consts::EXE_SUFFIX)));
    }
}
