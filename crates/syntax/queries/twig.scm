; After the tree-sitter-jinja-dialects query for Twig files, so scopes match VS Code's
; twig-language-2 TextMate grammar.
(comment ["{#" "{#-" "{#~"] @tm.comment.block.twig__punctuation.definition.comment.begin.twig)
(comment ["#}" "-#}" "~#}"] @tm.comment.block.twig__punctuation.definition.comment.end.twig)
"|" @tm.keyword.operator.other.twig
(set_statement "=" @tm.keyword.operator.assignment.twig)
