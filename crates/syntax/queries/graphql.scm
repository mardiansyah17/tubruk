; After the GraphQL query from its library (crates/grammars/queries/graphql.scm), so scopes match
; the TextMate grammar of the VS Code GraphQL extension (vscode-graphql-syntax).

; Types: all type names (also in definitions) `support.type`, built-in scalars `support.type.builtin`.
(named_type (name) @tm.support.type.graphql)
[(object_type_definition (name) @tm.support.type.graphql)
 (interface_type_definition (name) @tm.support.type.graphql)
 (input_object_type_definition (name) @tm.support.type.graphql)
 (union_type_definition (name) @tm.support.type.graphql)
 (object_type_extension (name) @tm.support.type.graphql)]
(enum_type_definition (name) @tm.support.type.enum.graphql)
(scalar_type_definition (name) @tm.entity.scalar.graphql)
((named_type (name) @tm.support.type.builtin.graphql) (#any-of? @tm.support.type.builtin.graphql "Int" "Float" "String" "Boolean" "ID"))
"!" @tm.keyword.operator.nulltype.graphql
"&" @tm.keyword.operator.logical.graphql
":" @tm.punctuation.colon.graphql

; Fragment
(fragment_definition (fragment_name (name) @tm.entity.name.fragment.graphql))
(fragment_spread (fragment_name (name) @tm.variable.fragment.graphql))
"..." @tm.keyword.operator.spread.graphql

; Directive: `@` takes the name color.
(directive ["@" (name)] @tm.entity.name.function.directive.graphql)
(directive_definition ["@" (name)] @tm.entity.name.function.directive.graphql)
(directive_location) @tm.support.type.location.graphql

; Variables in operation definitions, input object keys, input fields, `schema` root.
(variable_definition (variable) @tm.meta.variables.graphql__variable.parameter.graphql)
(object_field (name) @tm.constant.object.key.graphql__string.unquoted.graphql)
(object_field ":" @tm.meta.objectvalues.graphql__punctuation.graphql)
(input_fields_definition (input_value_definition (name) @tm.variable.graphql))
(root_operation_type_definition (operation_type) @tm.variable.arguments.graphql)

; Descriptions `"""..."""` and `"..."` are documentation (comments), their quotes too (`quote_pieces`
; skips strings inside `description`).
(description (string_value) @tm.comment.line.documentation.graphql)
((description (string_value) @tm.comment.block.documentation.graphql) (#match? @tm.comment.block.documentation.graphql "^\"\"\""))
