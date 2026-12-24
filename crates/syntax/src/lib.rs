//! Syntax highlighting built on tree-sitter: language detection, incremental parsing, TextMate
//! scopes per text range (mapped to the theme's `tokenColors`), and bracket pairs.
//!
//! Commonly used grammars are compiled into the binary; other languages are loaded from dynamic libraries
//! (`php.dll`, built by the `grammars` crate via `cargo grammars`) when their first file is opened,
//! so the binary stays small. With the `bundled-grammars` feature everything is linked statically. `highlights.scm` queries come from the grammar crates (MIT). A pattern
//! that appears later wins when several patterns capture the same node.

mod dotenv;
mod php;
mod phpdoc;
mod python;
mod scss;
mod sql;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock};

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, Tree};

/// A language that has a grammar, along with its compiled queries.
pub struct Language {
    pub name: &'static str,
    /// TextMate root scope (`Def::root`), filled in by `load`.
    root: &'static str,
    ts: tree_sitter::Language,
    query: Query,
    /// TextMate scope per query capture index (`None`: not colored).
    scopes: Vec<Option<&'static str>>,
    /// Lines ending with `:` increase indentation (Python).
    pub indent_after_colon: bool,
    /// `tags.scm` query (symbol definitions for the outline), if the grammar has one.
    tags: Option<Query>,
    /// Injection query: `@injection.content` nodes are colored by another grammar (`#set! injection.language`
    /// or the text of the `@injection.language` capture); later patterns win.
    injections: Option<Query>,
}

enum Source {
    /// Compiled into the binary: grammar and query pieces (concatenated in order).
    Builtin(fn() -> tree_sitter::Language, &'static [&'static str]),
    /// Dynamic library `<name>.<dll>` from the grammar folders (see `set_grammar_dirs`); name =
    /// feature of the `grammars` crate.
    Dynamic(&'static str),
}

struct Def {
    name: &'static str,
    /// VS Code TextMate root scope (`source.rust`, `text.html.basic`), the outermost level of every scope
    /// of this language, so theme selectors like `source.shell variable.other` apply. Empty:
    /// embedded-only languages (regex, JSDoc) use the root of their parent language.
    root: &'static str,
    /// Extensions (lowercase), or the whole file name for files without a distinctive extension
    /// (`dockerfile`, `makefile`, `cmakelists.txt`).
    extensions: &'static [&'static str],
    source: Source,
    indent_after_colon: bool,
    /// Pieces of the built-in grammar's `tags.scm` query (concatenated in order; empty: no tree-sitter
    /// outline).
    tags: &'static [&'static str],
    /// Pieces of the injection query (concatenated in order; empty: no embedded languages).
    injections: &'static [&'static str],
    /// Dynamic grammar: highlight query pieces after the query from its library.
    queries: &'static [&'static str],
    /// Replacement for `.LANG` in `@tm.` captures (`js`, `ts`, ...): this language's TextMate scope suffix,
    /// because themes can tell `variable.other.constant.js` apart from `variable.other.constant`.
    lang: &'static str,
}

const fn builtin(
    name: &'static str,
    root: &'static str,
    extensions: &'static [&'static str],
    grammar: fn() -> tree_sitter::Language,
    queries: &'static [&'static str],
) -> Def {
    Def { name, root, extensions, source: Source::Builtin(grammar, queries), indent_after_colon: false, tags: &[], injections: &[], queries: &[], lang: "" }
}

const fn dynamic(name: &'static str, root: &'static str, extensions: &'static [&'static str], library: &'static str) -> Def {
    Def { name, root, extensions, source: Source::Dynamic(library), indent_after_colon: false, tags: &[], injections: &[], queries: &[], lang: "" }
}

