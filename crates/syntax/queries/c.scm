; After the built-in C query and `c-before.scm` (C) / `cpp-before.scm` (C++) so scopes match
; VS Code's TextMate grammar (cpp-textmate-grammar). Used by C and C++ (the C++ grammar inherits C
; nodes); C++-specific additions in `cpp.scm`.
; ponytail: macro bodies (`preproc_arg`) as raw text, format placeholders (`%d`), number suffixes
; (`ULL`), include `<` `>`, and Doxygen tags in comments aren't colored yet; needs a per-token scanner
; like `python.rs`.

; Built-in types (`size_t`, `uint32_t`: `built-in`, the rest `built-in.primitive`).
[(primitive_type) (sized_type_specifier)] @tm.storage.type.built-in.primitive.LANG
((primitive_type) @tm.storage.type.built-in.LANG (#match? @tm.storage.type.built-in.LANG "_t$"))

; Member access: object before `.`/`->`, last member.
(field_expression argument: (identifier) @tm.variable.other.object.access.LANG)
(field_expression field: (field_identifier) @tm.variable.other.member.LANG)
(field_expression argument: (field_expression field: (field_identifier) @tm.variable.other.object.access.LANG))
(field_expression "->" @tm.punctuation.separator.pointer-access.LANG)
(field_expression "." @tm.punctuation.separator.dot-access.LANG)

; Functions: definitions/declarations and calls.
(function_declarator declarator: (identifier) @tm.entity.name.function.LANG)
(call_expression function: (identifier) @tm.entity.name.function.LANG)
(call_expression function: (field_expression field: (field_identifier) @tm.entity.name.function.member.LANG))

; Indexed names (`buf[16]`, `ranges[i]`).
(subscript_expression argument: (identifier) @tm.variable.object.LANG)
(array_declarator declarator: (identifier) @tm.variable.object.LANG)

; Parameters (also `*p`, `**p`, `p[]`).
[(parameter_declaration declarator: (identifier) @tm.variable.parameter.probably.LANG)
 (parameter_declaration declarator: (_ declarator: (identifier) @tm.variable.parameter.probably.LANG))
 (parameter_declaration declarator: (_ declarator: (_ declarator: (identifier) @tm.variable.parameter.probably.LANG)))]
(parameter_declaration declarator: (array_declarator ["[" "]"] @tm.storage.modifier.array.bracket.square.LANG))

; Preprocessor: macro names and their parameters.
(preproc_def name: (identifier) @tm.entity.name.function.preprocessor.LANG)
(preproc_function_def name: (identifier) @tm.entity.name.function.preprocessor.LANG)
(preproc_params (identifier) @tm.variable.parameter.preprocessor.LANG)
(preproc_ifdef name: (identifier) @tm.entity.name.function.preprocessor.LANG)

; Literals.
[(true) (false) (null)] @tm.constant.language.LANG
(char_literal) @tm.string.quoted.single.LANG
(char_literal "'" @tm.string.quoted.single.LANG__punctuation.definition.string.begin.LANG)
(escape_sequence) @tm.constant.character.escape.LANG

; Keywords and operators missing from the built-in query.
"goto" @tm.keyword.control.LANG
["!" "~" "%" "/" "^" "|" "<<" ">>" "*=" "/=" "%=" "&=" "|=" "^=" "<<=" ">>="] @tm.keyword.operator.LANG
["<=" ">="] @tm.keyword.operator.comparison.LANG
(conditional_expression ["?" ":"] @tm.keyword.operator.ternary.LANG)
