// ANTLR4 grammar for Wado, consumed by Gale.
// Checked against the compiler's parser by `mise run check-grammar`.

grammar Wado;

options { language = Wado; }

// A hole's specifier follows its first `:` outside brackets. Each open hole
// counts its own braces apart from its parentheses and brackets, as the
// compiler's scanner does: only a `}` closes the hole.
@lexer::members {
    raw_hashes: List<i32> = [];
    hole_braces: List<i32> = [];
    hole_brackets: List<i32> = [];

    fn open_hole(&mut self) {
        self.hole_braces.push(0);
        self.hole_brackets.push(0);
    }

    fn close_brace(&mut self) {
        let Some(depth) = self.hole_braces.last() else {
            return;
        };
        if depth > 0 {
            self.hole_braces[self.hole_braces.len() - 1] = depth - 1;
        } else {
            self.close_hole();
        }
    }

    fn close_hole(&mut self) {
        self.hole_braces.pop();
        self.hole_brackets.pop();
    }

    fn open_brace(&mut self) {
        if let Some(depth) = self.hole_braces.last() {
            self.hole_braces[self.hole_braces.len() - 1] = depth + 1;
        }
    }

    fn open_bracket(&mut self) {
        if let Some(depth) = self.hole_brackets.last() {
            self.hole_brackets[self.hole_brackets.len() - 1] = depth + 1;
        }
    }

    fn close_bracket(&mut self) {
        if let Some(depth) = self.hole_brackets.last() && depth > 0 {
            self.hole_brackets[self.hole_brackets.len() - 1] = depth - 1;
        }
    }

    fn at_hole_top(&self) -> bool {
        return self.hole_braces.last() == Some(0) && self.hole_brackets.last() == Some(0);
    }

    fn ends_name(&self, c: i32) -> bool {
        return c >= 0 && c < 128 && ((c as u8).is_ascii_alphanumeric() || c == b'_');
    }
}

sourceFile
    : innerAttribute* item* EOF
    ;

// A re-export names its members, so it takes no modifier. Only an exported
// function runs asynchronously, and `export(…)` names the world export one
// provides. An `impl` and a `test` take no visibility: each member of an
// `impl` states its own.
item
    : attribute* ('pub' | internalReach)? scopedItem
    | attribute* 'pub'? 'export' exportableItem
    | attribute* 'pub'? 'export' exportTargets? 'async'? 'fn' funcSig
    | attribute* (implBlock | testDecl)
    | attribute* wholeModuleUse
    ;

// The paths name the modules of the package it reaches.
internalReach
    : 'internal' ('(' STRING_LITERAL (',' STRING_LITERAL)* ','? ')')?
    ;

exportTargets
    : '(' exportTarget (',' exportTarget)* ','? ')'
    ;

exportTarget
    : identifier '::' identifier ('::' identifier)?
    ;

// What the Component Model carries across a boundary.
exportableItem
    : useDecl
    | typeAliasDecl
    | structDecl
    | enumDecl
    | variantDecl
    | flagsDecl
    ;

scopedItem
    : exportableItem
    | globalDecl
    | traitDecl
    | interfaceDecl
    | worldDecl
    | resourceDecl
    | 'fn' funcSig
    ;

globalDecl
    : 'global' 'mut'? name ':' typeRef '=' expression ';'
    ;

typeAliasDecl
    : 'type' bindingName genericParams? ('=' typeRef)? ';'
    | 'type' typeRef ';'
    ;

testDecl
    : 'test' STRING_LITERAL? block
    ;

attribute
    : '#' '[' identifier attrArgs? ']'
    ;

innerAttribute
    : '#' '!' '[' (identifier | 'internal') attrArgs? ']'
    ;

attrArgs
    : '(' (attrArg (',' attrArg)* ','?)? ')'
    ;

attrArg
    : identifier ('=' attrValue)?
    | '_'
    | STRING_LITERAL
    | number
    ;

// An array holds strings or names, never both.
attrValue
    : STRING_LITERAL
    | '-'? number
    | identifier
    | '[' ']'
    | '[' STRING_LITERAL (',' STRING_LITERAL)* ','? ']'
    | '[' identifier (',' identifier)* ','? ']'
    ;

number
    : INTEGER
    | FLOAT
    | FLOAT_EXP
    ;

useDecl
    : 'use' '{' importList? '}' useSource
    ;

// A namespace or wildcard import, which no modifier re-exports.
wholeModuleUse
    : 'use' (name | '_') useSource
    ;

useSource
    : 'from' STRING_LITERAL ('with' importAttributes)? ';'
    ;

// A tree of plain values: what the keys mean is the analyzer's and Kiln's.
importAttributes
    : '{' (importAttribute (',' importAttribute)* ','?)? '}'
    ;

importAttribute
    : importKey ':' importValue
    ;

importKey
    : identifier
    ;

importValue
    : STRING_LITERAL
    | '-'? number
    | 'true'
    | 'false'
    | '[' (importValue (',' importValue)* ','?)? ']'
    | importAttributes
    ;

