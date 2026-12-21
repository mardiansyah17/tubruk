; Vue additions after html.scm (Volar TextMate grammar scopes). Expression contents are a TypeScript injection.
(directive_attribute "=" @tm.punctuation.separator.key-value.html.vue)
(directive_attribute (quoted_attribute_value ["\"" "'"] @tm.punctuation.definition.string.begin.html.vue))
(directive_attribute ":" @tm.punctuation.attribute-shorthand.bind.html.vue)
(directive_attribute "@" @tm.punctuation.attribute-shorthand.event.html.vue)
(directive_attribute "#" @tm.punctuation.attribute-shorthand.slot.html.vue)
(directive_attribute (directive_name) . ":" @tm.punctuation.separator.key-value.html.vue)
(directive_modifiers "." @tm.punctuation.attribute-shorthand.bind.html.vue)
[(directive_name) (directive_value) (directive_modifier)] @tm.entity.other.attribute-name.html.vue
((directive_name) @tm.keyword.control.conditional.vue (#match? @tm.keyword.control.conditional.vue "^v-(if|else|else-if)$"))
((directive_name) @tm.keyword.control.loop.vue (#eq? @tm.keyword.control.loop.vue "v-for"))
(interpolation "{{" @tm.expression.embedded.vue__punctuation.definition.interpolation.begin.html.vue)
(interpolation "}}" @tm.expression.embedded.vue__punctuation.definition.interpolation.end.html.vue)
