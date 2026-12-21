; Contents of regex `/../` in JS/TS (embedded language), scopes match the `regexp` rules of the VS Code
; JavaScript/TypeScript TextMate grammar. Parent `string.regexp` without a language suffix: this grammar is
; shared, and themes match on the prefix.
; ponytail: `(?=` etc. is a single "(?" token in this grammar, so `?` takes the paren color (VS Code: the
; assertion color); `\-` in classes and `{L}` in `\p{L}` are not distinguished.

[(pattern) (ERROR)] @tm.string.regexp

[(start_assertion) (end_assertion) (boundary_assertion) (non_boundary_assertion)] @tm.string.regexp__keyword.control.anchor.regexp
[(one_or_more) (zero_or_more) (optional) (count_quantifier)] @tm.string.regexp__keyword.operator.quantifier.regexp
"|" @tm.string.regexp__keyword.operator.or.regexp

; Escape
[(any_character) (character_class_escape)] @tm.string.regexp__constant.other.character-class.regexp
((character_class_escape) @tm.string.regexp__constant.character.escape.backslash.regexp
 (#match? @tm.string.regexp__constant.character.escape.backslash.regexp "^\\\\[pP]"))
(identity_escape) @tm.string.regexp__constant.character.escape.backslash.regexp
(control_escape) @tm.string.regexp__constant.character.escape.backslash.regexp
((control_escape) @tm.string.regexp__constant.other.character-class.regexp
 (#match? @tm.string.regexp__constant.other.character-class.regexp "^\\\\[trnvf]$"))
((control_escape) @tm.string.regexp__constant.character.numeric.regexp
 (#match? @tm.string.regexp__constant.character.numeric.regexp "^\\\\(x[0-9A-Fa-f]{2}|u[0-9A-Fa-f]{4}|[0-7]{3})$"))
(unicode_character_escape) @tm.string.regexp__constant.character.numeric.regexp
(control_letter_escape) @tm.string.regexp__constant.character.control.regexp
[(decimal_escape) (backreference_escape) (named_group_backreference)] @tm.string.regexp__keyword.other.back-reference.regexp
(backreference_escape (group_name) @tm.string.regexp__keyword.other.back-reference.regexp__variable.other.regexp)

; Character class `[..]`
(character_class) @tm.string.regexp__constant.other.character-class.set.regexp
(character_class ["[" "]"] @tm.string.regexp__constant.other.character-class.set.regexp__punctuation.definition.character-class.regexp)
(character_class "^" @tm.string.regexp__constant.other.character-class.set.regexp__keyword.operator.negation.regexp)
(class_range) @tm.string.regexp__constant.other.character-class.set.regexp__constant.other.character-class.range.regexp
((class_character) @tm.string.regexp__constant.other.character-class.set.regexp__constant.other.character-class.regexp
 (#eq? @tm.string.regexp__constant.other.character-class.set.regexp__constant.other.character-class.regexp "."))

; Groups
[(anonymous_capturing_group) (named_capturing_group)] @tm.string.regexp__meta.group.regexp
(lookaround_assertion) @tm.string.regexp__meta.group.assertion.regexp
(anonymous_capturing_group ["(" ")"] @tm.string.regexp__meta.group.regexp__punctuation.definition.group.regexp)
(named_capturing_group ["(?<" ">" ")"] @tm.string.regexp__meta.group.regexp__punctuation.definition.group.regexp)
(non_capturing_group ")" @tm.string.regexp__meta.group.regexp__punctuation.definition.group.regexp)
(non_capturing_group "(?:" @tm.string.regexp__meta.group.regexp__punctuation.definition.group.regexp__punctuation.definition.group.no-capture.regexp)
(named_capturing_group (group_name) @tm.string.regexp__meta.group.regexp__punctuation.definition.group.regexp__variable.other.regexp)
(lookaround_assertion ["(?" "(?<" ")"] @tm.string.regexp__meta.group.assertion.regexp__punctuation.definition.group.regexp)
(lookaround_assertion ["=" "!"] @tm.string.regexp__meta.group.assertion.regexp__punctuation.definition.group.assertion.regexp)
(lookaround_assertion "(?" . "=" @tm.string.regexp__meta.group.assertion.regexp__punctuation.definition.group.assertion.regexp__meta.assertion.look-ahead.regexp)