importList
    : importItem (',' importItem)* ','?
    ;

importItem
    : bindingName '::' '{' importList? '}'
    | bindingName ('as' bindingName)?
    | STRING_LITERAL 'as' bindingName
    ;

funcSig
    : bindingName genericParams? '(' paramList? ')' sigTail
    ;

methodSig
    : methodHead sigTail
    ;

// Only a function in an `impl`, a trait, an interface or a resource takes `self`.
methodHead
    : memberDeclName genericParams? '(' (selfParam (',' paramList?)? | paramList)? ')'
    ;

// Elsewhere a contract is checked in the body, so a bodyless declaration takes none.
sigTail
    : returnType? withClause? (contractClause* block | ';')
    ;

contractClause
    : 'contract' exprNoStruct (',' exprNoStruct)?
    ;

identifier
    : IDENTIFIER
    | 'from' | 'of' | 'type' | 'matches' | 'world'
    | 'interface' | 'resource' | 'import' | 'export'
    | 'forward' | 'trap' | 'effect' | 'flags' | 'variant'
    | 'test' | 'do' | 'task' | 'extends' | 'contract'
    ;

// A declared or type name. The compiler lexes `resume` and `yield` as names and
// refuses each only once bound; it is `resume value;` or `yield place;` only
// where a statement begins.
name
    : IDENTIFIER
    | 'resume' | 'yield' | clauseKeyword
    ;

// A keyword only where a declaration or a clause reads it, and a name elsewhere.
clauseKeyword
    : 'from' | 'of' | 'type' | 'flags' | 'extends'
    ;

bindingName
    : identifier
    | 'resume'
    | 'yield'
    ;

// The name a type declaration introduces.
typeName
    : name
    ;

// Defaults trail: a parameter without one follows none with one.
paramList
    : param (',' param)* (',' defaultedParam)* ','?
    | defaultedParam (',' defaultedParam)* ','?
    ;

param
    : attribute* 'mut'? ('_' | bindingName) ':' typeRef
    ;

defaultedParam
    : param '=' expression
    ;

selfParam
    : '&' 'mut'? 'self'
    | 'self'
    ;

returnType
    : '->' typeRef
    ;

withClause
    : 'with' ('(' (withItem (',' withItem)* ','?)? ')' | withItem)
    ;

withItem
    : name
    | '_'
    ;

structDecl
    : 'affine'? 'struct' typeName genericParams? '{' fieldList? '}'
    ;

fieldList
    : fieldDecl (',' fieldDecl)* ','?
    ;

fieldDecl
    : attribute* ('pub' | internalReach)? fieldName ':' typeRef ('=' expression)?
    ;

enumDecl
    : 'enum' typeName '{' enumCaseList? '}'
    ;

enumCaseList
    : enumCase (',' enumCase)* ','?
    ;

enumCase
    : attribute* memberDeclName ('=' expression)?
    ;

flagsDecl
    : 'flags' typeName '{' flagsCaseList? '}'
    ;

flagsCaseList
    : flagsCase (',' flagsCase)* ','?
    ;

flagsCase
    : attribute* memberDeclName
    ;

variantDecl
    : 'affine'? 'variant' typeName genericParams? '{' variantCaseList? '}'
    ;

variantCaseList
    : variantCase (',' variantCase)* ','?
    ;

variantCase
    : attribute* memberDeclName ('(' typeRef ','? ')')?
    ;

traitDecl
    : 'affine'? 'trait' typeName genericParams? (':' namedBounds)? withClause? '{' traitMember* '}'
    ;

interfaceDecl
    : 'interface' typeName '{' operation* '}'
    ;

worldDecl
    : 'world' name '{' worldItem* '}'
    ;

worldItem
    : 'import' name ';'
    | 'export' ('async'? 'fn' bindingName genericParams? '(' paramList? ')' returnType? | name) ';'
    ;

resourceDecl
    : 'resource' typeName genericParams? ('extends' typeRef)? ('{' operation* '}' | ';')
    ;

// A trait method's contract binds every implementation, so it needs no body.
traitMember
    : attribute* 'affine'? 'type' typeName genericParams? (':' namedBounds)? ';'
    | attribute* 'fn' methodHead returnType? withClause? contractClause* (block | ';')
    ;

// An interface operation or a resource method: modifiers come from the
// declaration, and a contract is not supported yet.
operation
    : attribute* 'async'? 'fn' methodHead returnType? withClause? (block | ';')
    ;

implBlock
    : 'impl' genericParams? implTarget ('for' implTarget)? ('{' implMember* '}' | ';')
    ;

// A type or one reference to it, never a reference to a reference.
implTarget
    : '&' 'mut'? typeAtom
    | name implTargetArgs
    | typeAtom
    ;

// `impl MyArray<T: Ord>` declares `T` where the target writes it.
implTargetArgs
    : '<' (implTargetArg (',' implTargetArg)* ','?)? '>'
    ;

