; Additions after the bundled CSS and SCSS queries so the scopes match the TextMate grammar in
; VS Code. `@tm.<scope>` = TextMate scope as is, `__` separates levels (`a__b` = `a b`);
; `@tm.none` removes the color of an earlier pattern.

; Selector
(class_selector "." @tm.entity.other.attribute-name.class__punctuation.definition.entity)
(class_selector (class_name) @tm.entity.other.attribute-name.class)
(id_selector "#" @tm.entity.other.attribute-name.id__punctuation.definition.entity)
(id_selector (id_name) @tm.entity.other.attribute-name.id)
(pseudo_class_selector ":" @tm.entity.other.attribute-name.pseudo-class__punctuation.definition.entity)
(pseudo_class_selector (class_name) @tm.entity.other.attribute-name.pseudo-class)
(pseudo_element_selector "::" @tm.entity.other.attribute-name.pseudo-element__punctuation.definition.entity)
(pseudo_element_selector (tag_name) @tm.entity.other.attribute-name.pseudo-element)
(attribute_selector ["[" "]"] @tm.punctuation.definition.entity.bracket.square)
(attribute_selector (attribute_name) @tm.entity.other.attribute-name)
(attribute_selector ["=" "~=" "^=" "|=" "*=" "$="] @tm.keyword.operator.pattern)
(attribute_selector (plain_value) @tm.string.unquoted.attribute-value)
(universal_selector) @tm.entity.name.tag.wildcard
(nesting_selector) @tm.entity.name.tag.reference
(child_selector ">" @tm.keyword.operator.combinator)
(sibling_selector "~" @tm.keyword.operator.combinator)
(adjacent_sibling_selector "+" @tm.keyword.operator.combinator)

