; After the built-in Less query and `css.scm`, so the scopes match VS Code's Less TextMate grammar.
; The `@` before a variable name is split off by `scss::less_pieces`.
; ponytail: `@{x}` inside a `~"..."` string and the guard `when (@a = b)` (ERROR in this grammar) are not
; split.

(comment) @tm.comment.block.less

; Variables: declaration `@a: 1`, usage, mixin parameters, `@{a}` in a selector. The VS Code grammar
; also reads at-rules it doesn't know (`@plugin`) as variables.
[(variable) (at_keyword)] @tm.variable.other.readwrite.less__support.other.variable.less
((property_name) @tm.variable.other.readwrite.less__support.other.variable.less (#match? @tm.variable.other.readwrite.less__support.other.variable.less "^@"))
(plugin_statement "@plugin" @tm.variable.other.readwrite.less__support.other.variable.less)
(interpolation ["@{" "}"] @tm.variable.other.readwrite.less__punctuation.definition.expression.less)
(call_expression (arguments (variable) @tm.meta.function-call.less__variable.other.readwrite.less__support.other.variable.less))
(interpolation (plain_value) @tm.variable.other.readwrite.less__support.other.variable.less)

; Mixins: definition and call are colored as a class; to VS Code both are selectors, so the parentheses and
; separators take the `meta.selector` color.
[(mixin_definition "." @tm.entity.other.attribute-name.class.less__punctuation.definition.entity.less)
 (mixin_statement (function_name "." @tm.entity.other.attribute-name.class.less__punctuation.definition.entity.less))]
[(mixin_definition (class_name) @tm.entity.other.attribute-name.class.less)
 (mixin_statement (function_name (class_name) @tm.entity.other.attribute-name.class.less))]
[(parameters ["(" ")"] @tm.meta.selector.less__meta.group.less__punctuation.definition.group.begin.less)
 (mixin_statement (arguments ["(" ")"] @tm.meta.selector.less__meta.group.less__punctuation.definition.group.begin.less))
 (when_condition ["(" ")"] @tm.meta.selector.less__meta.group.less__punctuation.definition.group.begin.less)]
[(parameters (parameter ":" @tm.meta.selector.less__meta.group.less__punctuation.separator.key-value.less))
 (parameters (parameter (ERROR ":" @tm.meta.selector.less__meta.group.less__punctuation.separator.key-value.less)))]
[(parameters (parameter (ERROR ";" @tm.meta.selector.less__meta.group.less__punctuation.terminator.rule.less)))
 (mixin_statement (arguments ";" @tm.meta.selector.less__meta.group.less__punctuation.terminator.rule.less))]
(when_condition "when" @tm.meta.conditional.guarded-namespace.less__keyword.control.conditional.less)
((tag_name) @tm.meta.conditional.guarded-namespace.less__keyword.control.conditional.less
 (#eq? @tm.meta.conditional.guarded-namespace.less__keyword.control.conditional.less "when"))

; Miscellaneous
(import_statement (parenthesized_value (plain_value) @tm.meta.at-rule.import.less__constant.language.import-directive.less))
(media_statement "@media" @tm.keyword.control.at-rule.media.less)
(binary_query "and" @tm.keyword.operator.logic.media.less)
(binary_expression ["*" "/" "+" "-"] @tm.keyword.operator.arithmetic.less)
(ERROR "~" @tm.string.quoted.other.less__constant.character.escape.less)
(pseudo_class_selector ":" @tm.meta.function-call.less__punctuation.definition.entity.less)
(pseudo_class_selector (nesting_selector) @tm.entity.other.attribute-name.parent.less__punctuation.definition.entity.less)
(nesting_selector) @tm.entity.other.attribute-name.parent.less__punctuation.definition.entity.less
((tag_name) @tm.meta.function-call.less__constant.language.all.less (#eq? @tm.meta.function-call.less__constant.language.all.less "all"))
(arguments [(class_selector "." @tm.meta.function-call.less__entity.other.attribute-name.class.less__punctuation.definition.entity.less) (descendant_selector (class_selector "." @tm.meta.function-call.less__entity.other.attribute-name.class.less__punctuation.definition.entity.less))])
(at_rule (ERROR ":" @tm.punctuation.separator.key-value.less))
