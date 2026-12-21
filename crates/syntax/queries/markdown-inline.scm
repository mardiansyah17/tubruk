; Additions after the Markdown inline query so scopes match the VS Code TextMate grammar.
(code_span) @tm.markup.inline.raw.string.markdown
(code_span_delimiter) @tm.markup.inline.raw.string.markdown__punctuation.definition.raw.markdown
(emphasis) @tm.markup.italic.markdown
(emphasis (emphasis_delimiter) @tm.markup.italic.markdown__punctuation.definition.italic.markdown)
(strong_emphasis) @tm.markup.bold.markdown
(strong_emphasis (emphasis_delimiter) @tm.markup.bold.markdown__punctuation.definition.bold.markdown)
(strikethrough) @tm.markup.strikethrough.markdown
(inline_link (link_text) @tm.meta.link.inline.markdown__string.other.link.title.markdown)
(inline_link ["[" "]"] @tm.meta.link.inline.markdown__punctuation.definition.link.title.begin.markdown)
(inline_link ["(" ")"] @tm.meta.link.inline.markdown__punctuation.definition.metadata.markdown)
(inline_link (link_destination) @tm.meta.link.inline.markdown__markup.underline.link.markdown)
(image (image_description) @tm.meta.image.inline.markdown__string.other.link.description.markdown)
(image ["!" "[" "]"] @tm.meta.image.inline.markdown__punctuation.definition.link.description.begin.markdown)
(image ["(" ")"] @tm.meta.image.inline.markdown__punctuation.definition.metadata.markdown)
(image (link_destination) @tm.meta.image.inline.markdown__markup.underline.link.image.markdown)
; Inline code in bold/italic text is bold/italic too, like VS Code's scope stacking.
(strong_emphasis (code_span) @tm.markup.bold.markdown__markup.inline.raw.string.markdown)
(strong_emphasis (code_span (code_span_delimiter) @tm.markup.bold.markdown__markup.inline.raw.string.markdown__punctuation.definition.raw.markdown))
(emphasis (code_span) @tm.markup.italic.markdown__markup.inline.raw.string.markdown)
(emphasis (code_span (code_span_delimiter) @tm.markup.italic.markdown__markup.inline.raw.string.markdown__punctuation.definition.raw.markdown))
(backslash_escape) @tm.constant.character.escape.markdown
