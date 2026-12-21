; Additions after the HTML query (HTML, Vue, Svelte) so scopes match the VS Code TextMate grammar.
(attribute "=" @tm.punctuation.separator.key-value.html)
(attribute (quoted_attribute_value) @tm.string.quoted.double.html)
(attribute (quoted_attribute_value ["\"" "'"] @tm.string.quoted.double.html__punctuation.definition.string.begin.html))
(entity) @tm.constant.character.entity.html
; `<!DOCTYPE html>`: the built-in query colors all of it as a constant.
(doctype) @tm.meta.tag.metadata.doctype.html__entity.other.attribute-name.html
(doctype "<!" @tm.meta.tag.metadata.doctype.html__punctuation.definition.tag.begin.html)
(doctype "doctype" @tm.meta.tag.metadata.doctype.html__entity.name.tag.html)
(doctype ">" @tm.meta.tag.metadata.doctype.html__punctuation.definition.tag.end.html)
