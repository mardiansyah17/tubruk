; Additions after the YAML query so scopes match VS Code's TextMate grammar: mapping keys are
; `entity.name.tag.yaml`, not properties.
(block_mapping_pair key: (flow_node (plain_scalar (string_scalar) @tm.string.unquoted.plain.out.yaml__entity.name.tag.yaml)))
(block_mapping_pair key: (flow_node [(double_quote_scalar) (single_quote_scalar)] @tm.string.quoted.yaml__entity.name.tag.yaml))
(flow_mapping (_ key: (flow_node (plain_scalar (string_scalar) @tm.string.unquoted.plain.in.yaml__entity.name.tag.yaml))))
(flow_mapping (_ key: (flow_node [(double_quote_scalar) (single_quote_scalar)] @tm.string.quoted.yaml__entity.name.tag.yaml)))
":" @tm.punctuation.separator.key-value.mapping.yaml
(block_sequence_item "-" @tm.punctuation.definition.block.sequence.item.yaml)
