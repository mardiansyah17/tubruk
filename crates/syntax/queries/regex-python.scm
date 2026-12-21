; Python raw string contents (embedded language "Regex (Python)"), scopes the same as VS Code's MagicRegExp.
; ponytail: its regex grammar is the JavaScript dialect, so `(?P<name>..)`, `(?P=name)`, and the
; `(?i)` flag parse as ERROR (plain string color); `\A`/`\Z` are treated as plain escapes. Regexes in call
; arguments (`re.compile(..)`) don't get the `meta.function-call` context, so group parentheses
; use the `support` color (VS Code: `meta.function-call punctuation`).

[(pattern) (ERROR)] @tm.string.regexp.quoted.single.python

(start_assertion) @tm.string.regexp.quoted.single.python__support.other.match.begin.regexp
(end_assertion) @tm.string.regexp.quoted.single.python__support.other.match.end.regexp
(any_character) @tm.string.regexp.quoted.single.python__support.other.match.any.regexp
[(one_or_more) (zero_or_more) (optional) (count_quantifier)] @tm.string.regexp.quoted.single.python__keyword.operator.quantifier.regexp
"|" @tm.string.regexp.quoted.single.python__keyword.operator.disjunction.regexp

; Escapes: `\d \w \s \b \B` are special, the rest are character escapes.
[(identity_escape) (control_escape) (control_letter_escape) (unicode_character_escape)] @tm.string.regexp.quoted.single.python__constant.character.escape.regexp
[(character_class_escape) (boundary_assertion) (non_boundary_assertion)] @tm.string.regexp.quoted.single.python__support.other.escape.special.regexp
[(decimal_escape) (backreference_escape)] @tm.string.regexp.quoted.single.python__meta.backreference.regexp__entity.name.tag.backreference.regexp

; Character class `[..]`
(character_class [(class_character) (class_range)] @tm.string.regexp.quoted.single.python__meta.character.set.regexp__constant.character.set.regexp)
(character_class "[" @tm.string.regexp.quoted.single.python__meta.character.set.regexp__punctuation.character.set.begin.regexp__constant.other.set.regexp)
(character_class "]" @tm.string.regexp.quoted.single.python__meta.character.set.regexp__punctuation.character.set.end.regexp__constant.other.set.regexp)
(character_class "^" @tm.string.regexp.quoted.single.python__meta.character.set.regexp__keyword.operator.negation.regexp)

; Groups
(anonymous_capturing_group "(" @tm.string.regexp.quoted.single.python__support.other.parenthesis.regexp__punctuation.parenthesis.begin.regexp)
(anonymous_capturing_group ")" @tm.string.regexp.quoted.single.python__support.other.parenthesis.regexp__punctuation.parenthesis.end.regexp)
(non_capturing_group "(?:" @tm.string.regexp.quoted.single.python__support.other.parenthesis.regexp__punctuation.parenthesis.non-capturing.begin.regexp)
(non_capturing_group ")" @tm.string.regexp.quoted.single.python__support.other.parenthesis.regexp__punctuation.parenthesis.non-capturing.end.regexp)
(lookaround_assertion ["(?" "(?<" "=" "!" ")"] @tm.string.regexp.quoted.single.python__keyword.operator.lookahead.regexp)
