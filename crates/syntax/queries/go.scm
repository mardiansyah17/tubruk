; After the built-in Go query so scopes match the VS Code TextMate grammar (go.tmLanguage).
; ponytail: format placeholders (`%d`), number prefixes (`0x`, `e`), and rune quotes (`'c'`) are not
; split yet; that needs a per-token scanner like `python.rs`.

; Calls: functions and methods are both `support`; builtins are special.
(call_expression function: (identifier) @tm.entity.name.function.support.go)
(call_expression function: (selector_expression field: (field_identifier) @tm.entity.name.function.support.go))
((call_expression function: (identifier) @tm.entity.name.function.support.builtin.go)
 (#match? @tm.entity.name.function.support.builtin.go "^(append|cap|clear|close|complex|copy|delete|imag|len|make|max|min|new|panic|print|println|real|recover)$"))

; Definitions of functions, methods, and interface methods.
(function_declaration name: (identifier) @tm.entity.name.function.go)
(method_declaration name: (field_identifier) @tm.entity.name.function.go)
(method_elem name: (field_identifier) @tm.entity.name.function.support.go)

; Parameters (including receivers, named results, and type parameters).
(parameter_declaration name: (identifier) @tm.variable.parameter.go)
(variadic_parameter_declaration name: (identifier) @tm.variable.parameter.go)
(type_parameter_declaration name: (identifier) @tm.variable.parameter.go)

; Packages: the name in `package` and type qualifiers (`sync.Mutex`: both are types).
(package_clause (package_identifier) @tm.entity.name.type.package.go)
(qualified_type package: (package_identifier) @tm.entity.name.type.go)

; Constants, labels, and `nil` in type position (`case nil:` in a type switch).
(const_spec name: (identifier) @tm.variable.other.constant.go)
(labeled_statement label: (label_name) @tm.variable.other.label.go)
[(goto_statement (label_name) @tm.variable.other.label.go)
 (break_statement (label_name) @tm.variable.other.label.go)
 (continue_statement (label_name) @tm.variable.other.label.go)]
((type_identifier) @tm.constant.language.null.go (#eq? @tm.constant.language.null.go "nil"))
