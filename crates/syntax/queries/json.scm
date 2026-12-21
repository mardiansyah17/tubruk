; Additions after the JSON query so scopes match the VS Code TextMate grammar. The built-in query
; gives keys `@string.special.key` and then overrides them with `(string) @string`.
(pair key: (string) @tm.string.json__support.type.property-name.json)
; ponytail: the closing quote is also `.begin` (query anchors ignore anonymous nodes); themes style
; begin/end the same.
(pair key: (string "\"" @tm.string.json__support.type.property-name.json__punctuation.support.type.property-name.begin.json))
(pair ":" @tm.punctuation.separator.dictionary.key-value.json)
