; Written for this project (the tree-sitter-groovy crate does not export a highlight query).
(identifier) @variable
(type_identifier) @type
[(integral_type) (floating_point_type) (boolean_type) (void_type)] @type.builtin
(method_declaration (identifier) @function)
(function_definition (identifier) @function)
(method_invocation (identifier) @function)
(juxt_function_call (identifier) @function)
(formal_parameter (identifier) @variable.parameter)
[(annotation) (marker_annotation)] @attribute
[(this) (super)] @variable.builtin
[(true) (false)] @boolean
(null_literal) @constant.builtin
[
  (decimal_integer_literal) (hex_integer_literal) (octal_integer_literal) (binary_integer_literal)
  (decimal_floating_point_literal) (hex_floating_point_literal)
] @number
[(string_literal) (character_literal)] @string
(string_interpolation) @punctuation
(escape_sequence) @escape
[(line_comment) (block_comment) (shebang)] @comment
[
  "abstract" "as" "assert" "break" "case" "catch" "class" "continue" "def" "default" "do"
  "else" "enum" "extends" "final" "finally" "for" "if" "implements" "import" "in" "instanceof"
  "interface" "new" "package" "private" "protected" "public" "return" "static" "switch"
  "synchronized" "throw" "throws" "transient" "try" "volatile" "while"
] @keyword
