; After the built-in Python query so scopes match the VS Code TextMate grammar (MagicPython).
; Later patterns win, so the order is: plain names, builtins, context (after `.`,
; indexed), magic names, then definitions (parameters, classes, decorators).

; Plain names, names after `.`, CONSTANTS, and calls.
(identifier) @tm.none
(attribute attribute: (identifier) @tm.meta.member.access.python__meta.attribute.python)
((identifier) @tm.constant.other.caps.python (#match? @tm.constant.other.caps.python "^_*[A-Z][_0-9]*[A-Z][A-Z0-9]*(_[A-Za-z0-9_]*)?$"))
(call function: (identifier) @tm.meta.function-call.python__meta.function-call.generic.python)
(call function: (attribute attribute: (identifier) @tm.meta.function-call.python__meta.function-call.generic.python))

; Builtins. Types also in call position (`float(x)`), but indexed names (`list[str]`,
; `Optional[..]`) get no scope except builtin functions and CONSTANTS.
((identifier) @tm.support.type.python
 (#match? @tm.support.type.python "^(bool|bytearray|bytes|classmethod|complex|dict|float|frozenset|int|list|object|property|set|slice|staticmethod|str|tuple|type|super)$"))
(subscript value: (identifier) @tm.meta.item-access.python__meta.indexed-name.python)
(generic_type (identifier) @tm.meta.item-access.python__meta.indexed-name.python)
((subscript value: (identifier) @tm.constant.other.caps.python) (#match? @tm.constant.other.caps.python "^_*[A-Z][_0-9]*[A-Z][A-Z0-9]*(_[A-Za-z0-9_]*)?$"))
((identifier) @tm.support.function.builtin.python
 (#match? @tm.support.function.builtin.python "^(__import__|abs|aiter|all|any|anext|ascii|bin|breakpoint|callable|chr|compile|copyright|credits|delattr|dir|divmod|enumerate|eval|exec|exit|filter|format|getattr|globals|hasattr|hash|help|hex|id|input|isinstance|issubclass|iter|len|license|locals|map|max|memoryview|min|next|oct|open|ord|pow|print|quit|range|reload|repr|reversed|round|setattr|sorted|sum|vars|zip)$"))
((identifier) @tm.variable.legacy.builtin.python
 (#match? @tm.variable.legacy.builtin.python "^(file|reduce|intern|raw_input|unicode|cmp|basestring|execfile|long|xrange)$"))
((identifier) @tm.support.type.exception.python
 (#match? @tm.support.type.exception.python "^(Arithmetic|Assertion|Attribute|Buffer|BlockingIO|BrokenPipe|ChildProcess|(Connection(Aborted|Refused|Reset)?)|EOF|Environment|FileExists|FileNotFound|FloatingPoint|IO|Import|Indentation|Index|Interrupted|IsADirectory|NotADirectory|Permission|ProcessLookup|Timeout|Key|Lookup|Memory|Name|NotImplemented|OS|Overflow|Reference|Runtime|Recursion|Syntax|System|Tab|Type|UnboundLocal|Unicode(Encode|Decode|Translate)?|Value|Windows|ZeroDivision|ModuleNotFound)Error$|^((Pending)?Deprecation|Runtime|Syntax|User|Future|Import|Unicode|Bytes|Resource)?Warning$|^(SystemExit|Stop(Async)?Iteration|KeyboardInterrupt|GeneratorExit|(Base)?Exception)$"))
((identifier) @tm.constant.language.python (#any-of? @tm.constant.language.python "NotImplemented" "Ellipsis"))

; After `.` it is never a builtin.
(attribute attribute: (identifier) @tm.meta.member.access.python__meta.attribute.python)
((attribute attribute: (identifier) @tm.meta.member.access.python__constant.other.caps.python)
 (#match? @tm.meta.member.access.python__constant.other.caps.python "^_*[A-Z][_0-9]*[A-Z][A-Z0-9]*(_[A-Za-z0-9_]*)?$"))
(call function: (attribute attribute: (identifier) @tm.meta.function-call.python__meta.function-call.generic.python))

; Magic names known to MagicPython (also after `.`); other dunders get no scope.
((identifier) @tm.support.function.magic.python
 (#match? @tm.support.function.magic.python "^__(abs|add|aenter|aexit|aiter|and|anext|await|bool|call|ceil|class_getitem|cmp|coerce|complex|contains|copy|deepcopy|del|delattr|delete|delitem|delslice|dir|div|divmod|enter|eq|exit|float|floor|floordiv|format|ge|get|getattr|getattribute|getinitargs|getitem|getnewargs|getslice|getstate|gt|hash|hex|iadd|iand|idiv|ifloordiv|ilshift|imod|imul|index|init|instancecheck|int|invert|ior|ipow|irshift|isub|iter|itruediv|ixor|le|len|long|lshift|lt|missing|mod|mul|ne|neg|new|next|nonzero|oct|or|pos|pow|radd|rand|rdiv|rdivmod|reduce|reduce_ex|repr|reversed|rfloordiv|rlshift|rmod|rmul|ror|round|rpow|rrshift|rshift|rsub|rtruediv|rxor|set|setattr|setitem|set_name|setslice|setstate|sizeof|str|sub|subclasscheck|truediv|trunc|unicode|xor|matmul|rmatmul|imatmul|init_subclass|fspath|bytes|prepare|length_hint)__$"))
((identifier) @tm.support.variable.magic.python
 (#match? @tm.support.variable.magic.python "^__(all|annotations|bases|builtins|class|closure|code|debug|defaults|dict|doc|file|func|globals|kwdefaults|match_args|members|metaclass|methods|module|mro|mro_entries|name|qualname|post_init|self|signature|slots|subclasses|version|weakref|wrapped|classcell|spec|path|package|future|traceback)__$"))
(future_import_statement "__future__" @tm.support.variable.magic.python)
((identifier) @tm.variable.language.special.self.python (#eq? @tm.variable.language.special.self.python "self"))
((identifier) @tm.variable.language.special.cls.python (#eq? @tm.variable.language.special.cls.python "cls"))

; Function definitions: name and parameters (parameters named like builtins stay parameters; `self` and
; `cls` are special). Magic names in `def` come from the `support.function.magic` pattern above.
((function_definition name: (identifier) @tm.meta.function.python__entity.name.function.python)
 (#not-match? @tm.meta.function.python__entity.name.function.python "^__(abs|add|aenter|aexit|aiter|and|anext|await|bool|call|ceil|class_getitem|cmp|coerce|complex|contains|copy|deepcopy|del|delattr|delete|delitem|delslice|dir|div|divmod|enter|eq|exit|float|floor|floordiv|format|ge|get|getattr|getattribute|getinitargs|getitem|getnewargs|getslice|getstate|gt|hash|hex|iadd|iand|idiv|ifloordiv|ilshift|imod|imul|index|init|instancecheck|int|invert|ior|ipow|irshift|isub|iter|itruediv|ixor|le|len|long|lshift|lt|missing|mod|mul|ne|neg|new|next|nonzero|oct|or|pos|pow|radd|rand|rdiv|rdivmod|reduce|reduce_ex|repr|reversed|rfloordiv|rlshift|rmod|rmul|ror|round|rpow|rrshift|rshift|rsub|rtruediv|rxor|set|setattr|setitem|set_name|setslice|setstate|sizeof|str|sub|subclasscheck|truediv|trunc|unicode|xor|matmul|rmatmul|imatmul|init_subclass|fspath|bytes|prepare|length_hint)__$"))
[(parameters (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (lambda_parameters (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (typed_parameter (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (default_parameter name: (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (typed_default_parameter name: (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (list_splat_pattern (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)
 (dictionary_splat_pattern (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python)]
((parameters (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.self.python)
 (#eq? @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.self.python "self"))
((typed_parameter (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.self.python)
 (#eq? @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.self.python "self"))
((parameters (identifier) @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.cls.python) (#eq? @tm.meta.function.parameters.python__variable.parameter.function.language.python__variable.parameter.function.language.special.cls.python "cls"))
(typed_parameter ":" @tm.punctuation.separator.annotation.python)
(typed_default_parameter ":" @tm.punctuation.separator.annotation.python)
(function_definition "->" @tm.punctuation.separator.annotation.result.python)
(keyword_argument name: (identifier) @tm.meta.function-call.arguments.python__variable.parameter.function-call.python)
(keyword_pattern . (identifier) @tm.meta.function-call.arguments.python__variable.parameter.function-call.python)

; Classes: class name not italic, base classes and `metaclass=`.
(class_definition name: (identifier) @tm.entity.name.type.class.python)
(class_definition superclasses: (argument_list (identifier) @tm.entity.other.inherited-class.python))
(class_definition superclasses: (argument_list (attribute (identifier) @tm.meta.class.inheritance.python__entity.other.inherited-class.python)))
(class_definition superclasses: (argument_list "," @tm.meta.class.python__meta.class.inheritance.python__punctuation.separator.inheritance.python))
(class_definition superclasses: (argument_list (keyword_argument name: (identifier) @tm.support.type.metaclass.python value: (identifier) @tm.entity.other.inherited-class.python)))

; Decorators: `@name` and `@a.b` one color, their arguments not; `@property` etc. stay builtin.
(decorator) @tm.meta.function.decorator.python
(decorator "@" @tm.meta.function.decorator.python__entity.name.function.decorator.python)
[(decorator (identifier) @tm.meta.function.decorator.python__entity.name.function.decorator.python)
 (decorator (attribute) @tm.meta.function.decorator.python__entity.name.function.decorator.python)
 (decorator (call function: (_) @tm.meta.function.decorator.python__entity.name.function.decorator.python))]
[(decorator (attribute (identifier) @tm.meta.function.decorator.python__entity.name.function.decorator.python))
 (decorator (call function: (attribute (identifier) @tm.meta.function.decorator.python__entity.name.function.decorator.python)))]
((decorator (identifier) @tm.meta.function.decorator.python__support.type.python)
 (#match? @tm.meta.function.decorator.python__support.type.python "^(classmethod|property|staticmethod)$"))

; Slice `:` only after a name (`a[1:]`, `a.b[1:]`); after `)` or a string it is plain.
(subscript value: [(identifier) (attribute)] subscript: (slice ":" @tm.meta.item-access.python__meta.item-access.arguments.python__punctuation.separator.slice.python))

; Docstring: a string standing alone as a statement (MagicPython does not look at its position);
; escapes inside it are not colored.
(expression_statement (string) @tm.string.quoted.docstring.multi.python)
(expression_statement (string (string_content (escape_sequence) @tm.string.quoted.docstring.multi.python__constant.character.escape.python)))

; f-string: the content of `{ }` is not a string; `{ }`, `{{`, and the format spec.
(interpolation) @tm.meta.fstring.python
(escape_interpolation) @tm.meta.fstring.python__constant.character.escape.python
(interpolation "{" @tm.meta.fstring.python__constant.character.format.placeholder.other.python "}" @tm.meta.fstring.python__constant.character.format.placeholder.other.python)
(type_conversion) @tm.meta.fstring.python__storage.type.format.python
(format_specifier) @tm.meta.fstring.python__storage.type.format.python
