; After the tree-sitter-jinja-dialects query for Jinja files, so scopes match VS Code's
; jinjahtml TextMate grammar: `{{ }}` contents are colored as variables (also numbers and punctuation), filters
; and `.`/`|` without special color.
(comment ["{#" "{#-" "{#~" "#}" "-#}" "~#}"] @tm.comment.block.jinja__entity.other.jinja.delimiter.comment)
(output ["{{" "{{-" "{{~" "}}" "-}}" "~}}"] @tm.variable.meta.scope.jinja__variable.entity.other.jinja.delimiter)
(filter_expression name: (identifier) @tm.variable.other.jinja.filter)
["." "|" ":"] @tm.punctuation.other.jinja
"=" @tm.keyword.operator.assignment.jinja
[(integer) (float)] @tm.none
((identifier) @tm.variable.language.jinja (#any-of? @tm.variable.language.jinja "loop" "super" "self" "varargs" "kwargs" "caller"))
; Inside `{{ }}` (up to four levels).
(output [(integer) (float)] @tm.variable.meta.scope.jinja)
(output (_ [(integer) (float)] @tm.variable.meta.scope.jinja))
(output (_ ["." "|"] @tm.variable.meta.scope.jinja__punctuation.other.jinja))
(output (_ (_ [(integer) (float)] @tm.variable.meta.scope.jinja)))
(output (_ (_ ["." "|"] @tm.variable.meta.scope.jinja__punctuation.other.jinja)))
(output (_ (_ (_ [(integer) (float)] @tm.variable.meta.scope.jinja))))
(output (_ (_ (_ ["." "|"] @tm.variable.meta.scope.jinja__punctuation.other.jinja))))
