//! Lists the bundled icon theme files (`assets/icon-themes/**`) to embed into the binary via
//! `include_bytes!`: far too many (thousands of SVGs) to write by hand in the `icons!` macro.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let dir = root.join("icon-themes");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files = Vec::new();
    collect(&dir, &mut files);
    files.sort();
    let out_dir = Path::new(&std::env::var("OUT_DIR").unwrap()).to_path_buf();
    let mut out = String::from("&[\n");
    for file in files {
        let key = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let sized = out_dir.join(&key);
        std::fs::create_dir_all(sized.parent().unwrap()).unwrap();
        std::fs::write(&sized, with_icon_size(&std::fs::read_to_string(&file).unwrap())).unwrap();
        writeln!(out, "    ({key:?}, include_bytes!({:?})),", sized.to_string_lossy()).unwrap();
    }
    out.push(']');
    std::fs::write(out_dir.join("icon_theme_files.rs"), out).unwrap();
}

/// GPUI's `img()` rasterizes an SVG at its intrinsic size (× screen scale × 2), and without
/// `width`/`height` that is the `viewBox` size: `editorconfig.svg` (3473) becomes a bitmap of hundreds of MB for
/// a 16 px icon. The intrinsic size is pinned to 16 (the largest display size of a file icon) in the `<svg>` tag.
fn with_icon_size(svg: &str) -> String {
    let start = svg.find("<svg").expect("icon theme SVG starts with <svg");
    let end = start + svg[start..].find('>').expect("<svg> tag is closed");
    let attrs = &svg[start..end];
    let mut out = svg.to_string();
    if !attrs.contains(" width=") && !attrs.contains(" height=") {
        out.insert_str(start + "<svg".len(), r#" width="16" height="16""#);
    }
    out
}

/// SVGs in `dir` and its subfolders.
fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "svg") {
            out.push(path);
        }
    }
}