implTargetArg
    : name ':' traitBounds
    | typeRef
    ;

implMember
    : attribute* implMemberBody
    ;

implMemberBody
    : 'type' typeName genericParams? '=' typeRef ';'
    | '..' ('trap' | 'forward')
    | 'export' 'async'? 'fn' methodSig
    | ('pub' | internalReach)? implPubMember
    ;

implPubMember
    : 'const' memberDeclName ':' typeRef '=' expression ';'
    | 'fn' methodSig
    ;

// The attributes sit here rather than in `genericParam`, whose subtree the
// highlighter paints as types outright. An attribute holds plain names.
genericParams
    : '<' attribute* genericParam (',' attribute* genericParam)* ','? '>'
    ;

// `affine` admits an affine type argument, and an effect parameter stands for a
// row of effects, so it takes neither `affine` nor a bound.
genericParam
    : 'affine'? '..'? name (':' traitBounds)? ('=' typeRef)?
    | 'effect' name ('=' typeRef)?
    ;

traitBounds
    : traitBound ('+' traitBound)*
    ;

traitBound
    : fnType
    | namedBound
    ;

// Where an impl answers the bounds, each is a trait a type can implement.
namedBounds
    : namedBound ('+' namedBound)*
    ;

namedBound
    : name ('::' name)? boundArgs?
    ;

// Unlike `typeArgs`, a bound's list may be empty, and what it says of
// associated types closes the trait's own arguments.
boundArgs
    : '<' (typeRef (',' typeRef)* (',' assocArg)* ','?)? '>'
    | '<' assocArg (',' assocArg)* ','? '>'
    ;

assocArg
    : name '=' typeRef
    | name ':' namedBounds
    ;

fnType
    : 'fn' 'mut'? '(' (typeRef (',' typeRef)* ','?)? ')' returnType? withClause?
    ;

typeRef
    : ('&' | '&&') 'mut'? typeRef
    | typeAtom
    ;

typeAtom
    : '!'
    | '_'
<<<<<<< HEAD
    | '(' (typeRef (',' typeRef)*)? ')'
    | '[' (typeElement (',' typeElement)*)? ']'
    | 'fn' '(' (typeRef (',' typeRef)*)? ')' returnType? withClause?
||||||| bacc2deddb0
    | '(' (typeRef (',' typeRef)*)? ')'
    | '[' (typeElement (',' typeElement)*)? ']'
    | 'fn' 'mut'? '(' (typeRef (',' typeRef)*)? ')' returnType? withClause?
=======
    | '(' typeRef? ')'
    | '[' (typeElement (',' typeElement)* ','?)? ']'
    | fnType
>>>>>>> origin/main
    | typePath typeArgs?
    ;

// A type's path. Only `path`, which an expression can begin with, leaves
// `resume` and `yield` out.
typePath
    : (name | 'Self') ('::' name)*
    ;

typeElement
    : '..'? typeRef
    ;

typeArgs
    : '<' typeRef (',' typeRef)* ','? '>'
    ;

path
    : (IDENTIFIER | clauseKeyword | 'Self') ('::' name)*
    ;

// `memberName` is the token set. Each use site wraps it in a rule naming what
// the name is there, and the query captures those wrappers rather than
// `memberName`, which would fire under every use site at once.

// The name a case, an associated constant or a method declares.
memberDeclName
    : memberName
    ;

// The name in `.name(...)`.
methodName
    : memberName
    ;

// The name in `.name`, a field declaration's, a struct literal's and a
// pattern's `name:`.
fieldName
    : memberName
    ;

memberName
    : IDENTIFIER
    | memberKeyword
    ;

// Every keyword, each a name here. A rule of its own so the highlight query
// can paint them a name in one capture and leave IDENTIFIER alone.
memberKeyword
    : 'use' | 'from' | 'as' | 'fn' | 'with' | 'let' | 'mut' | 'return'
    | 'if' | 'else' | 'match' | 'for' | 'while' | 'loop' | 'break'
    | 'continue' | 'in' | 'of' | 'pub' | 'effect' | 'interface'
    | 'struct' | 'enum' | 'variant' | 'flags'
    | 'type' | 'impl' | 'trait' | 'resource' | 'world' | 'async'
    | 'import' | 'export' | 'assert' | 'global' | 'const' | 'matches'
    | 'true' | 'false' | 'null' | 'trap' | 'forward' | 'Self'
    | 'test' | 'do' | 'task' | 'extends' | 'internal' | 'resume' | 'yield' | 'self'
    | 'contract' | 'unchecked' | 'vouched' | 'move' | 'affine'
    ;

// A lone `;` is an empty statement.
block
    : '{' (';' | compoundStatement | simpleStatement ';')* simpleStatement? '}'
    ;

// Where `fragment_entries` resumes a parse; no rule refers to it.
statement
    : compoundStatement
    | simpleStatement ';'?
    ;

