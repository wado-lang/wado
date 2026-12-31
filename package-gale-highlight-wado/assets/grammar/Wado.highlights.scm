; Syntax-highlight query for Wado.g4 (Gale highlights.scm subset).
; Captures use the tree-sitter standard vocabulary; each becomes a CSS class.

; Comments, strings, numbers (lexer-rule names)
(LINE_COMMENT) @comment
(BLOCK_COMMENT) @comment

; The `__DATA__` data section: raw embedded text, muted like a comment.
(DATA_SECTION) @comment
(STRING_LITERAL) @string
(BYTE_STRING_LITERAL) @string
(CHAR_LITERAL) @string
(FLOAT) @number
(FLOAT_EXP) @number
(INTEGER) @number

; Template strings. Everything that is not code is string — backticks, text
; chunks, and the `${` / `}` that bracket an interpolation — matching what
; the compiler's own classifier paints. A `${ ... }` holds code; its `:spec`
; tail is formatting metadata, so it mutes.
(TEMPLATE_TEXT) @string
(BACKTICK) @string
(TAG_BACKTICK) @string
(RAW_OPEN) @string
(TAG_RAW_OPEN) @string
(RAW_CLOSE) @string
(INTERP_OPEN) @string
(interpolationEnd "}" @string)

; A tag is the function the template calls. A qualified tag's owner stays
; uncoloured, like the head of `Foo::new`.
(tagName) @function
(tagMember) @function

; A specifier is not code: `${x:>8.2}` must not colour `>` as an operator.
(formatSpec ":" @comment)
(FORMAT_SPEC) @comment

; Constants: `true` / `false` / `null` / `self` are `KeywordCategory::Constant`
; in the compiler's registry, not keywords.
"true" @constant.builtin
"false" @constant.builtin
"null" @constant.builtin
"self" @constant.builtin

; `matches` lexes as a keyword but is a binary pattern-test operator, and
; `vouched` and `move` prefix ones, as is the reserved `unchecked` it parses in
; place of `vouched`.
"matches" @operator
"move" @operator
"unchecked" @operator
"vouched" @operator

; Identifiers the grammar can classify on its own, most specific first. An
; override matches anywhere under its rule and the first one declared wins, so
; a rule nested inside another is listed above it.
;
; Only a rule whose whole subtree is of one nature can carry an override.
; `typeAtom`, `namedBound`, `implTarget` and `genericParam` hold nothing but
; types. For a member name the subtree is whatever `postfixOp` holds beside it,
; so `Wado.g4` wraps each use site in a one-token rule and those carry the
; captures instead.
;
; Telling a function from a variable takes name resolution, which no
; context-free grammar has. `mise run check-highlight` reports what stays
; uncoloured, by the kind the compiler resolved it to.
(typeAtom (IDENTIFIER) @type)
(typeAtom "from" @type)
(typeAtom "of" @type)
(typeAtom "type" @type)
(typeAtom "flags" @type)
(typeAtom "extends" @type)
(typeAtom "each" @type)
(typeAtom "resume" @type)
(typeAtom "yield" @type)
(namedBound (IDENTIFIER) @type)
(namedBound "from" @type)
(namedBound "of" @type)
(namedBound "type" @type)
(namedBound "flags" @type)
(namedBound "extends" @type)
(namedBound "each" @type)
(namedBound "resume" @type)
(namedBound "yield" @type)
(implTarget (IDENTIFIER) @type)
(implTarget "from" @type)
(implTarget "of" @type)
(implTarget "type" @type)
(implTarget "flags" @type)
(implTarget "extends" @type)
(implTarget "each" @type)
(implTarget "resume" @type)
(implTarget "yield" @type)
(genericParam (IDENTIFIER) @type)
(genericParam "from" @type)
(genericParam "of" @type)
(genericParam "type" @type)
(genericParam "flags" @type)
(genericParam "extends" @type)
(genericParam "each" @type)
(genericParam "resume" @type)
(genericParam "yield" @type)
; `.method()`, and `.field` with a field's name wherever it is declared or
; written. A member name is a name whichever word it is, `self` and `Self`
; included, and `memberName` accepts ~47 of them. The whole rule carries the
; capture: the compiler reads every one of those words through its name path.
(methodName) @function.method
(fieldName) @property
(shorthandField) @property
(importKey) @property
; A `::` segment stays uncoloured, a keyword in one too: `Option::None`,
; `Foo::new` and `Branch::else` are one shape that only name resolution splits.
(pathSegment) @none
; A keyword is a name wherever a member's name goes: `fn from(…)`,
; `enum Branch { if, else }`. Listed below the captures above, so `.match`
; stays a method, `.type` a field, and `Branch::else` uncoloured.
(memberKeyword) @variable
; An interpolation holds ordinary code, so its names take the classes the rules
; above give them and nothing more. Painting the rest `@variable` would colour
; inside a template what the same name is left plain outside one.

