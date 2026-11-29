// Both alts of `r` start with `A`, so they share an overlap group, and only
// the second token tells them apart: the prediction tree dispatches past the
// shared prefix, and both alternatives stay reachable.
grammar OverlapTournament;

r : A B | A C ;

A : 'a' ;
B : 'b' ;
C : 'c' ;
WS : [ \t\r\n]+ -> skip ;
