; After the Prisma query from its library (crates/grammars/queries/prisma.scm), so scopes match
; the TextMate grammar of VS Code's Prisma extension. String quotes take the string color (`quote_pieces`
; skips Prisma).

; The built-in query colors whole arguments as properties; commas and parentheses plain.
[(arguments) (array)] @tm.none

; Block names and configuration keys.
[(generator_declaration (identifier) @tm.entity.name.type.config.prisma)
 (datasource_declaration (identifier) @tm.entity.name.type.config.prisma)]
(model_declaration (identifier) @tm.entity.name.type.model.prisma)
(enum_declaration (identifier) @tm.entity.name.type.enum.prisma)
(assignment_expression (variable) @tm.variable.other.assignment.prisma)

; Column types: primitives `support.type.primitive`, other models/enums `variable.language.relations`.
(column_type (identifier) @tm.variable.language.relations.prisma)
((column_type (identifier) @tm.support.type.primitive.prisma)
 (#any-of? @tm.support.type.primitive.prisma "String" "Boolean" "Int" "BigInt" "Float" "Decimal" "DateTime" "Json" "Bytes" "Unsupported"))
(column_type (array ["[" "]"] @tm.keyword.operator.list_type.prisma))
(column_type (maybe) @tm.keyword.operator.optional_type.prisma)

; Attributes `@id`, `@default(..)`, `@@index(..)`: `@` takes the name color.
[(attribute "@" @tm.entity.name.function.attribute.prisma)
 (attribute (identifier) @tm.entity.name.function.attribute.prisma)
 (attribute (call_expression . (identifier) @tm.entity.name.function.attribute.prisma))
 (block_attribute_declaration "@@" @tm.entity.name.function.attribute.prisma)
 (block_attribute_declaration (call_expression . (identifier) @tm.entity.name.function.attribute.prisma))]

; Arguments: constants (`USER`, `[email]`, `Cascade`), functions (`now()`, `env(..)`), `fields:` keys.
[(arguments (identifier) @tm.support.constant.constant.prisma)
 (array (identifier) @tm.support.constant.constant.prisma)
 (type_expression ":" . (identifier) @tm.support.constant.constant.prisma)]
[(arguments (call_expression . (identifier) @tm.support.function.functional.prisma))
 (assignment_expression (call_expression . (identifier) @tm.support.function.functional.prisma))]
(type_expression . (identifier) @tm.variable.parameter.key.prisma)
(type_expression ":" @tm.punctuation.definition.separator.key-value.prisma)
