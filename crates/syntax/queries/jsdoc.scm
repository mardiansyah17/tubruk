; `/** */` comments in JS/TS (injected language), scopes match the `docblock` rules of the VS Code
; JavaScript/TypeScript TextMate grammar. Themes use the selector `comment.block.documentation <x>`, so
; all scopes are under that parent.
; ponytail: `@example` content is not colored as code, tags mid-sentence (`Parse @page ..`)
; are not recognized by this grammar, and `=value` in `[name=value]` keeps the name color.

; Single-line comments (`/** @type {T} */`) are parsed by this grammar as an ERROR at the root.
[(document) (ERROR)] @tm.comment.block.documentation

(tag_name) @tm.comment.block.documentation__storage.type.class.jsdoc

; Types `{string|number}` and inline tags `{@link Foo}`
(tag ["{" "}"] @tm.comment.block.documentation__entity.name.type.instance.jsdoc)
(type) @tm.comment.block.documentation__entity.name.type.instance.jsdoc
(inline_tag) @tm.comment.block.documentation__entity.name.type.instance.jsdoc
(inline_tag (tag_name) @tm.comment.block.documentation__entity.name.type.instance.jsdoc__storage.type.class.jsdoc)
(inline_tag (description) @tm.comment.block.documentation__entity.name.type.instance.jsdoc__variable.other.description.jsdoc)

; Names after a type: parameters, properties; `[optional]` only after `{Type}`. `@typedef {T} Name`
; is a type.
(tag [(identifier) (member_expression) (path_expression) (qualified_expression)] @tm.comment.block.documentation__variable.other.jsdoc)
(tag "}" . [(optional_identifier) (array_expression)] @tm.comment.block.documentation__variable.other.jsdoc)
((tag (tag_name) @_tag (identifier) @tm.comment.block.documentation__entity.name.type.instance.jsdoc)
 (#any-of? @_tag "@typedef" "@callback"))
