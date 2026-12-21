; TypeScript additions after js.scm (nodes that only exist in the TypeScript grammar).
(public_field_definition name: [(property_identifier) (private_property_identifier)] @tm.variable.object.property.LANG)
(required_parameter pattern: (identifier) @tm.variable.parameter.LANG)
(optional_parameter pattern: (identifier) @tm.variable.parameter.LANG)
(required_parameter pattern: (object_pattern (shorthand_property_identifier_pattern) @tm.variable.parameter.LANG))
(required_parameter pattern: (rest_pattern (identifier) @tm.variable.parameter.LANG))
(extends_clause value: (identifier) @tm.entity.other.inherited-class.LANG)

; Types
(type_identifier) @tm.entity.name.type.LANG
(predefined_type) @tm.support.type.primitive.LANG
((predefined_type) @tm.support.type.builtin.LANG (#match? @tm.support.type.builtin.LANG "^(object|symbol)$"))
(literal_type [(null) (undefined)] @tm.support.type.builtin.LANG)
(type_annotation ":" @tm.keyword.operator.type.annotation.LANG)
(union_type "|" @tm.keyword.operator.type.LANG)
(intersection_type "&" @tm.keyword.operator.type.LANG)
(type_arguments "<" @tm.punctuation.definition.typeparameters.begin.LANG)
(type_arguments ">" @tm.punctuation.definition.typeparameters.end.LANG)
(type_parameters "<" @tm.punctuation.definition.typeparameters.begin.LANG)
(type_parameters ">" @tm.punctuation.definition.typeparameters.end.LANG)
(as_expression "as" @tm.keyword.control.as.LANG)
["?" "?:"] @tm.keyword.operator.optional.LANG
(ternary_expression "?" @tm.keyword.operator.ternary.LANG)

; Type declarations (after the generic `type_identifier`)
(interface_declaration name: (type_identifier) @tm.entity.name.type.interface.LANG)
(type_alias_declaration name: (type_identifier) @tm.entity.name.type.alias.LANG)
(enum_declaration name: (identifier) @tm.entity.name.type.enum.LANG)
(enum_body [(property_identifier) (enum_assignment name: (property_identifier))] @tm.variable.other.enummember.LANG)
(class_declaration name: (type_identifier) @tm.entity.name.type.class.LANG)
(extends_type_clause type: (type_identifier) @tm.entity.other.inherited-class.LANG)
(implements_clause (type_identifier) @tm.entity.other.inherited-class.LANG)
(property_signature name: (property_identifier) @tm.variable.object.property.LANG)
(internal_module name: (identifier) @tm.entity.name.type.module.LANG)
(type_arguments (type_identifier) @tm.meta.type.parameters.LANG__entity.name.type.LANG)
(type_parameter name: (type_identifier) @tm.meta.type.parameters.LANG__entity.name.type.LANG)
(nested_type_identifier module: (identifier) @tm.entity.name.type.module.LANG)
; Nested types in generic arguments (`ref<A | null>`, `Map<K, B[]>`) are also `meta.type.parameters`.
(type_arguments (_ (type_identifier) @tm.meta.type.parameters.LANG__entity.name.type.LANG))
(type_arguments (_ (_ (type_identifier) @tm.meta.type.parameters.LANG__entity.name.type.LANG)))