// A statement its own closing brace ends.
compoundStatement
    : ifStatement
    | forStatement
    | whileStatement
    | loopStatement
    | matchStatement
    | withStatement
    | labeledBlock
    | localItem
    ;

// A statement a `;` ends, or the `}` of its block.
simpleStatement
    : letStatement
    | returnStatement
    | resumeStatement
    | yieldStatement
    | taskReturnStatement
    | breakStatement
    | continueStatement
    | assertStatement
    | exprStatement
    ;

localItem
    : attribute* localItemKind
    ;

localItemKind
    : structDecl
    | enumDecl
    | variantDecl
    | flagsDecl
    | traitDecl
    | implBlock
    | typeAliasDecl
    ;

labeledBlock
    : identifier ':' block
    ;

// Only a typed binding may wait for its value.
letStatement
    : attribute* 'let' letPattern (':' typeRef)? '=' expression ('else' block)?
    | attribute* 'let' letPattern ':' typeRef
    ;

// The annotation types the whole pattern, so no alternative carries its own.
letPattern
    : letPatternRange ('|' letPatternRange)*
    ;

letPatternRange
    : patternPrimary (('..<' | '..=') patternPrimary)?
    ;

assertStatement
    : 'assert' expression (',' expression)?
    ;

returnStatement
    : 'return' expression?
    ;

taskReturnStatement
    : 'task' 'return' expression?
    ;

resumeStatement
    : 'resume' expression
    ;

yieldStatement
    : 'yield' expression
    ;

ifStatement
    : 'if' condition block ('else' (ifStatement | block))?
    ;

// A condition holding a `let` is a let chain: comparison-level operands that
// only `&&` joins. Without one it is an expression.
condition
    : exprNoStruct
    | (cmpExprNoStruct '&&')* letCondition ('&&' (letCondition | cmpExprNoStruct))*
    ;

letCondition
    : 'let' pattern '=' cmpExprNoStruct
    ;

forStatement
    : 'for' forHead block
    | 'for' '(' ('let' pattern '=' expression | expression)? ';' condition? ';' expression? ')' block
    ;

forHead
    : 'let' pattern forTail
    | exprNoStruct? ';' condition? ';' exprNoStruct?
    ;

forTail
    : 'of' exprNoStruct
    | '=' expression ';' condition? ';' exprNoStruct?
    ;

whileStatement
    : 'while' condition block
    ;

loopStatement
    : 'loop' block
    ;

breakStatement
    : 'break' (identifier (':' expression)? | '(' ')')?
    ;

continueStatement
    : 'continue'
    ;

matchStatement
    : matchExpr
    ;

withStatement
    : withExpr
    ;

exprStatement
    : stmtExpression
    ;

// The levels the compiler's parser climbs, loosest first: assignment
// (right-associative), range (non-associative), `||`, `&&`, comparison, `!`,
// `matches`, `|`, `^`, `&`, shift, `+ -`, `* / %`, `as`, then the prefix
// operators. Each level's operand is the level below it. `notTail` and
// `logicTail` continue the levels after a left edge that a context narrows: a
// statement leaves `if`, `match`, `with` and a labeled block to the statement
// forms, and a closure or match arm body leaves a leading `{` to the block.
expression
    : notExpr logicTail
    ;

stmtExpression
    : ('!' notExpr | stmtUnary notTail) logicTail
    ;

bodyExpression
    : ('!' notExpr | bodyUnary notTail) logicTail
    ;

logicTail
    : cmpChain? ('&&' cmpExpr)* ('||' andExpr)* (rangeOp orExpr)? (assignOp expression)?
    ;

orExpr
    : andExpr ('||' andExpr)*
    ;

andExpr
    : cmpExpr ('&&' cmpExpr)*
    ;

cmpExpr
    : notExpr cmpChain?
    ;

// A chain runs one way: ascending, descending or `==`. A `!=` stands alone.
cmpChain
    : (('<' | '<=') notExpr)+
    | (('>' | '>=') notExpr)+
    | ('==' notExpr)+
    | '!=' notExpr
    ;

notExpr
    : '!' notExpr
    | unary notTail
    ;

notTail
    : ('as' typeRef)* (mulOp castExpr)* (addOp mulExpr)* (shiftOp addExpr)* ('&' shiftExpr)* ('^' bitAndExpr)* ('|' bitXorExpr)* matchesTest*
    ;

matchesTest
    : 'matches' '{' pattern ('&&' expression)? '}'
    ;

bitXorExpr
    : bitAndExpr ('^' bitAndExpr)*
    ;

bitAndExpr
    : shiftExpr ('&' shiftExpr)*
    ;

shiftExpr
    : addExpr (shiftOp addExpr)*
    ;

addExpr
    : mulExpr (addOp mulExpr)*
    ;

mulExpr
    : castExpr (mulOp castExpr)*
    ;

castExpr
    : unary ('as' typeRef)*
    ;

assignOp
    : '=' | '+=' | '-=' | '*=' | '/=' | '%=' | '&=' | '|=' | '^=' | '<<=' | '>>='
    ;

