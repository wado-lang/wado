// Pins how a left-recursive rule's loop settles an input that both a binary
// alternative (`e op e`) and a suffix alternative (`e ...`, not ending in `e`)
// can take. The jar ranks every binary alternative ahead of every suffix
// alternative, whatever their written order, and each group keeps its written
// order. Hard because the written order says otherwise: `call`'s suffix comes
// first and still loses `a < b > (c)` to the relational reading, and `bang`'s
// suffix `'!' '?'` loses `a ! ?` to the binary `'!' e` over the atom `'?'`.
grammar lr_binary_before_suffix;

call : c ';' EOF ;
c : c targs? args
  | c '<' c
  | c '>' c
  | '(' c ')'
  | ID
  ;
targs : '<' ID '>' ;
args : '(' c? ')' ;

bang : b ';' EOF ;
b : b '!' '?'
  | b '!' b
  | '?'
  | ID
  ;

ID : [a-z]+ ;
WS : [ \t\r\n]+ -> skip ;
