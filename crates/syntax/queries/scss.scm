; SCSS additions after css.scm (scopes of the VS Code SCSS TextMate grammar).
(variable) @tm.variable.scss
(flag) @tm.keyword.other.default.scss
["as" "in"] @tm.keyword.control.operator
(placeholder) @tm.entity.other.attribute-name.placeholder
(interpolation) @tm.variable.interpolation.scss
(interpolation "#{" @tm.variable.interpolation.scss__punctuation.definition.interpolation.begin.bracket.curly.scss)
(interpolation "}" @tm.variable.interpolation.scss__punctuation.definition.interpolation.end.bracket.curly.scss)
(interpolation (variable) @tm.variable.interpolation.scss__variable.scss)
(binary_expression ["+" "-" "*" "/" "%"] @tm.keyword.operator.css)
(binary_expression ["==" "!=" "<" ">" "<=" ">="] @tm.keyword.operator.comparison.scss)
(unary_expression "-" @tm.keyword.operator.css)
(mixin_statement name: (identifier) @tm.entity.name.function.scss)
(include_statement (identifier) @tm.entity.name.function.scss)
(function_statement name: (identifier) @tm.support.function.misc.scss)
(parameters "(" @tm.punctuation.definition.parameters.begin.bracket.round.scss)
(parameters ")" @tm.punctuation.definition.parameters.end.bracket.round.scss)
(parameter ":" @tm.punctuation.separator.key-value.scss)
(mixin_statement (parameters (parameter (variable) @tm.meta.at-rule.mixin.scss__variable.scss)))
(function_statement (parameters (parameter (variable) @tm.meta.at-rule.function.scss__variable.scss)))
(map_value "(" @tm.punctuation.definition.map.begin.bracket.round.scss)
(map_value ")" @tm.punctuation.definition.map.end.bracket.round.scss)
; Only word keys are colored (`large: 8px`); string keys stay strings, the `:` after them is plain.
((map_pair key: (_) @tm.support.type.map.key.scss . ":" @tm.punctuation.separator.key-value.scss)
 (#not-match? @tm.support.type.map.key.scss "^['\"]"))
(call_expression (function_name) @tm.support.function.misc.scss)
(call_expression (arguments ["(" ")"] @tm.punctuation.section.function.scss))
(interpolation (call_expression (arguments ["(" ")"] @tm.variable.interpolation.scss__punctuation.section.function.scss)))
(interpolation (call_expression (arguments "," @tm.variable.interpolation.scss__punctuation.separator.delimiter.scss)))
; Variable as a declaration name (`$x: 1`).
((property_name) @tm.variable.scss (#match? @tm.variable.scss "^[$]"))
; Selector combinators are not colored by the SCSS grammar (unlike CSS).
(child_selector ">" @tm.none)
(sibling_selector "~" @tm.none)
(adjacent_sibling_selector "+" @tm.none)
; Plain `(..)` list in `@include` arguments.
(list_value "(" @tm.punctuation.definition.begin.bracket.round.scss)
(list_value ")" @tm.punctuation.definition.end.bracket.round.scss)
(as_clause "*" @tm.variable.language.expanded-namespace.scss)
; Class name with interpolation (`.#{$ns}-btn`): all its parts are inside the class scope.
(class_name (identifier) @tm.entity.other.attribute-name.class)
(class_name (interpolation "#{" @tm.entity.other.attribute-name.class__variable.interpolation.scss__punctuation.definition.interpolation.begin.bracket.curly.scss))
(class_name (interpolation "}" @tm.entity.other.attribute-name.class__variable.interpolation.scss__punctuation.definition.interpolation.end.bracket.curly.scss))
(class_name (interpolation (variable) @tm.entity.other.attribute-name.class__variable.interpolation.scss__variable.scss))
