//! Project build tool.
//!
//! `cargo grammars [--release] [name...]`: build the dynamic grammar libraries (crate `grammars`,
//! one build per language) into `target/<profile>/grammars/`, next to `tubruk.exe`, which
//! looks for them there, then check each library (ABI and highlight query). Without names, all
//! grammars in the `syntax` table are built.
//!
//! `cargo run -p xtask -- node <folder>`: download Node.js LTS to `<folder>/node/`, bundled by
//! `release.sh` next to the exe for npm language servers.
//!
//! `cargo run -q -p xtask --features syntax/bundled-grammars -- highlight "<theme>" <file>`: syntax
//! colors of `file` in built-in theme `<theme>` as JSON, for comparison with the VS Code TextMate
//! tokenizer: `{"default": text color, "lines": [[[start column, end column, scope, color,
//! fontStyle], ...], ...]}` (columns in chars, colors `#RRGGBB`).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

struct Options {
    release: bool,
    only: Vec<String>,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let (Some("grammars"), rest) = (args.first().map(String::as_str), args.get(1..).unwrap_or_default()) else {
        return Err("usage: cargo grammars [--release] [name...]".into());
    };
    let mut options = Options { release: false, only: Vec::new() };
    for arg in rest {
        match arg.as_str() {
            "--release" => options.release = true,
            flag if flag.starts_with('-') => return Err(format!("unknown option {flag}")),
            name if syntax::dynamic_grammars().any(|g| g == name) => options.only.push(name.to_string()),
            name => return Err(format!("unknown grammar {name}")),
        }
    }
    Ok(options)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [cmd, theme, file] if cmd == "highlight" => highlight(theme, Path::new(file)),
        [cmd, file] if cmd == "tree" => tree(Path::new(file)),
        [cmd, dir] if cmd == "node" => lsp::install::install_node(Path::new(dir), &|line| eprintln!("{line}"))
            .map(|node| eprintln!("Node.js: {}", node.display()))
            .map_err(|e| format!("{e:#}")),
        _ => parse(&args).and_then(|o| build(&o)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn build(options: &Options) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let profile = if options.release { "release" } else { "debug" };
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join(profile);
    let out = target.join("grammars");
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let built = target.join(format!("{}grammars.{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_EXTENSION));
    let mut failed = Vec::new();
    let names: Vec<&str> = syntax::dynamic_grammars().filter(|n| options.only.is_empty() || options.only.iter().any(|o| o == n)).collect();
    for (i, name) in names.iter().enumerate() {
        eprintln!("[{}/{}] {name}", i + 1, names.len());
        let mut cmd = Command::new(&cargo);
        cmd.args(["build", "-q", "-p", "grammars", "--features", name]);
        if options.release {
            cmd.arg("--release");
        }
        if !cmd.status().map_err(|e| format!("{cargo}: {e}"))?.success() {
            failed.push(format!("{name}: build failed"));
            continue;
        }
        let dest = out.join(syntax::grammar_file(name));
        if let Err(e) = std::fs::copy(&built, &dest) {
            // A library in use by the editor is locked on Windows.
            failed.push(format!("{name}: copy to {} failed: {e} (close the editor first)", dest.display()));
            continue;
        }
        if let Err(e) = syntax::verify_grammar(&dest) {
            failed.push(format!("{name}: {e}"));
        }
    }
    if failed.is_empty() {
        eprintln!("{} grammar(s) in {}", names.len(), out.display());
        Ok(())
    } else {
        Err(format!("failed:\n  {}", failed.join("\n  ")))
    }
}

fn highlight(theme: &str, file: &Path) -> Result<(), String> {
    let theme = theme::Theme::named(theme).ok_or_else(|| format!("unknown built-in theme {theme}"))?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let language = syntax::language_for(file).ok_or_else(|| format!("no grammar for {}", file.display()))?;
    let out = serde_json::json!({"default": hex(theme.color("editor.foreground")), "lines": colored_lines(&text, language, &theme)});
    println!("{out}");
    Ok(())
}

/// Print the file's syntax tree (see `Syntax::dump_tree`).
fn tree(file: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let language = syntax::language_for(file).ok_or_else(|| format!("no grammar for {}", file.display()))?;
    print!("{}", syntax::Syntax::new(language).dump_tree(&ropey::Rope::from_str(&text)));
    Ok(())
}

fn hex(c: u32) -> String {
    format!("#{:06X}", c >> 8)
}

/// (start char column, end, scope, color, fontStyle).
type Piece = (usize, usize, &'static str, String, String);

/// Colored segments per line; segments crossing the end of a line are split per line.
fn colored_lines(text: &str, language: &'static syntax::Language, theme: &theme::Theme) -> Vec<Vec<Piece>> {
    let rope = ropey::Rope::from_str(text);
    let spans = syntax::Syntax::new(language).highlights(&rope, 0..rope.len_bytes());
    let mut lines = vec![Vec::new(); rope.len_lines()];
    for (range, scope) in spans {
        let style = theme.token_style(scope);
        let color = hex(style.foreground.unwrap_or(theme.color("editor.foreground")));
        let font: Vec<&str> = [("italic", style.italic), ("bold", style.bold), ("underline", style.underline)].into_iter().filter(|(_, on)| *on).map(|(n, _)| n).collect();
        let (start, end) = (rope.byte_to_char(range.start), rope.byte_to_char(range.end));
        let (first, last) = (rope.char_to_line(start), rope.char_to_line(end.saturating_sub(1).max(start)));
        for (line, pieces) in lines.iter_mut().enumerate().take(last + 1).skip(first) {
            let line_start = rope.line_to_char(line);
            let line_end = line_start + rope.line(line).len_chars();
            let (s, e) = (start.max(line_start), end.min(line_end));
            if s < e {
                pieces.push((s - line_start, e - line_start, scope, color.clone(), font.join(" ")));
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn colors_spans_per_line() {
        let theme = theme::Theme::named("Dracula Dark+").unwrap();
        let language = syntax::language_for(Path::new("a.rs")).unwrap();
        let lines = colored_lines("/* a
b */ fn", language, &theme);
        assert_eq!(lines[0], [(0, 5, "source.rust comment", "#6272A4".to_string(), String::new())], "comment split per line");
        assert_eq!(lines[1][0].0..lines[1][0].1, 0..4);
        assert_eq!(lines[1][1], (5, 7, "source.rust keyword", "#FF79C6".to_string(), String::new()));
    }

    #[test]
    fn parses_grammar_command() {
        let o = parse(&args(&["grammars", "--release", "php", "kotlin"])).unwrap();
        assert!(o.release);
        assert_eq!(o.only, ["php", "kotlin"]);
        assert!(parse(&args(&["grammars"])).unwrap().only.is_empty(), "no names: all");
        assert!(parse(&args(&["grammars", "rust"])).is_err(), "a built-in grammar is not a dynamic library");
        assert!(parse(&args(&["grammars", "--fast"])).is_err());
        assert!(parse(&args(&["build"])).is_err());
    }
}
