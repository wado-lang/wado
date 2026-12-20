// Source: https://github.com/antlr/grammars-v4/blob/master/javascript/typescript/TypeScriptLexer.g4
// License: MIT (see below)

/*
 * The MIT License (MIT)
 *
 * Copyright (c) 2014 by Bart Kiers (original author) and Alexandre Vitorelli (contributor -> ported to CSharp)
 * Copyright (c) 2017 by Ivan Kochurkin (Positive Technologies):
    added ECMAScript 6 support, cleared and transformed to the universal grammar.
 * Copyright (c) 2018 by Juan Alvarez (contributor -> ported to Go)
 * Copyright (c) 2019 by Andrii Artiushok (contributor -> added TypeScript support)
 * Copyright (c) 2024 by Andrew Leppard (www.wegrok.review)
 *
 * Permission is hereby granted, free of charge, to any person
 * obtaining a copy of this software and associated documentation
 * files (the "Software"), to deal in the Software without
 * restriction, including without limitation the rights to use,
 * copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the
 * Software is furnished to do so, subject to the following
 * conditions:
 *
 * The above copyright notice and this permission notice shall be
 * included in all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
 * OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
 * NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
 * HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
 * WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
 * FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 */

// $antlr-format alignTrailingComments true, columnLimit 150, maxEmptyLinesToKeep 1, reflowComments false, useTab false
// $antlr-format allowShortRulesOnASingleLine true, allowShortBlocksOnASingleLine true, minEmptyLines 0, alignSemicolons ownLine
// $antlr-format alignColons trailing, singleLineOverrulesHangingColon true, alignLexerCommands true, alignLabels true, alignTrailers true

lexer grammar TypeScriptLexer;

channels {
    ERROR
}

options {
    superClass = TypeScriptLexerBase;
}

// LOCAL: a hashbang, absent upstream, as the grammars-v4 JavaScript lexer has
// one. ECMA-262 (12.5, "Hashbang Comments"): `HashbangComment :: #!
// SingleLineCommentChars?`; it is "location-sensitive and like other types of
// comments are discarded from the stream of input elements for the syntactic
// grammar", and only a Script or Module starts with one.
HashBangLine      : {this.IsStartOfFile()}? '#!' ~[\r\n\u2028\u2029]* -> channel(HIDDEN);
MultiLineComment  : '/*' .*? '*/'             -> channel(HIDDEN);
SingleLineComment : '//' ~[\r\n\u2028\u2029]* -> channel(HIDDEN);
RegularExpressionLiteral:
    '/' RegularExpressionFirstChar RegularExpressionChar* {this.IsRegexPossible()}? '/' IdentifierPart*
;