rangeOp
    : '..<' | '..='
    ;

shiftOp
    : '<<' | '>' '>'
    ;

addOp
    : '+' | '-'
    ;

mulOp
    : '*' | '/' | '%'
    ;

prefixOp
    : '-' | '~' | ('&' | '&&') 'mut'? | '*' | 'vouched' | 'move'
    ;

unary
    : prefixOp unary
    | primary postfixOp*
    ;

stmtUnary
    : prefixOp unary
    | stmtPrimary postfixOp*
    ;

bodyUnary
    : prefixOp unary
    | bodyPrimary postfixOp*
    ;

postfixOp
    : '(' argumentList? ')'
    | '::' typeArgs '(' argumentList? ')'
    // A turbofish after a `.` belongs to a call: the parser demands the `(`
    // after it, so a field read carries no type arguments.
    | '.' (methodName ('::' typeArgs)? '(' argumentList? ')' | fieldName | INTEGER | FLOAT)
    | '[' expression ']'
    | '?'
    ;

argumentList
    : expression (',' expression)* ','?
    ;

// A brace in value position is a struct literal, never a block.
primary
    : atom
    | structLiteral
    | braceLiteral
    | ifExpr
    | matchExpr
    | withExpr
    | labeledBlock
    ;

stmtPrimary
    : atom
    | structLiteral
    | braceLiteral
    ;

atom
    : literal
    | 'self'
    | compileTimeExpr
    | taggedTemplate
    | selfBoundCall
    | '_' '::' pathSegment
    | exprPath
    | tupleOrArrayLiteral
    | closure
    | '(' expression? ')'
    ;

withExpr
    : 'with' withBinding (',' withBinding)* ','? 'do' block
    ;

withBinding
    : typeRef '=>' expression
    | expression
    ;

braceLiteral
    : '{' fieldInitList? '}'
    ;

// One turbofish: a second belongs to a static method call, which `postfixOp`
// spells with its `(`.
exprPath
    : (identifier | 'Self') ('::' pathSegment)* ('::' typeArgs ('::' pathSegment)*)?
    ;

// `Trait::<Self = T>::method(…)` binds the receiver of a trait's static
// method. The binding closes the trait's own arguments, and a call follows. A
// namespace is as much qualification as the trait takes.
selfBoundCall
    : identifier ('::' pathSegment)? '::' '<' (typeRef ',')* 'Self' '=' typeRef ','? '>'
      '::' pathSegment ('::' typeArgs)? '(' argumentList? ')'
    ;

// A template literal directly after a path tags it (WEP 2026-01-10). A gap
// leaves two expressions side by side, which nothing accepts.
taggedTemplate
    : tagOwner ('::' pathSegment)* '::' tagMember taggedTemplateString
    | tagName taggedTemplateString
    ;

taggedTemplateString
    : TAG_BACKTICK templatePart* BACKTICK
    | TAG_RAW_OPEN templatePart* RAW_CLOSE
    ;

// The head of the path a qualified tag hangs off, uncoloured like a `::`
// segment's head; the tag itself is the function the template calls.
tagOwner
    : identifier
    | 'Self'
    ;

tagName
    : identifier
    ;

// A qualified tag ends in a member, which a keyword may name.
tagMember
    : memberName
    ;

// A `::` segment: a variant case, a static method, or the middle of a module
// path. It has its own rule so no capture on `fieldName` or `methodName`
// reaches it, and the query leaves it uncoloured, keyword or not.
pathSegment
    : memberName
    ;

// The name is an identifier read by its spelling, so a predicate checks it,
// after the name: prediction reads the tokens alone and takes the first arm
// that can match. `#file("a")` matches the include, so it is refused here and
// parsed by the compiler.
compileTimeExpr
    : '#' ( IDENTIFIER { p.token_text(p.lt(-1)) matches { "include_str" | "include_bytes" } }?
            '(' STRING_LITERAL ','? ')'
          | IDENTIFIER { p.token_text(p.lt(-1)) matches { "file" | "line" | "function" | "data" } }?
          )
    ;

// `expression`'s levels where a brace opens the block that follows, as in a
// condition: no operand outside brackets is a struct literal.
exprNoStruct
    : notExprNoStruct cmpChainNoStruct? ('&&' cmpExprNoStruct)* ('||' andExprNoStruct)* (rangeOp orExprNoStruct)? (assignOp exprNoStruct)?
    ;

orExprNoStruct
    : andExprNoStruct ('||' andExprNoStruct)*
    ;

andExprNoStruct
    : cmpExprNoStruct ('&&' cmpExprNoStruct)*
    ;

cmpExprNoStruct
    : notExprNoStruct cmpChainNoStruct?
    ;

cmpChainNoStruct
    : (('<' | '<=') notExprNoStruct)+
    | (('>' | '>=') notExprNoStruct)+
    | ('==' notExprNoStruct)+
    | '!=' notExprNoStruct
    ;

