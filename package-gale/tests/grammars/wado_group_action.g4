// An action written in a group's alternative belongs to that alternative: it
// runs when that alternative is taken, and once per iteration under a repeat.
// A predicate at a group alternative's head selects the alternative the way one
// at a rule alternative's head does — `gated` takes its branch only while the
// predicate holds, so the repeat exits into the trailing `B` instead of eating
// it. A group whose one alternative holds an action or a predicate and no
// element runs it where the group stands, and under `?` the jar enters it
// whenever the predicate holds.
grammar WadoGroupAction;

options { language = Wado; }

alts : ( A { p.emit("a") } | B { p.emit("b") } )+ EOF ;

one : ( A B { p.emit("ab") } ) EOF ;

opt : ( A { p.emit("opt") } )? B EOF ;

gated : ( A { p.emit("in") } | { p.la(2) == TokenKind::B }? B { p.emit("gated") } )* B { p.emit("out") } EOF ;

bare : A ( { p.emit("x") } ) B EOF ;

bare_pred : A ( { false }? ) B EOF ;

opt_bare : A ( { p.emit("x") } )? B EOF ;

opt_pred : A ( { false }? { p.emit("x") } )? B EOF ;

A : 'a' ;
B : 'b' ;
WS : ' ' -> skip ;