const JS: &str = tree_sitter_javascript::HIGHLIGHT_QUERY;
// Additions so scopes match VS Code's TextMate grammars: `css.scm` for CSS and SCSS,
// `css-only.scm` for nodes that only exist in the CSS grammar, `scss-before.scm` and `scss.scm` before and
// after `css.scm` for SCSS.
const CSS: &str = include_str!("../queries/css.scm");
const CSS_ONLY: &str = include_str!("../queries/css-only.scm");
const SCSS: &str = include_str!("../queries/scss.scm");
const SCSS_BEFORE: &str = include_str!("../queries/scss-before.scm");
const JS_TM: &str = include_str!("../queries/js.scm");
const TS_TM: &str = include_str!("../queries/ts.scm");
const JS_ONLY: &str = include_str!("../queries/js-only.scm");
const JSX_TM: &str = include_str!("../queries/jsx.scm");
const HTML_TM: &str = include_str!("../queries/html.scm");
const VUE_TM: &str = include_str!("../queries/vue.scm");
const REGEX_TM: &str = include_str!("../queries/regex.scm");
const JSDOC_TM: &str = include_str!("../queries/jsdoc.scm");
const JSON_TM: &str = include_str!("../queries/json.scm");
const YAML_TM: &str = include_str!("../queries/yaml.scm");
const XML_TM: &str = include_str!("../queries/xml.scm");
const RUST_BEFORE: &str = include_str!("../queries/rust-before.scm");
const RUST_TM: &str = include_str!("../queries/rust.scm");
const SHELL_TM: &str = include_str!("../queries/shell.scm");
const PYTHON_TM: &str = include_str!("../queries/python.scm");
const REGEX_PYTHON_TM: &str = include_str!("../queries/regex-python.scm");
const LESS_TM: &str = include_str!("../queries/less.scm");
const GRAPHQL_TM: &str = include_str!("../queries/graphql.scm");
const PRISMA_TM: &str = include_str!("../queries/prisma.scm");
const BLADE_TM: &str = include_str!("../queries/blade.scm");
const TWIG_TM: &str = include_str!("../queries/twig.scm");
const JINJA_TM: &str = include_str!("../queries/jinja.scm");
const MD_TM: &str = include_str!("../queries/markdown.scm");
const MD_INLINE_TM: &str = include_str!("../queries/markdown-inline.scm");
const GO_TM: &str = include_str!("../queries/go.scm");
const C_BEFORE: &str = include_str!("../queries/c-before.scm");
const C_TM: &str = include_str!("../queries/c.scm");
const CPP_BEFORE: &str = include_str!("../queries/cpp-before.scm");
const CPP_TM: &str = include_str!("../queries/cpp.scm");
/// Queries that use `@tm.<scope>` captures (TextMate scope as is, `__` = level separator,
/// `@tm.none` = remove color). Their scopes are collected from here so the theme can compute their styles.
const TM_QUERIES: &[&str] = &[CSS, CSS_ONLY, SCSS_BEFORE, SCSS, JS_TM, TS_TM, JS_ONLY, JSX_TM, HTML_TM, VUE_TM, REGEX_TM, JSDOC_TM, JSON_TM, YAML_TM, XML_TM, MD_TM, MD_INLINE_TM, RUST_BEFORE, RUST_TM, SHELL_TM, PYTHON_TM, REGEX_PYTHON_TM, LESS_TM, GRAPHQL_TM, PRISMA_TM, BLADE_TM, TWIG_TM, JINJA_TM, GO_TM, C_BEFORE, C_TM, CPP_BEFORE, CPP_TM];
const JSX: &str = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
const TS: &str = tree_sitter_typescript::HIGHLIGHTS_QUERY;
const RUST_NUMBERS: &str = "[(integer_literal) (float_literal)] @number";
// `impl` blocks become method containers in the outline and breadcrumb, like rust-analyzer.
const RUST_IMPL_TAGS: &str = "(impl_item type: (_) @name) @definition.impl";
const JS_TAGS: &str = tree_sitter_javascript::TAGS_QUERY;
// The TypeScript tags only contain additions on top of JavaScript.
const TS_TAGS: &str = tree_sitter_typescript::TAGS_QUERY;
// Contents of `<script>`/`<style>` (HTML, Svelte), language from the `lang` attribute.
const HTML_INJECTIONS: &str = r#"
(script_element (raw_text) @injection.content (#set! injection.language "javascript"))
(style_element (raw_text) @injection.content (#set! injection.language "css"))
((script_element (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language))) (raw_text) @injection.content)
 (#eq? @_a "lang"))
((style_element (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language))) (raw_text) @injection.content)
 (#eq? @_a "lang"))
"#;
// CSS declarations in `style="a: b"` attributes (HTML, Vue, Svelte; like Volar's injection in VS Code).
// Not for HTML in PHP files: VS Code's PHP grammar leaves it colored as a string.
const STYLE_ATTRIBUTE_INJECTION: &str = r#"
((attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.content))
 (#eq? @_a "style") (#set! injection.language "css") (#set! injection.block))
"#;
// Vue (same nodes as HTML): `{{ }}` expressions and directive values (`:prop`, `@click`, `v-if`).
const VUE_INJECTIONS: &str = r#"
(interpolation (raw_text) @injection.content (#set! injection.language "typescript"))
(directive_attribute (quoted_attribute_value (attribute_value) @injection.content) (#set! injection.language "typescript"))
"#;
// Regex contents and `/** */` doc comments (not `/**/`), like VS Code's TextMate grammars.
const JS_INJECTIONS: &str = r#"
((regex_pattern) @injection.content (#set! injection.language "regex"))
((comment) @injection.content (#match? @injection.content "^/[*][*][^/]") (#set! injection.language "jsdoc"))
"#;
// Blade: `{{ }}`, `{!! !!}`, `@php`, `@if(..)` directive arguments, and `:prop` attributes of
// `<x-..>` components are PHP code.
// ponytail: the Blade grammar splits directive arguments into several `parameter`s (`$a->b` `()`
// ` && c`), so their PHP is parsed per piece (`$a->b()` reads as a property). Upgrade: a combined
// injection per directive.
const BLADE_INJECTIONS: &str = r#"
((php_only) @injection.content (#set! injection.language "php (code)"))
((parameter) @injection.content (#set! injection.language "php (code)"))
(element (_ (tag_name) @_tag (attribute (attribute_name) @_attr (quoted_attribute_value (attribute_value) @injection.content)))
 (#match? @_tag "^x-") (#match? @_attr "^:[a-z]") (#set! injection.language "php (code)"))
"#;
// Contents of raw strings `r".."` (not `R".."`) are regex for MagicPython (see `python::is_regexp_prefix`).
const PYTHON_INJECTIONS: &str = r#"
((string (string_start) @_s (string_content) @injection.content)
 (#match? @_s "^([uUbB]r|r[bB]?)['\"]") (#set! injection.language "regex (python)"))
"#;
// Twig/Jinja: text outside `{{ }}`/`{% %}` is parsed as a single HTML document.
const TEMPLATE_HTML_INJECTION: &str = r#"((text) @injection.content (#set! injection.language "html") (#set! injection.combined))"#;
// Astro: frontmatter `---`, `<script>`, and `{ }` expressions are TypeScript (TSX for expressions,
// since they may contain tags), `<style>` is CSS. `<script>`/`<style>` with `lang` follow `HTML_INJECTIONS`.
const ASTRO_INJECTIONS: &str = r#"
(frontmatter (frontmatter_js_block) @injection.content (#set! injection.language "typescript"))
(script_element (raw_text) @injection.content (#set! injection.language "typescript"))
(attribute_interpolation (attribute_js_expr) @injection.content (#set! injection.language "typescript jsx"))
(html_interpolation (permissible_text) @injection.content (#set! injection.language "typescript jsx"))
"#;
// Paragraph/heading contents (`inline`) are colored by the Markdown inline grammar (code, bold, italic, links); plain
// text keeps its block color (heading, quote).
const MARKDOWN_INJECTIONS: &str = r#"
(fenced_code_block (info_string (language) @injection.language) (code_fence_content) @injection.content)
(fenced_code_block (info_string (language) @_l) (code_fence_content) @injection.content (#eq? @_l "php") (#set! injection.language "php (code)"))
((pipe_table_cell) @injection.content (#set! injection.language "markdown inline") (#set! injection.inherit))
((html_block) @injection.content (#set! injection.language "html"))
((inline) @injection.content (#set! injection.language "markdown inline") (#set! injection.inherit))
"#;

static DEFS: &[Def] = &[
    // The Rust query marks numbers as `constant.builtin`; VS Code colors them as numbers.
    Def {
        tags: &[tree_sitter_rust::TAGS_QUERY, RUST_IMPL_TAGS],
        ..builtin("Rust", "source.rust", &["rs"], || tree_sitter_rust::LANGUAGE.into(), &[RUST_BEFORE, tree_sitter_rust::HIGHLIGHTS_QUERY, RUST_NUMBERS, RUST_TM])
    },
    Def {
        tags: &[JS_TAGS],
        lang: "js",
        injections: &[JS_INJECTIONS],
        ..builtin("JavaScript", "source.js", &["js", "mjs", "cjs", "jsx"], || tree_sitter_javascript::LANGUAGE.into(), &[JS, JSX, JS_TM, JS_ONLY, JSX_TM])
    },
    // The TypeScript query only contains additions on top of JavaScript.
    Def {
        tags: &[JS_TAGS, TS_TAGS],
        lang: "ts",
        injections: &[JS_INJECTIONS],
        ..builtin("TypeScript", "source.ts", &["ts", "mts", "cts"], || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), &[JS, TS, JS_TM, TS_TM])
    },
    Def {
        tags: &[JS_TAGS, TS_TAGS],
        lang: "tsx",
        injections: &[JS_INJECTIONS],
        ..builtin("TypeScript JSX", "source.tsx", &["tsx"], || tree_sitter_typescript::LANGUAGE_TSX.into(), &[JS, JSX, TS, JS_TM, TS_TM, JSX_TM])
    },
    Def {
        indent_after_colon: true,
        tags: &[tree_sitter_python::TAGS_QUERY],
        injections: &[PYTHON_INJECTIONS],
        ..builtin("Python", "source.python", &["py", "pyw", "pyi"], || tree_sitter_python::LANGUAGE.into(), &[tree_sitter_python::HIGHLIGHTS_QUERY, PYTHON_TM])
    },
    builtin("JSON", "source.json", &["json", "jsonc", "json5"], || tree_sitter_json::LANGUAGE.into(), &[tree_sitter_json::HIGHLIGHTS_QUERY, JSON_TM]),
    Def { tags: &[tree_sitter_go::TAGS_QUERY], ..builtin("Go", "source.go", &["go"], || tree_sitter_go::LANGUAGE.into(), &[tree_sitter_go::HIGHLIGHTS_QUERY, GO_TM]) },
    builtin("TOML", "source.toml", &["toml"], || tree_sitter_toml_ng::LANGUAGE.into(), &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY]),
    Def { tags: &[tree_sitter_c::TAGS_QUERY], lang: "c", ..builtin("C", "source.c", &["c", "h"], || tree_sitter_c::LANGUAGE.into(), &[tree_sitter_c::HIGHLIGHT_QUERY, C_BEFORE, C_TM]) },
    builtin("CSS", "source.css", &["css"], || tree_sitter_css::LANGUAGE.into(), &[tree_sitter_css::HIGHLIGHTS_QUERY, CSS, CSS_ONLY]),
    Def {
        injections: &[HTML_INJECTIONS, STYLE_ATTRIBUTE_INJECTION],
        ..builtin("HTML", "text.html.basic", &["html", "htm", "xhtml"], || tree_sitter_html::LANGUAGE.into(), &[tree_sitter_html::HIGHLIGHTS_QUERY, HTML_TM])
    },
    // Embedded language only: text outside `<?php ?>`.
    Def {
        injections: &[HTML_INJECTIONS],
        ..builtin("HTML (PHP)", "text.html.php", &[], || tree_sitter_html::LANGUAGE.into(), &[tree_sitter_html::HIGHLIGHTS_QUERY, HTML_TM])
    },
    builtin("YAML", "source.yaml", &["yaml", "yml"], || tree_sitter_yaml::LANGUAGE.into(), &[tree_sitter_yaml::HIGHLIGHTS_QUERY, YAML_TM]),
    Def {
        injections: &[MARKDOWN_INJECTIONS],
        ..builtin("Markdown", "text.html.markdown", &["md", "markdown", "mdx"], || tree_sitter_md::LANGUAGE.into(), &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK, MD_TM])
    },
    // Embedded language only: contents of Markdown `inline`.
    builtin("Markdown Inline", "", &[], || tree_sitter_md::INLINE_LANGUAGE.into(), &[tree_sitter_md::HIGHLIGHT_QUERY_INLINE, MD_INLINE_TM]),
    builtin(
        "Shell", "source.shell",
        &["sh", "bash", "zsh", "ksh", ".bashrc", ".zshrc", ".profile"],
        || tree_sitter_bash::LANGUAGE.into(),
        &[tree_sitter_bash::HIGHLIGHT_QUERY, SHELL_TM],
    ),
    // ---- loaded from dynamic libraries ----
    Def { queries: &[CPP_BEFORE, C_TM, CPP_TM], lang: "cpp", ..dynamic("C++", "source.cpp", &["cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ipp", "inl", "tpp", "ixx", "cppm"], "cpp") },
    dynamic("CUDA", "source.cuda-cpp", &["cu", "cuh"], "cuda"),
    dynamic("Objective-C", "source.objc", &["m"], "objc"),
    dynamic("C#", "source.cs", &["cs", "csx"], "csharp"),
    dynamic("Java", "source.java", &["java"], "java"),
    dynamic("Kotlin", "source.kotlin", &["kt", "kts"], "kotlin"),
    dynamic("Scala", "source.scala", &["scala", "sc", "sbt"], "scala"),
    dynamic("Groovy", "source.groovy", &["groovy", "gradle", "gvy", "jenkinsfile"], "groovy"),
    dynamic("Swift", "source.swift", &["swift"], "swift"),
    dynamic("Dart", "source.dart", &["dart"], "dart"),
    // Text outside `<?php ?>` is HTML, parsed as a single document.
    Def { injections: &[r#"((text) @injection.content (#set! injection.language "html (php)") (#set! injection.combined))"#], ..dynamic("PHP", "source.php", &["php", "phtml"], "php") },
    // Embedded language only: PHP code without `<?php` (```php blocks in Markdown).
    // ponytail: the `php.rs` additions (phpdoc, regex in strings, `meta.function-call` context) are only
    // for PHP files; here the query alone is enough.
    dynamic("PHP (code)", "source.php", &[], "php-only"),
    dynamic("Ruby", "source.ruby", &["rb", "rake", "gemspec", "ru", "gemfile", "rakefile", "podfile", "vagrantfile"], "ruby"),
    dynamic("Lua", "source.lua", &["lua"], "lua"),
    dynamic("R", "source.r", &["r", "rprofile"], "r"),
    dynamic("Elixir", "source.elixir", &["ex", "exs"], "elixir"),
    dynamic("Erlang", "source.erlang", &["erl", "hrl"], "erlang"),
    dynamic("Haskell", "source.haskell", &["hs"], "haskell"),
    dynamic("OCaml", "source.ocaml", &["ml"], "ocaml"),
    dynamic("OCaml Interface", "source.ocaml.interface", &["mli"], "ocaml-interface"),
    dynamic("F#", "source.fsharp", &["fs", "fsx", "fsi"], "fsharp"),
    dynamic("Elm", "source.elm", &["elm"], "elm"),
    dynamic("Zig", "source.zig", &["zig", "zon"], "zig"),
    dynamic("Nix", "source.nix", &["nix"], "nix"),
    dynamic("SQL", "source.sql", &["sql"], "sql"),
    Def { queries: &[GRAPHQL_TM], ..dynamic("GraphQL", "source.graphql", &["graphql", "gql", "graphqls"], "graphql") },
    dynamic("Protocol Buffers", "source.proto", &["proto"], "proto"),
    Def { queries: &[CSS, LESS_TM], ..dynamic("Less", "source.css.less", &["less"], "less") },
    Def { queries: &[SCSS_BEFORE, CSS, SCSS], ..dynamic("SCSS", "source.css.scss", &["scss"], "scss") },
    Def { injections: &[HTML_INJECTIONS, STYLE_ATTRIBUTE_INJECTION, VUE_INJECTIONS], queries: &[HTML_TM, VUE_TM], ..dynamic("Vue", "source.vue", &["vue"], "vue") },
    Def { injections: &[HTML_INJECTIONS, STYLE_ATTRIBUTE_INJECTION], queries: &[HTML_TM], ..dynamic("Svelte", "source.svelte", &["svelte"], "svelte") },
    dynamic("Embedded Template", "text.html.erb", &["erb", "ejs"], "embedded-template"),
    Def {
        queries: &[XML_TM],
        ..dynamic(
            "XML",
            "text.xml",
            &[
                "xml", "xsd", "xsl", "xslt", "svg", "plist", "xaml", "csproj", "fsproj", "vbproj", "vcxproj", "props", "targets",
                "resx", "nuspec", "wsdl", "rss", "atom",
            ],
            "xml",
        )
    },
    dynamic("INI", "source.ini", &["ini", "cfg", "conf", "editorconfig", ".editorconfig", ".gitconfig", ".gitattributes", ".npmrc", "desktop"], "ini"),
    dynamic("Properties", "source.java-properties", &["properties"], "properties"),
    // Its colors come from VS Code's `dotenv` grammar rules (`dotenv.rs`); the properties grammar is only for
    // the tree. `.env.*` via `def_index`.
    dynamic("Dotenv", "source.dotenv", &["env", ".env"], "properties"),
    dynamic(
        "Ignore",
        "source.ignore",
        &[".gitignore", ".dockerignore", ".npmignore", ".prettierignore", ".eslintignore", ".vscodeignore", "gitignore"],
        "gitignore",
    ),
    Def { injections: &[HTML_INJECTIONS, STYLE_ATTRIBUTE_INJECTION, BLADE_INJECTIONS], queries: &[HTML_TM, BLADE_TM], ..dynamic("Blade", "text.html.php.blade", &["blade.php"], "blade") },
    // One grammar for both (tree-sitter-jinja-dialects); text outside tags is HTML.
    Def { injections: &[TEMPLATE_HTML_INJECTION], queries: &[TWIG_TM], ..dynamic("Twig", "text.html.twig", &["twig", "html.twig"], "jinja") },
    Def { injections: &[TEMPLATE_HTML_INJECTION], queries: &[JINJA_TM], ..dynamic("Jinja", "text.html.jinja", &["jinja", "jinja2", "j2", "html.j2"], "jinja") },
    Def { queries: &[PRISMA_TM], ..dynamic("Prisma", "source.prisma", &["prisma"], "prisma") },
    Def { injections: &[HTML_INJECTIONS, STYLE_ATTRIBUTE_INJECTION, ASTRO_INJECTIONS], ..dynamic("Astro", "source.astro", &["astro"], "astro") },
    Def { injections: &[TEMPLATE_HTML_INJECTION], ..dynamic("Handlebars", "text.html.handlebars", &["hbs", "handlebars", "mustache"], "handlebars") },
    dynamic("Terraform", "source.hcl.terraform", &["tf", "tfvars", "hcl"], "terraform"),
    dynamic("Dockerfile", "source.dockerfile", &["dockerfile", "containerfile"], "dockerfile"),
    dynamic("Makefile", "source.makefile", &["mk", "mak", "makefile", "gnumakefile"], "make"),
    dynamic("CMake", "source.cmake", &["cmake", "cmakelists.txt"], "cmake"),
    dynamic("PowerShell", "source.powershell", &["ps1", "psm1", "psd1"], "powershell"),
    dynamic("Batch", "source.batchfile", &["bat", "cmd"], "batch"),
    dynamic("GLSL", "source.glsl", &["glsl", "vert", "frag", "geom", "comp", "tesc", "tese"], "glsl"),
    dynamic("HLSL", "source.hlsl", &["hlsl", "hlsli", "fx", "fxh"], "hlsl"),
    dynamic("Diff", "source.diff", &["diff", "patch"], "diff"),
    // Embedded language only: contents of `/../` regexes and `/** */` comments in JS/TS.
    Def { queries: &[REGEX_TM], ..dynamic("Regex", "", &[], "regex") },
    Def { queries: &[JSDOC_TM], ..dynamic("JSDoc", "", &[], "jsdoc") },
    // Embedded language only: contents of Python raw strings, MagicRegExp scope.
    Def { queries: &[REGEX_PYTHON_TM], ..dynamic("Regex (Python)", "", &[], "regex") },
];

/// Tree-sitter capture name → TextMate scope. Captures not in the table are retried
/// without their last segment (`function.method.call` → `function.method` → `function`).
const SCOPES: &[(&str, &str)] = &[
    ("attribute", "entity.other.attribute-name"),
    ("attribute.support", "support.attribute"),
    ("boolean", "constant.language"),
    ("comment", "comment"),
    ("comment.documentation", "comment.block.documentation"),
    ("constant", "variable.other.constant"),
    ("constant.builtin", "constant.language"),
    ("constant.support", "support.constant"),
    ("constructor", "entity.name.type"),
    ("escape", "constant.character.escape"),
    ("function", "entity.name.function"),
    ("function.builtin", "support.function"),
    ("function.macro", "entity.name.function.macro"),
    ("function.magic", "support.function.magic"),
    ("keyword", "keyword"),
    ("label", "entity.name.label"),
    ("module", "entity.name.namespace"),
    ("module.reference", "support.other.namespace"),
    ("namespace", "entity.name.namespace"),
    ("number", "constant.numeric"),
    ("operator", "keyword.operator"),
    ("property", "variable.other.property"),
    ("punctuation", "punctuation"),
    ("punctuation.arguments.begin", "punctuation.definition.arguments.begin.bracket.round"),
    ("punctuation.arguments.end", "punctuation.definition.arguments.end.bracket.round"),
    ("punctuation.array.begin", "punctuation.section.array.begin"),
    ("punctuation.array.end", "punctuation.section.array.end"),
    ("punctuation.interpolation", "punctuation.definition.variable"),
    // Nested scopes (parent first, space-separated): themes that don't style the leaf use the parent's style.
    ("punctuation.delimiter.namespace", "support.other.namespace punctuation.separator.inheritance"),
    ("punctuation.delimiter.namespace.definition", "entity.name.type.namespace punctuation.separator.inheritance"),
    ("string", "string"),
    // ponytail: closing quotes are also `.begin` (query anchors ignore anonymous nodes); themes style
    // begin/end the same. Need a difference → capture `string.delimiter.end` from a position pattern.
    ("string.delimiter", "string punctuation.definition.string.begin"),
    ("string.special", "string.regexp"),
    ("string.special.key", "support.type.property-name"),
    // `.php`: themes have a dedicated selector `variable.language punctuation.definition.variable.php`.
    ("punctuation.variable", "variable punctuation.definition.variable.php"),
    ("punctuation.variable.builtin", "variable.language punctuation.definition.variable.php"),
    ("tag", "entity.name.tag"),
    ("tag.error", "invalid"),
    ("type", "entity.name.type"),
    ("type.alias", "entity.other.alias"),
    ("type.class", "entity.name.type.class"),
    ("type.inherited", "entity.other.inherited-class"),
    ("type.namespace", "entity.name.type.namespace"),
    ("variable", "variable"),
    ("variable.builtin", "variable.language"),
    ("variable.parameter", "variable.parameter"),
    // Old-style (nvim-treesitter) capture names still used by some grammar queries.
    ("character", "string"),
    ("character.special", "constant.character.escape"),
    ("conditional", "keyword"),
    ("delimiter", "punctuation"),
    ("error", "invalid"),
    ("exception", "keyword"),
    ("field", "variable.other.property"),
    ("float", "constant.numeric"),
    ("include", "keyword"),
    ("method", "entity.name.function"),
    ("parameter", "variable.parameter"),
    ("preproc", "keyword"),
    ("repeat", "keyword"),
    ("storageclass", "keyword"),
    // Markdown and other markup.
    ("markup.bold", "markup.bold"),
    ("markup.heading", "markup.heading"),
    ("markup.italic", "markup.italic"),
    ("markup.link", "markup.underline.link"),
    ("markup.raw", "markup.inline.raw"),
    ("text.emphasis", "markup.italic"),
    ("text.literal", "markup.inline.raw"),
    ("text.reference", "markup.underline.link"),
    ("text.strong", "markup.bold"),
    ("text.title", "markup.heading"),
    ("text.uri", "markup.underline.link"),
];

impl Language {
    /// Has a `tags.scm` query, so `Syntax::symbols` can fill the outline.
    pub fn has_tags(&self) -> bool {
        self.tags.is_some()
    }
}

/// Scopes from `@tm.` captures in `TM_QUERIES` (`""` for `@tm.none`).
fn textmate_scopes() -> &'static [&'static str] {
    static SCOPES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut out: Vec<&'static str> = vec![""];
        let mut langs: Vec<&str> = DEFS.iter().map(|d| d.lang).filter(|l| !l.is_empty()).collect();
        langs.dedup();
        for query in TM_QUERIES {
            for piece in query.split("@tm.").skip(1) {
                let name = piece.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))).next().unwrap_or("");
                let scope = name.replace("__", " ");
                let variants: Vec<String> = match scope.contains(".LANG") {
                    true => langs.iter().map(|l| scope.replace(".LANG", &format!(".{l}"))).collect(),
                    false => vec![scope],
                };
                for scope in variants {
                    if name != "none" && !out.contains(&scope.as_str()) {
                        out.push(Box::leak(scope.into_boxed_str()));
                    }
                }
            }
        }
        out
    });
    &SCOPES
}

/// Scopes from the capture table, `@tm.` queries, and the PHP scanner, without context variants.
fn base_scopes() -> impl Iterator<Item = &'static str> {
    let textmate = textmate_scopes().iter().copied().filter(|s| !s.is_empty());
    SCOPES.iter().map(|(_, s)| *s).chain(textmate).chain(phpdoc::SCOPES.iter().copied()).chain(php::SCOPES.iter().copied()).chain(sql::scopes()).chain(scss::SCOPES.iter().copied()).chain(python::scopes()).chain(dotenv::SCOPES.iter().copied()).chain([STRING_BEGIN, STRING_END])
}

/// All TextMate scopes `Syntax::highlights` can return, without the language root
/// (`highlights` prepends `Def::root`) and without duplicates.
pub fn scopes() -> impl Iterator<Item = &'static str> {
    let mut seen = HashSet::new();
    base_scopes().chain(php::context_scopes()).filter(move |s| seen.insert(*s))
}

fn scope_for(capture: &str) -> Option<&'static str> {
    if let Some(name) = capture.strip_prefix("tm.") {
        let scope = if name == "none" { String::new() } else { name.replace("__", " ") };
        return textmate_scopes().iter().find(|s| **s == scope).copied();
    }
    let mut name = capture;
    loop {
        if let Some((_, scope)) = SCOPES.iter().find(|(c, _)| *c == name) {
            return Some(scope);
        }
        name = &name[..name.rfind('.')?];
    }
}

/// Compiles the highlight query (and `tags`, if not empty) for grammar `ts`.
fn compile(name: &'static str, ts: tree_sitter::Language, query: &str, tags: &str, injections: &str, indent_after_colon: bool) -> Result<Language, String> {
    let query = Query::new(&ts, query).map_err(|e| format!("invalid query: {e}"))?;
    let scopes: Vec<_> = query.capture_names().iter().map(|c| scope_for(c)).collect();
    if let Some(c) = query.capture_names().iter().zip(&scopes).find(|(c, s)| c.starts_with("tm.") && s.is_none()) {
        return Err(format!("capture @{} is not from a query in TM_QUERIES", c.0));
    }
    if !scopes.iter().any(Option::is_some) {
        return Err("query has no highlight captures".into());
    }
    let optional = |source: &str, what: &str| match source.is_empty() {
        true => Ok(None),
        false => Query::new(&ts, source).map(Some).map_err(|e| format!("invalid {what} query: {e}")),
    };
    let tags = optional(tags, "tags")?;
    let injections = optional(injections, "injections")?;
    Ok(Language { name, root: "", ts, query, scopes, indent_after_colon, tags, injections })
}

/// Grammar number `i`, loaded when first requested. Failures (library missing or broken) are also
/// remembered: not retried until the application restarts.
fn load(i: usize) -> &'static Result<Language, String> {
    static CACHE: LazyLock<Vec<OnceLock<Result<Language, String>>>> =
        LazyLock::new(|| DEFS.iter().map(|_| OnceLock::new()).collect());
    CACHE[i].get_or_init(|| {
        let d = &DEFS[i];
        match d.source {
            Source::Builtin(grammar, queries) => {
                let language = compile(d.name, grammar(), &d.query_source(queries), &d.tags.concat(), &d.injections.concat(), d.indent_after_colon);
                Ok(Language { root: d.root, ..language.unwrap_or_else(|e| panic!("{}: {e}", d.name)) })
            }
            Source::Dynamic(library) => {
                #[cfg(feature = "bundled-grammars")]
                if let Some((grammar, query)) = grammars::bundled(library) {
                    return compile_dynamic(d, grammar.into(), &query);
                }
                let file = grammar_file(library);
                let dirs = GRAMMAR_DIRS.get().map(Vec::as_slice).unwrap_or_default();
                let path = dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file());
                let path = path.ok_or_else(|| format!("grammar {file} is not installed"))?;
                let (ts, query) = load_grammar(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                compile_dynamic(d, ts, &query).map_err(|e| format!("{}: {e}", path.display()))
            }
        }
    })
}

/// Compiles a dynamic grammar: query from its library + additions from `Def`.
fn compile_dynamic(d: &Def, ts: tree_sitter::Language, query: &str) -> Result<Language, String> {
    let language = compile(d.name, ts, &[query, &d.query_source(d.queries)].concat(), "", &d.injections.concat(), d.indent_after_colon)?;
    Ok(Language { root: d.root, ..language })
}

impl Def {
    /// Query pieces concatenated, `.LANG` replaced by this language's scope suffix.
    fn query_source(&self, parts: &[&str]) -> String {
        let query = parts.concat();
        match self.lang.is_empty() {
            true => query,
            false => query.replace(".LANG", &format!(".{}", self.lang)),
        }
    }
}

static GRAMMAR_DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Folders where grammar libraries are looked up, in order. Called once at application start,
/// before the first file is opened.
pub fn set_grammar_dirs(dirs: Vec<PathBuf>) {
    let _ = GRAMMAR_DIRS.set(dirs);
}

/// Names of dynamically loaded grammar libraries (= features of the `grammars` crate), without duplicates (Twig
/// and Jinja are one library).
pub fn dynamic_grammars() -> impl Iterator<Item = &'static str> {
    let mut seen = HashSet::new();
    DEFS.iter()
        .filter_map(|d| match d.source {
            Source::Dynamic(library) => Some(library),
            Source::Builtin(..) => None,
        })
        .filter(move |l| seen.insert(*l))
}

/// Grammar library file name: `php.dll` on Windows, `php.so` / `php.dylib` on other OSes.
pub fn grammar_file(library: &str) -> String {
    format!("{library}.{}", std::env::consts::DLL_EXTENSION)
}

/// Loads a grammar library: the tree-sitter language and its highlight query. The library is never
/// unloaded because the language points to static tables inside it.
pub fn load_grammar(path: &Path) -> Result<(tree_sitter::Language, String), String> {
    type GrammarFn = unsafe extern "C" fn() -> *const ();
    type HighlightsFn = unsafe extern "C" fn(*mut usize) -> *const u8;
    // SAFETY: the library is built by the `grammars` crate with the two functions above. Loading a library from
    // the grammar folder is the same as installing an extension: its code is trusted.
    unsafe {
        let lib = libloading::Library::new(path).map_err(|e| e.to_string())?;
        let grammar = *lib.get::<GrammarFn>(b"tubruk_grammar").map_err(|e| e.to_string())?;
        let highlights = *lib.get::<HighlightsFn>(b"tubruk_highlights").map_err(|e| e.to_string())?;
        let mut len = 0;
        let ptr = highlights(&mut len);
        let query = std::str::from_utf8(std::slice::from_raw_parts(ptr, len)).map_err(|e| e.to_string())?.to_string();
        let ts = tree_sitter::Language::new(tree_sitter_language::LanguageFn::from_raw(grammar));
        let abi = ts.abi_version();
        if !(tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION).contains(&abi) {
            return Err(format!("grammar ABI {abi} is not supported"));
        }
        std::mem::forget(lib);
        Ok((ts, query))
    }
}

/// Loads and checks a grammar library (used by `cargo grammars`): ABI matches and its query
/// compiles and colors something.
/// Additional queries from `DEFS` are checked too.
pub fn verify_grammar(path: &Path) -> Result<(), String> {
    let (ts, query) = load_grammar(path)?;
    let library = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    match DEFS.iter().find(|d| matches!(d.source, Source::Dynamic(l) if l == library)) {
        Some(d) => compile_dynamic(d, ts, &query).map(|_| ()),
        None => compile("", ts, &query, "", "", false).map(|_| ()),
    }
}

/// `files.associations` patterns (glob → language id), in priority order.
static ASSOCIATIONS: RwLock<Vec<(globset::GlobMatcher, String)>> = RwLock::new(Vec::new());

/// Installs the user's `files.associations`, like VS Code: patterns containing `/` are matched against the absolute
/// path, others against the file name; path patterns and longer patterns come first. Unknown
/// language ids (e.g. `plaintext`) make the file plain text.
// ponytail: only for files opened afterwards, and the LSP `languageId` still comes from the extension.
pub fn set_associations(associations: &BTreeMap<String, String>) {
    let mut list: Vec<(&String, &String)> = associations.iter().collect();
    list.sort_by_key(|(glob, _)| (Reverse(glob.contains('/')), Reverse(glob.len())));
    let build = |glob: &str| globset::GlobBuilder::new(glob).case_insensitive(true).literal_separator(true).build().ok();
    let list = list.into_iter().filter_map(|(glob, id)| Some((build(glob)?.compile_matcher(), id.clone()))).collect();
    *ASSOCIATIONS.write().unwrap_or_else(|e| e.into_inner()) = list;
}

/// Language id from `files.associations` for this file.
fn associated(path: &Path, name: &str) -> Option<String> {
    let full = path.to_string_lossy().replace('\\', "/");
    let list = ASSOCIATIONS.read().unwrap_or_else(|e| e.into_inner());
    list.iter().find(|(glob, _)| glob.is_match(if glob.glob().glob().contains('/') { full.as_str() } else { name })).map(|(_, id)| id.clone())
}

/// Language id from `files.associations` for `path`, if a pattern matches.
pub fn associated_language(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    associated(path, &name)
}

/// `DEFS` index from a language name, its extension, or a VS Code language id.
fn def_named(token: &str) -> Option<usize> {
    let token = token.trim().to_ascii_lowercase();
    // VS Code ids that differ from the names and extensions in `DEFS`.
    let token = match token.as_str() {
        "javascriptreact" => "jsx",
        "typescriptreact" => "tsx",
        "shellscript" => "sh",
        "ignore" => ".gitignore",
        "jinja-html" | "django-html" | "django-txt" => "jinja",
        t => t,
    };
    DEFS.iter().position(|d| d.name.eq_ignore_ascii_case(token)).or_else(|| DEFS.iter().position(|d| d.extensions.contains(&token)))
}

/// `DEFS` index for this file: `files.associations`, double suffixes (`x.blade.php` is not PHP),
/// `.env.*` (`.env.local` is not extension `local`), extension, then the whole file name.
fn def_index(path: &Path) -> Option<usize> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if let Some(id) = associated(path, &name) {
        return def_named(&id);
    }
    let find = |key: &str| DEFS.iter().position(|d| d.extensions.contains(&key));
    let parts: Vec<&str> = name.split('.').collect();
    let double = (parts.len() > 2).then(|| find(&parts[parts.len() - 2..].join("."))).flatten();
    let dotenv = (name == ".env" || name.starts_with(".env.")).then(|| find(".env")).flatten();
    let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("");
    double.or(dotenv).or_else(|| find(ext).filter(|_| !ext.is_empty())).or_else(|| find(&name))
}

/// Language with a grammar for this file, if any and its grammar can be loaded. Grammar and
/// queries are loaded on first use.
pub fn language_for(path: &Path) -> Option<&'static Language> {
    load(def_index(path)?).as_ref().ok()
}

/// Why this file has no highlighting although its language is known (e.g. grammar library not yet
/// installed). `None` if the grammar is loaded or the language is genuinely unknown.
pub fn missing_grammar(path: &Path) -> Option<&'static str> {
    load(def_index(path)?).as_ref().err().map(String::as_str)
}

/// Language from a name in source code (`lang="ts"`, Markdown code block ```` ```rust ````): language
/// name or its extension, case-insensitive.
pub fn language_named(token: &str) -> Option<&'static Language> {
    load(def_named(token)?).as_ref().ok()
}

/// Scopes per byte range of `text` as language `lang` (name or extension, e.g. a chat code
/// block); empty if the language is unknown.
pub fn highlight_text(lang: &str, text: &str) -> Vec<(Range<usize>, &'static str)> {
    // A PHP snippet without `<?php` (common in chat answers) is just HTML text to the `php` grammar.
    let lang = match def_named(lang).map(|i| DEFS[i].name) {
        Some("PHP") if !text.contains("<?") => "PHP (code)",
        _ => lang,
    };
    let Some(language) = language_named(lang) else { return Vec::new() };
    let rope = Rope::from_str(text);
    Syntax::new(language).highlights(&rope, 0..rope.len_bytes())
}

/// Language name for display, based on extension or file name.
pub fn language_name(path: &Path) -> &'static str {
    def_index(path).map_or("Plain Text", |i| DEFS[i].name)
}

/// Comment markers of a language (like `comments` in VS Code's language configuration).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comments {
    /// Line comment (`//`, `#`, `--`); `None`: Toggle Line Comment uses the block comment.
    pub line: Option<&'static str>,
    pub block: Option<(&'static str, &'static str)>,
}

type Block = Option<(&'static str, &'static str)>;
const C_BLOCK: Block = Some(("/*", "*/"));
const HTML_BLOCK: Block = Some(("<!--", "-->"));

/// (language name in `DEFS`, line comment, block comment). Embedded-only languages (Markdown
/// Inline, JSDoc, Regex) are deliberately absent: their comments follow the parent language.
const COMMENTS: &[(&[&str], Option<&str>, Block)] = &[
    (
        &[
            "Rust", "JavaScript", "TypeScript", "TypeScript JSX", "Go", "C", "C++", "CUDA", "Objective-C", "C#", "Java", "Kotlin",
            "Scala", "Groovy", "Swift", "Dart", "PHP", "PHP (code)", "Protocol Buffers", "Less", "SCSS", "GLSL", "HLSL", "JSON",
        ],
        Some("//"),
        C_BLOCK,
    ),
    (&["Zig", "Prisma"], Some("//"), None),
    (&["F#"], Some("//"), Some(("(*", "*)"))),
    (&["CSS"], None, C_BLOCK),
    (&["Python", "Shell", "YAML", "TOML", "Ruby", "R", "Elixir", "Dockerfile", "Makefile", "GraphQL", "Dotenv", "Ignore", "Properties"], Some("#"), None),
    (&["Nix", "Terraform"], Some("#"), C_BLOCK),
    (&["CMake"], Some("#"), Some(("#[[", "]]"))),
    (&["PowerShell"], Some("#"), Some(("<#", "#>"))),
    (&["INI"], Some(";"), None),
    (&["SQL"], Some("--"), C_BLOCK),
    (&["Lua"], Some("--"), Some(("--[[", "]]"))),
    (&["Haskell", "Elm"], Some("--"), Some(("{-", "-}"))),
    (&["Erlang"], Some("%"), None),
    (&["OCaml", "OCaml Interface"], None, Some(("(*", "*)"))),
    (&["Batch"], Some("REM"), None),
    (&["HTML", "HTML (PHP)", "XML", "Markdown", "Vue", "Svelte", "Astro"], None, HTML_BLOCK),
    (&["Blade"], None, Some(("{{--", "--}}"))),
    (&["Twig", "Jinja"], None, Some(("{#", "#}"))),
    (&["Handlebars"], None, Some(("{{!--", "--}}"))),
    (&["Embedded Template"], None, Some(("<%#", "%>"))),
];

/// Comment markers of the language named `name` (`Language::name` / `language_name`).
pub fn comments(name: &str) -> Option<Comments> {
    COMMENTS.iter().find(|(names, ..)| names.contains(&name)).map(|&(_, line, block)| Comments { line, block })
}

const BRACKETS: [(&str, &str); 3] = [("(", ")"), ("[", "]"), ("{", "}")];

/// Bracket tokens in `tree` that intersect `range` (including those touching its
/// ends), in position order: (byte range, kind). Subtrees outside `range` are skipped.
fn bracket_tokens(tree: &Tree, range: Range<usize>, out: &mut Vec<(Range<usize>, &'static str)>) {
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        if node.start_byte() > range.end {
            break;
        }
        if node.child_count() > 0 {
            // First child ending at/after `range.start`; if none, skip this node.
            if cursor.goto_first_child_for_byte(range.start.saturating_sub(1)).is_some() {
                continue;
            }
        } else if node.end_byte() >= range.start && !node.is_named() && !node.is_missing() && node.start_byte() < node.end_byte() {
            let kind = node.kind();
            // Interpolation openers (`${`, `#{`) are recorded as `${`.
            let interpolation = kind.len() > 1 && kind.ends_with('{') && !kind.starts_with('{');
            let token = BRACKETS.iter().flat_map(|&(o, c)| [o, c]).find(|b| *b == kind).or(interpolation.then_some("${"));
            if let Some(token) = token {
                out.push((node.byte_range(), token));
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
}

/// Level of each bracket token (see [`Syntax::bracket_levels`]). A closer that doesn't match the
/// top opener closes the matching opener below it; the skipped ones, and openers that are never
/// closed, become unpaired.
fn bracket_levels(tokens: &[(Range<usize>, &'static str)]) -> Vec<(usize, Option<u32>)> {
    let mut out: Vec<(usize, Option<u32>)> = Vec::new();
    // Openers still open: (expected closer, its index in `out` if colored).
    let mut open: Vec<(&str, Option<usize>)> = Vec::new();
    for (range, kind) in tokens {
        let (start, kind) = (range.start, *kind);
        // Level = colored openers still open (interpolation doesn't add a level).
        let level = open.iter().filter(|(_, i)| i.is_some()).count() as u32;
        if let Some(&(_, close)) = BRACKETS.iter().find(|(o, _)| *o == kind) {
            out.push((start, Some(level)));
            open.push((close, Some(out.len() - 1)));
        } else if !BRACKETS.iter().any(|(_, c)| *c == kind) {
            open.push(("}", None));
        } else {
            match open.iter().rposition(|(c, _)| *c == kind) {
                Some(i) => {
                    for (_, skipped) in open.drain(i + 1..) {
                        if let Some(j) = skipped {
                            out[j].1 = None;
                        }
                    }
                    if let Some((_, Some(j))) = open.pop() {
                        out.push((start, out[j].1));
                    }
                }
                None => out.push((start, None)),
            }
        }
    }
    for (_, unclosed) in open {
        if let Some(j) = unclosed {
            out[j].1 = None;
        }
    }
    out
}

/// Ranges (bytes, sorted, non-overlapping) whose structure differs between `old` (already given the
/// edit) and `new`, plus the edited ranges: old results outside these ranges remain valid.
fn changed_ranges(old: &Tree, new: &Tree, edited: Option<Range<usize>>) -> Vec<Range<usize>> {
    let mut changed: Vec<Range<usize>> = old.changed_ranges(new).map(|r| r.start_byte..r.end_byte).chain(edited).collect();
    changed.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in changed {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// `r` intersects one of `ranges`, including ones that only touch at its ends.
fn touches(ranges: &[Range<usize>], r: &Range<usize>) -> bool {
    ranges.iter().any(|c| r.start <= c.end && r.end >= c.start)
}

/// Updates `tokens` (belonging to the old tree, already shifted by the edit) for the new tree: tokens that
/// intersect `changed` are re-collected from `new`, the rest are kept as is.
fn update_bracket_tokens(tokens: &mut Vec<(Range<usize>, &'static str)>, new: &Tree, changed: &[Range<usize>]) {
    tokens.retain(|(t, _)| !touches(changed, t));
    for r in changed {
        bracket_tokens(new, r.clone(), tokens);
    }
    tokens.sort_by_key(|(t, _)| t.start);
    tokens.dedup_by_key(|(t, _)| t.start);
}

/// Symbol definition from the `tags.scm` query, for the outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    /// Kind from the `@definition.<kind>` capture: `function`, `method`, `class`, `interface`,
    /// `module`, `macro`, `constant`, ...
    pub kind: &'static str,
    /// Range of the whole definition and of its name (bytes; `Editor::symbols` converts them to chars).
    pub range: Range<usize>,
    pub name_range: Range<usize>,
    /// Index of the nearest enclosing symbol in the same list (e.g. the class owning a method).
    pub parent: Option<usize>,
}

/// Body of `Syntax::symbols`: runs the `tags.scm` query on `tree`.
fn symbols_in(query: &'static Query, tree: &Tree, rope: &Rope) -> Vec<Symbol> {
    let names = query.capture_names();
    let text = |node: Node| rope.byte_slice(node.byte_range()).chunks().map(str::as_bytes);
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), text);
    let mut found = Vec::new();
    while let Some(m) = matches.next() {
        let mut def = None;
        let mut name = None;
        for c in m.captures() {
            match names[c.index as usize] {
                "name" => name = Some(c.node.byte_range()),
                n => def = n.strip_prefix("definition.").map(|kind| (kind, c.node.byte_range())).or(def),
            }
        }
        if let (Some((kind, range)), Some(name_range)) = (def, name) {
            found.push((m.pattern_index, Symbol { name: rope.byte_slice(name_range.clone()).to_string(), kind, range, name_range, parent: None }));
        }
    }
    // One node can match several patterns (a function inside `impl` matches both the method
    // and the function pattern): the first in the query wins.
    found.sort_by_key(|(pattern, s)| (s.range.start, Reverse(s.range.end), *pattern));
    found.dedup_by(|b, a| a.1.range == b.1.range);
    let mut out: Vec<Symbol> = Vec::with_capacity(found.len());
    // Stack of symbols still enclosing the current position.
    let mut open: Vec<usize> = Vec::new();
    for (_, mut s) in found {
        while open.last().is_some_and(|&i| out[i].range.end < s.range.end) {
            open.pop();
        }
        s.parent = open.last().copied();
        open.push(out.len());
        out.push(s);
    }
    out
}

/// Syntax tree of one document. Edits are recorded via `edit`; the (incremental) re-parse only
/// happens when the result is needed, so several consecutive edits need just one parse.
pub struct Syntax {
    language: &'static Language,
    parser: Parser,
    tree: Option<Tree>,
    stale: bool,
    /// Embedded languages, recomputed every time the text is re-parsed.
    injections: Option<Vec<Injection>>,
    /// Injections before the edit (trees and ranges already given the same edit as the main
    /// tree): old trees for incremental parsing of their contents.
    previous: Vec<Injection>,
    /// Brackets of the whole document and their levels (`bracket_levels`), recomputed after parsing.
    brackets: Option<Vec<(usize, Option<u32>)>>,
    /// Bracket tokens of the whole document (`bracket_tokens`). Shifted on every edit and updated per
    /// parse only in the changed ranges, so typing doesn't walk the whole tree.
    tokens: Option<Vec<(Range<usize>, &'static str)>>,
    /// Top-level injection query matches (`injection_matches`), shifted and updated per parse
    /// like `tokens`.
    found: Option<Vec<Found>>,
    /// Union of ranges edited since the last parse (bytes, positions after the edit).
    edited: Option<Range<usize>>,
    /// The first parse is running on another thread (`parse_job`): meanwhile there is no tree
    /// (empty highlights/brackets/symbols) and no synchronous parse. An edit cancels it.
    pending: bool,
}

/// Tree produced by `Syntax::parse_job`, installed via `Syntax::finish_parse`.
pub struct Parsed(Tree);

/// Contents of `@injection.content`, parsed by its own grammar with document offsets. Patterns with
/// `#set! injection.combined` merge all their nodes into one document (HTML in PHP files).
struct Injection {
    ranges: Vec<Range<usize>>,
    language: &'static Language,
    tree: Tree,
    /// `#set! injection.inherit`: text not colored by the embedded grammar keeps its parent's
    /// color (Markdown heading text stays `markup.heading`) instead of being cleared.
    inherit: bool,
    /// An edit touched its range since it was parsed (only for `Syntax::previous`).
    dirty: bool,
}

/// Reads the rope in chunks for the tree-sitter parser. `swap`: the byte at a given offset is read as
/// another byte (the quotes of `style="a: b"` become `{` `}`), offsets stay the same.
fn reader<'a>(rope: &'a Rope, swap: &'a [(usize, &'static [u8])]) -> impl FnMut(usize, Point) -> &'a [u8] + 'a {
    let len = rope.len_bytes();
    move |byte, _| {
        if let Some((_, b)) = swap.iter().find(|(at, _)| *at == byte) {
            return b;
        }
        if byte >= len {
            return &[];
        }
        let (chunk, start, _, _) = rope.chunk_at_byte(byte);
        let chunk = &chunk.as_bytes()[byte - start..];
        let next = swap.iter().filter(|(at, _)| *at > byte).map(|(at, _)| at - byte).min();
        &chunk[..next.unwrap_or(chunk.len()).min(chunk.len())]
    }
}

/// One injection query match.
#[derive(Clone)]
struct Found {
    /// The `@injection.content` node.
    content: Range<usize>,
    /// Union of all captures of the match (contents + context like the `lang` attribute): an edit anywhere
    /// inside it can change the match result.
    extent: Range<usize>,
    pattern: usize,
    language: &'static Language,
    /// `#set! injection.combined`
    combined: bool,
}

/// Matches of the injection query `language` in `tree` whose `extent` intersects `range`
/// (including touching ones), in position order.
fn injection_matches(language: &Language, tree: &Tree, rope: &Rope, range: Range<usize>, out: &mut Vec<Found>) {
    let Some(query) = &language.injections else { return };
    let content = query.capture_index_for_name("injection.content");
    let named = query.capture_index_for_name("injection.language");
    let text = |node: Node| rope.byte_slice(node.byte_range()).chunks().map(str::as_bytes);
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(range.start.saturating_sub(1)..range.end.saturating_add(1));
    let mut matches = cursor.matches(query, tree.root_node(), text);
    let first = out.len();
    while let Some(m) = matches.next() {
        let Some(node) = m.captures().iter().find(|c| Some(c.index) == content).map(|c| c.node) else { continue };
        let extent = m.captures().iter().map(|c| c.node.start_byte()).min().unwrap_or(0)..m.captures().iter().map(|c| c.node.end_byte()).max().unwrap_or(0);
        if !touches(std::slice::from_ref(&range), &extent) {
            continue;
        }
        let settings = query.property_settings(m.pattern_index);
        let name = match settings.iter().find(|p| &*p.key == "injection.language").and_then(|p| p.value.as_deref()) {
            Some(name) => name.to_string(),
            None => match m.captures().iter().find(|c| Some(c.index) == named) {
                Some(c) => rope.byte_slice(c.node.byte_range()).to_string(),
                None => continue,
            },
        };
        let Some(injected) = language_named(&name) else { continue };
        let combined = settings.iter().any(|p| &*p.key == "injection.combined");
        out.push(Found { content: node.byte_range(), extent, pattern: m.pattern_index, language: injected, combined });
    }
    out[first..].sort_by_key(|f| (f.extent.start, f.extent.end, f.content.start, f.pattern));
}

/// Updates `found` (belonging to the old tree, already shifted by the edit) for the new tree, like
/// `update_bracket_tokens`.
fn update_injection_matches(found: &mut Vec<Found>, language: &Language, new: &Tree, rope: &Rope, changed: &[Range<usize>]) {
    found.retain(|f| !touches(changed, &f.extent));
    for r in changed {
        injection_matches(language, new, rope, r.clone(), found);
    }
    found.sort_by_key(|f| (f.extent.start, f.extent.end, f.content.start, f.pattern));
    found.dedup_by(|a, b| (&a.extent, &a.content, a.pattern) == (&b.extent, &b.content, b.pattern));
}

/// Parses the contents of each injection match in `found` (from `injection_matches` over `tree`), and also injections
/// inside them (CSS in HTML in PHP) up to depth 3. A node matched by several patterns
/// uses the last pattern whose language is known. Patterns with `#set! injection.block` contain
/// CSS declarations without a block (`style="a: b"`): the quotes on either side are parsed as `{` `}`,
/// because tree-sitter-css only accepts a final declaration without `;` inside a block.
/// `previous`: injections before the edit; those with the same language and an intersecting range are used
/// as the old tree (incremental parse, single use).
// ponytail: only top-level matches are incremental (`Syntax::found`); embedded languages inside
// embedded languages are re-queried in full on every parse.
fn find_injections(language: &Language, rope: &Rope, depth: usize, previous: &mut Vec<Injection>, matches: &[Found]) -> Vec<Injection> {
    let mut olds = Olds::new(std::mem::take(previous));
    let out = injections_in(language, rope, depth, &mut olds, matches);
    *previous = olds.items.into_iter().flatten().collect();
    out
}

/// Injections before the edit, each handed out once. Untouched ones are found by their place
/// (`by_place`); a search through all of them per injection is quadratic in a file with thousands
/// (Markdown inlines, JSDoc comments).
struct Olds {
    items: Vec<Option<Injection>>,
    /// (language, start of the first range, end of the last) → index of an injection the edit left alone.
    by_place: HashMap<(usize, usize, usize), usize>,
}

impl Olds {
    fn new(previous: Vec<Injection>) -> Self {
        let mut by_place = HashMap::new();
        for (i, p) in previous.iter().enumerate().filter(|(_, p)| !p.dirty) {
            by_place.entry(Self::place(p.language, p.ranges.iter().cloned())).or_insert(i);
        }
        Self { items: previous.into_iter().map(Some).collect(), by_place }
    }

    fn place(language: &Language, mut ranges: impl DoubleEndedIterator<Item = Range<usize>> + Clone) -> (usize, usize, usize) {
        (language as *const Language as usize, ranges.clone().next().map_or(0, |r| r.start), ranges.next_back().map_or(0, |r| r.end))
    }

    /// The old injection for `ranges` (parsed as `span`): the untouched one with exactly these ranges, otherwise
    /// the first of the same language touching `span`.
    fn take(&mut self, language: &Language, ranges: impl DoubleEndedIterator<Item = Range<usize>> + Clone, span: Range<usize>) -> Option<Injection> {
        let same = |p: &Injection| std::ptr::eq(p.language, language) && !p.dirty && p.ranges.iter().cloned().eq(ranges.clone());
        let exact = self.by_place.get(&Self::place(language, ranges.clone())).copied().filter(|&i| self.items[i].as_ref().is_some_and(same));
        let at = exact.or_else(|| {
            self.items.iter().position(|p| {
                p.as_ref().is_some_and(|p| {
                    let p_span = p.ranges.first().map_or(0, |r| r.start)..p.ranges.last().map_or(0, |r| r.end);
                    std::ptr::eq(p.language, language) && p_span.start <= span.end && span.start <= p_span.end
                })
            })
        })?;
        self.items[at].take()
    }
}

fn injections_in(language: &Language, rope: &Rope, depth: usize, previous: &mut Olds, matches: &[Found]) -> Vec<Injection> {
    let Some(query) = &language.injections else { return Vec::new() };
    let point = |byte: usize| {
        let row = rope.byte_to_line(byte);
        Point::new(row, byte - rope.line_to_byte(row))
    };
    let node_range = |r: &Range<usize>| tree_sitter::Range { start_byte: r.start, end_byte: r.end, start_point: point(r.start), end_point: point(r.end) };
    // (range, pattern, language, combined)
    let mut found: Vec<(Vec<tree_sitter::Range>, usize, &'static Language, bool)> = Vec::new();
    // Contents → its index in `found` (the non-combined ones).
    let mut by_content: HashMap<(usize, usize), usize> = HashMap::new();
    for m in matches {
        if m.combined {
            match found.iter_mut().find(|f| f.3 && f.1 == m.pattern) {
                Some(f) => f.0.push(node_range(&m.content)),
                None => found.push((vec![node_range(&m.content)], m.pattern, m.language, true)),
            }
            continue;
        }
        match by_content.get(&(m.content.start, m.content.end)).map(|&i| &mut found[i]) {
            Some(f) if f.1 < m.pattern => (f.1, f.2) = (m.pattern, m.language),
            Some(_) => {}
            None => {
                by_content.insert((m.content.start, m.content.end), found.len());
                found.push((vec![node_range(&m.content)], m.pattern, m.language, false));
            }
        }
    }
    found.sort_by_key(|f| f.0[0].start_byte);
    let mut parser = Parser::new();
    let mut out = Vec::new();
    for (ranges, pattern, language, _) in found {
        let mut parsed = ranges.clone();
        let mut swap = Vec::new();
        if query.property_settings(pattern).iter().any(|p| &*p.key == "injection.block") {
            let r = &mut parsed[0];
            let quote = |at: usize| at < rope.len_bytes() && matches!(rope.byte(at), b'"' | b'\'');
            if r.start_byte == 0 || !quote(r.start_byte - 1) || !quote(r.end_byte) || r.start_point.column == 0 {
                continue;
            }
            swap = vec![(r.start_byte - 1, &b"{"[..]), (r.end_byte, &b"}"[..])];
            r.start_byte -= 1;
            r.start_point.column -= 1;
            r.end_byte += 1;
            r.end_point.column += 1;
        }
        if parser.set_language(&language.ts).is_err() || parser.set_included_ranges(&parsed).is_err() {
            continue;
        }
        let span = |r: &[Range<usize>]| r.first().map_or(0, |r| r.start)..r.last().map_or(0, |r| r.end);
        let new = span(&parsed.iter().map(|r| r.start_byte..r.end_byte).collect::<Vec<_>>());
        let old = previous.take(language, ranges.iter().map(|r| r.start_byte..r.end_byte), new);
        let same = |o: &Injection| !o.dirty && o.ranges.iter().cloned().eq(ranges.iter().map(|r| r.start_byte..r.end_byte));
        let tree = match old {
            // Contents untouched by the edit: its tree remains valid, no parse (re-parsing contents that are
            // full of ERROR, e.g. HTML in a Python raw string, can't be incremental).
            Some(o) if same(&o) => o.tree,
            old => {
                // An incremental parse can differ from a fresh parse (found via random edit
                // tests) for combined injections whose range list changed (HTML in PHP) and
                // for the Markdown inline grammar (italic/bold markers); both are parsed from scratch.
                let old = old.as_ref().filter(|o| o.ranges.len() == 1 && ranges.len() == 1 && language.name != "Markdown Inline").map(|o| &o.tree);
                let Some(tree) = parser.parse_with_options(&mut reader(rope, &swap), old, None) else { continue };
                tree
            }
        };
        let nested = if depth < 3 && language.injections.is_some() {
            let mut matches = Vec::new();
            injection_matches(language, &tree, rope, 0..usize::MAX, &mut matches);
            injections_in(language, rope, depth + 1, previous, &matches)
        } else {
            Vec::new()
        };
        let inherit = query.property_settings(pattern).iter().any(|p| &*p.key == "injection.inherit");
        out.push(Injection { ranges: ranges.iter().map(|r| r.start_byte..r.end_byte).collect(), language, tree, inherit, dirty: false });
        out.extend(nested);
    }
    out
}

/// `scss::pieces` for SCSS captures (also SCSS embedded in Vue), clipped to `range`.
// ponytail: SCSS-specific additions keyed by language name, like PHP.
fn scss_pieces(language: &Language, node: Node, scope: &str, rope: &Rope, range: Range<usize>, spans: &mut Vec<(usize, usize, usize, &'static str)>) {
    let r = node.byte_range();
    let text = || rope.byte_slice(r.clone()).to_string();
    let pieces = match language.name {
        "SCSS" => scss::pieces(node.kind(), scope, text),
        "Less" => scss::less_pieces(scope, text),
        _ => return,
    };
    for (d, scope) in pieces {
        let (s, e) = ((r.start + d.start).max(range.start), (r.start + d.end).min(range.end));
        if s < e {
            spans.push((s, e, usize::MAX, scope));
        }
    }
}

/// `<root> <scope>` scopes (also `<parent> <scope>` for `inherit` injections) already created,
/// so `highlights` can keep returning `&'static str`.
// ponytail: never cleared; its contents are bounded (languages × scopes ever shown).
static ROOTED: LazyLock<Mutex<HashMap<(&'static str, &'static str), &'static str>>> = LazyLock::new(Default::default);

fn with_root(rooted: &mut HashMap<(&'static str, &'static str), &'static str>, root: &'static str, scope: &'static str) -> &'static str {
    if root.is_empty() {
        return scope;
    }
    rooted.entry((root, scope)).or_insert_with(|| Box::leak(format!("{root} {scope}").into_boxed_str()))
}

const STRING_BEGIN: &str = "string punctuation.definition.string.begin";
const STRING_END: &str = "string punctuation.definition.string.end";

/// Opening and closing quotes of generic `string` captures (`"`, `'''`, `f'`, `@"`) become
/// `punctuation.definition.string.begin/end`, like TextMate grammars: themes like Dracula
/// color quotes differently from the contents. Quotes from `@tm.`/PHP queries win because their pattern comes
/// later (`pattern` = the pattern of its string capture).
// ponytail: prefixes (`b`, `r`, `f`, `@`, `$`) go with the opening quote, although VS Code sometimes gives them
// `storage.type.string`; character literals are skipped because VS Code grammars vary (Rust without
// `punctuation.definition.string`, C with). Need a difference → per-language rules.
fn quote_pieces(language: &Language, node: Node, scope: &str, rope: &Rope, range: Range<usize>, pattern: usize, spans: &mut Vec<(usize, usize, usize, &'static str)>) {
    // VS Code's Rust grammar gives quotes `punctuation.definition.string.rust` (no begin/end),
    // so the quotes take the string color.
    if language.root == "source.python" {
        let mut push = |p: Range<usize>, scope| {
            let (s, e) = (p.start.max(range.start), p.end.min(range.end));
            if s < e {
                spans.push((s, e, pattern, scope));
            }
        };
        return python::pieces(node, scope, rope, &mut push);
    }
    // GraphQL descriptions are doc comments, their quotes aren't split. Prisma quotes
    // (`string.quoted.double.start.prisma`) take the string color.
    // `parent()` walks from the root (expensive, called per capture): checked last.
    if scope != "string"
        || matches!(language.root, "source.rust" | "source.prisma")
        || matches!(node.kind(), "char_literal" | "character_literal" | "rune_literal")
        || node.parent().is_some_and(|p| p.kind() == "description")
    {
        return;
    }
    let r = node.byte_range();
    let b = |i: usize| rope.byte(i);
    let mut i = r.start;
    while i < r.end && i - r.start < 3 && matches!(b(i).to_ascii_lowercase(), b'b' | b'r' | b'u' | b'f' | b'l' | b'8' | b'@' | b'$') {
        i += 1;
    }
    if i >= r.end || !matches!(b(i), b'"' | b'\'' | b'`') {
        return;
    }
    let quote = b(i);
    let run = (i..r.end).take_while(|&j| b(j) == quote).count();
    // `""` empty string, `"""` triple quote.
    let quotes = if run >= 3 { 3 } else { 1 };
    let open = r.start..i + quotes;
    let mut push = |p: Range<usize>, scope| {
        let (s, e) = (p.start.max(range.start), p.end.min(range.end));
        if s < e {
            spans.push((s, e, pattern, scope));
        }
    };
    push(open.clone(), STRING_BEGIN);
    let close = r.end.saturating_sub(quotes)..r.end;
    if close.start >= open.end && close.clone().all(|j| b(j) == quote) {
        push(close, STRING_END);
    }
}

impl Syntax {
    pub fn new(language: &'static Language) -> Self {
        let mut parser = Parser::new();
        parser.set_language(&language.ts).expect("grammar version matches tree-sitter");
        Self { language, parser, tree: None, stale: true, injections: None, previous: Vec::new(), brackets: None, tokens: None, found: None, edited: None, pending: false }
    }

    /// The first parse as a job for another thread (large files: ~300 ms per 2.5 MB), over
    /// a copy of the rope (cheap). `None` if the tree already exists or is being built. Until
    /// `finish_parse`, `Syntax` has no tree and doesn't parse synchronously.
    pub fn parse_job(&mut self, rope: &Rope) -> Option<impl FnOnce() -> Option<Parsed> + Send + use<>> {
        if self.tree.is_some() || self.pending {
            return None;
        }
        self.pending = true;
        let ts: &'static tree_sitter::Language = &self.language.ts;
        let rope = rope.clone();
        Some(move || {
            let mut parser = Parser::new();
            parser.set_language(ts).ok()?;
            parser.parse_with_options(&mut reader(&rope, &[]), None, None).map(Parsed)
        })
    }

    /// Installs the result of `parse_job`. Ignored if the text was edited since (an edit cancels the job, the next
    /// parse is synchronous as usual). `true` if installed.
    pub fn finish_parse(&mut self, parsed: Parsed) -> bool {
        if !std::mem::take(&mut self.pending) {
            return false;
        }
        self.tree = Some(parsed.0);
        self.stale = false;
        (self.injections, self.brackets, self.tokens, self.found, self.edited) = (None, None, None, None, None);
        self.previous.clear();
        true
    }

    /// The tree is being built on another thread (`parse_job`).
    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn language(&self) -> &'static Language {
        self.language
    }

    /// Indented syntax tree, one node per line (`field: kind "leaf text"`); a helper for
    /// writing queries (`cargo run -p xtask -- tree <file>`).
    pub fn dump_tree(&mut self, rope: &Rope) -> String {
        let mut out = String::new();
        let Some(tree) = self.tree(rope) else { return out };
        let mut cursor = tree.walk();
        let mut depth = 0;
        loop {
            let node = cursor.node();
            let field = cursor.field_name().map(|f| format!("{f}: ")).unwrap_or_default();
            let kind = if node.is_named() { node.kind().to_string() } else { format!("{:?}", node.kind()) };
            let leaf = if node.child_count() == 0 && node.is_named() { format!(" {:?}", rope.byte_slice(node.byte_range()).to_string()) } else { String::new() };
            out += &format!("{}{field}{kind}{leaf}\n", "  ".repeat(depth));
            if cursor.goto_first_child() {
                depth += 1;
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return out;
                }
                depth -= 1;
            }
        }
    }

    /// Records the replacement of char range `chars` with `text`. `rope` is the text before the edit.
    pub fn edit(&mut self, rope: &Rope, chars: Range<usize>, text: &str) {
        self.stale = true;
        // The parse result from the other thread is stale; the next parse is synchronous.
        self.pending = false;
        if let Some(injections) = self.injections.take() {
            self.previous = injections;
        }
        let Some(tree) = &mut self.tree else {
            self.previous.clear();
            return;
        };
        let point = |byte: usize| {
            let row = rope.byte_to_line(byte);
            Point::new(row, byte - rope.line_to_byte(row))
        };
        let start_byte = rope.char_to_byte(chars.start);
        let old_end_byte = rope.char_to_byte(chars.end);
        let start_position = point(start_byte);
        let new_end_position = match text.rfind('\n') {
            Some(i) => Point::new(start_position.row + text.matches('\n').count(), text.len() - i - 1),
            None => Point::new(start_position.row, start_position.column + text.len()),
        };
        let edit = InputEdit {
            start_byte,
            old_end_byte,
            new_end_byte: start_byte + text.len(),
            start_position,
            old_end_position: point(old_end_byte),
            new_end_position,
        };
        tree.edit(&edit);
        let shift = |b: usize| match b {
            b if b <= edit.start_byte => b,
            b if b >= edit.old_end_byte => b - edit.old_end_byte + edit.new_end_byte,
            _ => edit.new_end_byte,
        };
        // Tokens/matches touching the deleted range are re-collected from `edited` after the parse.
        let outside = |r: &Range<usize>| r.end < edit.start_byte || r.start > edit.old_end_byte;
        if let Some(tokens) = &mut self.tokens {
            tokens.retain(|(t, _)| outside(t));
            for (t, _) in tokens.iter_mut().filter(|(t, _)| t.start > edit.old_end_byte) {
                *t = shift(t.start)..shift(t.end);
            }
        }
        if let Some(found) = &mut self.found {
            found.retain(|f| outside(&f.extent));
            for f in found.iter_mut().filter(|f| f.extent.start > edit.old_end_byte) {
                f.extent = shift(f.extent.start)..shift(f.extent.end);
                f.content = shift(f.content.start)..shift(f.content.end);
            }
        }
        let edited = self.edited.take().map(|r| shift(r.start)..shift(r.end));
        self.edited = Some(edited.as_ref().map_or(edit.start_byte, |r| r.start.min(edit.start_byte))..edited.map_or(edit.new_end_byte, |r| r.end.max(edit.new_end_byte)));
        for injection in &mut self.previous {
            let (first, last) = (injection.ranges.first().map_or(0, |r| r.start), injection.ranges.last().map_or(0, |r| r.end));
            injection.dirty |= edit.start_byte <= last && first <= edit.old_end_byte;
            injection.tree.edit(&edit);
            for r in &mut injection.ranges {
                *r = shift(r.start)..shift(r.end);
            }
        }
    }

    /// Many [`Self::edit`]s follow (Replace All, formatting): forget what each edit would otherwise shift
    /// (every bracket token and injection, per edit). The tree stays and is re-parsed incrementally; the rest
    /// is collected again from it once.
    pub fn forget_caches(&mut self) {
        (self.injections, self.tokens, self.found) = (None, None, None);
        self.previous.clear();
    }

    /// Text replaced without an edit list (undo/redo): full re-parse.
    // ponytail: undo triggers a full parse (O(n)); store edits in the undo snapshot if large files feel slow.
    pub fn reset(&mut self) {
        self.pending = false;
        self.tree = None;
        self.stale = true;
        self.injections = None;
        self.previous.clear();
        self.tokens = None;
        self.found = None;
    }

    // ponytail: the incremental parse after an edit runs synchronously on the UI thread (a few ms); only
    // the first parse of a large file goes through `parse_job` on another thread.
    fn tree(&mut self, rope: &Rope) -> Option<&Tree> {
        if self.stale && !self.pending {
            let old = self.tree.take();
            self.tree = self.parser.parse_with_options(&mut reader(rope, &[]), old.as_ref(), None);
            self.stale = false;
            self.injections = None;
            self.brackets = None;
            let edited = self.edited.take();
            match (&old, &self.tree) {
                (Some(old), Some(new)) if self.tokens.is_some() || self.found.is_some() => {
                    let changed = changed_ranges(old, new, edited);
                    if let Some(tokens) = &mut self.tokens {
                        update_bracket_tokens(tokens, new, &changed);
                    }
                    if let Some(found) = &mut self.found {
                        update_injection_matches(found, self.language, new, rope, &changed);
                    }
                }
                _ => (self.tokens, self.found) = (None, None),
            }
        }
        self.tree.as_ref()
    }

    /// `()` `[]` `{}` brackets starting in `range` (bytes) with their nesting level, for
    /// bracket pair colorization: (byte, level), `None` if unpaired. Like VS
    /// Code, all bracket kinds are counted together. Brackets inside strings or comments aren't
    /// separate tokens, so they're excluded; interpolation openers (`${`, `#{`) are paired
    /// with `}` but not colored.
    // ponytail: tokens are re-collected only in changed ranges, but levels are recomputed
    // for all tokens on every parse (O(brackets)); and only the main tree: brackets in embedded
    // languages (`<script>`, Markdown code blocks) are not colored.
    pub fn bracket_levels(&mut self, rope: &Rope, range: Range<usize>) -> &[(usize, Option<u32>)] {
        self.tree(rope);
        let Some(tree) = &self.tree else { return &[] };
        let tokens = self.tokens.get_or_insert_with(|| {
            let mut tokens = Vec::new();
            bracket_tokens(tree, 0..usize::MAX, &mut tokens);
            tokens
        });
        let all = self.brackets.get_or_insert_with(|| bracket_levels(tokens));
        let first = all.partition_point(|b| b.0 < range.start);
        let last = all.partition_point(|b| b.0 < range.end);
        &all[first..last]
    }

    /// TextMate scopes for byte range `range`: sorted, non-overlapping pieces.
    /// Parts without a scope are not returned.
    pub fn highlights(&mut self, rope: &Rope, range: Range<usize>) -> Vec<(Range<usize>, &'static str)> {
        let language = self.language;
        if self.tree(rope).is_none() {
            return Vec::new();
        }
        let tree = self.tree.as_ref().expect("parsed above");
        let (previous, found) = (&mut self.previous, &mut self.found);
        let injections = &*self.injections.get_or_insert_with(|| {
            let found = found.get_or_insert_with(|| {
                let mut found = Vec::new();
                injection_matches(language, tree, rope, 0..usize::MAX, &mut found);
                found
            });
            find_injections(language, rope, 0, previous, found)
        });
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());
        let text = |node: Node| rope.byte_slice(node.byte_range()).chunks().map(str::as_bytes);
        let mut captures = cursor.captures(&language.query, tree.root_node(), text);
        let mut spans = Vec::new();
        // ponytail: PHP-specific additions keyed by language name; other languages need it → a field in `Language`.
        let php = language.name == "PHP";
        // Ranges whose inner captures are replaced by scanner pieces (regex strings).
        let mut replaced = Vec::new();
        let mut regexes = Vec::new();
        // SQL files: VS Code's SQL grammar rules (`sql.rs`) replace the tree-sitter query. The tree
        // is only used to start scanning at the beginning of a top-level statement (block comments and
        // strings aren't cut) without scanning the whole file.
        let sql_file = language.name == "SQL";
        let dotenv_file = language.name == "Dotenv";
        if dotenv_file {
            let first = rope.byte_to_line(range.start);
            let last = rope.byte_to_line(range.end.min(rope.len_bytes()));
            for line in first..=last.min(rope.len_lines().saturating_sub(1)) {
                let start = rope.line_to_byte(line);
                let text = rope.line(line).to_string();
                for (r, scope) in dotenv::line_spans(text.lines().next().unwrap_or_default()) {
                    let (s, e) = ((start + r.start).max(range.start), (start + r.end).min(range.end));
                    if s < e {
                        spans.push((s, e, 0, scope));
                    }
                }
            }
        }
        if sql_file {
            let root = tree.root_node();
            let mut walk = root.walk();
            let top: Vec<_> = root.children(&mut walk).map(|n| n.byte_range()).collect();
            let from = top.iter().find(|r| r.end > range.start).map_or(range.start, |r| r.start.min(range.start));
            let to = top.iter().find(|r| r.end >= range.end).map_or(rope.len_bytes(), |r| r.end.max(range.end));
            for (r, scope) in sql::file_spans(&rope.byte_slice(from..to).to_string()) {
                let (s, e) = ((from + r.start).max(range.start), (from + r.end).min(range.end));
                if s < e {
                    spans.push((s, e, 0, scope));
                }
            }
        }
        while !sql_file && !dotenv_file && let Some((m, i)) = captures.next() {
            let capture = m.captures()[*i];
            let Some(scope) = language.scopes[capture.index as usize] else { continue };
            let r = capture.node.byte_range();
            let (start, end) = (r.start.max(range.start), r.end.min(range.end));
            if start < end {
                spans.push((start, end, m.pattern_index, scope));
            }
            scss_pieces(language, capture.node, scope, rope, range.clone(), &mut spans);
            quote_pieces(language, capture.node, scope, rope, range.clone(), m.pattern_index, &mut spans);
            if php && let Some((pieces, replace)) = php::pieces(capture.node, scope, || rope.byte_slice(r.clone()).to_string()) {
                if !replace.is_empty() {
                    regexes.push(r.clone());
                }
                replaced.extend(replace.into_iter().map(|g| r.start + g.start..r.start + g.end));
                for (d, scope) in pieces {
                    let (s, e) = ((r.start + d.start).max(range.start), (r.start + d.end).min(range.end));
                    if s < e {
                        spans.push((s, e, usize::MAX, scope));
                    }
                }
            }
        }
        if php {
            spans.retain(|&(s, e, p, _)| p == usize::MAX || !replaced.iter().any(|o| o.start <= s && e <= o.end && (s, e) != (o.start, o.end)));
            for span in &mut spans {
                span.3 = php::context(tree.root_node(), span.0, span.3, &regexes);
            }
        }
        // Outer nodes are painted first and then overwritten by inner nodes; for the same node, the later
        // pattern overwrites.
        let mut rooted = ROOTED.lock().unwrap_or_else(|e| e.into_inner());
        // Per byte: (root of the coloring language, scope).
        let mut paint: Vec<Option<(&'static str, &'static str)>> = vec![None; range.len()];
        // `base`: parent color for `inherit` injections (a copy of `paint` from index `.1` on: only the piece being
        // colored, a copy of the whole range per piece is quadratic); its scope is stacked in front of
        // the embedded grammar's scope, so styles the inner scope doesn't set are inherited (inline code in
        // a Markdown heading stays bold).
        type Paint = Option<(&'static str, &'static str)>;
        let fill = |paint: &mut [Paint], root: &'static str, mut spans: Vec<(usize, usize, usize, &'static str)>, base: Option<(&[Paint], usize)>, rooted: &mut HashMap<_, _>| {
            spans.sort_by_key(|&(start, end, pattern, _)| (start, Reverse(end), pattern));
            for (start, end, _, scope) in spans {
                for i in start - range.start..end - range.start {
                    paint[i] = match (scope.is_empty(), base.and_then(|(b, at)| b[i - at])) {
                        (true, _) => None,
                        (false, Some((_, parent))) => Some((root, with_root(rooted, parent, scope))),
                        (false, None) => Some((root, scope)),
                    };
                }
            }
        };
        fill(&mut paint, language.root, spans, None, &mut rooted);
        // Injection contents: the parent grammar's color (e.g. string) is cleared (except `inherit`), then
        // colored by its own grammar.
        let pieces = injections.iter().flat_map(|i| i.ranges.iter().map(move |r| (i, r)));
        for (injection, r) in pieces.filter(|(_, r)| r.start < range.end && range.start < r.end) {
            let (start, end) = (r.start.max(range.start), r.end.min(range.end));
            if !injection.inherit {
                paint[start - range.start..end - range.start].fill(None);
            }
            let mut cursor = QueryCursor::new();
            cursor.set_byte_range(start..end);
            let mut captures = cursor.captures(&injection.language.query, injection.tree.root_node(), text);
            let mut spans = Vec::new();
            while let Some((m, i)) = captures.next() {
                let capture = m.captures()[*i];
                let Some(scope) = injection.language.scopes[capture.index as usize] else { continue };
                let r = capture.node.byte_range();
                let (s, e) = (r.start.max(start), r.end.min(end));
                if s < e {
                    spans.push((s, e, m.pattern_index, scope));
                }
                scss_pieces(injection.language, capture.node, scope, rope, start..end, &mut spans);
                quote_pieces(injection.language, capture.node, scope, rope, start..end, m.pattern_index, &mut spans);
            }
            let root = if injection.language.root.is_empty() { language.root } else { injection.language.root };
            let at = start - range.start;
            let base = injection.inherit.then(|| paint[at..end - range.start].to_vec());
            fill(&mut paint, root, spans, base.as_deref().map(|b| (b, at)), &mut rooted);
        }
        let mut out: Vec<(Range<usize>, (&'static str, &'static str))> = Vec::new();
        for (i, scope) in paint.into_iter().enumerate() {
            let byte = range.start + i;
            match (scope, out.last_mut()) {
                (Some(s), Some((r, last))) if r.end == byte && *last == s => r.end += 1,
                (Some(s), _) => out.push((byte..byte + 1, s)),
                (None, _) => {}
            }
        }
        out.into_iter().map(|(r, (root, scope))| (r, with_root(&mut rooted, root, scope))).collect()
    }

    /// Symbol definitions in the document, in position order. Empty if the grammar has no `tags.scm`.
    pub fn symbols(&mut self, rope: &Rope) -> Vec<Symbol> {
        self.symbols_job(rope).map_or_else(Vec::new, |job| job())
    }

    /// `symbols` as a job that can run on another thread: the tree is parsed here
    /// (owner thread), the expensive `tags.scm` query (~150 ms per 50k lines) inside the closure
    /// over a copy of the tree and rope (both cheap to clone). `None` without `tags.scm`/tree.
    pub fn symbols_job(&mut self, rope: &Rope) -> Option<impl FnOnce() -> Vec<Symbol> + Send + use<>> {
        let language: &'static Language = self.language;
        let query = language.tags.as_ref()?;
        let tree = self.tree(rope)?.clone();
        let rope = rope.clone();
        Some(move || symbols_in(query, &tree, &rope))
    }

    /// Nested byte ranges enclosing `range`, from the smallest (larger than
    /// `range`) up to the whole document: each ancestor node, and before nodes enclosed by brackets
    /// or quotes, just their contents (without edge whitespace). For Expand Selection.
    pub fn enclosing_ranges(&mut self, rope: &Rope, range: Range<usize>) -> Vec<Range<usize>> {
        const PAIRS: [(&str, &str); 6] = [("(", ")"), ("[", "]"), ("{", "}"), ("\"", "\""), ("'", "'"), ("`", "`")];
        let Some(tree) = self.tree(rope) else { return Vec::new() };
        let mut node = tree.root_node().descendant_for_byte_range(range.start, range.end);
        let mut out: Vec<Range<usize>> = Vec::new();
        let mut push = |r: Range<usize>| {
            let wider = r.start <= range.start && r.end >= range.end && r != range;
            if wider && out.last().is_none_or(|last| r.start <= last.start && r.end >= last.end && r != *last) {
                out.push(r);
            }
        };
        while let Some(n) = node {
            let count = n.child_count();
            if count >= 2
                && let (Some(first), Some(last)) = (n.child(0), n.child(count - 1))
                && !first.is_named()
                && PAIRS.contains(&(first.kind(), last.kind()))
                && first.end_byte() < last.start_byte()
            {
                // Contents without edge whitespace: `{ x; }` → `x;`.
                let (mut start, mut end) = (first.end_byte(), last.start_byte());
                while start < end && rope.byte(start).is_ascii_whitespace() {
                    start += 1;
                }
                while end > start && rope.byte(end - 1).is_ascii_whitespace() {
                    end -= 1;
                }
                push(start..end);
            }
            push(n.byte_range());
            node = n.parent();
        }
        out
    }

    /// Comment markers at `byte`: the innermost embedded language that has comment markers
    /// (`<script>` in Vue → `//`, `<style>` → `/* */`, text outside `<?php` → `<!-- -->`), otherwise
    /// the document language. HTML embedded by a template (Twig, Handlebars, Markdown HTML blocks) keeps
    /// using the template's comments, like VS Code.
    pub fn comments_at(&mut self, rope: &Rope, byte: usize) -> Option<Comments> {
        let language = self.language;
        self.languages_at(rope, byte)
            .into_iter()
            .filter(|(_, name)| *name != "HTML")
            .filter_map(|(len, name)| Some((len, comments(name)?)))
            .min_by_key(|(len, _)| *len)
            .map(|(_, c)| c)
            .or_else(|| comments(language.name))
    }

    /// Name of the innermost language at `byte`: the embedded language containing it (smallest range), or
    /// the file's language.
    pub fn language_at(&mut self, rope: &Rope, byte: usize) -> &'static str {
        let host = self.language.name;
        self.languages_at(rope, byte).into_iter().min_by_key(|(len, _)| *len).map_or(host, |(_, name)| name)
    }

    /// Embedded languages whose range contains `byte`: (range length, language name).
    fn languages_at(&mut self, rope: &Rope, byte: usize) -> Vec<(usize, &'static str)> {
        let language = self.language;
        self.tree(rope);
        let Some(tree) = &self.tree else { return Vec::new() };
        let (previous, found) = (&mut self.previous, &mut self.found);
        let injections = self.injections.get_or_insert_with(|| {
            let found = found.get_or_insert_with(|| {
                let mut found = Vec::new();
                injection_matches(language, tree, rope, 0..usize::MAX, &mut found);
                found
            });
            find_injections(language, rope, 0, previous, found)
        });
        injections.iter().filter_map(|i| Some((i.ranges.iter().find(|r| r.start <= byte && byte < r.end)?.len(), i.language.name))).collect()
    }

    /// Bracket pair for the bracket at `byte`: (opening byte, closing byte). `None` if
    /// there's no bracket token there (e.g. `(` inside a string or comment).
    pub fn bracket_pair(&mut self, rope: &Rope, byte: usize) -> Option<(usize, usize)> {
        let tree = self.tree(rope)?;
        let node = tree.root_node().descendant_for_byte_range(byte, byte + 1)?;
        if node.start_byte() != byte || node.end_byte() != byte + 1 || node.is_named() {
            return None;
        }
        let kind = node.kind();
        let (target, forward) = BRACKETS.iter().find_map(|&(open, close)| {
            if kind == open {
                Some((close, true))
            } else if kind == close {
                Some((open, false))
            } else {
                None
            }
        })?;
        // One walk over the parent's children: `next_sibling`/`prev_sibling` each search the parent from
        // its first child, quadratic for the brackets of a long list.
        let parent = node.parent()?;
        let mut cursor = parent.walk();
        let (mut before, mut passed) = (None, false);
        for sibling in parent.children(&mut cursor) {
            if sibling.id() == node.id() {
                if !forward {
                    return before.map(|open| (open, byte));
                }
                passed = true;
            } else if sibling.kind() == target {
                if passed {
                    return Some((byte, sibling.start_byte()));
                }
                before = Some(sibling.start_byte());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_text_by_fence_name() {
        let spans = highlight_text("rust", "fn main() {}");
        assert!(spans.iter().any(|(r, s)| *r == (0..2) && s.contains("keyword")), "{spans:?}");
        assert!(highlight_text("no-such-language", "fn x").is_empty());
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn php_snippet_without_open_tag_is_highlighted() {
        let spans = highlight_text("php", "$total = (int) round($score / $weight);");
        assert!(scope_at(&spans, 1).is_some_and(|s| s.contains("variable")), "{spans:?}");
        let tagged = highlight_text("php", "<?php $a = 1;");
        assert!(scope_at(&tagged, 7).is_some_and(|s| s.contains("variable")), "{tagged:?}");
    }

    /// Scope at `byte` without its language root (`source.rust keyword` → `keyword`).
    fn scope_at(spans: &[(Range<usize>, &'static str)], byte: usize) -> Option<&'static str> {
        spans.iter().find(|(r, _)| r.contains(&byte)).map(|(_, s)| s.split_once(' ').map_or(*s, |(_, rest)| rest))
    }

    /// Old injection trees reused after an edit: the result must equal a parse from scratch,
    /// including edits that create, change, and remove injections (several edits at once).
    #[test]
    fn injections_after_edits_match_fresh_parse() {
        let cases: &[(&str, &str, &[(&str, &str, &str)])] = &[
            (
                "a.html",
                "<p>x</p>\n<style>a { color: red; }</style>\n<script>let a = 1;</script>\n<div style=\"b: c\"></div>\n",
                &[("red", "red", "blue"), ("let a", "let", "const"), ("</div>", "", "<script>f()</script>"), ("<style>", "<style>", "<x>")],
            ),
            (
                "a.md",
                "# Title *italic*\n\n```js\nlet a = 1;\n```\n\ntext `code` **bold**\n",
                &[("let a", "let", "var"), ("text", "text", "```css\na{}\n```\n"), ("```js", "```js", "```"), ("**bold**", "**", "_")],
            ),
        ];
        for (file, src, edits) in cases {
            let language = language_for(Path::new(file)).unwrap();
            let mut syntax = Syntax::new(language);
            let mut rope = Rope::from_str(src);
            syntax.highlights(&rope, 0..rope.len_bytes());
            for (i, (anchor, old, new)) in edits.iter().enumerate() {
                let text = rope.to_string();
                let at = text.find(anchor).unwrap_or_else(|| panic!("{file}: {anchor}"));
                let (start, end) = (rope.byte_to_char(at), rope.byte_to_char(at + old.len()));
                syntax.edit(&rope, start..end, new);
                rope.remove(start..end);
                rope.insert(start, new);
                // Odd edits are highlighted immediately, even ones pile up with the next edit.
                if i % 2 == 1 || i + 1 == edits.len() {
                    let fresh = Syntax::new(language).highlights(&rope, 0..rope.len_bytes());
                    assert_eq!(syntax.highlights(&rope, 0..rope.len_bytes()), fresh, "{file} after edit {i}:\n{rope}");
                }
            }
        }
    }

    #[test]
    fn untouched_injection_gets_its_own_old_tree_back() {
        let src = "*a* b\n\n*c* d\n";
        let rope = Rope::from_str(src);
        let mut syntax = Syntax::new(language_for(Path::new("a.md")).unwrap());
        syntax.highlights(&rope, 0..src.len());
        let injections = syntax.injections.take().unwrap();
        let second = injections.iter().rfind(|i| i.language.name == "Markdown Inline").unwrap();
        let (language, ranges) = (second.language, second.ranges.clone());
        assert!(ranges[0].start >= src.find("*c*").unwrap());
        let mut olds = Olds::new(injections);
        // The span touches every injection: the one with exactly these ranges wins, then it is used up.
        assert_eq!(olds.take(language, ranges.iter().cloned(), 0..src.len()).unwrap().ranges, ranges);
        assert_ne!(olds.take(language, ranges.iter().cloned(), 0..src.len()).unwrap().ranges, ranges);
        assert!(olds.take(language, ranges.iter().cloned(), 0..src.len()).is_none());
    }

    #[test]
    fn many_edits_without_caches_match_fresh_parse() {
        for (file, line, old, new) in [("a.md", "# T *i* `c` [x]\n\n", "*i*", "**bold**"), ("a.js", "f({a: [1, /x/]}); /** @type {X} */\n", "[1", "[(22)")] {
            let language = language_for(Path::new(file)).unwrap();
            let mut syntax = Syntax::new(language);
            let mut rope = Rope::from_str(&line.repeat(40));
            syntax.highlights(&rope, 0..rope.len_bytes());
            syntax.bracket_levels(&rope, 0..rope.len_bytes());
            syntax.forget_caches();
            // From the back, so earlier offsets stay valid.
            for i in (0..40).rev() {
                let at = rope.byte_to_char(i * line.len() + line.find(old).unwrap());
                syntax.edit(&rope, at..at + old.len(), new);
                rope.remove(at..at + old.len());
                rope.insert(at, new);
            }
            let mut fresh = Syntax::new(language);
            assert_eq!(syntax.highlights(&rope, 0..rope.len_bytes()), fresh.highlights(&rope, 0..rope.len_bytes()), "{file}");
            assert_eq!(syntax.bracket_levels(&rope, 0..rope.len_bytes()), fresh.bracket_levels(&rope, 0..rope.len_bytes()), "{file}");
        }
    }

    #[test]
    fn scopes_start_with_language_root() {
        let spans = |file: &str, src: &str| Syntax::new(language_for(Path::new(file)).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let full = |spans: &[(Range<usize>, &'static str)], byte: usize| spans.iter().find(|(r, _)| r.contains(&byte)).map(|(_, s)| *s);
        let s = spans("a.rs", "fn f() {}");
        assert_eq!(full(&s, 0), Some("source.rust keyword"));
        let src = "<style>p { color: red; }</style>";
        let s = spans("a.html", src);
        assert_eq!(full(&s, 1), Some("text.html.basic entity.name.tag"));
        assert!(full(&s, src.find("color").unwrap()).unwrap().starts_with("source.css "), "embedded language uses its own root");
        let src = "echo \"$HOME\"";
        assert!(full(&spans("a.sh", src), src.find("HOME").unwrap()).unwrap().starts_with("source.shell "));
    }

    #[test]
    fn jsx_tags_are_tags_not_variables() {
        let src = "const a = <div className=\"x\"><Foo.Bar>{y}</Foo.Bar><my-el /><svg:rect /></div>;";
        for (file, lang) in [("a.tsx", "tsx"), ("a.jsx", "js")] {
            let s = Syntax::new(language_for(Path::new(file)).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
            let at = |needle: &str| scope_at(&s, src.find(needle).unwrap()).map(str::to_string);
            let component = format!("entity.name.tag.{lang} support.class.component.{lang}");
            assert_eq!(at("div"), Some(format!("entity.name.tag.{lang}")), "{file}: {s:?}");
            assert_eq!(at("Foo"), Some(component.clone()));
            assert_eq!(at(".Bar"), Some(component.clone()), "dot in component name");
            assert_eq!(at("my-el"), Some(component));
            assert_eq!(at("svg"), Some(format!("entity.name.tag.namespace.{lang}")));
            assert_eq!(at("{y"), Some(format!("punctuation.section.embedded.begin.{lang}")));
        }
    }

    #[test]
    fn string_quotes_are_punctuation() {
        let check = |file: &str, src: &str, expect: &[(&str, Option<&str>)]| {
            let s = Syntax::new(language_for(Path::new(file)).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
            for &(needle, scope) in expect {
                assert_eq!(scope_at(&s, src.find(needle).unwrap()), scope, "{file} `{needle}`: {s:?}");
            }
        };
        let (begin, end) = (Some(STRING_BEGIN), Some(STRING_END));
        // Rust: quotes are `punctuation.definition.string.rust`, taking the string color (VS Code grammar).
        check("a.rs", r#"let a = "x";"#, &[("\"x", Some("string.quoted.double.rust punctuation.definition.string.rust"))]);
        check("a.py", "a = u'q'\nb = \"\"\"doc\"\"\"\nc = ''\n", &[
            ("u'", Some("storage.type.string.python")), ("'q", begin), ("q'", Some("string")), ("'\nb", end),
            ("\"\"\"doc", begin), ("doc", Some("string")), ("\"\"\"\nc", end),
            ("''", begin), ("'\n", end),
        ]);
    }

    #[test]
    fn python_like_vscode() {
        let src = concat!(
            "\"\"\"Doc.\"\"\"\n",
            "@dataclass(frozen=True)\n",
            "class P(Base, metaclass=M):\n",
            "    @property\n",
            "    def __init__(self, help: int, *args) -> None:\n",
            "        super().__init__(MAX_SIZE, x.__name__, file=1)\n",
            "        print(f\"{self.x!r:>4} {{y}}\", '%s and {0}' % x, 0x1F, 2j)  # TODO: z\n",
            "        return items[1:], list[str], len(a)\n",
        );
        let s = Syntax::new(language_for(Path::new("a.py")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        let param = "meta.function.parameters.python variable.parameter.function.language.python";
        assert_eq!(at("\"\"\"Doc"), Some("string.quoted.docstring.multi.python punctuation.definition.string.begin.python"));
        assert_eq!(at("@dataclass"), Some("meta.function.decorator.python entity.name.function.decorator.python"));
        assert_eq!(at("(frozen"), Some("meta.function.decorator.python"), "decorator argument doesn't take the name color");
        assert_eq!(at("frozen"), Some("meta.function-call.arguments.python variable.parameter.function-call.python"));
        assert_eq!(at("P("), Some("entity.name.type.class.python"));
        assert_eq!(at("Base"), Some("entity.other.inherited-class.python"));
        assert_eq!(at("metaclass"), Some("support.type.metaclass.python"));
        assert_eq!(at("property"), Some("meta.function.decorator.python support.type.python"));
        assert_eq!(at("__init__(self"), Some("support.function.magic.python"));
        assert_eq!(at("self,"), Some(&*format!("{param} variable.parameter.function.language.special.self.python")));
        assert_eq!(at("help"), Some(param), "parameter named like a builtin");
        assert_eq!(at("int,"), Some("support.type.python"));
        assert_eq!(at("args"), Some(param));
        assert_eq!(at("super"), Some("support.type.python"));
        assert_eq!(at("__init__(MAX"), Some("support.function.magic.python"));
        assert_eq!(at("MAX_SIZE"), Some("constant.other.caps.python"));
        assert_eq!(at("__name__"), Some("support.variable.magic.python"));
        assert_eq!(at("print"), Some("support.function.builtin.python"));
        assert_eq!(at("f\"{"), Some("storage.type.string.python"));
        assert_eq!(at("{self"), Some("meta.fstring.python constant.character.format.placeholder.other.python"));
        assert_eq!(at("self.x"), Some("variable.language.special.self.python"));
        assert_eq!(at("!r"), Some("meta.fstring.python storage.type.format.python"));
        assert_eq!(at("{{y"), Some("meta.fstring.python constant.character.escape.python"));
        assert_eq!(at("%s"), Some("meta.format.percent.python constant.character.format.placeholder.other.python"));
        assert_eq!(at("{0}"), Some("meta.format.brace.python constant.character.format.placeholder.other.python"));
        assert_eq!(at("0x1F"), Some("storage.type.number.python"));
        assert_eq!(at("j)"), Some("storage.type.imaginary.number.python"));
        assert_eq!(at("TODO"), Some("comment.line.number-sign.python keyword.codetag.notation.python"));
        assert_eq!(at(": z"), Some("comment"));
        assert_eq!(at(":]"), Some("meta.item-access.python meta.item-access.arguments.python punctuation.separator.slice.python"));
        assert_eq!(at("list["), Some("meta.item-access.python meta.indexed-name.python"));
        assert_eq!(at("len("), Some("support.function.builtin.python"));
        assert_eq!(at("a)
"), None, "plain name without scope");
    }

    #[test]
    fn detects_by_extension_case_insensitive() {
        assert_eq!(language_name(Path::new("src/main.RS")), "Rust");
        assert_eq!(language_name(Path::new("README")), "Plain Text");
        assert_eq!(language_for(Path::new("a.tsx")).unwrap().name, "TypeScript JSX");
        assert_eq!(language_for(Path::new("a.md")).unwrap().name, "Markdown");
        assert!(language_for(Path::new("a.txt")).is_none());
        assert_eq!(language_name(Path::new("docker/Dockerfile")), "Dockerfile");
        assert_eq!(language_name(Path::new("CMakeLists.txt")), "CMake", "file name wins over .txt");
        assert_eq!(language_name(Path::new("Makefile")), "Makefile");
        assert_eq!(language_name(Path::new("app/Http/Kernel.php")), "PHP");
        assert_eq!(language_name(Path::new("Foo.KT")), "Kotlin");
    }

    #[test]
    fn detects_double_suffix_dotenv_and_ignore_files() {
        let cases = [
            (".env", "Dotenv"),
            (".env.local", "Dotenv"),
            ("proj/.env.production", "Dotenv"),
            ("app.env", "Dotenv"),
            ("foo.envrc", "Plain Text"),
            ("x.blade.php", "Blade"),
            ("x.php", "PHP"),
            ("x.html.twig", "Twig"),
            ("x.twig", "Twig"),
            ("x.html.j2", "Jinja"),
            ("x.min.js", "JavaScript"),
            ("schema.prisma", "Prisma"),
            (".gitattributes", "INI"),
            (".npmrc", "INI"),
        ];
        for (file, name) in cases {
            assert_eq!(language_name(Path::new(file)), name, "{file}");
        }
        for file in [".gitignore", ".dockerignore", ".npmignore", ".prettierignore", ".eslintignore", ".vscodeignore"] {
            assert_eq!(language_name(Path::new(file)), "Ignore", "{file}");
        }
    }

    #[test]
    fn files_associations_override_detection() {
        // Global for all tests: the pattern is made unique so it doesn't hit other test files.
        let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(g, l)| (g.to_string(), l.to_string())).collect();
        set_associations(&map(&[
            ("**/assoc-templates/**/*.html", "jinja-html"),
            ("*.assoc-html", "html"),
            ("*.assoc.html", "plaintext"),
            ("*.assoc-tsx", "typescriptreact"),
        ]));
        assert_eq!(language_name(Path::new("D:\\proj\\assoc-templates\\a\\page.html")), "Jinja", "glob path, separator Windows");
        assert_eq!(language_name(Path::new("/proj/assoc-templates/page.HTML")), "Jinja", "case-insensitive");
        assert_eq!(language_name(Path::new("/proj/other/page.html")), "HTML");
        assert_eq!(language_name(Path::new("x.assoc-html")), "HTML");
        assert_eq!(language_name(Path::new("x.assoc.html")), "Plain Text", "unknown id = plain text");
        assert_eq!(language_name(Path::new("x.assoc-tsx")), "TypeScript JSX", "VS Code language id");
        assert_eq!(language_name(Path::new("/proj/assoc-templates/x.assoc.html")), "Jinja", "path pattern wins over name pattern");
    }

    #[test]
    fn builtin_queries_compile() {
        // All failures are reported at once (not stopping at the first grammar). Dynamic grammar
        // queries are checked by `cargo grammars` when their library is built.
        let broken: Vec<String> = DEFS
            .iter()
            .filter_map(|d| match d.source {
                Source::Builtin(grammar, queries) => compile(d.name, grammar(), &d.query_source(queries), &d.tags.concat(), &d.injections.concat(), false).err().map(|e| format!("{}: {e}", d.name)),
                Source::Dynamic(_) => None,
            })
            .collect();
        assert!(broken.is_empty(), "{broken:#?}");
    }

    #[test]
    fn highlights_with_built_dynamic_grammar() {
        // Needs the output of `cargo grammars php`; skipped if not built yet.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/grammars").join(grammar_file("php"));
        if !path.is_file() {
            eprintln!("skipped: {} not built yet", path.display());
            return;
        }
        let (ts, query) = load_grammar(&path).unwrap();
        let def = DEFS.iter().find(|d| d.name == "PHP").unwrap();
        let language: &'static Language = Box::leak(Box::new(compile_dynamic(def, ts, &query).unwrap()));
        let rope = Rope::from_str("<?php function f($x) { return 1; }");
        let spans = Syntax::new(language).highlights(&rope, 0..rope.len_bytes());
        assert_eq!(scope_at(&spans, 6), Some("keyword"));
        assert_eq!(scope_at(&spans, 15), Some("entity.name.function"));

        // Scopes match VS Code's PHP TextMate grammar (queries/php.scm).
        let src = "<?php namespace App\\Api; use App\\Services\\Svc; use Facades\\DB; \
                   class A extends Base implements \\Foo\\I { function f(string $s): int { return $this->x ?? 'q' . (int) DB::t(\"SELECT n FROM {$t}\"); } }";
        let spans = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&spans, src.find(needle).unwrap());
        assert_eq!(at("App\\Api"), Some("entity.name.type.namespace"));
        assert_eq!(at("\\Api"), Some("entity.name.type.namespace punctuation.separator.inheritance"));
        assert_eq!(at("\\Services"), Some("support.other.namespace punctuation.separator.inheritance"));
        assert_eq!(at("Services"), Some("support.other.namespace"));
        assert_eq!(at("Svc"), Some("entity.name.type"));
        assert_eq!(at("DB;"), Some("entity.name.type"), "uppercase class name is not a constant");
        assert_eq!(at("A extends"), Some("entity.name.type.class"));
        assert_eq!(at("Base"), Some("entity.other.inherited-class"));
        assert_eq!(at("Foo"), Some("support.other.namespace"));
        assert_eq!(at("I {"), Some("entity.other.inherited-class"));
        assert_eq!(at("string $s"), Some("keyword"));
        assert_eq!(at("$s"), Some("variable punctuation.definition.variable.php"), "`$` belongs to the variable, not an operator");
        assert_eq!(at("$this"), Some("variable.language punctuation.definition.variable.php"));
        assert_eq!(at(": int"), Some("keyword.operator"));
        assert_eq!(at("->"), Some("keyword.operator"));
        assert_eq!(at("??"), Some("keyword.operator"));
        assert_eq!(at("'q"), Some("string punctuation.definition.string.begin"));
        assert_eq!(at("int)"), Some("keyword"));
        assert_eq!(at("DB::"), Some("entity.name.type"));
        assert_eq!(at("FROM"), Some("string source.sql keyword.other.DML.sql"), "SQL in string");
        assert_eq!(at("{$t}"), Some("string punctuation.definition.variable"), "interpolation stays PHP");

        let src = "<?php /** Total. @return int|Foo */ $x = 1;";
        let spans = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&spans, src.find(needle).unwrap());
        assert_eq!(at("Total"), Some("comment"));
        assert_eq!(at("@return"), Some("keyword.other.phpdoc"));
        assert_eq!(at("int|"), Some("keyword.other.type"));
        assert_eq!(at("Foo"), Some("support.class"));

        // Punctuation context, regex in strings, built-in constants, aliases, attributes, decimal points.
        let src = r#"<?php use A\B as C; #[Attr] function f() { $v = "x {$v}"; g($v, "y {$w}", '/^\d+$/', STR_PAD_LEFT, 1.5); new D($z); }"#;
        let spans = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&spans, src.find(needle).unwrap());
        assert_eq!(at("C;"), Some("entity.other.alias"));
        assert_eq!(at("Attr"), Some("support.attribute"));
        assert_eq!(at("$v ="), Some("variable punctuation.definition.variable.php"));
        assert_eq!(at("{$v}"), Some("string punctuation.definition.variable"));
        assert_eq!(at("$v, "), Some("meta.function-call variable punctuation.definition.variable.php"));
        assert_eq!(at("{$w}"), Some("meta.function-call string punctuation.definition.variable"));
        assert_eq!(at("'/^"), Some("meta.function-call string.regexp punctuation.definition.string.begin"));
        assert_eq!(at(r"\d"), Some("string.regexp constant.character.escape"), "regex replaces string escape");
        assert_eq!(at("+$"), Some("string.regexp keyword.operator.regexp"));
        assert_eq!(at("STR_PAD_LEFT"), Some("support.constant"));
        assert_eq!(at(".5"), Some("meta.function-call constant.numeric punctuation.separator.decimal.period"));
        assert_eq!(at("$z"), Some("meta.function-call variable punctuation.definition.variable.php"), "`new` argument");

        let src = r#"<?php $r = "/^{$p['k']}\d\.$/"; unset($u); $c = X::class;"#;
        let spans = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&spans, src.find(needle).unwrap());
        assert_eq!(at("\"/^"), Some("string.regexp punctuation.definition.string.begin"));
        assert_eq!(at("{$p"), Some("string.regexp punctuation.definition.variable"), "interpolation in regex");
        assert_eq!(at("'k'"), Some("string.regexp string punctuation.definition.string.begin"));
        assert_eq!(at(r"\d"), Some("string.regexp"), "`\\d` is not an escape in double quotes");
        assert_eq!(at(r"\."), Some("string.regexp constant.character.escape"));
        assert_eq!(at("$u"), Some("meta.function-call variable punctuation.definition.variable.php"), "`unset(..)`");
        assert_eq!(at("class;"), Some("keyword"));

        // Text outside `<?php ?>` is colored as one HTML document, CSS inside it too.
        let src = "<div class=\"a\"><?php echo 1; ?></div><style>p { color: red; }</style><p style=\"width: 1px\">";
        let spans = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&spans, src.find(needle).unwrap());
        assert_eq!(at("div"), Some("entity.name.tag"));
        assert_eq!(at("class"), Some("entity.other.attribute-name"));
        assert_eq!(at("echo"), Some("support.function"), "PHP code isn't overwritten by HTML");
        assert_eq!(at("div>"), Some("entity.name.tag"), "tag cut by PHP code is still recognized");
        assert_eq!(at("color"), Some("support.type.property-name"), "CSS in HTML in PHP");
        assert_eq!(at("width"), Some("string"), "`style` attribute in PHP stays a string, like VS Code");
    }

    #[test]
    fn injected_languages_highlight() {
        let spans = |language: &'static Language, src: &str| Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
        let html = language_for(Path::new("a.html")).unwrap();
        let src = "<style>a { color: red; }</style><script>let x = 1;</script><script lang=\"ts\">let y: number;</script>\
                   <p style=\"margin: 0; display:none\">";
        let s = spans(html, src);
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("color"), Some("support.type.property-name"), "CSS in <style>");
        assert_eq!(at("let x"), Some("keyword"), "JavaScript in <script>");
        assert_eq!(at("number"), Some("support.type.primitive.ts"), "TypeScript from lang=\"ts\"");
        assert_eq!(at("margin"), Some("support.type.property-name"), "CSS in style attribute");
        assert_eq!(at("display"), Some("support.type.property-name"), "last declaration without `;`");
        assert_eq!(at("none"), Some("support.constant.property-value"));
        assert_eq!(at("\"margin"), Some("string.quoted.double.html punctuation.definition.string.begin.html"), "quotes still belong to HTML");

        let md = language_for(Path::new("a.md")).unwrap();
        let src = "# A\n\n```rust\nfn f() {}\n```\n";
        let s = spans(md, src);
        assert_eq!(scope_at(&s, src.find("fn f").unwrap()), Some("keyword"), "Markdown code block");

        // Vue: dynamic grammar (bundled, or built by `cargo grammars vue`).
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/grammars").join(grammar_file("vue"));
        let vue = language_for(Path::new("a.vue")).or_else(|| {
            let (ts, query) = load_grammar(&path).ok()?;
            let def = DEFS.iter().find(|d| d.name == "Vue").unwrap();
            Some(&*Box::leak(Box::new(compile_dynamic(def, ts, &query).unwrap())))
        });
        let Some(vue) = vue else { return eprintln!("skipped: {} not built yet", path.display()) };
        let src = "<template><p :title=\"a.b\">{{ count + 1 }}</p></template>\n<script setup lang=\"ts\">const n: number = 1;</script>\n<style scoped>\n.card { position: relative; }\n</style>\n<style lang=\"scss\">.x { width: 1px; }</style>\n";
        let s = spans(vue, src);
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at(":title"), Some("punctuation.attribute-shorthand.bind.html.vue"), "directive Vue");
        assert_eq!(at("title="), Some("entity.other.attribute-name.html.vue"));
        assert_eq!(at("{{"), Some("expression.embedded.vue punctuation.definition.interpolation.begin.html.vue"));
        assert_eq!(at("position"), Some("support.type.property-name"), "CSS in <style scoped>");
        assert_eq!(at("width"), Some("support.type.property-name"), "SCSS");
        assert_eq!(at("const"), Some("keyword"), "TypeScript in <script lang=\"ts\">");
        assert_eq!(at("number"), Some("support.type.primitive.ts"));
        assert_eq!(at("1 }}"), Some("constant.numeric"), "{{ }} expression");
        assert_eq!(at(" + 1"), None, "space in expression doesn't take the parent color");
        assert_eq!(at(".b"), Some("punctuation.accessor.ts"), "`:title` directive value is JavaScript");
    }

    #[test]
    fn dynamic_grammars_match_grammars_crate() {
        // Every dynamic library must have a feature with the same name in the `grammars` crate.
        let manifest = include_str!("../../grammars/Cargo.toml");
        let features = &manifest[manifest.find("[features]").unwrap()..];
        for name in dynamic_grammars() {
            assert!(features.contains(&format!("
{name} = [")), "feature `{name}` missing from crates/grammars/Cargo.toml");
        }
    }

    #[test]
    fn comments_follow_embedded_language() {
        // Names in the comment table must be existing language names (a typo = a language without comments).
        for (names, ..) in COMMENTS {
            for name in *names {
                assert!(DEFS.iter().any(|d| d.name == *name), "language `{name}` missing from DEFS");
            }
        }
        let src = "<p>x</p>\n<script>\nlet a;\n</script>\n<style>\np {}\n</style>\n";
        let rope = Rope::from_str(src);
        let mut s = Syntax::new(language_for(Path::new("a.html")).unwrap());
        let at = |s: &mut Syntax, needle: &str| s.comments_at(&rope, src.find(needle).unwrap());
        assert_eq!(at(&mut s, "<p>").unwrap().block, Some(("<!--", "-->")));
        assert_eq!(at(&mut s, "let").unwrap().line, Some("//"));
        assert_eq!(at(&mut s, "p {").unwrap(), Comments { line: None, block: Some(("/*", "*/")) });
        assert_eq!(at(&mut s, "</style>").unwrap().line, None);
        let lang = |s: &mut Syntax, needle: &str| s.language_at(&rope, src.find(needle).unwrap());
        assert_eq!((lang(&mut s, "<p>"), lang(&mut s, "let"), lang(&mut s, "p {")), ("HTML", "JavaScript", "CSS"));
        // HTML blocks in Markdown keep Markdown comments; code blocks use their language.
        let md = "# a\n\n```python\nx = 1\n```\n";
        let mut s = Syntax::new(language_for(Path::new("a.md")).unwrap());
        assert_eq!(s.comments_at(&Rope::from_str(md), md.find("x =").unwrap()).unwrap().line, Some("#"));
        assert_eq!(s.comments_at(&Rope::from_str(md), 0).unwrap().block, Some(("<!--", "-->")));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn comments_in_vue_php_and_templates() {
        let at = |file: &str, src: &str, needle: &str| {
            Syntax::new(language_for(Path::new(file)).unwrap()).comments_at(&Rope::from_str(src), src.find(needle).unwrap()).unwrap()
        };
        let vue = "<template>\n  <div>{{ a }}</div>\n</template>\n<script setup lang=\"ts\">\nconst a = 1;\n</script>\n<style lang=\"scss\">\n.a {}\n</style>\n";
        assert_eq!(at("a.vue", vue, "<div>").block, Some(("<!--", "-->")));
        assert_eq!(at("a.vue", vue, "const").line, Some("//"));
        assert_eq!(at("a.vue", vue, ".a {").line, Some("//"), "SCSS");
        let php = "<div>\n<?php\necho 1;\n?>\n</div>\n";
        assert_eq!(at("a.php", php, "<div>").block, Some(("<!--", "-->")));
        assert_eq!(at("a.php", php, "echo").line, Some("//"));
        // HTML text in templates keeps template comments.
        assert_eq!(at("a.twig", "<p>{{ a }}</p>\n", "<p>").block, Some(("{#", "#}")));
        assert_eq!(at("a.blade.php", "<p>{{ $a }}</p>\n", "<p>").block, Some(("{{--", "--}}")));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn bundled_grammars_all_load() {
        let broken: Vec<String> = (0..DEFS.len()).filter_map(|i| load(i).as_ref().err().map(|e| format!("{}: {e}", DEFS[i].name))).collect();
        assert!(broken.is_empty(), "{broken:#?}");
        assert_eq!(language_for(Path::new("a.php")).unwrap().name, "PHP");
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn astro_and_handlebars_embed_other_languages() {
        let spans = |file: &str, src: &str| Syntax::new(language_for(Path::new(file)).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let src = "---\nconst title: string = 'x';\n---\n<Layout title={title}><p>{items.map((i) => <li>{i}</li>)}</p></Layout>\n<style>p { color: red; }</style>\n";
        let s = spans("a.astro", src);
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("const"), Some("keyword"), "frontmatter TypeScript");
        assert_eq!(at("string"), Some("support.type.primitive.ts"));
        assert!(at("map").is_some_and(|s| s.ends_with(".tsx")), "{{ }} expression colored as TSX");
        assert_eq!(at("p>"), Some("entity.name.tag"));
        assert_eq!(at("color"), Some("support.type.property-name"), "CSS in <style>");

        let src = "<ul>{{#each items as |item|}}<li class=\"a\">{{item.name}}</li>{{/each}}</ul>";
        let s = spans("a.hbs", src);
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("each"), Some("keyword"));
        assert_eq!(at("li"), Some("entity.name.tag"), "HTML outside {{ }}");
        assert_eq!(at("class"), Some("entity.other.attribute-name"));
        assert_eq!(language_name(Path::new("a.mustache")), "Handlebars");
    }

    #[test]
    fn go_like_vscode() {
        let src = "package main\nfunc (s *S) Run(n int) { fmt.Println(len(x)); go f[T](); }\ntype S struct{ mu sync.Mutex }\n";
        let s = Syntax::new(language_for(Path::new("a.go")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("main"), Some("entity.name.type.package.go"));
        assert_eq!(at("func"), Some("keyword"));
        assert_eq!(at("s *S"), Some("variable.parameter.go"), "receiver");
        assert_eq!(at("Run"), Some("entity.name.function.go"));
        assert_eq!(at("n int"), Some("variable.parameter.go"));
        assert_eq!(at("Println"), Some("entity.name.function.support.go"));
        assert_eq!(at("len"), Some("entity.name.function.support.builtin.go"));
        assert_eq!(at("sync"), Some("entity.name.type.go"), "package qualifier in type");
    }

    #[test]
    fn c_like_vscode() {
        let src = "#define MAX(a, b) a\nstatic size_t sum(Node *head) { return MAX(head->n, NULL); }\n";
        let s = Syntax::new(language_for(Path::new("a.c")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("MAX("), Some("entity.name.function.preprocessor.c"));
        assert_eq!(at("a,"), Some("variable.parameter.preprocessor.c"));
        assert_eq!(at("static"), Some("keyword"));
        assert_eq!(at("size_t"), Some("storage.type.built-in.c"));
        assert_eq!(at("sum"), Some("entity.name.function.c"));
        assert_eq!(at("Node"), None, "user-defined type without color");
        assert_eq!(at("head)"), Some("variable.parameter.probably.c"));
        assert_eq!(at("MAX(head"), Some("entity.name.function.c"), "macro call");
        assert_eq!(at("head->"), Some("variable.other.object.access.c"));
        assert_eq!(at("NULL"), Some("constant.language.c"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn cpp_like_vscode() {
        let src = "namespace a::b {\ntemplate <typename T>\nclass Buf {\npublic:\n  ~Buf();\n  auto get(const T& v) -> int { return std::max<int>(v, 0); }\n};\n}\n";
        let s = Syntax::new(language_for(Path::new("a.cpp")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("b {"), Some("entity.name.namespace.cpp"));
        assert_eq!(at("T>"), Some("entity.name.type.template.cpp"));
        assert_eq!(at("Buf {"), Some("entity.name.type.class.cpp"));
        assert_eq!(at(":\n  ~"), Some("storage.type.modifier.access.control.cpp punctuation.separator.colon.access.control.cpp"));
        assert_eq!(at("Buf()"), Some("entity.name.function.destructor.cpp"));
        assert_eq!(at("auto"), Some("storage.type.built-in.primitive.cpp"));
        assert_eq!(at("get"), Some("entity.name.function.definition.cpp"));
        assert_eq!(at("v)"), Some("variable.parameter.cpp"), "reference parameter");
        assert_eq!(at("::max"), Some("punctuation.separator.namespace.access.cpp punctuation.separator.scope-resolution.cpp"));
        assert_eq!(at("max"), Some("entity.name.function.call.cpp"));
        assert_eq!(at("v, 0"), Some("variable.other.cpp"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn scss_like_vscode() {
        let src = "$m: (large: 8px, 'k': 1);\n.a > .b { w: map.get($m, large); }\n@include b(checkbox-button);\n@function f($a) { @return $a; }\n";
        let s = Syntax::new(language_for(Path::new("a.scss")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("$m:"), Some("variable.scss"));
        assert_eq!(at("large:"), Some("support.type.map.key.scss"));
        assert_ne!(at("k'"), Some("support.type.map.key.scss"), "string key stays a string");
        assert_eq!(at("> .b"), None, "SCSS combinator without color");
        assert_eq!(at("map."), Some("variable.scss"));
        assert_eq!(at(".get"), Some("punctuation.access.module.scss"));
        assert_eq!(at("get("), Some("support.function.misc.scss"));
        assert_eq!(at("-button"), Some("meta.at-rule.include.scss support.constant.mathematical-symbols.scss"));
        assert_eq!(at("$a)"), Some("meta.at-rule.function.scss variable.scss"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn template_and_config_grammars_highlight() {
        let check = |file: &str, src: &str, expect: &[(&str, Option<&str>)]| {
            let language = language_for(Path::new(file)).unwrap();
            let s = Syntax::new(language).highlights(&Rope::from_str(src), 0..src.len());
            for (needle, scope) in expect {
                assert_eq!(scope_at(&s, src.find(needle).unwrap()), *scope, "{file}: {needle}");
            }
        };
        check("v.blade.php", "<p>{{ $user->name }}</p>\n@if($x)\n@endif\n@php $y = 1; @endphp\n<x-a :m=\"$v\" />\n", &[
            ("@if", Some("entity.name.tag")),
            ("{{", Some("meta.function.echo.blade support.function.construct.begin.blade")),
            ("$user", Some("variable punctuation.definition.variable.php")),
            ("$x", Some("variable punctuation.definition.variable.php")),
            ("1;", Some("constant.numeric")),
            ("p>", Some("entity.name.tag")),
            ("$v", Some("variable punctuation.definition.variable.php")),
        ]);
        let twig = "{% block body %}\n<h1>{{ title | upper }}</h1>\n{# c #}\n{% set n = 1 %}\n{% endblock %}\n";
        check("x.html.twig", twig, &[
            ("block", Some("keyword")),
            ("| upper", Some("keyword.operator.other.twig")),
            ("upper", Some("support.function")),
            ("{# c", Some("comment.block.twig punctuation.definition.comment.begin.twig")),
            ("c #}", Some("comment")),
            ("= 1", Some("keyword.operator.assignment.twig")),
            ("h1>", Some("entity.name.tag")),
        ]);
        check("x.html.j2", twig, &[
            ("block", Some("keyword")),
            ("{{", Some("variable.meta.scope.jinja variable.entity.other.jinja.delimiter")),
            ("upper", Some("variable.other.jinja.filter")),
            ("{# c", Some("comment.block.jinja entity.other.jinja.delimiter.comment")),
            ("1 %", None),
            ("h1>", Some("entity.name.tag")),
        ]);
        check("schema.prisma", "model User {\n  id Int @id @default(now())\n  p Post[]\n}\n", &[
            ("model", Some("keyword")),
            ("User", Some("entity.name.type.model.prisma")),
            ("Int", Some("support.type.primitive.prisma")),
            ("@id", Some("entity.name.function.attribute.prisma")),
            ("now", Some("support.function.functional.prisma")),
            ("Post", Some("variable.language.relations.prisma")),
            ("[]", Some("keyword.operator.list_type.prisma")),
        ]);
        check(".env.local", "# c\nexport APP_KEY=\"secret\"\nURL=${BASE}/api\nPORT=80\n", &[
            ("# c", Some("comment.line.dotenv")),
            ("export", Some("keyword.key.export.dotenv")),
            ("APP_KEY", Some("variable.key.dotenv")),
            ("secret", Some("property.value.dotenv string.quoted.double.dotenv")),
            ("BASE", Some("property.value.dotenv variable.interpolation.dotenv")),
            ("/api", Some("property.value.dotenv")),
            ("80", Some("constant.numeric.dotenv")),
        ]);
        check(".gitignore", "# c\n/target\n!keep.txt\n", &[("# c", Some("comment")), ("/target", None), ("!", None)]);
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn less_like_vscode() {
        let src = "@pad: 10px;\n.m(@w: 2px) when (lightness(@c) >= 50%) { border: @w solid; }\n#h { color: darken(@c, 10%); .m(4px); &:hover {} }\n";
        let s = Syntax::new(language_for(Path::new("a.less")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        let var = "variable.other.readwrite.less support.other.variable.less";
        assert_eq!(at("@pad"), Some("variable.other.readwrite.less punctuation.definition.variable.less"));
        assert_eq!(at("pad:"), Some(var));
        assert_eq!(at("m(@w"), Some("entity.other.attribute-name.class.less"));
        assert_eq!(at("w:"), Some(var));
        assert_eq!(at("(@w"), Some("meta.selector.less meta.group.less punctuation.definition.group.begin.less"));
        assert_eq!(at("when"), Some("meta.conditional.guarded-namespace.less keyword.control.conditional.less"));
        assert_eq!(at("border"), Some("support.type.property-name"));
        assert_eq!(at("@c,"), Some("meta.function-call.less variable.other.readwrite.less punctuation.definition.variable.less"));
        assert_eq!(at("m(4px"), Some("entity.other.attribute-name.class.less"));
        assert_eq!(at("&"), Some("entity.other.attribute-name.parent.less punctuation.definition.entity.less"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn sql_file_uses_vscode_rules_from_statement_start() {
        let src = "/* block\n   SELECT */\nSELECT 'x' FROM t;\nUPDATE t SET a = 1;\n";
        let mut syntax = Syntax::new(language_for(Path::new("a.sql")).unwrap());
        let rope = Rope::from_str(src);
        let at = |s: &[(Range<usize>, &'static str)], needle: &str| scope_at(s, src.find(needle).unwrap());
        let all = syntax.highlights(&rope, 0..src.len());
        assert_eq!(at(&all, "SELECT */"), Some("comment.block"), "block comment contents");
        assert_eq!(at(&all, "SELECT 'x"), Some("keyword.other.DML.sql"));
        // A range in the middle of a block comment is still scanned from the start of its comment.
        let mid = src.find("SELECT */").unwrap();
        let part = syntax.highlights(&rope, mid..src.len());
        assert_eq!(at(&part, "SELECT */"), Some("comment.block"));
        assert_eq!(at(&part, "UPDATE"), Some("keyword.other.DML.sql"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn graphql_like_vscode() {
        let src = "\"\"\"Doc\"\"\"\ntype User @key(f: \"id\") { id: ID! name: Name }\nquery Q($id: ID!) { user(where: {id: $id}) { ...F } }\n";
        let s = Syntax::new(language_for(Path::new("a.graphql")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("\"\"\"Doc"), Some("comment.block.documentation.graphql"), "description quotes follow the comment");
        assert_eq!(at("User"), Some("support.type.graphql"));
        assert_eq!(at("@key"), Some("entity.name.function.directive.graphql"));
        assert_eq!(at("ID!"), Some("support.type.builtin.graphql"));
        assert_eq!(at("! name"), Some("keyword.operator.nulltype.graphql"));
        assert_eq!(at("Name"), Some("support.type.graphql"));
        assert_eq!(at("$id:"), Some("meta.variables.graphql variable.parameter.graphql"));
        assert_eq!(at("id: $"), Some("constant.object.key.graphql string.unquoted.graphql"));
        assert_eq!(at("..."), Some("keyword.operator.spread.graphql"));
        assert_eq!(at("F }"), Some("variable.fragment.graphql"));
    }

    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn python_raw_string_is_regex() {
        let src = "p = re.compile(r'^\\d+(?:x)$')\nq = R'^a'\n";
        let s = Syntax::new(language_for(Path::new("a.py")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        let re = "string.regexp.quoted.single.python";
        assert_eq!(at("r'"), Some("storage.type.string.python"));
        assert_eq!(at("'^"), Some(&*format!("{re} punctuation.definition.string.begin.python")));
        assert_eq!(at("^\\"), Some(&*format!("{re} support.other.match.begin.regexp")));
        assert_eq!(at("\\d"), Some(&*format!("{re} support.other.escape.special.regexp")));
        assert_eq!(at("+("), Some(&*format!("{re} keyword.operator.quantifier.regexp")));
        assert_eq!(at("(?:"), Some(&*format!("{re} support.other.parenthesis.regexp punctuation.parenthesis.non-capturing.begin.regexp")));
        assert_eq!(at("^a"), Some("string"), "`R` is not regex");
    }

    // Regex and JSDoc dynamic grammars: only available via the bundle.
    #[cfg(feature = "bundled-grammars")]
    #[test]
    fn regex_and_jsdoc_injected_in_javascript() {
        let src = "/**\n * @param {string} name label\n */\nconst r = /^(?:\\d{2}|[a-z])+$/g;\n";
        let s = Syntax::new(language_for(Path::new("a.ts")).unwrap()).highlights(&Rope::from_str(src), 0..src.len());
        let at = |needle: &str| scope_at(&s, src.find(needle).unwrap());
        assert_eq!(at("@param"), Some("comment.block.documentation storage.type.class.jsdoc"));
        assert_eq!(at("string}"), Some("comment.block.documentation entity.name.type.instance.jsdoc"));
        assert_eq!(at("name label"), Some("comment.block.documentation variable.other.jsdoc"));
        assert_eq!(at(" label"), Some("comment.block.documentation"));
        assert_eq!(at("^"), Some("string.regexp keyword.control.anchor.regexp"));
        assert_eq!(at("(?:"), Some("string.regexp meta.group.regexp punctuation.definition.group.regexp punctuation.definition.group.no-capture.regexp"));
        assert_eq!(at("\\d"), Some("string.regexp constant.other.character-class.regexp"));
        assert_eq!(at("{2}"), Some("string.regexp keyword.operator.quantifier.regexp"));
        assert_eq!(at("[a"), Some("string.regexp constant.other.character-class.set.regexp punctuation.definition.character-class.regexp"));
        assert_eq!(at("a-z"), Some("string.regexp constant.other.character-class.set.regexp constant.other.character-class.range.regexp"));
        assert_eq!(at("g;"), Some("string.regexp.ts keyword.other.ts"), "flag from the TypeScript query");
    }

    #[cfg(not(feature = "bundled-grammars"))]
    #[test]
    fn missing_library_is_reported_not_fatal() {
        // Tests don't call `set_grammar_dirs`, so dynamic libraries aren't found.
        assert!(language_for(Path::new("a.php")).is_none());
        assert_eq!(language_name(Path::new("a.php")), "PHP");
        let reason = missing_grammar(Path::new("a.php")).unwrap();
        assert!(reason.contains(&grammar_file("php")), "{reason}");
        assert_eq!(missing_grammar(Path::new("a.rs")), None, "built-in grammar always present");
        assert_eq!(missing_grammar(Path::new("a.txt")), None, "unknown language is not 'missing'");
        assert!(load_grammar(Path::new("nonexistent.dll")).is_err());
    }

    #[test]
    fn capture_falls_back_to_parent_scope() {
        assert_eq!(scope_for("function.method.call"), Some("entity.name.function"));
        assert_eq!(scope_for("embedded"), None);
    }

    #[test]
    fn highlights_and_incremental_edit() {
        let mut rope = Rope::from_str("fn main() { let x = 1; }");
        let mut syntax = Syntax::new(language_for(Path::new("a.rs")).unwrap());
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(scope_at(&spans, 0), Some("keyword"));
        assert_eq!(scope_at(&spans, 3), Some("entity.name.function"));
        assert_eq!(scope_at(&spans, 20), Some("constant.numeric"));

        // Insert `// c\n` at the front: old positions shift by 5 bytes, the new comment is recognized.
        syntax.edit(&rope, 0..0, "// c\n");
        rope.insert(0, "// c\n");
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(scope_at(&spans, 1), Some("comment"));
        assert_eq!(scope_at(&spans, 8), Some("entity.name.function"));

        // A partial range only returns the pieces inside it.
        let spans = syntax.highlights(&rope, 8..10);
        assert!(spans.iter().all(|(r, _)| r.start >= 8 && r.end <= 10));
    }

    #[test]
    fn new_languages_highlight() {
        let check = |file: &str, src: &str, expect: &[(usize, &str)]| {
            let rope = Rope::from_str(src);
            let mut syntax = Syntax::new(language_for(Path::new(file)).unwrap());
            let spans = syntax.highlights(&rope, 0..rope.len_bytes());
            for &(byte, scope) in expect {
                assert_eq!(scope_at(&spans, byte), Some(scope), "{file} byte {byte}: {spans:?}");
            }
        };
        check("README.md", "# Title\n", &[(2, "markup.heading")]);
        check("a.yml", "key: 1\n", &[(0, "string.unquoted.plain.out.yaml entity.name.tag.yaml"), (3, "punctuation.separator.key-value.mapping.yaml"), (5, "constant.numeric")]);
        check("a.json", r#"{"k": "v"}"#, &[
            (1, "string.json support.type.property-name.json punctuation.support.type.property-name.begin.json"),
            (2, "string.json support.type.property-name.json"),
            (4, "punctuation.separator.dictionary.key-value.json"),
            (6, "string punctuation.definition.string.begin"),
        ]);
        // Markdown `inline` contents: inline grammar, its parent block scope stacked in front.
        let md = "# A `b`\n\n| `c` |\n|---|\n\n> **d**\n";
        check("a.md", md, &[
            (0, "markup.heading.markdown punctuation.definition.heading.markdown"),
            (2, "markup.heading"),
            (5, "markup.heading markup.inline.raw.string.markdown"),
            (md.find("c`").unwrap(), "markup.inline.raw.string.markdown"),
            (md.find("d*").unwrap(), "markup.quote.markdown markup.bold.markdown"),
        ]);
        // The parent's scope is copied per inline piece: also right for a range starting inside the document.
        let mut syntax = Syntax::new(language_for(Path::new("a.md")).unwrap());
        let spans = syntax.highlights(&Rope::from_str(md), 3..md.len());
        assert_eq!(scope_at(&spans, 5), Some("markup.heading markup.inline.raw.string.markdown"));
        assert_eq!(scope_at(&spans, md.find("d*").unwrap()), Some("markup.quote.markdown markup.bold.markdown"));
        // `@tm.` captures with `.LANG`: the scope suffix matches the language, themes can tell them apart.
        let js = "const A = 1;";
        check("a.js", js, &[(6, "meta.definition.variable.js variable.other.constant.js")]);
        check("a.ts", js, &[(6, "meta.definition.variable.ts variable.other.constant.ts")]);
        check("a.css", ".a { top: 0; }", &[(1, "entity.other.attribute-name.class"), (5, "support.type.property-name"), (8, "punctuation.separator.key-value")]);
        assert!(scopes().any(|s| s == "variable.other.constant.tsx"), "`.LANG` variants get their style computed too");
    }

    #[test]
    fn symbols_from_tags_query() {
        let rope = Rope::from_str("struct A;\nimpl A {\n    fn m(&self) {}\n}\nfn main() {}\n");
        let mut syntax = Syntax::new(language_for(Path::new("a.rs")).unwrap());
        let got: Vec<_> = syntax.symbols(&rope).into_iter().map(|s| (s.name, s.kind, s.parent)).collect();
        assert_eq!(got, [("A".into(), "class", None), ("A".into(), "impl", None), ("m".into(), "method", Some(1)), ("main".into(), "function", None)]);

        let rope = Rope::from_str("class K:\n    def f(self): pass\ndef g(): pass\n");
        let mut syntax = Syntax::new(language_for(Path::new("a.py")).unwrap());
        let got: Vec<_> = syntax.symbols(&rope).into_iter().map(|s| (s.name, s.kind, s.parent)).collect();
        assert_eq!(got, [("K".into(), "class", None), ("f".into(), "function", Some(0)), ("g".into(), "function", None)]);

        let rope = Rope::from_str("interface I { x(): void }\nclass C { m() {} }\n");
        let mut syntax = Syntax::new(language_for(Path::new("a.ts")).unwrap());
        let got: Vec<_> = syntax.symbols(&rope).into_iter().map(|s| (s.name, s.kind, s.parent)).collect();
        assert_eq!(got, [("I".into(), "interface", None), ("x".into(), "method", Some(0)), ("C".into(), "class", None), ("m".into(), "method", Some(2))]);

        let json = language_for(Path::new("a.json")).unwrap();
        assert!(!json.has_tags() && Syntax::new(json).symbols(&Rope::from_str("{}")).is_empty());
    }

    #[test]
    fn enclosing_ranges_grow_outward() {
        let src = "fn f() { g(a, b); }";
        let rope = Rope::from_str(src);
        let mut syntax = Syntax::new(language_for(Path::new("a.rs")).unwrap());
        let a = src.find('a').unwrap();
        let got: Vec<&str> = syntax.enclosing_ranges(&rope, a..a + 1).into_iter().map(|r| &src[r]).collect();
        assert_eq!(got, ["a, b", "(a, b)", "g(a, b)", "g(a, b);", "{ g(a, b); }", src]);
        // An empty cursor starts from the token at its position.
        assert_eq!(syntax.enclosing_ranges(&rope, a..a).first().map(|r| &src[r.clone()]), Some("a"));
        assert!(syntax.enclosing_ranges(&rope, 0..src.len()).is_empty(), "already the whole document");
    }

    #[test]
    fn bracket_levels_nest_across_kinds() {
        fn levels<'a>(file: &str, src: &'a str) -> Vec<(&'a str, Option<u32>)> {
            let mut syntax = Syntax::new(language_for(Path::new(file)).unwrap());
            let rope = Rope::from_str(src);
            syntax.bracket_levels(&rope, 0..src.len()).iter().map(|&(b, l)| (&src[b..b + 1], l)).collect()
        }
        let src = "f(a[1], { b: \"(\" }); // )";
        assert_eq!(
            levels("a.js", src),
            [("(", Some(0)), ("[", Some(1)), ("]", Some(1)), ("{", Some(1)), ("}", Some(1)), (")", Some(0))],
            "all kinds counted together; string and comment contents skipped"
        );
        let src = "x = `a ${f(1)} b`;";
        assert_eq!(levels("a.js", src), [("(", Some(0)), (")", Some(0))], "interpolation opener not colored but still paired");
        assert_eq!(levels("a.rs", "fn f() { g(] }")[..3], [("(", Some(0)), (")", Some(0)), ("{", Some(0))]);
        assert!(levels("a.rs", "fn f() { g(] }").contains(&("]", None)), "unpaired closer");
        let mut syntax = Syntax::new(language_for(Path::new("a.rs")).unwrap());
        let rope = Rope::from_str("fn f() { (1) }");
        assert_eq!(syntax.bracket_levels(&rope, 9..12), [(9, Some(1)), (11, Some(1))], "only those starting in the range");
    }

    #[test]
    fn bracket_levels_after_edits_match_fresh_parse() {
        let cases = [
            ("a.rs", "fn f(a: [u8; 2]) -> Vec<u8> {\n    let x = g(a[0], \"(\");\n    if x { h({ 1 }) } // )\n}\n"),
            ("a.js", "const f = (a) => { return `x ${a[0]} y`; };\nfoo({ b: [1, 2] });\n"),
            ("a.json", "{\"a\": [1, {\"b\": [2]}], \"c\": {}}\n"),
        ];
        let pieces = ["(", ")", "{", "}", "[", "]", "\"", "`", "${", "//", "\n", "x", "/*", ""];
        let mut seed = 0x9e37_79b9_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for (file, src) in cases {
            let language = language_for(Path::new(file)).unwrap();
            let mut syntax = Syntax::new(language);
            let mut rope = Rope::from_str(src);
            syntax.bracket_levels(&rope, 0..rope.len_bytes());
            for i in 0..300 {
                let len = rope.len_chars();
                let start = next(len + 1);
                let end = (start + next(3)).min(len);
                let text = pieces[next(pieces.len())];
                syntax.edit(&rope, start..end, text);
                rope.remove(start..end);
                rope.insert(start, text);
                // Sometimes several edits pile up before re-parsing.
                if next(3) > 0 {
                    let mut fresh = Syntax::new(language);
                    let expected = fresh.bracket_levels(&rope, 0..rope.len_bytes()).to_vec();
                    assert_eq!(syntax.bracket_levels(&rope, 0..rope.len_bytes()), expected, "{file} after edit {i}:\n{rope}");
                }
            }
        }
    }

    #[test]
    fn injection_matches_after_random_edits_match_fresh_parse() {
        let cases = [
            ("a.html", "<p style=\"color: red\">x</p>\n<style>a { b: c; }</style>\n<script lang=\"ts\">let a = 1;</script>\n"),
            ("a.md", "# A *b*\n\n```js\nlet a = 1;\n```\n\n| a | `b` |\n|---|---|\n\n<div>x</div>\n"),
            ("a.vue", "<template><p :a=\"b\">{{ c }}</p></template>\n<script lang=\"ts\">let a = 1;</script>\n<style lang=\"scss\">.x { y: z; }</style>\n"),
            ("a.php", "<div>a</div>\n<?php\nfunction f() { ?>\n<p style=\"a: b\">x</p>\n<?php }\n"),
        ];
        let pieces = [
            "<style>", "</style>", "<script>", "</script>", " lang=\"", "scss", "ts", "\"", " style=\"a: b\"", "<?php ", "?>", "```", "```js\n",
            "`", "*", "|", "# ", "{{", "}}", ":", "<", ">", "{", "}", "\n", "x", "",
        ];
        let mut seed = 0x2545_f491_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for (file, src) in cases {
            // Vue and PHP are dynamic grammars: skipped if not bundled.
            let Some(language) = language_for(Path::new(file)) else { continue };
            let mut syntax = Syntax::new(language);
            let mut rope = Rope::from_str(src);
            syntax.highlights(&rope, 0..rope.len_bytes());
            for i in 0..300 {
                let len = rope.len_chars();
                let start = next(len + 1);
                let end = (start + next(4)).min(len);
                let text = pieces[next(pieces.len())];
                syntax.edit(&rope, start..end, text);
                rope.remove(start..end);
                rope.insert(start, text);
                if next(3) > 0 {
                    let fresh = Syntax::new(language).highlights(&rope, 0..rope.len_bytes());
                    assert_eq!(syntax.highlights(&rope, 0..rope.len_bytes()), fresh, "{file} after edit {i}:\n{rope}");
                }
            }
        }
    }

    #[test]
    fn bracket_pairs_ignore_strings() {
        let rope = Rope::from_str("f(a[1], \"(\")");
        let mut syntax = Syntax::new(language_for(Path::new("a.rs")).unwrap());
        assert_eq!(syntax.bracket_pair(&rope, 1), Some((1, 11)));
        assert_eq!(syntax.bracket_pair(&rope, 11), Some((1, 11)));
        assert_eq!(syntax.bracket_pair(&rope, 5), Some((3, 5)));
        assert_eq!(syntax.bracket_pair(&rope, 9), None, "bracket inside a string");
        // Siblings between the brackets, and the same kinds nested inside them, are passed over.
        let src = "f(a, (b), [c], d)";
        let (rope, mut syntax) = (Rope::from_str(src), Syntax::new(language_for(Path::new("a.rs")).unwrap()));
        assert_eq!((syntax.bracket_pair(&rope, 1), syntax.bracket_pair(&rope, 16)), (Some((1, 16)), Some((1, 16))));
        assert_eq!((syntax.bracket_pair(&rope, 5), syntax.bracket_pair(&rope, 12)), (Some((5, 7)), Some((10, 12))));
    }
}
