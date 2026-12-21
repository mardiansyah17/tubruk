; Added after the HTML query: Vue directives (`v-if`, `:prop`, `@click`, `#slot`) are colored
; like attribute names, `{{ }}` braces like punctuation. The expressions inside are a TypeScript
; injection (see `VUE_INJECTIONS` in the syntax crate).
(directive_attribute [":" "@" "#"] @attribute)
(directive_name) @attribute
(directive_value) @attribute
(directive_modifiers "." @attribute)
(directive_modifier) @attribute
(dynamic_directive_value ["[" "]"] @punctuation.bracket)
(dynamic_directive_inner_value) @variable
(interpolation ["{{" "}}"] @punctuation.bracket)