OpenBracket                : '[';
CloseBracket               : ']';
OpenParen                  : '(';
CloseParen                 : ')';
OpenBrace                  : '{' {this.ProcessOpenBrace();};
TemplateCloseBrace         :     {this.IsInTemplateString()}? '}' -> popMode;
// LOCAL: the `}` that closes a JSX attribute or child expression.
JsxCloseBrace              :     {this.IsInJsxExpression()}? '}' {this.EndJsxExpression();} -> type(CloseBrace), popMode;
CloseBrace                 : '}' {this.ProcessCloseBrace();};
SemiColon                  : ';';
Comma                      : ',';
Assign                     : '=';
QuestionMark               : '?';
QuestionMarkDot            : '?.';
Colon                      : ':';
Ellipsis                   : '...';
Dot                        : '.';
PlusPlus                   : '++';
MinusMinus                 : '--';
Plus                       : '+';
Minus                      : '-';
BitNot                     : '~';
Not                        : '!';
Multiply                   : '*';
Divide                     : '/';
Modulus                    : '%';
Power                      : '**';
NullCoalesce               : '??';
Hashtag                    : '#';
LeftShiftArithmetic        : '<<';
// We can't match these in the lexer because it would cause issues when parsing
// types like Map<string, Map<string, string>>
// RightShiftArithmetic       : '>>';
// RightShiftLogical          : '>>>';
// LOCAL: JSX, absent upstream, and only where the base turns it on: a `.tsx`
// file. The JSX specification (1.1) extends ECMA-262's `PrimaryExpression` by
// `JSXElement` and `JSXFragment`, each opening with `<`, so a `<` that starts
// an expression opens one.
JsxTagOpen                 : [<] {this.IsJsxPossible()}? -> pushMode(JSX_TAG);
// LOCAL: the `>` that closes a JSX tag name's type arguments (see JSX_TAG).
JsxTypeArgumentsClose      : [>] {this.IsJsxTypeArgumentsEnd()}? {this.EndJsxTypeArguments();} -> popMode;
LessThan                   : '<';
MoreThan                   : '>';
LessThanEquals             : '<=';
GreaterThanEquals          : '>=';
Equals_                    : '==';
NotEquals                  : '!=';
IdentityEquals             : '===';
IdentityNotEquals          : '!==';
BitAnd                     : '&';
BitXOr                     : '^';
BitOr                      : '|';
And                        : '&&';
Or                         : '||';
MultiplyAssign             : '*=';
DivideAssign               : '/=';
ModulusAssign              : '%=';
PlusAssign                 : '+=';
MinusAssign                : '-=';
LeftShiftArithmeticAssign  : '<<=';
RightShiftArithmeticAssign : '>>=';
RightShiftLogicalAssign    : '>>>=';
BitAndAssign               : '&=';
BitXorAssign               : '^=';
BitOrAssign                : '|=';
PowerAssign                : '**=';
NullishCoalescingAssign    : '??=';
ARROW                      : '=>';

/// Null Literals

NullLiteral: 'null';

/// Boolean Literals

BooleanLiteral: 'true' | 'false';

/// Numeric Literals

DecimalLiteral:
    DecimalIntegerLiteral '.' [0-9] [0-9_]* ExponentPart?
    | '.' [0-9] [0-9_]* ExponentPart?
    | DecimalIntegerLiteral ExponentPart?
;

/// Numeric Literals

HexIntegerLiteral    : '0' [xX] [0-9a-fA-F] HexDigit*;
OctalIntegerLiteral  : '0' [0-7]+ {!this.IsStrictMode()}?;
OctalIntegerLiteral2 : '0' [oO] [0-7] [_0-7]*;
BinaryIntegerLiteral : '0' [bB] [01] [_01]*;

BigHexIntegerLiteral     : '0' [xX] [0-9a-fA-F] HexDigit* 'n';
BigOctalIntegerLiteral   : '0' [oO] [0-7] [_0-7]* 'n';
BigBinaryIntegerLiteral  : '0' [bB] [01] [_01]* 'n';
BigDecimalIntegerLiteral : DecimalIntegerLiteral 'n';

/// Keywords

Break      : 'break';
Do         : 'do';
Instanceof : 'instanceof';
Typeof     : 'typeof';
Case       : 'case';
Else       : 'else';
New        : 'new';
Var        : 'var';
Catch      : 'catch';
Finally    : 'finally';
Return     : 'return';
Void       : 'void';
Continue   : 'continue';
For        : 'for';
Switch     : 'switch';
While      : 'while';
Debugger   : 'debugger';
Function_  : 'function';
This       : 'this';
With       : 'with';
Default    : 'default';
If         : 'if';
Throw      : 'throw';
Delete     : 'delete';
In         : 'in';
Try        : 'try';
As         : 'as';
From       : 'from';
ReadOnly   : 'readonly';
Async      : 'async';
Await      : 'await';
Yield      : 'yield';
YieldStar  : 'yield*';

/// Future Reserved Words

Class   : 'class';
Enum    : 'enum';
Extends : 'extends';
Super   : 'super';
Const   : 'const';
Export  : 'export';
Import  : 'import';

/// The following tokens are also considered to be FutureReservedWords
/// when parsing strict mode

