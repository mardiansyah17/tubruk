; JSX additions (JavaScript and TSX) after js.scm, so tag names don't fall through to
; `variable.other.readwrite` and their scope matches the VS Code TextMate grammar.

; Plain HTML tag: lowercase letters/digits only. Anything else (uppercase, `-`, `motion.div`)
; is treated as a component, following the VS Code grammar's regex.
(jsx_opening_element name: (identifier) @tm.entity.name.tag.LANG)
(jsx_closing_element name: (identifier) @tm.entity.name.tag.LANG)
(jsx_self_closing_element name: (identifier) @tm.entity.name.tag.LANG)
((jsx_opening_element name: (identifier) @tm.entity.name.tag.LANG__support.class.component.LANG)
 (#not-match? @tm.entity.name.tag.LANG__support.class.component.LANG "^[a-z][a-z0-9]*$"))
((jsx_closing_element name: (identifier) @tm.entity.name.tag.LANG__support.class.component.LANG)
 (#not-match? @tm.entity.name.tag.LANG__support.class.component.LANG "^[a-z][a-z0-9]*$"))
((jsx_self_closing_element name: (identifier) @tm.entity.name.tag.LANG__support.class.component.LANG)
 (#not-match? @tm.entity.name.tag.LANG__support.class.component.LANG "^[a-z][a-z0-9]*$"))
(jsx_opening_element name: (member_expression) @tm.entity.name.tag.LANG__support.class.component.LANG)
(jsx_closing_element name: (member_expression) @tm.entity.name.tag.LANG__support.class.component.LANG)
(jsx_self_closing_element name: (member_expression) @tm.entity.name.tag.LANG__support.class.component.LANG)
; The inner parts of `Foo.Bar` / `a.b.c` too, because captures on inner nodes (identifier, `.`) override the outer node.
[(jsx_opening_element name: (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG))
 (jsx_closing_element name: (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG))
 (jsx_self_closing_element name: (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG))
 (jsx_opening_element name: (member_expression (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG)))
 (jsx_closing_element name: (member_expression (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG)))
 (jsx_self_closing_element name: (member_expression (member_expression [(identifier) (property_identifier) "."] @tm.entity.name.tag.LANG__support.class.component.LANG)))]

; `<svg:rect>`
(jsx_namespace_name . (identifier) @tm.entity.name.tag.namespace.LANG)
(jsx_namespace_name ":" @tm.punctuation.separator.namespace.LANG)
(jsx_namespace_name (identifier) @tm.entity.name.tag.LANG .)

; `{ }` in attributes and between tags
(jsx_expression "{" @tm.punctuation.section.embedded.begin.LANG)
(jsx_expression "}" @tm.punctuation.section.embedded.end.LANG)

; `<` `</` open, `>` `/>` close. The `>` in a closing tag can't be captured (pattern rejected
; by tree-sitter: its token is shared), so it stays plain `punctuation`.
(jsx_opening_element "<" @tm.punctuation.definition.tag.begin.LANG)
(jsx_opening_element ">" @tm.punctuation.definition.tag.end.LANG)
(jsx_closing_element "</" @tm.punctuation.definition.tag.begin.LANG)
(jsx_self_closing_element "<" @tm.punctuation.definition.tag.begin.LANG)
(jsx_self_closing_element "/>" @tm.punctuation.definition.tag.end.LANG)
