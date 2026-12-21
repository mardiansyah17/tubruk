; After the Rust query so scopes match VS Code's TextMate grammar (lexical: its rules are per
; token, so they also apply inside `token_tree` macro arguments).

; Fields after `.` without scope; field names in declarations/initializers like variables.
(field_identifier) @tm.none
(field_declaration name: (field_identifier) @tm.variable.other.rust)
(field_initializer field: (field_identifier) @tm.variable.other.rust)
(field_pattern name: (field_identifier) @tm.variable.other.rust)
(token_tree "." . (identifier) @tm.none)
(parameter pattern: (identifier) @tm.variable.other.rust)

; Function and method calls (also in macro arguments).
(call_expression function: (field_expression field: (field_identifier) @tm.meta.function.call.rust__entity.name.function.rust))
(generic_function function: (field_expression field: (field_identifier) @tm.meta.function.call.rust__entity.name.function.rust))
(token_tree (identifier) @tm.meta.function.call.rust__entity.name.function.rust . (token_tree) @_args (#match? @_args "^[(]"))

; Primitive types: `storage.type`, not type names.
(primitive_type) @tm.storage.type.numeric.rust
((primitive_type) @tm.storage.type.primitive.rust (#any-of? @tm.storage.type.primitive.rust "bool" "char" "str"))
((identifier) @tm.storage.type.numeric.rust
 (#match? @tm.storage.type.numeric.rust "^(f16|f32|f64|f128|i128|i16|i32|i64|i8|isize|u128|u16|u32|u64|u8|usize)$"))
((identifier) @tm.storage.type.primitive.rust (#any-of? @tm.storage.type.primitive.rust "bool" "char" "str"))

; Path segments before `::` (also `str::`, `char::`); uppercase stays a type, like VS Code.
[(scoped_identifier path: (identifier) @tm.entity.name.namespace.rust)
 (scoped_identifier path: (scoped_identifier name: (identifier) @tm.entity.name.namespace.rust))
 (scoped_type_identifier path: (identifier) @tm.entity.name.namespace.rust)
 (scoped_type_identifier path: (scoped_identifier name: (identifier) @tm.entity.name.namespace.rust))
 (scoped_use_list path: (identifier) @tm.entity.name.namespace.rust)
 (scoped_use_list path: (scoped_identifier name: (identifier) @tm.entity.name.namespace.rust))
 (token_tree (identifier) @tm.entity.name.namespace.rust . "::")]
((identifier) @tm.entity.name.type.rust (#match? @tm.entity.name.type.rust "^_?[A-Z]"))
((scoped_identifier path: [(identifier) (primitive_type)] @tm.entity.name.namespace.rust)
 (#any-of? @tm.entity.name.namespace.rust "bool" "char" "str"))
; Inside call arguments, the VS Code grammar puts namespace before type (`f(Vec::new())`).
[(arguments (scoped_identifier path: (identifier) @tm.entity.name.namespace.rust))
 (arguments (_ (scoped_identifier path: (identifier) @tm.entity.name.namespace.rust)))
 (arguments (_ (_ (scoped_identifier path: (identifier) @tm.entity.name.namespace.rust))))
 (arguments (_ (scoped_type_identifier path: (identifier) @tm.entity.name.namespace.rust)))
 (arguments (_ (_ (scoped_type_identifier path: (identifier) @tm.entity.name.namespace.rust))))]
; `Name(..)` (also constructors in patterns) is a function call to the VS Code grammar.
[(call_expression function: (identifier) @tm.meta.function.call.rust__entity.name.function.rust)
 (call_expression function: (scoped_identifier name: (identifier) @tm.meta.function.call.rust__entity.name.function.rust))
 (tuple_struct_pattern type: (identifier) @tm.meta.function.call.rust__entity.name.function.rust)
 (tuple_struct_pattern type: (scoped_identifier name: (identifier) @tm.meta.function.call.rust__entity.name.function.rust))]
(macro_invocation macro: (scoped_identifier name: (identifier) @tm.meta.macro.rust__entity.name.function.macro.rust) "!" @tm.meta.macro.rust__entity.name.function.macro.rust)
(token_tree "!" @tm.keyword.operator.logical.rust)
(token_tree (identifier) @tm.meta.macro.rust__entity.name.function.macro.rust . "!" @tm.meta.macro.rust__entity.name.function.macro.rust)
; `default` is not a keyword to the VS Code grammar.
(attribute (token_tree "default" @tm.meta.attribute.rust))
(token_tree "default" @tm.meta.function.call.rust__entity.name.function.rust . (token_tree) @_args (#match? @_args "^[(]"))
; Lowercase names imported by `use` without scope (`meta.use.rust`).
([(use_declaration argument: (identifier) @tm.meta.use.rust)
  (use_declaration argument: (scoped_identifier name: (identifier) @tm.meta.use.rust))
  (use_list (identifier) @tm.meta.use.rust)
  (use_list (scoped_identifier name: (identifier) @tm.meta.use.rust))
  (use_as_clause alias: (identifier) @tm.meta.use.rust)]
 (#not-match? @tm.meta.use.rust "^_?[A-Z]"))
(mod_item name: (identifier) @tm.entity.name.module.rust)
"_" @tm.variable.other.rust

; VS Code grammar order: uppercase constants and `Some`/`Ok` beat function calls.
((identifier) @tm.constant.other.caps.rust (#match? @tm.constant.other.caps.rust "^[A-Z]{2}[A-Z0-9_]*$"))
((identifier) @tm.entity.name.type.option.rust (#any-of? @tm.entity.name.type.option.rust "Some" "None"))
((identifier) @tm.entity.name.type.result.rust (#any-of? @tm.entity.name.type.result.rust "Ok" "Err"))
((type_identifier) @tm.variable.language.self.rust (#eq? @tm.variable.language.self.rust "Self"))
((identifier) @tm.variable.language.self.rust (#eq? @tm.variable.language.self.rust "Self"))
(self) @tm.variable.language.self.rust
(super) @tm.variable.language.super.rust
(crate) @tm.keyword.other.crate.rust

(lifetime "'" @tm.punctuation.definition.lifetime.rust)
(lifetime (identifier) @tm.entity.name.type.lifetime.rust)

; Attributes `#[..]` uncolored except types and literals inside them.
[(attribute_item) (inner_attribute_item)] @tm.meta.attribute.rust
[(attribute_item) (inner_attribute_item)] "#" @tm.meta.attribute.rust__punctuation.definition.attribute.rust
(attribute (identifier) @tm.meta.attribute.rust)
(attribute (token_tree (identifier) @tm.meta.attribute.rust))
(attribute (token_tree (token_tree (identifier) @tm.meta.attribute.rust)))
(attribute (token_tree ((identifier) @tm.meta.attribute.rust__entity.name.type.rust (#match? @tm.meta.attribute.rust__entity.name.type.rust "^_?[A-Z]"))))

; Strings: quotes are `punctuation.definition.string.rust` (without begin/end), so they take the string color.
[(string_literal) (raw_string_literal)] @tm.string.quoted.double.rust
(string_literal "\"" @tm.string.quoted.double.rust__punctuation.definition.string.rust)
(char_literal) @tm.string.quoted.single.char.rust

; Operators.
"." @tm.keyword.operator.access.dot.rust
"::" @tm.keyword.operator.namespace.rust
[".." "..="] @tm.keyword.operator.range.rust
"=" @tm.keyword.operator.assignment.equal.rust
["+=" "-=" "*=" "/=" "%=" "^=" "&=" "|=" "<<=" ">>="] @tm.keyword.operator.assignment.rust
["==" "!=" "<=" ">="] @tm.keyword.operator.comparison.rust
(binary_expression operator: ["<" ">"] @tm.keyword.operator.comparison.rust)
(binary_expression operator: ["+" "-" "*" "/" "%"] @tm.keyword.operator.math.rust)
(binary_expression operator: ["&&" "||"] @tm.keyword.operator.logical.rust)
(binary_expression operator: ["&" "|" "^" "<<" ">>"] @tm.keyword.operator.bitwise.rust)
(unary_expression "!" @tm.keyword.operator.logical.rust)
(unary_expression "-" @tm.keyword.operator.math.rust)
(closure_parameters "|" @tm.keyword.operator.bitwise.rust)
(token_tree ["+" "-" "/" "%"] @tm.keyword.operator.math.rust)
(token_tree ["&&" "||"] @tm.keyword.operator.logical.rust)
(token_tree "|" @tm.keyword.operator.bitwise.rust)
"->" @tm.keyword.operator.arrow.skinny.rust
"=>" @tm.keyword.operator.arrow.fat.rust
":" @tm.keyword.operator.key-value.rust
"?" @tm.keyword.operator.question.rust
"@" @tm.keyword.operator.subpattern.rust
