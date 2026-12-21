; Additions after the bundled JavaScript/TypeScript query so the scopes match the VS Code TextMate
; grammar. `.LANG` is replaced by the language scope suffix (`js`, `ts`, `tsx`), see `Def::lang`.

; Plain identifier: a variable, not a type (VS Code does not guess from capital letters).
(identifier) @tm.variable.other.readwrite.LANG
(shorthand_property_identifier) @tm.variable.other.readwrite.LANG
((identifier) @tm.variable.other.constant.LANG (#match? @tm.variable.other.constant.LANG "^[A-Z][_$0-9A-Z]*$"))
(this) @tm.variable.language.this.LANG
((identifier) @tm.support.class.promise.LANG (#eq? @tm.support.class.promise.LANG "Promise"))
(super) @tm.variable.language.super.LANG

; Member access
(member_expression object: (identifier) @tm.variable.other.object.LANG)
((member_expression object: (identifier) @tm.variable.other.constant.object.LANG)
 (#match? @tm.variable.other.constant.object.LANG "^[A-Z][_$0-9A-Z]*$"))
(member_expression property: (property_identifier) @tm.variable.other.property.LANG)
((member_expression property: (property_identifier) @tm.variable.other.constant.property.LANG)
 (#match? @tm.variable.other.constant.property.LANG "^[A-Z][_$0-9A-Z]*$"))
(member_expression "." @tm.punctuation.accessor.LANG)

; Declarations
(variable_declarator name: (identifier) @tm.meta.definition.variable.LANG__variable.other.readwrite.LANG)
(lexical_declaration "const" (variable_declarator name: (identifier) @tm.meta.definition.variable.LANG__variable.other.constant.LANG))
(variable_declarator name: (identifier) @tm.meta.definition.variable.LANG__entity.name.function.LANG value: [(arrow_function) (function_expression)])
(lexical_declaration "const"
  (variable_declarator name: (identifier) @tm.meta.definition.variable.LANG__variable.other.constant.LANG__entity.name.function.LANG
    value: [(arrow_function) (function_expression)]))
(variable_declarator name: (object_pattern (shorthand_property_identifier_pattern) @tm.meta.definition.variable.LANG__variable.other.readwrite.LANG))
(variable_declarator name: (object_pattern (object_assignment_pattern left: (shorthand_property_identifier_pattern) @tm.meta.definition.variable.LANG__variable.other.readwrite.LANG)))
(lexical_declaration "const" (variable_declarator name: (object_pattern (shorthand_property_identifier_pattern) @tm.meta.definition.variable.LANG__variable.other.constant.LANG)))
(lexical_declaration "const" (variable_declarator name: (object_pattern (object_assignment_pattern left: (shorthand_property_identifier_pattern) @tm.meta.definition.variable.LANG__variable.other.constant.LANG))))
(lexical_declaration "const" (variable_declarator name: (object_pattern (pair_pattern value: (identifier) @tm.meta.definition.variable.LANG__variable.other.constant.LANG))))
(lexical_declaration "const" (variable_declarator name: (array_pattern (identifier) @tm.meta.definition.variable.LANG__variable.other.constant.LANG)))
(assignment_expression left: (identifier) @tm.entity.name.function.LANG right: [(arrow_function) (function_expression)])
(assignment_expression left: (member_expression property: (property_identifier) @tm.entity.name.function.LANG) right: [(arrow_function) (function_expression)])
(binary_expression "instanceof" right: (identifier) @tm.entity.name.type.LANG)
(function_declaration name: (identifier) @tm.entity.name.function.LANG)
(function_expression name: (identifier) @tm.entity.name.function.LANG)
(method_definition name: (property_identifier) @tm.entity.name.function.LANG)
(class_declaration name: (_) @tm.entity.name.type.class.LANG)
(class name: (_) @tm.entity.name.type.class.LANG)

; Parameter
(arrow_function parameter: (identifier) @tm.variable.parameter.LANG)

; Calls
(call_expression function: (identifier) @tm.entity.name.function.LANG)
(call_expression function: (member_expression property: (property_identifier) @tm.entity.name.function.LANG))
(new_expression "new" @tm.new.expr.LANG__keyword.operator.new.LANG)
(new_expression constructor: (identifier) @tm.new.expr.LANG__entity.name.function.LANG)

; Objects
(pair key: (property_identifier) @tm.meta.object-literal.key.LANG)
(pair ":" @tm.meta.object-literal.key.LANG__punctuation.separator.key-value.LANG)
(pair key: (property_identifier) @tm.meta.object-literal.key.LANG__entity.name.function.LANG value: [(arrow_function) (function_expression)])
(spread_element "..." @tm.keyword.operator.spread.LANG)
(rest_pattern "..." @tm.keyword.operator.rest.LANG)
(ternary_expression ["?" ":"] @tm.keyword.operator.ternary.LANG)

; Import
(import_clause (identifier) @tm.meta.import.LANG__variable.other.readwrite.alias.LANG)
(namespace_import (identifier) @tm.meta.import.LANG__variable.other.readwrite.alias.LANG)
(import_specifier name: (identifier) @tm.meta.import.LANG__variable.other.readwrite.alias.LANG)
(import_specifier name: (identifier) @tm.meta.import.LANG__variable.other.readwrite.LANG alias: (identifier))
(import_specifier alias: (identifier) @tm.meta.import.LANG__variable.other.readwrite.alias.LANG)
(export_specifier name: (identifier) @tm.meta.export.LANG__variable.other.readwrite.alias.LANG)
(export_specifier alias: (identifier) @tm.meta.export.LANG__variable.other.readwrite.alias.LANG)

; String
(string ["\"" "'"] @tm.string.quoted.LANG__punctuation.definition.string.begin.LANG)
(template_string "`" @tm.string.template.LANG__punctuation.definition.string.template.begin.LANG)
(template_substitution "${" @tm.string.template.LANG__punctuation.definition.template-expression.begin.LANG)
(template_substitution "}" @tm.string.template.LANG__punctuation.definition.template-expression.end.LANG)
(escape_sequence) @tm.constant.character.escape.LANG
(regex "/" @tm.string.regexp.LANG__punctuation.definition.string.begin.LANG)
(regex_flags) @tm.string.regexp.LANG__keyword.other.LANG

; Miscellaneous
(for_in_statement "const" left: (identifier) @tm.meta.definition.variable.LANG__variable.other.constant.LANG)
(labeled_statement label: (statement_identifier) @tm.entity.name.label.LANG)
(break_statement label: (statement_identifier) @tm.entity.name.label.LANG)
(continue_statement label: (statement_identifier) @tm.entity.name.label.LANG)
(member_expression property: (private_property_identifier) @tm.variable.other.property.LANG)
(object_pattern (pair_pattern ":" @tm.punctuation.destructuring.LANG))

; Built-in classes and objects (not after `.`), like the VS Code TypeScript grammar.
((identifier) @tm.support.class.builtin.LANG
 (#match? @tm.support.class.builtin.LANG "^(Array|ArrayBuffer|Atomics|BigInt|BigInt64Array|BigUint64Array|Boolean|DataView|Date|Float32Array|Float64Array|Function|Generator|GeneratorFunction|Int8Array|Int16Array|Int32Array|Intl|Map|Number|Object|Proxy|Reflect|RegExp|Set|SharedArrayBuffer|SIMD|String|Symbol|TypedArray|Uint8Array|Uint16Array|Uint32Array|Uint8ClampedArray|WeakMap|WeakSet)$"))
(new_expression constructor: ((identifier) @tm.new.expr.LANG__support.class.builtin.LANG
 (#match? @tm.new.expr.LANG__support.class.builtin.LANG "^(Array|ArrayBuffer|BigInt64Array|BigUint64Array|Boolean|DataView|Date|Float32Array|Float64Array|Function|Int8Array|Int16Array|Int32Array|Map|Number|Object|Proxy|RegExp|Set|SharedArrayBuffer|String|Symbol|Uint8Array|Uint16Array|Uint32Array|Uint8ClampedArray|WeakMap|WeakSet)$")))
((identifier) @tm.support.constant.math.LANG (#eq? @tm.support.constant.math.LANG "Math"))
(new_expression constructor: (member_expression property: (property_identifier) @tm.new.expr.LANG__entity.name.function.LANG))
