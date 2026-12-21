; Additions after the HTML query for Astro.
"---" @punctuation.delimiter
["{" "}"] @punctuation.special
; Components (`<Layout>`) like `support.class.component` in VS Code.
((tag_name) @type (#match? @type "^[A-Z]"))