; Every contextual keyword the `identifier` rule accepts as a name. None of them
; is a keyword there: `let type = 1` binds a variable and `fn from(…)` declares
; a function. The compiler agrees, colouring these words by the position the
; parse read them in rather than by how they lex. (`self` is absent from
; `identifier`: the language reserves it.)
;
; Listed word by word rather than as `(identifier) @variable`, which would also
; claim the IDENTIFIER token and outrank `typeAtom` / `pathSegment` from further
; in, painting every type name and enum case a variable.
(identifier "from" @variable)
(identifier "of" @variable)
(identifier "type" @variable)
(identifier "matches" @variable)
(identifier "world" @variable)
(identifier "interface" @variable)
(identifier "resource" @variable)
(identifier "import" @variable)
(identifier "export" @variable)
(identifier "forward" @variable)
(identifier "trap" @variable)
(identifier "effect" @variable)
(identifier "flags" @variable)
(identifier "variant" @variable)
(identifier "test" @variable)
(identifier "do" @variable)
(identifier "task" @variable)
(identifier "extends" @variable)
(identifier "contract" @variable)
(identifier "each" @variable)
; `resume` and `yield` declare a name wherever no expression begins.
(typeName "resume" @type)
(typeName "yield" @type)
(withItem "from" @type)
(withItem "of" @type)
(withItem "type" @type)
(withItem "flags" @type)
(withItem "extends" @type)
(withItem "each" @type)
(withItem "resume" @type)
(withItem "yield" @type)
(name "resume" @variable)
(name "yield" @variable)
(bindingName "resume" @variable)
(bindingName "yield" @variable)
; A type's name can be a clause's keyword, and so can any other `name`.
(typeName "from" @type)
(typeName "of" @type)
(typeName "type" @type)
(typeName "flags" @type)
(typeName "extends" @type)
(typeName "each" @type)
(clauseKeyword) @variable

; Operators, matching the compiler's `is_highlight_operator` set. `&` / `|`
; (references, unions, closure params) and `::` / `?` / `..` / `...` double as
; punctuation and stay uncoloured on both sides. `>>` is absent because the
; grammar spells a shift `'>' '>'` so `List<Box<i32>>` can close.
; comparison
"==" @operator
"!=" @operator
"<=" @operator
">=" @operator
"<" @operator
">" @operator
; logical
"&&" @operator
"||" @operator
"!" @operator
; arithmetic
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"%" @operator
; bitwise
"^" @operator
"~" @operator
"<<" @operator
; assignment
"+=" @operator
"-=" @operator
"*=" @operator
"/=" @operator
"%=" @operator
"&=" @operator
"|=" @operator
"^=" @operator
"<<=" @operator
">>=" @operator
"=" @operator
; arrows and bounded ranges
"->" @operator
"=>" @operator
"..<" @operator
"..=" @operator

; Keywords (inline literals)
"Self" @keyword
"affine" @keyword
"as" @keyword
"assert" @keyword
"async" @keyword
"break" @keyword
"const" @keyword
"continue" @keyword
"contract" @keyword
"do" @keyword
"each" @keyword
"effect" @keyword
"else" @keyword
"enum" @keyword
"export" @keyword
"extends" @keyword
"flags" @keyword
"fn" @keyword
"for" @keyword
"forward" @keyword
"from" @keyword
"global" @keyword
"if" @keyword
"impl" @keyword
"import" @keyword
"in" @keyword
"interface" @keyword
"internal" @keyword
"let" @keyword
"loop" @keyword
"match" @keyword
"mut" @keyword
"of" @keyword
"pub" @keyword
"resource" @keyword
"resume" @keyword
"return" @keyword
"struct" @keyword
"task" @keyword
"test" @keyword
"trait" @keyword
"trap" @keyword
"type" @keyword
"use" @keyword
"variant" @keyword
"while" @keyword
"with" @keyword
"world" @keyword
"yield" @keyword
