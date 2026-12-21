//! VS Code format file icon themes (`contributes.iconThemes`, e.g. Material Icon Theme):
//! `iconDefinitions` (id → `iconPath`) and associations of file names, extensions, language ids, and folder
//! names to those ids, plus a `light` section that overrides them for light color themes.
//!
//! Matching order follows VS Code: file name, extension (longest first, so
//! `blade.php` wins over `php`), language id, then the generic file icon. Names are matched
//! case-insensitively.
//! ponytail: font icons (`fontCharacter`, Seti style) and `highContrast` aren't supported yet; definitions
//! without `iconPath` are treated as missing.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct IconTheme {
    #[serde(default)]
    icon_definitions: HashMap<String, Definition>,
    #[serde(flatten)]
    base: Associations,
    #[serde(default)]
    light: Associations,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Definition {
    icon_path: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Associations {
    file: Option<String>,
    folder: Option<String>,
    folder_expanded: Option<String>,
    file_names: HashMap<String, String>,
    file_extensions: HashMap<String, String>,
    language_ids: HashMap<String, String>,
    folder_names: HashMap<String, String>,
    folder_names_expanded: HashMap<String, String>,
}

impl Associations {
    /// Keys are lowercased once on load; lookups use lowercase names.
    fn lowercase(&mut self) {
        for map in [&mut self.file_names, &mut self.file_extensions, &mut self.folder_names, &mut self.folder_names_expanded] {
            *map = std::mem::take(map).into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
        }
    }
}

impl IconTheme {
    pub fn parse(text: &str) -> Result<Self> {
        let mut theme: IconTheme = serde_json::from_str(text).context("invalid icon theme")?;
        theme.base.lowercase();
        theme.light.lowercase();
        Ok(theme)
    }

    /// `iconPath` (relative to the theme JSON file) for a file named `name` (without folder).
    /// `language_id`: VS Code language id (`rust`, `php`, ...), used when the name and
    /// extension are unknown.
    pub fn file(&self, name: &str, language_id: &str, light: bool) -> Option<&str> {
        let name = name.to_lowercase();
        // Suffixes after each dot, longest first: `a.blade.php` → `blade.php`, `php`.
        let mut extensions = name.char_indices().filter(|&(_, c)| c == '.').map(|(i, _)| &name[i + 1..]);
        let id = self
            .pick(light, |a| a.file_names.get(&name))
            .or_else(|| extensions.find_map(|ext| self.pick(light, |a| a.file_extensions.get(ext))))
            .or_else(|| self.pick(light, |a| a.language_ids.get(language_id)))
            .or_else(|| self.pick(light, |a| a.file.as_ref()))?;
        self.path(id)
    }

    /// `iconPath` for a folder named `name`, open or closed.
    pub fn folder(&self, name: &str, expanded: bool, light: bool) -> Option<&str> {
        let name = name.to_lowercase();
        let id = self
            .pick(light, |a| match expanded {
                true => a.folder_names_expanded.get(&name).or_else(|| a.folder_names.get(&name)),
                false => a.folder_names.get(&name),
            })
            .or_else(|| {
                self.pick(light, |a| match expanded {
                    true => a.folder_expanded.as_ref().or(a.folder.as_ref()),
                    false => a.folder.as_ref(),
                })
            })?;
        self.path(id)
    }

    /// `light` associations take precedence for light color themes.
    fn pick<'a>(&'a self, light: bool, get: impl Fn(&'a Associations) -> Option<&'a String>) -> Option<&'a String> {
        light.then(|| get(&self.light)).flatten().or_else(|| get(&self.base))
    }

    fn path(&self, id: &str) -> Option<&str> {
        self.icon_definitions.get(id)?.icon_path.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEME: &str = r#"{
        "iconDefinitions": {
            "file": {"iconPath": "./icons/file.svg"},
            "php": {"iconPath": "./icons/php.svg"},
            "blade": {"iconPath": "./icons/blade.svg"},
            "rust": {"iconPath": "./icons/rust.svg"},
            "cargo": {"iconPath": "./icons/cargo.svg"},
            "docker": {"iconPath": "./icons/docker.svg"},
            "folder": {"iconPath": "./icons/folder.svg"},
            "folder-open": {"iconPath": "./icons/folder-open.svg"},
            "folder-src": {"iconPath": "./icons/folder-src.svg"},
            "folder-src-open": {"iconPath": "./icons/folder-src-open.svg"},
            "php_light": {"iconPath": "./icons/php_light.svg"},
            "font": {"fontCharacter": "\\E001"}
        },
        "file": "file",
        "folder": "folder",
        "folderExpanded": "folder-open",
        "fileExtensions": {"php": "php", "blade.php": "blade", "rs": "font"},
        "fileNames": {"Cargo.toml": "cargo"},
        "languageIds": {"rust": "rust", "dockerfile": "docker"},
        "folderNames": {"src": "folder-src"},
        "folderNamesExpanded": {"src": "folder-src-open"},
        "light": {"fileExtensions": {"php": "php_light"}}
    }"#;

    #[test]
    fn resolves_files_like_vscode() {
        let t = IconTheme::parse(THEME).unwrap();
        assert_eq!(t.file("Service.PHP", "php", false), Some("./icons/php.svg"));
        assert_eq!(t.file("view.blade.php", "php", false), Some("./icons/blade.svg"), "longest extension wins");
        assert_eq!(t.file("cargo.toml", "toml", false), Some("./icons/cargo.svg"), "file name case-insensitive");
        assert_eq!(t.file("Dockerfile", "dockerfile", false), Some("./icons/docker.svg"), "via language id");
        assert_eq!(t.file("notes", "plaintext", false), Some("./icons/file.svg"));
        assert_eq!(t.file("main.rs", "rust", false), None, "font icons not supported yet");
        assert_eq!(t.file("a.php", "php", true), Some("./icons/php_light.svg"), "light variant");
        assert_eq!(t.file("a.blade.php", "php", true), Some("./icons/blade.svg"), "no light variant: the regular one");
    }

    #[test]
    fn resolves_folders() {
        let t = IconTheme::parse(THEME).unwrap();
        assert_eq!(t.folder("SRC", false, false), Some("./icons/folder-src.svg"));
        assert_eq!(t.folder("src", true, false), Some("./icons/folder-src-open.svg"));
        assert_eq!(t.folder("docs", false, false), Some("./icons/folder.svg"));
        assert_eq!(t.folder("docs", true, false), Some("./icons/folder-open.svg"));
    }
}