Implements : 'implements';
Let        : 'let';
Private    : 'private';
Public     : 'public';
Interface  : 'interface';
Package    : 'package';
Protected  : 'protected';
Static     : 'static';

//keywords:
Any        : 'any';
Number     : 'number';
Never      : 'never';
Boolean    : 'boolean';
String     : 'string';
Unique     : 'unique';
Symbol     : 'symbol';
Undefined  : 'undefined';
Object     : 'object';

Of      : 'of';
KeyOf   : 'keyof';

TypeAlias: 'type';

Constructor : 'constructor';
Namespace   : 'namespace';
Require     : 'require';
Module      : 'module';
Declare     : 'declare';

Abstract: 'abstract';

Is: 'is';

//
// Ext.2 Additions to 1.8: Decorators
//
At: '@';

/// Identifier Names and Identifiers

Identifier: IdentifierStart IdentifierPart*;

/// String Literals
StringLiteral:
    ('"' DoubleStringCharacter* '"' | '\'' SingleStringCharacter* '\'') {this.ProcessStringLiteral();}
;

BackTick: '`' {this.IncreaseTemplateDepth();} -> pushMode(TEMPLATE);

WhiteSpaces: [\t\u000B\u000C\u0020\u00A0]+ -> channel(HIDDEN);

LineTerminator: [\r\n\u2028\u2029] -> channel(HIDDEN);

/// Comments

HtmlComment         : '<!--' .*? '-->'      -> channel(HIDDEN);
CDataComment        : '<![CDATA[' .*? ']]>' -> channel(HIDDEN);
UnexpectedCharacter : .                     -> channel(ERROR);

mode TEMPLATE;

