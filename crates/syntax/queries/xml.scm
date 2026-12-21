; Additions after the XML query so scopes match VS Code's TextMate grammar.
(Attribute (Name) @tm.entity.other.attribute-name.localname.xml)
(PseudoAtt (Name) @tm.entity.other.attribute-name.xml)
["version" "encoding" "standalone"] @tm.entity.other.attribute-name.xml
[(VersionNum) (EncName) (AttValue) (PseudoAttValue)] @tm.string.quoted.double.xml
; ponytail: the closing quote is also `.begin`; themes style begin/end the same.
["\"" "'"] @tm.string.quoted.double.xml__punctuation.definition.string.begin.xml
"=" @tm.none