; Declarations
(property_name) @tm.support.type.property-name
((property_name) @tm.variable.prop (#match? @tm.variable.prop "^--"))
((property_name) @tm.support.type.vendored.property-name
 (#match? @tm.support.type.vendored.property-name "(?i)^(-(ah|apple|atsc|epub|hp|khtml|moz|ms|o|rim|ro|tc|wap|webkit|xv)|mso|prince)-[a-zA-Z-]+$"))
(declaration ":" @tm.punctuation.separator.key-value)
(declaration ";" @tm.punctuation.terminator.rule)
(important) @tm.keyword.other.important
(block "{" @tm.punctuation.section.property-list.begin.bracket.curly)
(block "}" @tm.punctuation.section.property-list.end.bracket.curly)
"," @tm.punctuation.separator.list.comma

; Values
(integer_value) @tm.constant.numeric
(float_value) @tm.constant.numeric
(unit) @tm.constant.numeric__keyword.other.unit
(color_value) @tm.constant.other.color.rgb-value.hex
(color_value "#" @tm.constant.other.color.rgb-value.hex__punctuation.definition.constant)
(string_value) @tm.string.quoted
(string_value ["\"" "'"] @tm.string.quoted__punctuation.definition.string.begin)
(function_name) @tm.support.function.misc
(arguments "(" @tm.punctuation.section.function.begin.bracket.round)
(arguments ")" @tm.punctuation.section.function.end.bracket.round)
(binary_expression ["+" "-" "*" "/"] @tm.none)
((plain_value) @tm.variable.argument (#match? @tm.variable.argument "^--"))
((plain_value) @tm.support.constant.vendored.property-value
 (#match? @tm.support.constant.vendored.property-value "(?i)^(-(ah|apple|atsc|epub|hp|khtml|moz|ms|o|rim|ro|tc|wap|webkit|xv)|mso|prince)-[a-zA-Z-]+$"))
; Operators are colored only inside calc() and math functions, like VS Code.
((call_expression (function_name) @_f (arguments (binary_expression ["+" "-" "*" "/"] @tm.keyword.operator.arithmetic)))
 (#match? @_f "(?i)^(calc|clamp|max|min|minmax|repeat|abs|sign|pow|sqrt|hypot|log|exp|sin|cos|tan|asin|acos|atan|atan2)$"))

; At-rule
(feature_query "(" @tm.punctuation.definition.parameters.begin.bracket.round)
(feature_query ")" @tm.punctuation.definition.parameters.end.bracket.round)
(feature_query (feature_name) @tm.support.type.property-name.media)
(feature_query ":" @tm.punctuation.separator.key-value)
(keyframes_name) @tm.variable.parameter.keyframe-list
(keyframe_block [(from) (to)] @tm.entity.other.keyframe-offset)
(keyframe_block (integer_value) @tm.entity.other.keyframe-offset.percentage)
(keyframe_block (integer_value (unit) @tm.entity.other.keyframe-offset.percentage))

; Value keywords and color names (list from the VS Code CSS grammar).
((plain_value) @tm.support.constant.property-value (#match? @tm.support.constant.property-value "(?i)^(above|absolute|active|add|additive|after-edge|alias|all|all-petite-caps|all-scroll|all-small-caps|alpha|alphabetic|alternate|alternate-reverse|always|antialiased|auto|auto-fill|auto-fit|auto-pos|available|avoid|avoid-column|avoid-page|avoid-region|backwards|balance|baseline|before-edge|below|bevel|bidi-override|blink|block|block-axis|block-start|block-end|bold|bolder|border|border-box|both|bottom|bottom-outside|break-all|break-word|bullets|butt|capitalize|caption|cell|center|central|char|circle|clip|clone|close-quote|closest-corner|closest-side|col-resize|collapse|color|color-burn|color-dodge|column|column-reverse|common-ligatures|compact|condensed|contain|content|content-box|contents|context-menu|contextual|copy|cover|crisp-edges|crispEdges|crosshair|cyclic|dark|darken|dashed|decimal|default|dense|diagonal-fractions|difference|digits|disabled|disc|discretionary-ligatures|distribute|distribute-all-lines|distribute-letter|distribute-space|dot|dotted|double|double-circle|downleft|downright|e-resize|each-line|ease|ease-in|ease-in-out|ease-out|economy|ellipse|ellipsis|embed|end|evenodd|ew-resize|exact|exclude|exclusion|expanded|extends|extra-condensed|extra-expanded|fallback|farthest-corner|farthest-side|fill|fill-available|fill-box|filled|fit-content|fixed|flat|flex|flex-end|flex-start|flip|flow|flow-root|forwards|freeze|from-image|full-width|geometricPrecision|georgian|grab|grabbing|grayscale|grid|groove|hand|hanging|hard-light|help|hidden|hide|historical-forms|historical-ligatures|horizontal|horizontal-tb|hue|icon|ideograph-alpha|ideograph-numeric|ideograph-parenthesis|ideograph-space|ideographic|inactive|infinite|inherit|initial|inline|inline-axis|inline-block|inline-end|inline-flex|inline-grid|inline-list-item|inline-start|inline-table|inset|inside|inter-character|inter-ideograph|inter-word|intersect|invert|isolate|isolate-override|italic|jis04|jis78|jis83|jis90|justify|justify-all|kannada|keep-all|landscape|large|larger|left|light|lighten|lighter|line|line-edge|line-through|linear|linearRGB|lining-nums|list-item|local|loose|lowercase|lr|lr-tb|ltr|luminance|luminosity|main-size|mandatory|manipulation|manual|margin-box|match-parent|match-source|mathematical|max-content|medium|menu|message-box|middle|min-content|miter|mixed|move|multiply|n-resize|narrower|ne-resize|nearest-neighbor|nesw-resize|newspaper|no-change|no-clip|no-close-quote|no-common-ligatures|no-contextual|no-discretionary-ligatures|no-drop|no-historical-ligatures|no-open-quote|no-repeat|none|nonzero|normal|not-allowed|nowrap|ns-resize|numbers|numeric|nw-resize|nwse-resize|oblique|oldstyle-nums|open|open-quote|optimizeLegibility|optimizeQuality|optimizeSpeed|optional|ordinal|outset|outside|over|overlay|overline|padding|padding-box|page|painted|pan-down|pan-left|pan-right|pan-up|pan-x|pan-y|paused|petite-caps|pixelated|plaintext|pointer|portrait|pre|pre-line|pre-wrap|preserve-3d|progress|progressive|proportional-nums|proportional-width|proximity|radial|recto|region|relative|remove|repeat|repeat-[xy]|reset-size|reverse|revert|revert-layer|ridge|right|rl|rl-tb|round|row|row-resize|row-reverse|row-severse|rtl|ruby|ruby-base|ruby-base-container|ruby-text|ruby-text-container|run-in|running|s-resize|saturation|scale-down|screen|scroll|scroll-position|se-resize|semi-condensed|semi-expanded|separate|sesame|show|sideways|sideways-left|sideways-lr|sideways-right|sideways-rl|simplified|slashed-zero|slice|small|small-caps|small-caption|smaller|smooth|soft-light|solid|space|space-around|space-between|space-evenly|spell-out|square|sRGB|stacked-fractions|start|static|status-bar|swap|step-end|step-start|sticky|stretch|strict|stroke|stroke-box|style|sub|subgrid|subpixel-antialiased|subtract|super|sw-resize|symbolic|table|table-caption|table-cell|table-column|table-column-group|table-footer-group|table-header-group|table-row|table-row-group|tabular-nums|tb|tb-rl|text|text-after-edge|text-before-edge|text-bottom|text-top|thick|thin|titling-caps|top|top-outside|touch|traditional|transparent|triangle|ultra-condensed|ultra-expanded|under|underline|unicase|unset|upleft|uppercase|upright|use-glyph-orientation|use-script|verso|vertical|vertical-ideographic|vertical-lr|vertical-rl|vertical-text|view-box|visible|visibleFill|visiblePainted|visibleStroke|w-resize|wait|wavy|weight|whitespace|wider|words|wrap|wrap-reverse|x|x-large|x-small|xx-large|xx-small|y|zero|zoom-in|zoom-out)$"))
((plain_value) @tm.support.constant.property-value.list-style-type (#match? @tm.support.constant.property-value.list-style-type "(?i)^(arabic-indic|armenian|bengali|cambodian|circle|cjk-decimal|cjk-earthly-branch|cjk-heavenly-stem|cjk-ideographic|decimal|decimal-leading-zero|devanagari|disc|disclosure-closed|disclosure-open|ethiopic-halehame-am|ethiopic-halehame-ti-e[rt]|ethiopic-numeric|georgian|gujarati|gurmukhi|hangul|hangul-consonant|hebrew|hiragana|hiragana-iroha|japanese-formal|japanese-informal|kannada|katakana|katakana-iroha|khmer|korean-hangul-formal|korean-hanja-formal|korean-hanja-informal|lao|lower-alpha|lower-armenian|lower-greek|lower-latin|lower-roman|malayalam|mongolian|myanmar|oriya|persian|simp-chinese-formal|simp-chinese-informal|square|tamil|telugu|thai|tibetan|trad-chinese-formal|trad-chinese-informal|upper-alpha|upper-armenian|upper-latin|upper-roman|urdu)$"))
((plain_value) @tm.support.constant.font-name (#match? @tm.support.constant.font-name "(?i)^(arial|century|comic|courier|garamond|georgia|helvetica|impact|lucida|symbol|system-ui|system|tahoma|times|trebuchet|ui-monospace|ui-rounded|ui-sans-serif|ui-serif|utopia|verdana|webdings|sans-serif|serif|monospace)$"))
((plain_value) @tm.support.constant.color.w3c-standard-color-name (#match? @tm.support.constant.color.w3c-standard-color-name "(?i)^(aqua|black|blue|fuchsia|gray|green|lime|maroon|navy|olive|orange|purple|red|silver|teal|white|yellow)$"))
((plain_value) @tm.support.constant.color.w3c-extended-color-name (#match? @tm.support.constant.color.w3c-extended-color-name "(?i)^(aliceblue|antiquewhite|aquamarine|azure|beige|bisque|blanchedalmond|blueviolet|brown|burlywood|cadetblue|chartreuse|chocolate|coral|cornflowerblue|cornsilk|crimson|cyan|darkblue|darkcyan|darkgoldenrod|darkgray|darkgreen|darkgrey|darkkhaki|darkmagenta|darkolivegreen|darkorange|darkorchid|darkred|darksalmon|darkseagreen|darkslateblue|darkslategray|darkslategrey|darkturquoise|darkviolet|deeppink|deepskyblue|dimgray|dimgrey|dodgerblue|firebrick|floralwhite|forestgreen|gainsboro|ghostwhite|gold|goldenrod|greenyellow|grey|honeydew|hotpink|indianred|indigo|ivory|khaki|lavender|lavenderblush|lawngreen|lemonchiffon|lightblue|lightcoral|lightcyan|lightgoldenrodyellow|lightgray|lightgreen|lightgrey|lightpink|lightsalmon|lightseagreen|lightskyblue|lightslategray|lightslategrey|lightsteelblue|lightyellow|limegreen|linen|magenta|mediumaquamarine|mediumblue|mediumorchid|mediumpurple|mediumseagreen|mediumslateblue|mediumspringgreen|mediumturquoise|mediumvioletred|midnightblue|mintcream|mistyrose|moccasin|navajowhite|oldlace|olivedrab|orangered|orchid|palegoldenrod|palegreen|paleturquoise|palevioletred|papayawhip|peachpuff|peru|pink|plum|powderblue|rebeccapurple|rosybrown|royalblue|saddlebrown|salmon|sandybrown|seagreen|seashell|sienna|skyblue|slateblue|slategray|slategrey|snow|springgreen|steelblue|tan|thistle|tomato|transparent|turquoise|violet|wheat|whitesmoke|yellowgreen)$"))
((plain_value) @tm.support.constant.color.current (#match? @tm.support.constant.color.current "(?i)^currentColor$"))
((call_expression (function_name) @_f (arguments (plain_value) @tm.keyword.operator.gradient))
 (#match? @_f "(?i)gradient$")
 (#match? @tm.keyword.operator.gradient "(?i)^(from|to|at|in|hue)$"))
