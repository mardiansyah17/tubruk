; Written for this project (the tree-sitter-graphql crate ships no highlight query).
(field (name) @property)
(field (alias (name) @property))
(field_definition (name) @property)
(input_value_definition (name) @variable.parameter)
(argument (name) @variable.parameter)
(object_field (name) @property)
(named_type (name) @type)
(fragment_name (name) @type)
(type_condition (named_type (name) @type))
(directive (name) @attribute)
"@" @attribute
(variable) @variable
(enum_value) @constant
(operation_definition (name) @function)
(string_value) @string
(description) @comment
[(int_value) (float_value)] @number
(boolean_value) @boolean
(null_value) @constant.builtin
(comment) @comment
[
  "directive" "enum" "extend" "fragment" "implements" "input" "interface" "mutation" "on" "query"
  "repeatable" "scalar" "schema" "subscription" "type" "union"
] @keyword
(operation_type) @keyword
