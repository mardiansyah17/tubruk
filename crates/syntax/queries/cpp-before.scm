; Before `c.scm`, C++ only: VS Code's C++ TextMate grammar colors plain names and fields
; as variables (including CONSTANTS); types stay types.
(identifier) @tm.variable.other.cpp
(field_identifier) @tm.variable.other.cpp
(statement_identifier) @tm.none
((type_identifier) @tm.storage.type.built-in.cpp
 (#match? @tm.storage.type.built-in.cpp "^(u?int(8|16|32|64|max|ptr)_t|u?int_(least|fast)(8|16|32|64)_t|s?size_t|ptrdiff_t|wchar_t|char(8|16|32)_t)$"))
