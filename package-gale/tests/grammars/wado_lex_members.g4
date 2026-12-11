// Stage C: `@lexer::members`.
grammar WadoLexMembers;

options { language = Wado; }

@lexer::members {
    count: i32 = 0
}

s : t* ;
t : A { p.emit("A") }
  | B { p.emit("B") }
  ;

A : 'a' { lx.count += 1; if lx.count % 2 == 0 { lx.set_type(TokenKind::B) } } ;
B : 'b' ;
WS : ' ' -> skip ;