notExprNoStruct
    : '!' notExprNoStruct
    | bitXorExprNoStruct ('|' bitXorExprNoStruct)* matchesTest*
    ;

bitXorExprNoStruct
    : bitAndExprNoStruct ('^' bitAndExprNoStruct)*
    ;

bitAndExprNoStruct
    : shiftExprNoStruct ('&' shiftExprNoStruct)*
    ;

shiftExprNoStruct
    : addExprNoStruct (shiftOp addExprNoStruct)*
    ;

addExprNoStruct
    : mulExprNoStruct (addOp mulExprNoStruct)*
    ;

mulExprNoStruct
    : castExprNoStruct (mulOp castExprNoStruct)*
    ;

castExprNoStruct
    : unaryNoStruct ('as' typeRef)*
    ;

unaryNoStruct
    : prefixOp unaryNoStruct
    | primaryNoStruct postfixOp*
    ;

// A labeled block belongs here although it ends in a brace: its `:` says the
// brace opens the block and not the `if` / `while` / `for` body that follows.
primaryNoStruct
    : atom
    | ifExpr
    | matchExpr
    | labeledBlock
    | withExprNoStruct
    ;

withExprNoStruct
    : 'with' withBindingNoStruct (',' withBindingNoStruct)* ','? 'do' block
    ;

withBindingNoStruct
    : typeRef '=>' exprNoStruct
    | exprNoStruct
    ;

structLiteral
    : path ('::' typeArgs)? '{' fieldInitList? '}'
    ;

fieldInitList
    : fieldInit (',' fieldInit)* ','?
    ;

// A shorthand reads the variable of the field's name, so a keyword no variable
// takes needs the colon.
fieldInit
    : (fieldName | STRING_LITERAL) ':' expression
    | shorthandField
    | STRING_LITERAL
    | '..' expression
    ;

// A field's name and a variable's at once, coloured as the field.
shorthandField
    : bindingName
    ;

tupleOrArrayLiteral
    : '[' 'for' 'let' pattern 'of' exprNoStruct '{' expression '}' ']'
    | '[' (arrayElement (',' arrayElement)* ','?)? ']'
    ;

arrayElement
    : '..' expression
    | expression
    ;

// A closure declares no `with` row yet, and a `with` after its head would read
// as one, so a handler reaches the body through a block or parentheses.
closure
    : ('||' | '|' closureParamList? '|') returnType? (block | closureBody)
    ;

closureBody
    : ('!' notExpr | closureUnary notTail) logicTail
    ;

closureUnary
    : prefixOp unary
    | closurePrimary postfixOp*
    ;

closurePrimary
    : atom
    | structLiteral
    | ifExpr
    | matchExpr
    | labeledBlock
    ;

bodyPrimary
    : closurePrimary
    | withExpr
    ;

closureParamList
    : closureParam (',' closureParam)* ','?
    ;

closureParam
    : attribute* 'mut'? ('_' | bindingName) closureParamType?
    ;

closureParamType
    : ':' typeRef ('=' closureDefault)?
    ;

closureDefault
    : closureDefault '^' closureDefault
    | closureDefault '&' closureDefault
    | closureDefault ('==' | '!=') closureDefault
    | closureDefault ('<' | '<=' | '>' | '>=') closureDefault
    | closureDefault ('<<' | '>' '>') closureDefault
    | closureDefault ('+' | '-') closureDefault
    | closureDefault 'as' typeRef
    | closureDefault ('*' | '/' | '%') closureDefault
    | unary
    ;

ifExpr
    : 'if' condition block ('else' (ifExpr | block))?
    ;

matchExpr
    : 'match' exprNoStruct '{' (matchArm ','?)* '}'
    ;

matchArm
    : pattern ('&&' expression)? '=>' (block | 'return' expression? | resumeStatement | yieldStatement | bodyExpression)
    ;

pattern
    : patternRange ('|' patternRange)*
    ;

patternRange
    : patternPrimary (('..<' | '..=') patternPrimary)? (':' typeRef)?
    ;

patternPrimary
    : '_' '::' pathSegment ('(' (pattern (',' pattern)* ','?)? ')')?
    | '==' patternPath
    | '_'
    | 'mut'? bindingName
    | literal
    | '-' number
    | 'mut'? patternPath ('(' (pattern (',' pattern)* ','?)? ')')?
    | 'mut'? path? '{' patternFieldList? '}'
    | 'mut'? '(' (pattern (',' pattern)* ','?)? ')'
    | 'mut'? '[' patternElements? ']'
    ;

patternPath
    : (identifier | 'Self') typeArgs? ('::' (typeArgs | pathSegment))*
    ;

patternElements
    : '..' ','?
    | pattern (',' pattern)* (',' '..')? ','?
    ;

patternFieldList
    : '..' ','?
    | patternField (',' patternField)* (',' '..')? ','?
    ;

patternField
    : (fieldName | STRING_LITERAL) ':' pattern
    | shorthandField
    | STRING_LITERAL
    ;

