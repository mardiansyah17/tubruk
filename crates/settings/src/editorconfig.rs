//! `.editorconfig` (https://spec.editorconfig.org): properties for one file, from every
//! `.editorconfig` from the file's folder upward (stopping at one containing `root = true`). Files
//! closer by and sections further down win.
// ponytail: `charset` is ignored (the editor is always UTF-8), as are number ranges `{1..3}` in globs.

use std::path::Path;

/// Properties the editor uses; `None` = not set (use settings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditorConfig {
    pub insert_spaces: Option<bool>,
    /// Indent (and tab) width: `indent_size`, or `tab_width` for tab indentation.
    pub tab_size: Option<usize>,
    /// `Some(true)` = CRLF, `Some(false)` = LF (`cr` is ignored).
    pub crlf: Option<bool>,
    pub insert_final_newline: Option<bool>,
    pub trim_trailing_whitespace: Option<bool>,
}

/// Properties for file `path` from the `.editorconfig` files around it.
pub fn editorconfig(path: &Path) -> EditorConfig {
    // From the topmost folder to the nearest, so the closer one overrides.
    let mut files = Vec::new();
    for dir in path.ancestors().skip(1) {
        let Ok(text) = std::fs::read_to_string(dir.join(".editorconfig")) else { continue };
        let root = is_root(&text);
        files.push((dir.to_path_buf(), text));
        if root {
            break;
        }
    }
    let mut props: Vec<(String, String)> = Vec::new();
    for (dir, text) in files.iter().rev() {
        let Ok(relative) = path.strip_prefix(dir) else { continue };
        props.extend(properties(text, &relative.to_string_lossy().replace('\\', "/")));
    }
    resolve(&props)
}

/// `root = true` at the start (before the first section).
fn is_root(text: &str) -> bool {
    lines(text).take_while(|l| !l.starts_with('[')).filter_map(pair).any(|(k, v)| k == "root" && v == "true")
}

/// Non-empty lines without comments (`#`/`;` at line start).
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(['#', ';']))
}

/// `key = value`, key and value lowercased.
fn pair(line: &str) -> Option<(String, String)> {
    let (k, v) = line.split_once('=')?;
    Some((k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase()))
}

/// Key/value pairs from sections matching `relative` (path relative to the folder of the
/// `.editorconfig` file, `/` separator), in order.
fn properties(text: &str, relative: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut active = false;
    for line in lines(text) {
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            active = section_matches(section, relative);
        } else if active && let Some(p) = pair(line) {
            out.push(p);
        }
    }
    out
}

/// Section glob: without `/` it matches the file name in any folder; with `/` it is relative to the
/// `.editorconfig` folder.
fn section_matches(section: &str, relative: &str) -> bool {
    let glob = match section.strip_prefix('/') {
        Some(rooted) => rooted.to_string(),
        None if section.contains('/') => section.to_string(),
        None => format!("**/{section}"),
    };
    // `**` in the middle of a component (`lib/**.py`) must be its own component for globset.
    let glob = glob.split("**").collect::<Vec<_>>().join("**\u{0}").replace("**\u{0}/", "**/").replace("**\u{0}", "**/*");
    globset::GlobBuilder::new(&glob).literal_separator(true).build().is_ok_and(|g| g.compile_matcher().is_match(relative))
}

/// Final properties (later ones win; `unset` removes).
fn resolve(props: &[(String, String)]) -> EditorConfig {
    let get = |key: &str| props.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).filter(|v| *v != "unset");
    let bool_of = |key: &str| get(key).and_then(|v| v.parse().ok());
    let number = |key: &str| get(key).and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0);
    let insert_spaces = get("indent_style").and_then(|v| match v {
        "space" => Some(true),
        "tab" => Some(false),
        _ => None,
    });
    let tab_size = match insert_spaces {
        Some(false) => number("tab_width").or_else(|| number("indent_size")),
        _ => number("indent_size").or_else(|| number("tab_width")),
    };
    let crlf = get("end_of_line").and_then(|v| match v {
        "crlf" => Some(true),
        "lf" => Some(false),
        _ => None,
    });
    EditorConfig { insert_spaces, tab_size, crlf, insert_final_newline: bool_of("insert_final_newline"), trim_trailing_whitespace: bool_of("trim_trailing_whitespace") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_match_like_the_spec() {
        let text = "root = true\n[*]\nindent_style = space\nindent_size = 4\n[*.{js,ts}]\nindent_size = 2\n[Makefile]\nindent_style = tab\n[lib/**.py]\nindent_size = 8\n";
        let at = |file: &str| resolve(&properties(text, file));
        assert_eq!(at("a.rs").tab_size, Some(4));
        assert_eq!(at("src/x.ts").tab_size, Some(2), "lower section wins, without `/` matches in subfolders");
        assert_eq!(at("Makefile").insert_spaces, Some(false));
        assert_eq!(at("Makefile").tab_size, Some(4), "tab uses indent_size when tab_width is empty");
        assert_eq!(at("lib/a/b.py").tab_size, Some(8));
        assert_eq!(at("src/lib/b.py").tab_size, Some(4), "pattern with `/` is relative to the .editorconfig folder");
    }

    #[test]
    fn values_resolve() {
        let p = |pairs: &[(&str, &str)]| resolve(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>());
        let c = p(&[("indent_style", "tab"), ("indent_size", "tab"), ("tab_width", "8"), ("end_of_line", "crlf"), ("insert_final_newline", "true")]);
        assert_eq!((c.insert_spaces, c.tab_size, c.crlf, c.insert_final_newline), (Some(false), Some(8), Some(true), Some(true)));
        let c = p(&[("trim_trailing_whitespace", "true"), ("trim_trailing_whitespace", "unset")]);
        assert_eq!(c.trim_trailing_whitespace, None);
        assert_eq!(p(&[]), EditorConfig::default());
    }

    #[test]
    fn nearer_files_win_and_root_stops() {
        let base = std::env::temp_dir().join(format!("editorconfig-test-{}", std::process::id()));
        let sub = base.join("proj").join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(base.join(".editorconfig"), "[*]\nend_of_line = crlf\ninsert_final_newline = true\n").unwrap();
        std::fs::write(base.join("proj").join(".editorconfig"), "[*]\nindent_size = 2\nend_of_line = lf\n").unwrap();
        std::fs::write(sub.join(".editorconfig"), "[*.rs]\nindent_size = 4\n").unwrap();
        let c = editorconfig(&sub.join("main.rs"));
        assert_eq!((c.tab_size, c.crlf, c.insert_final_newline), (Some(4), Some(false), Some(true)));
        std::fs::write(base.join("proj").join(".editorconfig"), "root = true\n[*]\nindent_size = 2\n").unwrap();
        assert_eq!(editorconfig(&sub.join("main.js")).insert_final_newline, None, "`root = true` stops the search");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
