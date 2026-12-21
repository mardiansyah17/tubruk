; After `c.scm` for C++ so scopes match VS Code's TextMate grammar.
; ponytail: VS Code heuristics that depend on surrounding text (`std::map<int, int>{}` becoming a
; comparison, `sizeof(Point)` becoming a variable) are deliberately not mimicked. `std::ifstream f(path)`
; is read by tree-sitter as a function declaration (most vexing parse): `path` becomes a type.

; Namespaces and `::`.
(namespace_identifier) @tm.entity.name.scope-resolution.cpp
"::" @tm.punctuation.separator.namespace.access.cpp__punctuation.separator.scope-resolution.cpp
(namespace_definition name: (namespace_identifier) @tm.entity.name.namespace.cpp)
(nested_namespace_specifier (namespace_identifier) @tm.entity.name.namespace.cpp .)
(using_declaration "namespace" [(identifier) @tm.entity.name.namespace.cpp
                                (qualified_identifier name: (identifier) @tm.entity.name.namespace.cpp)])

; Types: names in class/struct/enum definitions, template parameters, `auto`.
(class_specifier name: (type_identifier) @tm.entity.name.type.class.cpp)
(struct_specifier name: (type_identifier) @tm.entity.name.type.struct.cpp)
(enum_specifier name: (type_identifier) @tm.entity.name.type.enum.cpp)
(enumerator name: (identifier) @tm.variable.other.enummember.cpp)
(type_parameter_declaration (type_identifier) @tm.entity.name.type.template.cpp)
(template_parameter_list (optional_parameter_declaration declarator: (identifier) @tm.entity.name.type.template.cpp))
(template_parameter_list (parameter_declaration declarator: (identifier) @tm.entity.name.type.template.cpp))
(placeholder_type_specifier) @tm.storage.type.built-in.primitive.cpp
(this) @tm.variable.language.this.cpp
((type_identifier) @tm.constant.language.cpp (#any-of? @tm.constant.language.cpp "true" "false"))
(field_declaration_list ":" @tm.storage.type.modifier.access.control.cpp__punctuation.separator.colon.access.control.cpp)
(template_argument_list ["<" ">"] @tm.punctuation.section.angle-brackets.template.call.cpp)
(template_parameter_list ["<" ">"] @tm.punctuation.section.angle-brackets.template.definition.cpp)

; Functions: methods in classes, `Class::method`, constructors/destructors, operators, calls
; through a namespace or with template arguments.
(function_declarator declarator: (field_identifier) @tm.entity.name.function.definition.cpp)
(function_declarator declarator: (qualified_identifier name: (identifier) @tm.entity.name.function.definition.cpp))
(function_declarator declarator: (qualified_identifier scope: (namespace_identifier) @tm.entity.name.scope-resolution.function.definition.cpp))
(destructor_name ["~" (identifier)] @tm.entity.name.function.destructor.cpp)
(trailing_return_type "->" @tm.punctuation.definition.function.return-type.cpp)
(operator_name) @tm.entity.name.operator.cpp
(operator_name "operator" @tm.keyword.other.operator.overload.cpp)
(field_initializer (field_identifier) @tm.entity.name.function.call.initializer.cpp)
(call_expression function: (qualified_identifier name: (identifier) @tm.entity.name.function.call.cpp))
(call_expression function: (template_function name: (identifier) @tm.entity.name.function.call.cpp))
(call_expression function: (qualified_identifier name: (template_function name: (identifier) @tm.entity.name.function.call.cpp)))
((template_function name: (identifier) @tm.keyword.operator.cast.cpp)
 (#match? @tm.keyword.operator.cast.cpp "^(static|dynamic|const|reinterpret)_cast$"))

; Parameters: references (`const T& v`), default values, lambda captures.
(parameter_declaration declarator: (reference_declarator (identifier) @tm.variable.parameter.cpp))
(optional_parameter_declaration declarator: (identifier) @tm.variable.parameter.cpp)
(optional_parameter_declaration declarator: (_ (identifier) @tm.variable.parameter.cpp))
(template_parameter_list (optional_parameter_declaration declarator: (identifier) @tm.entity.name.type.template.cpp))
(lambda_capture_specifier (identifier) @tm.variable.parameter.capture.cpp)
