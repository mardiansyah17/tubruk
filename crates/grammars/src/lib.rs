//! Tree-sitter grammars as dynamic libraries. One build contains one language (a Cargo feature
//! named the same as its library) and exports two C functions read by
//! `syntax::load_grammar`:
//! - `tubruk_grammar() -> *const TSLanguage`;
//! - `tubruk_highlights(len) -> *const u8`: the UTF-8 `highlights.scm` query, byte length
//!   written to `len`.
//!
//! Queries that say `; inherits: x` only contain additions, so their parent query is merged in.
//! Without features, this library is empty. The `bundle` feature enables all languages as an `rlib`
//! to be linked statically into `syntax` (`bundled`), without C exports.

#![allow(unused_imports)]

use std::sync::OnceLock;

use tree_sitter_language::LanguageFn;

/// Grammar table: `"feature" => LanguageFn, [query pieces..];`. A per-language build exports
/// two C functions for the active feature; with the `bundle` feature there are no exports (all features
/// active, their symbol names would clash), `bundled(name)` instead.
macro_rules! grammars {
    ($($feature:literal => $language:expr, [$($query:expr),+ $(,)?];)+) => {
        $(
            #[cfg(all(feature = $feature, not(feature = "bundle")))]
            #[unsafe(no_mangle)]
            pub extern "C" fn tubruk_grammar() -> *const () {
                let language: LanguageFn = $language;
                // SAFETY: a tree-sitter grammar function without arguments that returns a static table.
                unsafe { language.into_raw()() }
            }

            /// # Safety
            /// `len` must point to a writable `usize`.
            #[cfg(all(feature = $feature, not(feature = "bundle")))]
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn tubruk_highlights(len: *mut usize) -> *const u8 {
                static QUERY: OnceLock<String> = OnceLock::new();
                let query = QUERY.get_or_init(|| [$($query),+].concat());
                // SAFETY: guaranteed by the caller.
                unsafe { *len = query.len() };
                query.as_ptr()
            }
        )+

        /// Grammar and highlight query for library `name` (feature name), if bundled.
        #[cfg(feature = "bundle")]
        pub fn bundled(name: &str) -> Option<(LanguageFn, String)> {
            $(
                if name == $feature {
                    return Some(($language, [$($query),+].concat()));
                }
            )+
            None
        }
    };
}

/// Old grammar crates that only export `fn language() -> tree_sitter::Language`: their C
/// symbol is called directly (the crate is still linked via `use .. as _`).
macro_rules! legacy {
    ($feature:literal, $krate:ident, $symbol:ident) => {
        #[cfg(feature = $feature)]
        use $krate as _;
        #[cfg(feature = $feature)]
        unsafe extern "C" {
            fn $symbol() -> *const ();
        }
    };
}

legacy!("less", tree_sitter_less, tree_sitter_less);
legacy!("dockerfile", tree_sitter_dockerfile_updated, tree_sitter_dockerfile);

