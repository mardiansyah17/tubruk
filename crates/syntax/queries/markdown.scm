; Additions after the Markdown block query so the scopes match VS Code's TextMate grammar.
(atx_heading) @tm.markup.heading.markdown
[(atx_h1_marker) (atx_h2_marker) (atx_h3_marker) (atx_h4_marker) (atx_h5_marker) (atx_h6_marker)] @tm.markup.heading.markdown__punctuation.definition.heading.markdown
(setext_heading) @tm.markup.heading.setext.markdown
[(setext_h1_underline) (setext_h2_underline)] @tm.markup.heading.setext.markdown__punctuation.definition.heading.markdown
; Contents of code blocks without a language (or with an unknown language) are not colored, like VS Code.
(fenced_code_block) @tm.markup.fenced_code.block.markdown
(fenced_code_block_delimiter) @tm.markup.fenced_code.block.markdown__punctuation.definition.markdown
(info_string) @tm.markup.fenced_code.block.markdown__fenced_code.block.language.attributes.markdown
(info_string (language) @tm.markup.fenced_code.block.markdown__fenced_code.block.language.markdown)
(indented_code_block) @tm.markup.raw.block.markdown
(block_quote) @tm.markup.quote.markdown
(block_quote_marker) @tm.markup.quote.markdown__punctuation.definition.quote.begin.markdown
(thematic_break) @tm.meta.separator.markdown
[(list_marker_plus) (list_marker_minus) (list_marker_star) (list_marker_dot) (list_marker_parenthesis)] @tm.punctuation.definition.list.begin.markdown
(backslash_escape) @tm.constant.character.escape.markdown