literal
    : number
    | STRING_LITERAL
    | BYTE_STRING_LITERAL
    | templateString
    | CHAR_LITERAL
    | 'true'
    | 'false'
    | 'null'
    ;

// An untagged literal may still touch a keyword, as after `return`.
templateString
    : (BACKTICK | TAG_BACKTICK) templatePart* BACKTICK
    | (RAW_OPEN | TAG_RAW_OPEN) templatePart* RAW_CLOSE
    ;

templatePart
    : TEMPLATE_TEXT
    | interpolation
    ;

// The `:` and the closing `}` get their own rules so the highlight query can
// name them: an override matches anywhere under a rule, so `(interpolation ":"
// …)` would also catch the `:` in `${ xs.all(|p: P| …) }`.
interpolation
    : INTERP_OPEN expression formatSpec? interpolationEnd
    ;

interpolationEnd
    : '}'
    ;

formatSpec
    : ':' FORMAT_SPEC
    ;

// An `_` stands between two digits. A float with an exponent is its own token,
// as `t.0.1` reads a FLOAT as two tuple fields and `t.1.5e3` cannot.
FLOAT
    : DIGITS '.' DIGITS
    ;

FLOAT_EXP
    : DIGITS ('.' DIGITS)? [eE] [+-]? DIGITS
    ;

INTEGER
    : '0' [xX] [0-9a-fA-F] ('_'? [0-9a-fA-F])*
    | '0' [bB] [01] ('_'? [01])*
    | '0' [oO] [0-7] ('_'? [0-7])*
    | DIGITS
    ;

fragment DIGITS
    : [0-9] ('_'? [0-9])*
    ;