grammars! {
    "cpp" => tree_sitter_cpp::LANGUAGE, [tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY];
    "cuda" => tree_sitter_cuda::LANGUAGE, [
        tree_sitter_c::HIGHLIGHT_QUERY,
        tree_sitter_cpp::HIGHLIGHT_QUERY,
        tree_sitter_cuda::HIGHLIGHTS_QUERY,
    ];
    "objc" => tree_sitter_objc::LANGUAGE, [tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_objc::HIGHLIGHTS_QUERY];
    "csharp" => tree_sitter_c_sharp::LANGUAGE, [tree_sitter_c_sharp::HIGHLIGHTS_QUERY];
    "java" => tree_sitter_java::LANGUAGE, [tree_sitter_java::HIGHLIGHTS_QUERY];
    "kotlin" => tree_sitter_kotlin_ng::LANGUAGE, [include_str!("../queries/kotlin.scm")];
    "scala" => tree_sitter_scala::LANGUAGE, [tree_sitter_scala::HIGHLIGHTS_QUERY];
    "groovy" => tree_sitter_groovy::LANGUAGE, [include_str!("../queries/groovy.scm")];
    "swift" => tree_sitter_swift::LANGUAGE, [tree_sitter_swift::HIGHLIGHTS_QUERY];
    "dart" => tree_sitter_dart::LANGUAGE, [tree_sitter_dart::HIGHLIGHTS_QUERY];
    // The `php` grammar (not `php_only`): HTML text outside `<?php ?>` is parsed too.
    "php" => tree_sitter_php::LANGUAGE_PHP, [tree_sitter_php::HIGHLIGHTS_QUERY, "\n", include_str!("../queries/php.scm")];
    // PHP code without `<?php` (```php blocks in Markdown), like `source.php` in VS Code.
    "php-only" => tree_sitter_php::LANGUAGE_PHP_ONLY, [tree_sitter_php::HIGHLIGHTS_QUERY, "\n", include_str!("../queries/php.scm")];
    "ruby" => tree_sitter_ruby::LANGUAGE, [tree_sitter_ruby::HIGHLIGHTS_QUERY];
    "lua" => tree_sitter_lua::LANGUAGE, [tree_sitter_lua::HIGHLIGHTS_QUERY];
    "r" => tree_sitter_r::LANGUAGE, [tree_sitter_r::HIGHLIGHTS_QUERY];
    "elixir" => tree_sitter_elixir::LANGUAGE, [tree_sitter_elixir::HIGHLIGHTS_QUERY];
    "erlang" => tree_sitter_erlang::LANGUAGE, [tree_sitter_erlang::HIGHLIGHTS_QUERY];
    "haskell" => tree_sitter_haskell::LANGUAGE, [tree_sitter_haskell::HIGHLIGHTS_QUERY];
    "ocaml" => tree_sitter_ocaml::LANGUAGE_OCAML, [tree_sitter_ocaml::HIGHLIGHTS_QUERY];
    "ocaml-interface" => tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE, [tree_sitter_ocaml::HIGHLIGHTS_QUERY];
    "fsharp" => tree_sitter_fsharp::LANGUAGE_FSHARP, [tree_sitter_fsharp::HIGHLIGHTS_QUERY];
    "elm" => tree_sitter_elm::LANGUAGE, [tree_sitter_elm::HIGHLIGHTS_QUERY];
    "zig" => tree_sitter_zig::LANGUAGE, [tree_sitter_zig::HIGHLIGHTS_QUERY];
    "nix" => tree_sitter_nix::LANGUAGE, [tree_sitter_nix::HIGHLIGHTS_QUERY];
    "sql" => tree_sitter_sequel::LANGUAGE, [tree_sitter_sequel::HIGHLIGHTS_QUERY];
    "graphql" => tree_sitter_graphql::LANGUAGE, [include_str!("../queries/graphql.scm")];
    "proto" => tree_sitter_proto::LANGUAGE, [tree_sitter_proto::HIGHLIGHTS_QUERY];
    // SAFETY (the two below): C grammar symbols from crates linked by `legacy!`.
    "less" => unsafe { LanguageFn::from_raw(tree_sitter_less) }, [tree_sitter_less::HIGHLIGHTS_QUERY];
    "dockerfile" => unsafe { LanguageFn::from_raw(tree_sitter_dockerfile) }, [include_str!("../queries/dockerfile.scm")];
    "scss" => tree_sitter_scss_modern::LANGUAGE, [tree_sitter_scss_modern::HIGHLIGHTS_QUERY];
    // Vue nodes are the same as HTML (`element`, `attribute`, ...); directive additions in vue.scm.
    "vue" => tree_sitter_vue_next::LANGUAGE, [tree_sitter_html::HIGHLIGHTS_QUERY, include_str!("../queries/vue.scm")];
    "svelte" => tree_sitter_svelte_ng::LANGUAGE, [tree_sitter_html::HIGHLIGHTS_QUERY, tree_sitter_svelte_ng::HIGHLIGHTS_QUERY];
    "embedded-template" => tree_sitter_embedded_template::LANGUAGE, [tree_sitter_embedded_template::HIGHLIGHTS_QUERY];
    "xml" => tree_sitter_xml::LANGUAGE_XML, [tree_sitter_xml::XML_HIGHLIGHT_QUERY];
    "ini" => tree_sitter_ini::LANGUAGE, [tree_sitter_ini::HIGHLIGHTS_QUERY];
    "properties" => tree_sitter_properties::LANGUAGE, [tree_sitter_properties::HIGHLIGHTS_QUERY];
    "terraform" => tree_sitter_hcl::LANGUAGE, [include_str!("../queries/hcl.scm")];
    "make" => tree_sitter_make::LANGUAGE, [tree_sitter_make::HIGHLIGHTS_QUERY];
    "cmake" => tree_sitter_cmake::LANGUAGE, [tree_sitter_cmake::HIGHLIGHTS_QUERY];
    "powershell" => tree_sitter_powershell::LANGUAGE, [tree_sitter_powershell::HIGHLIGHTS_QUERY];
    "batch" => tree_sitter_batch::LANGUAGE, [tree_sitter_batch::HIGHLIGHTS_QUERY];
    "glsl" => tree_sitter_glsl::LANGUAGE_GLSL, [tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_glsl::HIGHLIGHTS_QUERY];
    // The HLSL grammar derives from C++ and brings no query of its own.
    "hlsl" => tree_sitter_hlsl::LANGUAGE_HLSL, [tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY];
    "diff" => tree_sitter_diff::LANGUAGE, [tree_sitter_diff::HIGHLIGHTS_QUERY];
    // Only used as an embedded language (regex in JS/TS, `/** */` comments); its query is in `syntax`.
    "regex" => tree_sitter_regex::LANGUAGE, [""];
    "jsdoc" => tree_sitter_jsdoc::LANGUAGE, [""];
    // Blade nodes are the same as HTML; `{{ }}` contents, `@php`, and directive arguments via PHP injection.
    "blade" => tree_sitter_blade::LANGUAGE, [tree_sitter_html::HIGHLIGHTS_QUERY, tree_sitter_blade::HIGHLIGHTS_QUERY];
    "jinja" => tree_sitter_jinja_dialects::LANGUAGE, [tree_sitter_jinja_dialects::HIGHLIGHTS_QUERY];
    "prisma" => tree_sitter_prisma_io::LANGUAGE, [include_str!("../queries/prisma.scm")];
    // Astro template nodes are the same as HTML; frontmatter, `<script>`, and `{ }` via TS injection.
    "astro" => tree_sitter_astro_next::LANGUAGE, [tree_sitter_html::HIGHLIGHTS_QUERY, include_str!("../queries/astro.scm")];
    // Also for Mustache: its syntax is part of Handlebars. Text outside `{{ }}` via HTML injection.
    "handlebars" => tree_sitter_handlebars::LANGUAGE, [tree_sitter_handlebars::HIGHLIGHTS_QUERY];
    "gitignore" => konomanoasa_tree_sitter_gitignore::LANGUAGE, [include_str!("../queries/gitignore.scm")];
}