TemplateStringEscapeAtom      : '\\' .;
BackTickInside                : '`'  {this.DecreaseTemplateDepth();} -> type(BackTick), popMode;
TemplateStringStartExpression : '${' {this.StartTemplateString();} -> pushMode(DEFAULT_MODE);
TemplateStringAtom            : ~[`\\];

// LOCAL: the inside of a JSX opening tag, after its `<`. The JSX specification
// (1.2, 1.3): `JSXOpeningElement : < JSXElementName JSXAttributes? >`,
// `JSXSelfClosingElement : < JSXElementName JSXAttributes? / >`, an attribute
// value is a string, `{ AssignmentExpression }`, an element or a fragment, and
// a `JSXString`'s characters take no `\` escape (1.5.1).
//
// Punctuation in the JSX modes is written as a one-character set: a parser
// literal names the token of the one rule that spells exactly it, and two
// rules spelling `'>'` would leave `'>'` naming none.
mode JSX_TAG;

// A `<` right after the tag's name opens its type arguments, which the JSX
// specification lacks and tsc takes (`<Select<string> />`). They are a type,
// so the default mode lexes them, up to the `>` that balances this `<`.
JsxTypeArgumentsOpen : [<] {this.IsJsxTypeArgumentsPossible()}? {this.StartJsxTypeArguments();} -> pushMode(DEFAULT_MODE);
JsxTagNestedOpen  : [<] -> type(JsxTagOpen), pushMode(JSX_TAG);
JsxTagClose       : [>] -> popMode, pushMode(JSX_CHILDREN);
JsxTagSelfClose   : '/' JsxSpace* '>' -> popMode;
JsxAssign         : [=] -> type(Assign);
JsxColon          : [:] -> type(Colon);
JsxDot            : [.] -> type(Dot);
JsxTagOpenBrace   : [{] {this.StartJsxExpression();} -> type(OpenBrace), pushMode(DEFAULT_MODE);
JsxIdentifier     : IdentifierStart (IdentifierPart | '-')*;
JsxString         : '"' ~["]* '"' | '\'' ~[']* '\'';
JsxTagSpace       : JsxSpace+ -> channel(HIDDEN);
JsxTagComment     : ('/*' .*? '*/' | '//' ~[\r\n\u2028\u2029]*) -> channel(HIDDEN);

// LOCAL: a JSX element's children. The JSX specification (1.4): `JSXChild :
// JSXText | JSXElement | JSXFragment | { JSXChildExpression? }`, where
// `JSXTextCharacter :: JSXStringCharacter but not one of { or < or > or }`.
mode JSX_CHILDREN;

JsxText            : ~[{<>}]+;
JsxClosingOpen     : '<' JsxSpace* '/' -> popMode, pushMode(JSX_CLOSING);
JsxChildOpen       : [<] -> type(JsxTagOpen), pushMode(JSX_TAG);
JsxChildOpenBrace  : [{] {this.StartJsxExpression();} -> type(OpenBrace), pushMode(DEFAULT_MODE);

// LOCAL: a JSX closing tag, after its `</`. The JSX specification (1.2):
// `JSXClosingElement : < / JSXElementName >`, and a fragment closes with
// `< / >`.
mode JSX_CLOSING;

JsxClosingClose      : [>] -> popMode;
JsxClosingColon      : [:] -> type(Colon);
JsxClosingDot        : [.] -> type(Dot);
JsxClosingIdentifier : IdentifierStart (IdentifierPart | '-')* -> type(JsxIdentifier);
JsxClosingSpace      : JsxSpace+ -> channel(HIDDEN);
JsxClosingComment    : ('/*' .*? '*/' | '//' ~[\r\n\u2028\u2029]*) -> channel(HIDDEN);

// Fragment rules

fragment JsxSpace: [\t\u000B\u000C\u0020\u00A0\r\n\u2028\u2029];

fragment DoubleStringCharacter: ~["\\\r\n] | '\\' EscapeSequence | LineContinuation;

fragment SingleStringCharacter: ~['\\\r\n] | '\\' EscapeSequence | LineContinuation;

fragment EscapeSequence:
    CharacterEscapeSequence
    | '0' // no digit ahead! TODO
    | HexEscapeSequence
    | UnicodeEscapeSequence
    | ExtendedUnicodeEscapeSequence
;

fragment CharacterEscapeSequence: SingleEscapeCharacter | NonEscapeCharacter;

fragment HexEscapeSequence: 'x' HexDigit HexDigit;

fragment UnicodeEscapeSequence:
    'u' HexDigit HexDigit HexDigit HexDigit
    | 'u' '{' HexDigit HexDigit+ '}'
;

fragment ExtendedUnicodeEscapeSequence: 'u' '{' HexDigit+ '}';

fragment SingleEscapeCharacter: ['"\\bfnrtv];

fragment NonEscapeCharacter: ~['"\\bfnrtv0-9xu\r\n];

fragment EscapeCharacter: SingleEscapeCharacter | [0-9] | [xu];

fragment LineContinuation: '\\' [\r\n\u2028\u2029]+;

fragment HexDigit: [_0-9a-fA-F];

fragment DecimalIntegerLiteral: '0' | [1-9] [0-9_]*;

fragment ExponentPart: [eE] [+-]? [0-9_]+;

fragment IdentifierPart: IdentifierStart | [\p{Mn}] | [\p{Nd}] | [\p{Pc}] | '\u200C' | '\u200D';

fragment IdentifierStart: [\p{L}] | [$_] | '\\' UnicodeEscapeSequence;

fragment RegularExpressionFirstChar:
    ~[*\r\n\u2028\u2029\\/[]
    | RegularExpressionBackslashSequence
    | '[' RegularExpressionClassChar* ']'
;

fragment RegularExpressionChar:
    ~[\r\n\u2028\u2029\\/[]
    | RegularExpressionBackslashSequence
    | '[' RegularExpressionClassChar* ']'
;

fragment RegularExpressionClassChar: ~[\r\n\u2028\u2029\]\\] | RegularExpressionBackslashSequence;

fragment RegularExpressionBackslashSequence: '\\' ~[\r\n\u2028\u2029];
