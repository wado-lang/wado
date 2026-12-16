// Pins that under `prediction: "longest"` a left-recursive loop does not take
// the jar's binary-first ranking: a binary whose scan succeeds on a prefix
// (`< a` in `f<a>()`) would cut short the suffix that reads the whole input,
// since the static path commits to the first candidate that scans.
grammar lr_suffix_longest;

call : c ';' EOF ;
c : c targs? args
  | c '<' c
  | c '>' c
  | '(' c ')'
  | ID
  ;
targs : '<' ID '>' ;
args : '(' c? ')' ;

ID : [a-z]+ ;
WS : [ \t\r\n]+ -> skip ;
