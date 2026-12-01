// Source: https://github.com/antlr/grammars-v4/blob/master/rust/RustParser.g4
// License: MIT - Copyright (c) 2010 The Rust Project Developers, Copyright (c)
// 2020-2022 Student Main — reduced from it.
//
// A type that ends in a `+` bound list, nested in the return type of another
// type's bound: `F: G() -> H +`. Both alternatives of `type_` start with a
// `bound`, and only `objectType` goes on to take a `+`, so whether the `+`
// belongs to the inner `type_` or to the outer `bounds` turns on where the
// inner type was entered. The jar gives it to the outer `bounds`. Reduced by
// `package-gale-rust/tools/reduce_grammar.wado` from the Rust grammar, on the
// input `tools/reduce.wado` reduced from `wado-cli/src/registry.rs`.
grammar TypeBoundPlus;

function_ : 'fn' ID '(' ')' 'where' item ',' item ;
item : type_ ':' bounds? ;
type_ : noBounds | objectType ;
noBounds : bound ;
objectType : bounds ;
bounds : bound '+' ;
bound : ID ( | '(' ')' '->' type_ ) ;

ID : [a-zA-Z_]+ ;
WS : [ \t\r\n]+ -> skip ;
