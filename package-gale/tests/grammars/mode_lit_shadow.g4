// `{` is an inline literal in `interp`, so it is a parser literal token naming
// INTERP_OPEN, the one rule that spells exactly `{`. That rule lives in the STR
// mode; it must keep its matcher — inline literals are only matched in the
// default mode, so shadowing it would leave STR with no `{` and the
// interpolation would never open. LBRACE is a set, not a literal: a literal two
// rules spell names no token (ANTLR4 error 126).
grammar ModeLitShadow;
prog   : block tstr EOF ;
block  : LBRACE '}' ;
tstr   : BACKTICK interp BACKTICK ;
interp : '{' WORD '}' ;

BACKTICK : '`' -> pushMode(STR) ;
WORD     : [a-z]+ ;
LBRACE   : [{] -> pushMode(DEFAULT_MODE) ;
RBRACE   : '}' -> popMode ;
WS       : [ \t\r\n]+ -> skip ;

mode STR;
INTERP_OPEN : '{' -> pushMode(DEFAULT_MODE) ;
STR_END     : '`' -> type(BACKTICK), popMode ;
