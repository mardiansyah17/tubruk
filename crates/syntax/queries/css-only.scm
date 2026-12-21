; CSS-only additions after css.scm: nodes absent from the SCSS grammar, or scopes that differ for SCSS in VS Code.
(class_name (escape_sequence) @tm.entity.other.attribute-name.class__constant.character.escape)
(string_value (escape_sequence) @tm.string.quoted__constant.character.escape)
; Selector argument parentheses (`:not(..)`) are inside meta.selector.
(pseudo_class_selector (arguments "(" @tm.meta.selector__punctuation.section.function.begin.bracket.round))
(pseudo_class_selector (arguments ")" @tm.meta.selector__punctuation.section.function.end.bracket.round))
; Tailwind (injected by the Tailwind CSS IntelliSense extension): classes in `@apply`, names in `@utility`,
; `@layer`, `@variant`.
((at_rule (at_keyword) @_k (keyword_query) @tm.meta.at-rule.apply.tailwind__entity.other.attribute-name.class.css) (#eq? @_k "@apply"))
((at_rule (at_keyword) @_k (keyword_query) @tm.variable.parameter.utility.tailwind) (#eq? @_k "@utility"))
((at_rule (at_keyword) @_k (keyword_query) @tm.variable.parameter.layer.tailwind) (#eq? @_k "@layer"))
((at_rule (at_keyword) @_k (keyword_query) @tm.variable.parameter.variant.tailwind) (#any-of? @_k "@variant" "@custom-variant"))
; `@apply` inside a block is parsed as `postcss_statement`.
((postcss_statement (at_keyword) @_k (plain_value) @tm.meta.at-rule.apply.tailwind__entity.other.attribute-name.class.css) (#eq? @_k "@apply"))