// In literal text a CR is the line break of a CRLF and nothing else.
STRING_LITERAL
    : '"' (~["\\\r] | '\r\n' | SIMPLE_ESCAPE | UNICODE_ESCAPE)* '"'
    ;

// A token of its own, since only an expression or a pattern takes one: a path,
// a name or an attribute argument is text. It is ASCII, escaped by `\xNN`
// where a string takes `\u`.
BYTE_STRING_LITERAL
    : 'b"' (~["\\\r\u0080-\u{10FFFF}] | '\r\n' | SIMPLE_ESCAPE | HEX_ESCAPE)* '"'
    ;

// A raw string is one STRING_LITERAL, as a cooked one is: `more` carries the
// opener and the text into the closer, which types the whole run. Its `#`s
// share the raw template's stack.
RAW_STRING_OPEN
    : '#'+ '"' { lx.raw_hashes.push(pos - start - 1) } -> more, pushMode(RAW_STRING)
    ;

RAW_BYTES_OPEN
    : 'b' '#'+ '"' { lx.raw_hashes.push(pos - start - 2) } -> more, pushMode(RAW_BYTES)
    ;

LBRACE
    : '{' { lx.open_brace() } -> pushMode(DEFAULT_MODE)
    ;

RBRACE
    : '}' { lx.close_brace() } -> popMode
    ;

LPAREN
    : '(' { lx.open_bracket() }
    ;

RPAREN
    : ')' { lx.close_bracket() }
    ;

LBRACKET
    : '[' { lx.open_bracket() }
    ;

RBRACKET
    : ']' { lx.close_bracket() }
    ;

// The specifier replaces the hole's mode, so its `}` returns to the template.
COLON
    : ':' { if lx.at_hole_top() { lx.set_mode(LexerMode::FORMAT); } }
    ;

// A template touching the name before it is tagged. Whitespace never reaches
// the parser, so the lexer tells the touching opener apart. Ahead of
// `BACKTICK` and `RAW_OPEN`, which it otherwise ties.
TAG_BACKTICK
    : { lx.ends_name(view.la(-1)) }? '`' -> pushMode(TEMPLATE)
    ;

TAG_RAW_OPEN
    : { lx.ends_name(view.la(-1)) }? '#'+ '`' { lx.raw_hashes.push(pos - start - 1) } -> pushMode(RAW_TEMPLATE)
    ;

BACKTICK
    : '`' -> pushMode(TEMPLATE)
    ;

// A raw template's closer repeats its opener's `#`s. The count is a stack,
// since a hole may hold a raw template of its own.
RAW_OPEN
    : '#'+ '`' { lx.raw_hashes.push(pos - start - 1) } -> pushMode(RAW_TEMPLATE)
    ;

// One character, or one ASCII byte; a line break may be it.
CHAR_LITERAL
    : '\'' (~['\\\r\n] | '\r'? '\n' | SIMPLE_ESCAPE | UNICODE_ESCAPE) '\''
    | 'b\'' (~['\\\r\n\u0080-\u{10FFFF}] | '\r'? '\n' | SIMPLE_ESCAPE | HEX_ESCAPE) '\''
    ;

fragment SIMPLE_ESCAPE
    : '\\' [ntr\\"'/bf0]
    ;

fragment HEX_ESCAPE
    : '\\' 'x' HEX HEX
    ;

// A scalar value: `\u{…}` up to 10FFFF, or `\uHHHH`, where a surrogate is
// only the high half of a pair whose low half follows.
fragment UNICODE_ESCAPE
    : '\\' 'u' '{' ('0'+ | '0'* SCALAR_DIGITS) '}'
    | '\\' 'u' BMP_UNIT
    | '\\' 'u' [dD] [89abAB] HEX HEX '\\' 'u' [dD] [c-fC-F] HEX HEX
    ;

fragment SCALAR_DIGITS
    : [1-9a-fA-F] HEX? HEX?
    | BMP_UNIT
    | [1-9a-fA-F] HEX HEX HEX HEX
    | '10' HEX HEX HEX HEX
    ;

// Four hex digits, past a leading zero, naming no surrogate.
fragment BMP_UNIT
    : [0-9a-cA-Ce-fE-F] HEX HEX HEX
    | [dD] [0-7] HEX HEX
    ;

fragment HEX
    : [0-9a-fA-F]
    ;

// `_` alone lexes as the wildcard token '_', defined ahead of this rule.
IDENTIFIER
    : [a-zA-Z_] [a-zA-Z0-9_]*
    ;

SHEBANG
    : '#!' ~[[\r\n] ~[\r\n]* -> channel(HIDDEN)
    ;

DATA_SECTION
    : '__DATA__' .*? EOF -> channel(HIDDEN)
    ;

LINE_COMMENT
    : '//' ~[\r\n]* -> channel(HIDDEN)
    ;

BLOCK_COMMENT
    : '/*' .*? '*/' -> channel(HIDDEN)
    ;

WS
    : [ \t\r\n\f]+ -> skip
    ;

mode TEMPLATE;

// A template also escapes its delimiter and the hole's syntax.
TEMPLATE_TEXT
    : (~[`$\\\r] | '\r\n' | SIMPLE_ESCAPE | '\\' [`${}] | UNICODE_ESCAPE)+
    ;

INTERP_OPEN
    : '${' { lx.open_hole() } -> pushMode(DEFAULT_MODE)
    ;

DOLLAR_TEXT
    : '$' -> type(TEMPLATE_TEXT)
    ;

TEMPLATE_END
    : '`' -> type(BACKTICK), popMode
    ;

// A backslash is text. The longest match takes `${` over `$`, and the closer
// over a lone backtick. The closer takes no more `#`s than the opener had, so
// one `#` past them is text.
mode RAW_TEMPLATE;

RAW_CLOSE
    : '`' ({ pos - start <= lx.raw_hashes.last().unwrap() }? '#')+
      { pos - start == lx.raw_hashes.last().unwrap() + 1 }?
      { lx.raw_hashes.pop() } -> popMode
    ;

RAW_INTERP_OPEN
    : '${' { lx.open_hole() } -> type(INTERP_OPEN), pushMode(DEFAULT_MODE)
    ;

RAW_TEXT
    : (~[`$\r] | '\r\n')+ -> type(TEMPLATE_TEXT)
    ;

RAW_LONE
    : [`$] -> type(TEMPLATE_TEXT)
    ;

mode RAW_STRING;

RAW_STRING_CLOSE
    : '"' ({ pos - start <= lx.raw_hashes.last().unwrap() }? '#')+
      { pos - start == lx.raw_hashes.last().unwrap() + 1 }?
      { lx.raw_hashes.pop() } -> type(STRING_LITERAL), popMode
    ;

RAW_STRING_TEXT
    : (~["\r] | '\r\n')+ -> more
    ;

RAW_STRING_QUOTE
    : '"' -> more
    ;

// RAW_STRING over ASCII.
mode RAW_BYTES;

RAW_BYTES_CLOSE
    : '"' ({ pos - start <= lx.raw_hashes.last().unwrap() }? '#')+
      { pos - start == lx.raw_hashes.last().unwrap() + 1 }?
      { lx.raw_hashes.pop() } -> type(BYTE_STRING_LITERAL), popMode
    ;

RAW_BYTES_TEXT
    : (~["\r\u0080-\u{10FFFF}] | '\r\n')+ -> more
    ;

RAW_BYTES_QUOTE
    : '"' -> more
    ;

// `[[fill] align] ['+'] ['#'] ['0'] [width] ['.' precision] [kind]`, read by
// character and trimmed. A fill is any character but a space, a brace or a
// quote, which the hole's scanner reads as its own structure.
mode FORMAT;

FORMAT_SPEC
    : (FORMAT_FILL? [<^>])? '+'? '#'? '0'? [0-9]* ('.' [0-9]+)? [boxXeEf?]?
    ;

// A set, not a literal: a parser `'}'` names the one rule that spells exactly
// it, and RBRACE does.
FORMAT_CLOSE
    : [}] { lx.close_hole() } -> type(RBRACE), popMode
    ;

FORMAT_WS
    : [\p{White_Space}]+ -> skip
    ;

fragment FORMAT_FILL
    : ~[{}'"`\p{White_Space}]
    ;
