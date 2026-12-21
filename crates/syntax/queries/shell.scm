; Additions after the Bash query so scopes match the VS Code TextMate grammar.
; Unquoted command arguments are colored as strings; `-x` options stay constants.
(command argument: [(word) (concatenation)] @tm.meta.argument.shell__string.unquoted.argument.shell)
((command argument: (word) @tm.constant.other.option.shell) (#match? @tm.constant.other.option.shell "^-"))
(variable_assignment value: [(word) (concatenation)] @tm.string.unquoted.shell)
(variable_assignment "=" @tm.keyword.operator.assignment.shell)
; Whole `$var` (including `$`, `${ }`) colored as a variable; `$1` is a positional parameter.
(simple_expansion ["$" (variable_name) (special_variable_name)] @tm.variable.other.normal.shell)
(expansion ["${" "}" (variable_name) (special_variable_name)] @tm.variable.other.normal.shell)
(expansion operator: _ @tm.keyword.operator.expansion.shell)
((simple_expansion "$" @tm.variable.parameter.positional.shell [(variable_name) (special_variable_name)] @tm.variable.parameter.positional.shell @_n)
 (#match? @_n "^([0-9]+|[@*])$"))
((expansion "${" @tm.variable.parameter.positional.shell [(variable_name) (special_variable_name)] @tm.variable.parameter.positional.shell @_n "}" @tm.variable.parameter.positional.shell)
 (#match? @_n "^([0-9]+|[@*])$"))
(case_item value: (_) @tm.string.unquoted.pattern.shell__string.regexp.unquoted.shell)
(case_item ")" @tm.keyword.operator.pattern.case.shell)
"|" @tm.keyword.operator.pipe.shell
(file_redirect [">" ">>" "<" ">&" "&>"] @tm.keyword.operator.redirect.shell)
(file_redirect descriptor: (file_descriptor) @tm.keyword.operator.redirect.shell)
(test_operator) @tm.keyword.operator.logical.shell
(unary_expression operator: "!" @tm.keyword.operator.logical.shell)
(binary_expression operator: ["=" "==" "!=" "=~" "&&" "||"] @tm.keyword.operator.logical.shell)
(list ["&&" "||"] @tm.keyword.operator.pipe.shell)
