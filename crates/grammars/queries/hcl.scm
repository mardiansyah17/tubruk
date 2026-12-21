; Written for this project (the tree-sitter-hcl grammar ships no highlight query).
(block (identifier) @type)
(attribute (identifier) @property)
(get_attr (identifier) @property)
(object_elem key: (expression (variable_expr (identifier) @property)))
(function_call (identifier) @function)
(variable_expr (identifier) @variable)
[(quoted_template) (template_literal) (heredoc_template) (heredoc_identifier) (heredoc_start)] @string
(template_interpolation) @punctuation
(template_interpolation (expression (variable_expr (identifier) @variable)))
(numeric_lit) @number
(bool_lit) @boolean
(null_lit) @constant.builtin
(comment) @comment
["if" "else" "endif" "for" "endfor" "in"] @keyword
