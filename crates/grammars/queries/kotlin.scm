; Written for this project (the tree-sitter-kotlin-ng grammar ships no highlight query).
(identifier) @variable
(function_declaration (identifier) @function)
(call_expression (identifier) @function)
(class_declaration (identifier) @type)
(object_declaration (identifier) @type)
(user_type (identifier) @type)
(class_parameter (identifier) @variable.parameter)
(parameter (identifier) @variable.parameter)
(annotation) @attribute
(label) @label
[(this_expression) (super_expression)] @variable.builtin
[(number_literal) (float_literal)] @number
[(string_literal) (multiline_string_literal) (character_literal)] @string
(escape_sequence) @escape
[(line_comment) (block_comment) (shebang)] @comment
[
  "abstract" "actual" "annotation" "as" "by" "catch" "class" "companion" "const" "constructor"
  "crossinline" "data" "do" "else" "enum" "expect" "external" "final" "finally" "for" "fun"
  "if" "import" "in" "infix" "init" "inline" "inner" "interface" "internal" "is" "lateinit"
  "noinline" "object" "open" "operator" "out" "override" "package" "private" "protected"
  "public" "return" "sealed" "suspend" "tailrec" "throw" "try" "typealias" "val" "value"
  "var" "vararg" "when" "where" "while"
] @keyword
