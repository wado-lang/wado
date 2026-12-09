//! The affine move check (WEP: Affine Types): a body reads an affine value at
//! most once, and a named declaration says whether it is affine. It runs on the
//! `Semantics` layer, over every module, and needs no instantiation: a generic
//! body is checked once, with its `affine` parameters affine.

mod tir;

use std::rc::Rc;

use crate::ast::{
    AstVisitor, walk_item,
    self, AssignExpr, AssignTarget, AstId, Block, ClosureExpr, Condition, ConditionElement, Expr,
    Function, IdentExpr, ImplBlock, Item, Pattern, SelfKind, Stmt, for_each_pattern_binding,
};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::divergence::{self, ExprTypes};
use crate::elaborator::sem::types::{DestructuringFallback, FallbackSite};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::RefKind;
use crate::ownership::{self, BodyFacts, Modes, OperandMode, PlacePath};
use crate::semantics::{Destination, Operand, Semantics};
use crate::symbol::SymbolKind;
use crate::tir::TypeId;
use crate::token::Span;
use crate::unparse::unparse_type_into;

#[derive(Debug, Clone)]
pub struct AffineMoveError {
    kind: MoveError,
    span: Span,
    module: String,
    /// Why the destructuring assignment the error sits in copies.
    note: Option<String>,
}

#[derive(Debug, Clone)]
enum MoveError {
    /// A binding read after a by-value use moved it.
    UseAfterMove { name: String, moved_at: Span },
    /// An affine value read by value through a reference, which leaves it with
    /// its owner: the read would be a second owner.
    MoveOutOfReference { type_name: String },
    /// A by-value `self` called on a `&mut` to a copyable value: the call
    /// would act on a copy, where `&mut` names the value itself.
    SelfCopiedOutOfMutReference { method: String, receiver: String },
    /// A closure body moving a binding it captured, by reference.
    CapturedMove { name: String },
    /// A guard moving a binding of its arm, which it sees by reference.
    GuardMove { name: String },
    /// A global holding an affine value, read by value.
    GlobalByValue { name: String },
    /// A named struct or variant holding an affine value without `affine`.
    AffineUndeclared {
        keyword: &'static str,
        name: String,
        /// The field or case that holds it.
        member: String,
    },
    /// A named struct or variant declared `affine` that holds no affine value.
    AffineHoldsNothing { keyword: &'static str, name: String },
    /// An affine type implementing a trait not declared `affine`.
    UnmarkedTraitImpl {
        type_name: String,
        trait_name: String,
    },
    /// A copyable type implementing `Drop`, which every copy would run.
    DropOnCopyable { type_name: String },
    /// A field moved out of a value whose type implements `Drop`.
    DropPartialMove { type_name: String },
    /// The `self` of a `Drop::drop` body moved as a whole.
    DropSelfMove { type_name: String },
    /// `..base` over a type that implements `Drop`.
    DropSpread { type_name: String },
    /// A value read after a local it refers into moved, dropped, went to a
    /// `&mut` use other than through the value, or took an assignment that
    /// replaced what the value names.
    DanglingReference {
        holder: String,
        owner: String,
        gone: Gone,
    },
    /// A body returning a reference into a local of its own.
    ReturnsLocalReference { owner: String },
    /// A `&mut` parameter or a capture keeping a reference into a local of the
    /// body past its end.
    ReferenceEscapes { holder: String, owner: String },
    /// A global keeping a reference into a local.
    GlobalHoldsReference { global: String, owner: String },
}

impl From<AffineMoveError> for Diagnostic {
    fn from(e: AffineMoveError) -> Self {
        let (code, message) = match e.kind {
            MoveError::UseAfterMove { name, moved_at } => (
                Code::TypeMismatch,
                format!(
                    "affine value `{name}` used after it was moved (moved at {}:{})",
                    moved_at.line, moved_at.column,
                ),
            ),
            MoveError::MoveOutOfReference { type_name } => (
                Code::TypeMismatch,
                format!("cannot move affine type `{type_name}` out of a reference"),
            ),
            MoveError::SelfCopiedOutOfMutReference { method, receiver } => (
                Code::ReceiverMismatch,
                format!(
                    "`{method}` takes `self` by value, and the receiver is `{receiver}`; \
                     write `*` to copy what it points to"
                ),
            ),
            MoveError::CapturedMove { name } => (
                Code::TypeMismatch,
                format!("a closure captures `{name}` by reference, so its body cannot move it"),
            ),
            MoveError::GuardMove { name } => (
                Code::TypeMismatch,
                format!("a guard sees `{name}` by reference, so it cannot move it"),
            ),
            MoveError::GlobalByValue { name } => (
                Code::TypeMismatch,
                format!("cannot read global `{name}` by value: it holds an affine value"),
            ),
            MoveError::AffineUndeclared {
                keyword,
                name,
                member,
            } => (
                Code::AffineDeclaration,
                format!(
                    "`{name}` holds an affine value in `{member}`, so it must be declared `affine {keyword}`"
                ),
            ),
            MoveError::AffineHoldsNothing { keyword, name } => (
                Code::AffineDeclaration,
                format!(
                    "`{name}` holds no affine value, so it cannot be declared `affine {keyword}`"
                ),
            ),
            MoveError::UnmarkedTraitImpl {
                type_name,
                trait_name,
            } => (
                Code::AffineDeclaration,
                format!(
                    "`{type_name}` is affine, so it implements only an `affine trait`, and `{trait_name}` is not one"
                ),
            ),
            MoveError::DropOnCopyable { type_name } => (
                Code::AffineDeclaration,
                format!(
                    "`{type_name}` is copyable, so it cannot implement `Drop`: every copy would run it"
                ),
            ),
            MoveError::DropPartialMove { type_name } => (
                Code::TypeMismatch,
                format!(
                    "`{type_name}` implements `Drop`, so no field moves out of it: its `drop` relies on the fields it was built with"
                ),
            ),
            MoveError::DropSelfMove { type_name } => (
                Code::TypeMismatch,
                format!(
                    "the `drop` of `{type_name}` cannot move `self` as a whole: wherever it went, it would drop and run `drop` again"
                ),
            ),
            MoveError::DropSpread { type_name } => (
                Code::TypeMismatch,
                format!(
                    "`{type_name}` implements `Drop`, so `..base` cannot take fields from it: its `drop` relies on the fields it was built with"
                ),
            ),
            MoveError::DanglingReference {
                holder,
                owner,
                gone,
            } => (
                Code::TypeMismatch,
                match gone {
                    Gone::Moved(at) => format!(
                        "{holder} refers into {owner}, which moved at {}:{}",
                        at.line, at.column,
                    ),
                    Gone::Ended => {
                        format!("{holder} refers into {owner}, which dropped as its scope ended")
                    }
                    Gone::StatementEnded => format!(
                        "{holder} refers into {owner}, which dropped as its statement ended"
                    ),
                    Gone::IterationEnded => format!(
                        "{holder} refers into {owner}, which dropped as its iteration ended"
                    ),
                    Gone::Disturbed(at) => format!(
                        "{holder} refers into {owner}, which a `&mut` use at {}:{} may have moved out of",
                        at.line, at.column,
                    ),
                    Gone::Replaced(at) => format!(
                        "{holder} refers into {owner}, which the assignment at {}:{} replaced",
                        at.line, at.column,
                    ),
                },
            ),
            MoveError::ReturnsLocalReference { owner } => (
                Code::TypeMismatch,
                format!("cannot return a reference into {owner}, which drops as the body returns"),
            ),
            MoveError::ReferenceEscapes { holder, owner } => (
                Code::TypeMismatch,
                format!(
                    "`{holder}` keeps a reference into {owner} past the body, where {owner} drops"
                ),
            ),
            MoveError::GlobalHoldsReference { global, owner } => (
                Code::TypeMismatch,
                format!("global `{global}` cannot keep a reference into {owner}, which drops"),
            ),
        };
        let message = match e.note {
            Some(note) => format!("{message}\n  note: {note}"),
            None => message,
        };
        Diagnostic {
            severity: Severity::Error,
            code,
            message,
            span: Some(DiagnosticSpan::from_span(&e.span, Some(&e.module))),
        }
    }
}

#[must_use]
pub fn check_affine_moves_semantic(sem: &Semantics) -> Vec<AffineMoveError> {
    let out = check_ast(sem, true);
    if crate::trace::filter().enabled("move_check_diff") {
        let drops = Drops::of(sem);
        let mut tir_out = check_ast(sem, false);
        tir::check_bodies(sem, &drops, &mut tir_out);
        let key = |errors: &[AffineMoveError]| {
            let mut keys: Vec<String> = errors
                .iter()
                .map(|e| format!("{}:{:?}: {:?} {:?}", e.module, e.span, e.kind, e.note))
                .collect();
            keys.sort();
            keys
        };
        let (ast_keys, tir_keys) = (key(&out), key(&tir_out));
        assert!(
            ast_keys == tir_keys,
            "move check differs\n--- ast only\n{}\n--- tir only\n{}",
            ast_keys
                .iter()
                .filter(|k| !tir_keys.contains(k))
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
            tir_keys
                .iter()
                .filter(|k| !ast_keys.contains(k))
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    out
}

/// The AST check: every declaration, and every body where `bodies`.
fn check_ast(sem: &Semantics, bodies: bool) -> Vec<AffineMoveError> {
    let drops = Drops::of(sem);
    let fallbacks = sem.destructuring_fallbacks();
    let mut out = Vec::new();
    for (src, module) in &sem.modules {
        if sem.snapshot_modules.contains(src) {
            continue;
        }
        let mut declarations = Declarations {
            sem,
            module: src,
            drops: &drops,
            out: &mut out,
        };
        for item in &module.items {
            declarations.visit_item(item);
        }
        if !bodies {
            continue;
        }
        let mut checker = Checker {
            sem,
            module: src,
            drops: &drops,
            out: &mut out,
            fallbacks: &fallbacks,
            in_fallback: None,
            regions_opened: 0,
            walked_in: IndexMap::default(),
            events: 0,
        };
        for item in &module.items {
            checker.check_item(item);
        }
    }
    out
}

/// The `Drop` trait and the declarations of the types implementing it.
pub(crate) struct Drops {
    /// `None` in `Semantics::empty`, which the language service checks after
    /// a failed load: it declares nothing, so nothing implements `Drop`.
    trait_id: Option<AstId>,
    implementors: IndexSet<AstId>,
    /// The impl blocks implementing `Drop`.
    drop_impls: IndexSet<AstId>,
}

impl Drops {
    pub(crate) fn of(sem: &Semantics) -> Drops {
        let mut drops = Drops {
            trait_id: sem
                .types
                .compiler_item_def(CompilerItem::Drop)
                .map(|def| sem.types.defs().ast_id(def)),
            implementors: IndexSet::default(),
            drop_impls: IndexSet::default(),
        };
        let blocks: Vec<&ImplBlock> = sem
            .modules
            .values()
            .flat_map(|module| &module.items)
            .filter_map(|item| match item {
                Item::Impl(b) if drops.implemented_by(b, sem) => Some(b),
                _ => None,
            })
            .collect();
        drops.implementors = blocks
            .iter()
            .filter_map(|b| sem.declaration_of(&b.ty).map(Item::id))
            .collect();
        drops.drop_impls = blocks.iter().map(|b| b.id).collect();
        drops
    }

    /// Whether the declaration `def` implements `Drop`.
    fn implements(&self, sem: &Semantics, def: DefId) -> bool {
        self.implementors.contains(&sem.types.defs().ast_id(def))
    }

    /// Whether dropping a value of `ty` acts on something, in a body whose
    /// `affine` type parameters are `affine_params`. A value affine only for a
    /// `&mut` it holds drops nothing.
    pub(crate) fn carried_by(&self, sem: &Semantics, ty: TypeId, affine_params: &[TypeId]) -> bool {
        sem.carries_drop_glue(ty, affine_params, &|def| self.implements(sem, def))
    }

    fn implemented_by(&self, b: &ImplBlock, sem: &Semantics) -> bool {
        self.trait_id
            .is_some_and(|id| sem.implemented(b).map(Item::id) == Some(id))
    }
}

struct Checker<'a> {
    sem: &'a Semantics,
    module: &'a ModuleSource,
    drops: &'a Drops,
    out: &'a mut Vec<AffineMoveError>,
    /// [`Semantics::destructuring_fallbacks`].
    fallbacks: &'a IndexMap<Span, &'a FallbackSite>,
    /// The falling-back destructuring assignment whose right side is being
    /// walked, where it has a cause to note.
    in_fallback: Option<NotedFallback>,
    /// The regions opened so far, which number the next.
    regions_opened: u32,
    /// Where each affine temporary was last walked: what it lives as long as,
    /// though a value carrying a borrow of it is traced after that may close.
    walked_in: IndexMap<AstId, WalkedIn>,
    /// The events so far, which number the next.
    events: u32,
}

/// The innermost regions open where a temporary was walked.
#[derive(Clone, Copy)]
struct WalkedIn {
    /// A statement or a loop iteration.
    statement: Option<Region>,
    /// A scope, where a `let` keeps it borrowed.
    scope: Option<Region>,
}

struct NotedFallback {
    /// The assignment's span, its first token.
    at: Span,
    /// [`FallbackSite::target_reads`].
    target_reads: Vec<Span>,
    note: String,
}

impl<'a> Checker<'a> {
    fn push(&mut self, kind: MoveError, span: Span) {
        // A copy the fallback makes is a read of a target: a move out of a
        // reference, or a second read of one the right side moved already,
        // between the assignment's first token and this read.
        let note = self
            .in_fallback
            .as_ref()
            .filter(|f| f.target_reads.iter().any(|read| read.encloses(&span)))
            .filter(|f| match &kind {
                MoveError::MoveOutOfReference { .. } => true,
                MoveError::UseAfterMove { moved_at, .. } => f.at.merge(&span).encloses(moved_at),
                _ => false,
            })
            .map(|f| f.note.clone());
        self.out.push(AffineMoveError {
            kind,
            span,
            module: self.module.source_path(),
            note,
        });
    }

    fn check_item(&mut self, item: &Item) {
        match item {
            Item::Function(func) => self.check_function(func, false),
            Item::Impl(b) => {
                let drop_impl = self.drops.implemented_by(b, self.sem);
                for method in &b.methods {
                    self.check_function(method, drop_impl);
                }
            }
            Item::Trait(t) => {
                for method in &t.methods {
                    self.check_function(method, false);
                }
            }
            Item::Interface(ast::InterfaceDecl { methods, .. })
            | Item::Resource(ast::ResourceDecl { methods, .. }) => {
                for method in methods {
                    self.check_function(method, false);
                }
            }
            Item::Test(test) => self.check_body(&test.body, &[], None, Vec::new()),
            _ => {}
        }
    }

    fn check_function(&mut self, func: &Function, drop_impl: bool) {
        if func.body.is_none() && func.params.iter().all(|p| p.default.is_none()) {
            return;
        }
        // A declaration no walk reached records no types, so nothing in it is
        // known to be affine.
        let Some(scope) = self.sem.affine_params(func.id) else {
            assert!(
                !self.sem.is_complete(),
                "complete semantics walk every declaration"
            );
            return;
        };
        let outside = self.mut_ref_params(func.params.iter().map(|p| (p.id, &p.name)));
        // A trait method's defaults are filled in at calls into every impl,
        // so they are checked whether or not the declaration has a body.
        self.check_defaults(func, scope, &outside);
        let Some(body) = &func.body else {
            return;
        };
        let drop_self = func
            .params
            .iter()
            .find(|p| drop_impl && matches!(p.self_kind, SelfKind::Value))
            .map(|p| p.id);
        self.check_body(body, scope, drop_self, outside);
    }

    /// `func`'s parameter defaults, each walked as a call fills it in, with the
    /// parameters before it bound. The call then passes every parameter on, so
    /// a default that moves one is refused here, whether or not a call fills
    /// it in. `outside` holds the `&mut` parameters, which outlive the call.
    fn check_defaults(
        &mut self,
        func: &Function,
        affine_params: &'a [TypeId],
        outside: &[(AstId, String)],
    ) {
        let facts = SemFacts {
            sem: self.sem,
            affine_params,
        };
        let defaults: Vec<(&Expr, Rc<Modes>)> = func
            .params
            .iter()
            .filter_map(|param| param.default.as_ref())
            .map(|default| (default, Rc::new(ownership::default_modes(default, &facts))))
            .collect();
        let Some((_, first_modes)) = defaults.first() else {
            return;
        };
        let reported = self.out.len();
        let mut walker = MoveWalker::new(self, first_modes.clone(), affine_params, None);
        // Each default binds its parameter as a statement of its own would, in
        // the scope of the call.
        walker.in_scope(|walker| {
            for (default, modes) in defaults {
                walker.modes = modes;
                walker.in_region(RegionKind::Statement, |walker| walker.visit_at(default));
            }
        });
        walker.refuse_escapes(outside);
        // A later default reading a moved parameter already reported its move.
        let reported_moves: Vec<Span> = walker.checker.out[reported..]
            .iter()
            .filter_map(|error| match &error.kind {
                MoveError::UseAfterMove { moved_at, .. } => Some(*moved_at),
                _ => None,
            })
            .collect();
        for param in &func.params {
            if let Some(moved_at) = walker.moved_overlap(param.id, &[])
                && !reported_moves.contains(&moved_at)
            {
                walker.report(
                    MoveError::UseAfterMove {
                        name: param.name.clone(),
                        moved_at,
                    },
                    param.name_span,
                );
            }
        }
    }

    /// The `&mut` parameters among `params`, which outlive the walk of the
    /// body or the defaults that read them.
    fn mut_ref_params<'p>(
        &self,
        params: impl Iterator<Item = (AstId, &'p String)>,
    ) -> Vec<(AstId, String)> {
        params
            .filter(|(id, _)| self.is_mut_ref_local(*id))
            .map(|(id, name)| (id, name.clone()))
            .collect()
    }

    fn is_mut_ref_local(&self, id: AstId) -> bool {
        self.sem
            .local_type(id)
            .is_some_and(|ty| self.sem.types.represents_mut_ref(ty))
    }

    /// `outside` holds the `&mut` parameters, which outlive the body.
    fn check_body(
        &mut self,
        body: &Block,
        affine_params: &'a [TypeId],
        drop_self: Option<AstId>,
        outside: Vec<(AstId, String)>,
    ) {
        let facts = SemFacts {
            sem: self.sem,
            affine_params,
        };
        let modes = ownership::body_modes(body, &facts);
        let mut walker = MoveWalker::new(self, Rc::new(modes), affine_params, drop_self);
        walker.visit_block(body);
        walker.refuse_escapes(&outside);
    }
}

/// The declarations of one module, each judged on whether it says it is
/// affine where it must.
struct Declarations<'a> {
    sem: &'a Semantics,
    module: &'a ModuleSource,
    drops: &'a Drops,
    out: &'a mut Vec<AffineMoveError>,
}

impl Declarations<'_> {
    fn push(&mut self, kind: MoveError, span: Span) {
        self.out.push(AffineMoveError {
            kind,
            span,
            module: self.module.source_path(),
            note: None,
        });
    }

    /// A named struct or variant is declared `affine` exactly when a field or a
    /// case holds an affine value in every instantiation.
    fn check_affine_declaration(&mut self, item: &Item) {
        let (keyword, id, name, name_span, is_affine, members): (_, _, _, _, _, Vec<&str>) =
            match item {
                Item::Struct(s) => (
                    "struct",
                    s.id,
                    &s.name,
                    s.name_span,
                    s.is_affine,
                    s.fields.iter().map(|f| f.name.as_str()).collect(),
                ),
                Item::Variant(v) => (
                    "variant",
                    v.id,
                    &v.name,
                    v.name_span,
                    v.is_affine,
                    v.cases.iter().map(|c| c.name.as_str()).collect(),
                ),
                _ => return,
            };
        match (self.sem.first_affine_member(id), is_affine) {
            (Some(index), false) => self.push(
                MoveError::AffineUndeclared {
                    keyword,
                    name: name.clone(),
                    member: members[index].to_string(),
                },
                name_span,
            ),
            (None, true) if !self.drops.implementors.contains(&id) => self.push(
                MoveError::AffineHoldsNothing {
                    keyword,
                    name: name.clone(),
                },
                name_span,
            ),
            _ => {}
        }
    }

    /// An affine type implements only an `affine trait`: an unmarked trait's
    /// default bodies are checked with `Self` copyable.
    fn check_impl_trait(&mut self, b: &ImplBlock) {
        let Some(trait_type) = &b.trait_type else {
            return;
        };
        let Some(Item::Trait(t)) = self.sem.implemented(b) else {
            return;
        };
        let mut type_name = String::new();
        unparse_type_into(&b.ty, &mut type_name);
        if Some(t.id) == self.drops.trait_id {
            if !self.impl_self_is_affine(b) {
                self.push(MoveError::DropOnCopyable { type_name }, trait_type.span());
            }
            return;
        }
        if t.is_affine || !self.impl_self_is_affine(b) {
            return;
        }
        self.push(
            MoveError::UnmarkedTraitImpl {
                type_name,
                trait_name: t.name.clone(),
            },
            trait_type.span(),
        );
    }

    /// Whether the implementing type is affine: affine in every instantiation,
    /// or written with an `affine` parameter of the impl as an argument.
    fn impl_self_is_affine(&self, b: &ImplBlock) -> bool {
        let mut mentioned = Vec::new();
        b.ty.mentioned_names(&mut mentioned);
        let names_affine_param = b
            .type_params
            .iter()
            .any(|p| p.is_affine && mentioned.contains(&p.name));
        names_affine_param
            || self
                .sem
                .declaration_of(&b.ty)
                .and_then(|decl| self.sem.types.type_of_symbol(&decl.id()))
                .is_some_and(|ty| self.sem.is_affine(ty, &[]))
    }
}

/// A function-local item is judged as a module-level one is.
impl<'ast> AstVisitor<'ast> for Declarations<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        self.check_affine_declaration(item);
        if let Item::Impl(b) = item {
            self.check_impl_trait(b);
        }
        walk_item(self, item);
    }
}

/// What a loop evaluates at the start of each iteration.
enum LoopHead<'a> {
    None,
    /// `while` and C-style `for`: a `let` in it binds afresh each time.
    Condition(&'a Condition),
    /// `for ... of`: the binding takes the next element, which refers into
    /// what the operand refers into.
    Binding(&'a Pattern, Owners),
}

impl LoopHead<'_> {
    /// Whether the head never ends the loop, leaving that to a jump.
    fn is_endless(&self) -> bool {
        match self {
            Self::None => true,
            Self::Condition(condition) => condition.is_always_true(),
            Self::Binding(..) => false,
        }
    }
}

/// A move or a `&mut` use: where it happened, and which run of it, since a
/// statement a loop runs again makes another at the same span.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Event {
    span: Span,
    serial: u32,
}

/// Each moved place, a binding and a field path into it, with its moves on the
/// paths that reach here.
type Moves = IndexMap<(AstId, Vec<String>), Vec<Event>>;

/// Why a local a value refers into no longer holds what the value reads.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gone {
    Moved(Span),
    Ended,
    /// A temporary no `let` keeps borrowed, whose statement ended.
    StatementEnded,
    /// A temporary a loop's head borrowed, whose iteration ended.
    IterationEnded,
    /// A `&mut` use of the local, not through the value, which may have moved
    /// a part of it out.
    Disturbed(Span),
    /// An assignment to a place holding the object, which dropped it.
    Replaced(Span),
}

/// A local a reference reaches into: the binding, the field path into it,
/// which binding of it, since a loop binds its locals afresh each iteration,
/// and the first event a `&mut` use of it disturbs the value from. A temporary
/// is one too: its expression, its instance the region it lives as long as.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Owner {
    def: AstId,
    path: Vec<String>,
    instance: u32,
    since: u32,
}

/// What a temporary borrowed in it lives as long as: the statement, a loop's
/// iteration for one its head borrows, or the scope where a `let` keeps the
/// borrow.
#[derive(Clone, Copy, PartialEq)]
struct Region {
    serial: u32,
    kind: RegionKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionKind {
    Statement,
    Iteration,
    Scope,
}

#[derive(Clone, PartialEq)]
struct OwnerSite {
    /// How a message names the owner.
    name: String,
    /// The region a temporary lives as long as; `None` for a local.
    region: Option<Region>,
    /// Where the reference was taken.
    span: Span,
    /// Only an affine local moves, and only dropping one ends what a reference
    /// into it reads.
    affine: bool,
    /// Whether the value may write through to the local: a `&mut`, or a
    /// closure making a `&mut` use of its capture.
    writes: bool,
    /// Why the object the value names left the local, once an assignment
    /// refilled or replaced the place holding it.
    gone: Option<Gone>,
    /// The events a join merged in from paths other than the ones the value
    /// came by, which never reached what it refers into.
    elsewhere: IndexSet<u32>,
}

impl OwnerSite {
    /// Whether a reference so taken can raise anything: a move or a drop ends
    /// only what reaches an affine local, and only a write through the value
    /// disturbs one or stores into it. A shared reference into a local that
    /// does not move is neither, and a generated pass hands thousands of them
    /// to the one `&mut` backend every value then refers into.
    fn matters(&self) -> bool {
        self.affine || self.writes
    }
}

/// A `&mut` use of a place: `via` is the binding it went through.
#[derive(Clone, PartialEq)]
struct Disturbance {
    via: AstId,
    path: Vec<String>,
    at: Event,
}

/// What a value refers into.
type Owners = IndexMap<Owner, OwnerSite>;

/// `from` added to `into`. An owner both refer into is gone where either has
/// it gone, and past only the events both are past.
fn merge_owners(into: &mut Owners, from: Owners) {
    for (owner, site) in from {
        match into.entry(owner) {
            indexmap::map::Entry::Occupied(mut kept) => {
                let kept = kept.get_mut();
                kept.gone = kept.gone.or(site.gone);
                kept.elsewhere
                    .retain(|serial| site.elsewhere.contains(serial));
            }
            indexmap::map::Entry::Vacant(slot) => {
                slot.insert(site);
            }
        }
    }
}

/// What a body knows at a point of it.
#[derive(Clone, Default, PartialEq)]
struct Flow {
    moved: Moves,
    /// The `&mut` uses of each local on the paths that reach here.
    disturbances: IndexMap<AstId, Vec<Disturbance>>,
    /// What each local holding a reference refers into.
    holders: IndexMap<AstId, Owners>,
    /// What the value of each branch, labeled block and closure the paths
    /// formed refers into, by its block, arm body or closure, until the
    /// statement holding it ends.
    formed: IndexMap<AstId, Owners>,
}

impl Flow {
    /// The state where paths join: a place moved on any of them, a `&mut` use
    /// made on any, and a reference held on any, past what only the paths
    /// that do not hold it did.
    fn merge(&mut self, mut from: Flow) {
        let holders = std::mem::take(&mut from.holders);
        let formed = std::mem::take(&mut from.formed);
        let mine = std::mem::take(&mut self.holders);
        self.holders = self.join_owner_maps(mine, &from, holders);
        let mine = std::mem::take(&mut self.formed);
        self.formed = self.join_owner_maps(mine, &from, formed);
        for (place, events) in from.moved {
            let kept = self.moved.entry(place).or_default();
            for event in events {
                if !kept.contains(&event) {
                    kept.push(event);
                }
            }
        }
        for (def, uses) in from.disturbances {
            let kept = self.disturbances.entry(def).or_default();
            for used in uses {
                if !kept.iter().any(|d| d.at == used.at) {
                    kept.push(used);
                }
            }
        }
    }

    /// The owner maps of this path, `mine`, and of `other`, `theirs`, joined.
    fn join_owner_maps(
        &self,
        mut mine: IndexMap<AstId, Owners>,
        other: &Flow,
        mut theirs: IndexMap<AstId, Owners>,
    ) -> IndexMap<AstId, Owners> {
        let keys: IndexSet<AstId> = mine.keys().chain(theirs.keys()).copied().collect();
        keys.into_iter()
            .map(|key| {
                let a = mine.shift_remove(&key).unwrap_or_default();
                let b = theirs.shift_remove(&key).unwrap_or_default();
                (key, join_owners(a, self, b, other))
            })
            .collect()
    }

    /// Whether this is `entry`, apart from the moves and holdings of
    /// `rebound`, which binding them again clears.
    fn settled(&self, entry: &Flow, rebound: &IndexSet<AstId>) -> bool {
        fn same<K: Eq + std::hash::Hash, V: PartialEq>(
            a: &IndexMap<K, V>,
            b: &IndexMap<K, V>,
            kept: impl Fn(&K) -> bool,
        ) -> bool {
            let a_kept = a.iter().filter(|(key, _)| kept(key));
            a_kept.clone().count() == b.keys().filter(|key| kept(key)).count()
                && a_kept
                    .into_iter()
                    .all(|(key, value)| b.get(key) == Some(value))
        }
        same(&self.moved, &entry.moved, |(def, _)| !rebound.contains(def))
            && same(&self.holders, &entry.holders, |def| !rebound.contains(def))
            && self.disturbances == entry.disturbances
            && self.formed == entry.formed
    }

    /// The serials of the moves of `def` and the `&mut` uses of it here.
    fn events(&self, def: AstId) -> IndexSet<u32> {
        let moves = self
            .moved
            .iter()
            .filter(|((moved, _), _)| *moved == def)
            .flat_map(|(_, events)| events.iter().map(|event| event.serial));
        let uses = self
            .disturbances
            .get(&def)
            .into_iter()
            .flatten()
            .map(|used| used.at.serial);
        moves.chain(uses).collect()
    }
}

/// What `a`, held on the path `a_flow`, and `b`, on `b_flow`, refer into where
/// the paths join. An event is past an owner where each path holding it did
/// not see it or already had it past.
fn join_owners(mut a: Owners, a_flow: &Flow, mut b: Owners, b_flow: &Flow) -> Owners {
    let past = |own: &Flow, other: &Flow, def: AstId| -> IndexSet<u32> {
        other
            .events(def)
            .difference(&own.events(def))
            .copied()
            .collect()
    };
    let owners: IndexSet<Owner> = a.keys().chain(b.keys()).cloned().collect();
    owners
        .into_iter()
        .map(|owner| {
            let site = match (a.shift_remove(&owner), b.shift_remove(&owner)) {
                (Some(mut on_a), Some(on_b)) => {
                    let past_a: IndexSet<u32> = on_a
                        .elsewhere
                        .union(&past(a_flow, b_flow, owner.def))
                        .copied()
                        .collect();
                    let past_b: IndexSet<u32> = on_b
                        .elsewhere
                        .union(&past(b_flow, a_flow, owner.def))
                        .copied()
                        .collect();
                    on_a.elsewhere = past_a.intersection(&past_b).copied().collect();
                    on_a.gone = on_a.gone.or(on_b.gone);
                    on_a
                }
                (Some(mut on_a), None) => {
                    on_a.elsewhere.extend(past(a_flow, b_flow, owner.def));
                    on_a
                }
                (None, Some(mut on_b)) => {
                    on_b.elsewhere.extend(past(b_flow, a_flow, owner.def));
                    on_b
                }
                (None, None) => unreachable!("the owner came from one of the two"),
            };
            (owner, site)
        })
        .collect()
}

/// What a body's modes read: the types the elaborator recorded, and the body's
/// `affine` type parameters.
pub(crate) struct SemFacts<'s> {
    pub(crate) sem: &'s Semantics,
    pub(crate) affine_params: &'s [TypeId],
}

impl BodyFacts for SemFacts<'_> {
    fn consumes_receiver(&self, call: AstId) -> bool {
        self.sem.method_call_consumes_receiver(call)
    }

    fn indexes_tuple(&self, base: &Expr) -> bool {
        self.sem.expression_type(base.id()).is_some_and(|ty| {
            let types = &self.sem.types;
            types.is_tuple(types.peel_refs(ty))
        })
    }

    fn is_affine(&self, expr: AstId) -> bool {
        self.sem
            .expression_type(expr)
            .is_some_and(|ty| self.sem.is_affine(ty, self.affine_params))
    }

    fn is_mut_ref(&self, expr: AstId) -> bool {
        self.sem
            .expression_type(expr)
            .is_some_and(|ty| self.sem.types.represents_mut_ref(ty))
    }

    fn names_variable(&self, ident: &IdentExpr) -> bool {
        self.sem
            .referenced_symbol(ident.id)
            .and_then(|def| self.sem.symbol_at(def))
            .is_some_and(ownership::is_variable)
    }

    fn walks_in_place(&self, for_of: AstId) -> bool {
        self.sem.walks_in_place(for_of)
    }
}

struct MoveWalker<'a, 'c> {
    checker: &'c mut Checker<'a>,
    /// The body's modes, which a closure inside it shares.
    modes: Rc<Modes>,
    affine_params: &'a [TypeId],
    /// The `self` of a `Drop::drop` body, which may move its fields out.
    drop_self: Option<AstId>,
    /// The scrutinees a pattern takes apart, so no binding holds them whole.
    decomposed: IndexSet<AstId>,
    flow: Flow,
    /// The bindings of the arm whose guard is being walked.
    guard_bindings: IndexSet<AstId>,
    /// Inside a closure body, the bindings it declares itself; every other
    /// local it names is a capture.
    closure_locals: Option<IndexSet<AstId>>,
    /// Inside a closure body, each local it captures, by name.
    captures: IndexMap<AstId, String>,
    /// How many times each binding was bound.
    instances: IndexMap<AstId, u32>,
    /// Each binding as it was bound, in order.
    bound: Vec<AstId>,
    /// The instance of each local at the end of its scope.
    ended: IndexMap<AstId, u32>,
    /// The bindings each open scope declares, innermost last.
    scopes: Vec<Vec<AstId>>,
    /// The open statements and scopes, innermost last.
    regions: Vec<Region>,
    /// The first region of this body: one before it is the enclosing body's.
    own_regions_from: u32,
    /// Inside a closure body, the captures it makes a `&mut` use of.
    disturbed_captures: IndexSet<AstId>,
    /// The state each enclosing loop's `break`s and `continue`s carry to where
    /// they jump, innermost last.
    loops: Vec<LoopJumps>,
    /// Each enclosing labeled block, by its label and its block, with the
    /// state its `break`s carry to its end, innermost last.
    labels: Vec<(String, AstId, Option<Flow>)>,
    suppress: u32,
}

#[derive(Default)]
struct LoopJumps {
    breaks: Option<Flow>,
    continues: Option<Flow>,
}

/// The receiver a call spells, if a method call, and its arguments.
fn call_operands(call: &Expr) -> (Option<&ast::MethodCallExpr>, &[Expr]) {
    match call {
        Expr::Call(c) => (None, &c.args),
        Expr::MethodCall(mc) => (Some(mc), &mc.args),
        Expr::StaticMethodCall(smc) => (None, &smc.args),
        _ => unreachable!("only a call has operands"),
    }
}

/// `flow` reaching a point other paths may reach too.
fn reach(point: &mut Option<Flow>, flow: Flow) {
    match point {
        Some(joined) => joined.merge(flow),
        None => *point = Some(flow),
    }
}

impl<'a, 'c> MoveWalker<'a, 'c> {
    fn new(
        checker: &'c mut Checker<'a>,
        modes: Rc<Modes>,
        affine_params: &'a [TypeId],
        drop_self: Option<AstId>,
    ) -> Self {
        MoveWalker {
            checker,
            modes,
            affine_params,
            drop_self,
            decomposed: IndexSet::default(),
            flow: Flow::default(),
            guard_bindings: IndexSet::default(),
            closure_locals: None,
            captures: IndexMap::default(),
            instances: IndexMap::default(),
            bound: Vec::new(),
            ended: IndexMap::default(),
            scopes: Vec::new(),
            regions: Vec::new(),
            own_regions_from: 0,
            disturbed_captures: IndexSet::default(),
            loops: Vec::new(),
            labels: Vec::new(),
            suppress: 0,
        }
    }

    /// A walker of a body nested in this one, which sees the state here.
    fn sub_walker(&mut self) -> MoveWalker<'a, '_> {
        let mut inner = MoveWalker::new(
            &mut *self.checker,
            Rc::clone(&self.modes),
            self.affine_params,
            self.drop_self,
        );
        inner.flow.clone_from(&self.flow);
        inner.guard_bindings.clone_from(&self.guard_bindings);
        inner.instances.clone_from(&self.instances);
        inner.ended.clone_from(&self.ended);
        inner.regions.clone_from(&self.regions);
        inner.own_regions_from = self.own_regions_from;
        inner.suppress = self.suppress;
        inner
    }
}

impl ExprTypes for MoveWalker<'_, '_> {
    fn is_never(&self, expr: &Expr) -> bool {
        self.sem()
            .expression_type(expr.id())
            .is_some_and(|ty| self.sem().types.is_never(ty))
    }
}

impl MoveWalker<'_, '_> {
    fn sem(&self) -> &Semantics {
        self.checker.sem
    }

    fn facts(&self) -> SemFacts<'_> {
        SemFacts {
            sem: self.sem(),
            affine_params: self.affine_params,
        }
    }

    fn is_affine(&self, type_id: TypeId) -> bool {
        self.sem().is_affine(type_id, self.affine_params)
    }

    fn expr_is_affine(&self, id: AstId) -> bool {
        self.facts().is_affine(id)
    }

    fn report(&mut self, kind: MoveError, span: Span) {
        if self.suppress == 0 {
            self.checker.push(kind, span);
        }
    }

    /// The moved place overlapping `def.path`, if any: the place itself, one
    /// inside it, or one holding it.
    fn moved_overlap(&self, def: AstId, path: &[&str]) -> Option<Span> {
        self.moves_overlapping(def, path)
            .next()
            .map(|event| event.span)
    }

    /// Each move of a place of `def` overlapping `path`.
    fn moves_overlapping<'s>(
        &'s self,
        def: AstId,
        path: &'s [&str],
    ) -> impl Iterator<Item = Event> + 's {
        self.flow
            .moved
            .iter()
            .filter(move |((moved_def, moved_path), _)| {
                *moved_def == def && paths_overlap(moved_path, path)
            })
            .flat_map(|(_, events)| events.iter().copied())
    }

    /// A move or a `&mut` use at `span`, happening now.
    fn event(&mut self, span: Span) -> Event {
        let serial = self.checker.events;
        self.checker.events += 1;
        Event { span, serial }
    }

    fn place_path<'e>(&self, expr: &'e Expr) -> Option<PlacePath<'e>> {
        ownership::place_path(expr, &self.facts())
    }

    fn field_step<'e>(&self, expr: &'e Expr) -> Option<(&'e Expr, &'e str)> {
        ownership::field_step(expr, &self.facts())
    }

    /// Whether `expr` is a container's element, or a field of one at any
    /// depth.
    fn roots_in_element(&self, expr: &Expr) -> bool {
        match self.field_step(expr) {
            Some((base, _)) => self.roots_in_element(base),
            None => matches!(expr, Expr::Index(_)),
        }
    }

    /// Whether `expr` is a reference, so a field read through it reads the
    /// referent.
    fn is_reference(&self, expr: &Expr) -> bool {
        self.sem()
            .expression_type(expr.id())
            .is_some_and(|ty| self.sem().types.represented_ref_kind(ty).is_some())
    }

    /// Whether a field path passes through a reference or a dereference.
    fn path_through_reference(&self, expr: &Expr) -> bool {
        self.field_step(expr).is_some_and(|(base, _)| {
            matches!(base, Expr::Unary(u) if u.op == ast::UnaryOp::Deref)
                || self.is_reference(base)
                || self.path_through_reference(base)
        })
    }

    fn read(&mut self, place: &PlacePath<'_>) {
        let Some(def) = self.local_use(place.root) else {
            return;
        };
        if let Some(moved_at) = self.moved_overlap(def, &place.fields) {
            self.report(
                MoveError::UseAfterMove {
                    name: place.root.name.clone(),
                    moved_at,
                },
                place.root.span,
            );
        }
    }

    /// The binding `ident` reads, once it is noted as a capture where it is one
    /// and what it holds is checked to be live.
    fn local_use(&mut self, ident: &IdentExpr) -> Option<AstId> {
        let def = self.note_capture(ident)?;
        self.refuse_dangling(def, ident);
        Some(def)
    }

    /// The binding `ident` names, noted as a capture where it is one.
    fn note_capture(&mut self, ident: &IdentExpr) -> Option<AstId> {
        let def = self.sem().referenced_symbol(ident.id)?;
        if self.sem().local_type(def).is_some()
            && let Some(locals) = &self.closure_locals
            && !locals.contains(&def)
        {
            self.captures.insert(def, ident.name.clone());
        }
        Some(def)
    }

    /// Refuse a read of `holder` once a local it refers into moved or dropped.
    fn refuse_dangling(&mut self, holder: AstId, ident: &IdentExpr) {
        let Some(owners) = self.flow.holders.get(&holder) else {
            return;
        };
        let gone = owners
            .iter()
            .find_map(|(owner, site)| self.site_gone(holder, owner, site));
        if let Some((owner, gone)) = gone {
            self.report(
                MoveError::DanglingReference {
                    holder: format!("`{}`", ident.name),
                    owner,
                    gone,
                },
                ident.span,
            );
        }
    }

    /// Refuse the value the block form `expr`, a `construct`, ends with once
    /// what it refers into moved or dropped. Nothing holds the value, so its use
    /// is the read.
    fn refuse_dangling_value(&mut self, expr: &Expr, construct: &str) {
        let gone = self
            .owners_of(expr)
            .iter()
            .find_map(|(owner, site)| self.site_gone(expr.id(), owner, site));
        if let Some((owner, gone)) = gone {
            self.report(
                MoveError::DanglingReference {
                    holder: format!("the value of this {construct}"),
                    owner,
                    gone,
                },
                expr.span(),
            );
        }
    }

    /// The affine owner's name, and why it no longer holds what `holder` reads
    /// through it, if it does not.
    fn site_gone(&self, holder: AstId, owner: &Owner, site: &OwnerSite) -> Option<(String, Gone)> {
        if !site.affine {
            return None;
        }
        let gone = site.gone.or_else(|| match site.region {
            Some(region) => self
                .temporary_gone(region)
                .or_else(|| self.disturbed_since(holder, owner, &site.elsewhere)),
            None => self.owner_gone(holder, owner, &site.elsewhere),
        })?;
        Some((site.name.clone(), gone))
    }

    /// `owners`, read out of `holder` here: one gone here stays gone, and only
    /// a `&mut` use from here on disturbs the rest.
    fn settle(&self, owners: Owners, holder: AstId) -> Owners {
        let mut settled = Owners::default();
        for (mut owner, mut site) in owners {
            match self.site_gone(holder, &owner, &site) {
                Some((_, gone)) => site.gone = Some(gone),
                None => owner.since = self.checker.events,
            }
            merge_owners(&mut settled, Owners::from_iter([(owner, site)]));
        }
        settled
    }

    /// Record on this path what the value of the branch, labeled block or
    /// closure `id` refers into: `owners`, which reads `id` as not formed yet.
    fn form(&mut self, id: AstId, owners: impl FnOnce(&Self) -> Owners) {
        self.flow.formed.shift_remove(&id);
        let owners = owners(self);
        self.flow.formed.insert(id, owners);
    }

    /// Why `owner` no longer holds what `holder` reads through it, if it does
    /// not, `elsewhere` being the events it is past.
    fn owner_gone(&self, holder: AstId, owner: &Owner, elsewhere: &IndexSet<u32>) -> Option<Gone> {
        if self.instance(owner.def) != owner.instance
            || self.ended.get(&owner.def) == Some(&owner.instance)
        {
            return Some(Gone::Ended);
        }
        let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
        if let Some(moved) = self
            .moves_overlapping(owner.def, &path)
            .find(|event| !elsewhere.contains(&event.serial))
        {
            return Some(Gone::Moved(moved.span));
        }
        self.disturbed_since(holder, owner, elsewhere)
    }

    /// The `&mut` use, not through `holder`, that may have moved what `holder`
    /// reads through `owner` out since it took the reference.
    fn disturbed_since(
        &self,
        holder: AstId,
        owner: &Owner,
        elsewhere: &IndexSet<u32>,
    ) -> Option<Gone> {
        let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
        self.flow
            .disturbances
            .get(&owner.def)?
            .iter()
            .find(|d| {
                d.at.serial >= owner.since
                    && !elsewhere.contains(&d.at.serial)
                    && d.via != holder
                    && paths_overlap(&d.path, &path)
            })
            .map(|d| Gone::Disturbed(d.at.span))
    }

    /// A `&mut` use of the place `expr` writes through: of the local it is
    /// rooted in, and of each affine local or temporary that local writes
    /// through to.
    fn disturb(&mut self, expr: &Expr) {
        let Some(root) = write_root(expr) else {
            return;
        };
        let Some(via) = self.sem().referenced_symbol(root.id) else {
            return;
        };
        let path: Vec<String> = self
            .place_path(expr)
            .map(|place| place.owned_fields())
            .unwrap_or_default();
        let at = self.event(expr.span());
        let mut places = vec![(via, path, false)];
        if let Some(owners) = self.flow.holders.get(&via) {
            places.extend(
                owners
                    .iter()
                    .filter(|(_, site)| site.writes)
                    .map(|(owner, site)| (owner.def, owner.path.clone(), site.region.is_some())),
            );
        }
        for (def, path, temporary) in places {
            if !temporary {
                if !self.owns_drop_glue(def) {
                    continue;
                }
                if !self.is_own_local(def) {
                    self.disturbed_captures.insert(def);
                }
            }
            self.flow
                .disturbances
                .entry(def)
                .or_default()
                .push(Disturbance { via, path, at });
        }
    }

    fn instance(&self, def: AstId) -> u32 {
        self.instances.get(&def).copied().unwrap_or(0)
    }

    /// The place `path` into `def` as it stands now.
    fn owner(&self, def: AstId, path: Vec<String>) -> Owner {
        Owner {
            def,
            path,
            instance: self.instance(def),
            since: self.checker.events,
        }
    }

    /// A by-value use of the place `expr` names, whose value is affine.
    fn consume(&mut self, expr: &Expr, place: &PlacePath<'_>) {
        let Some(def) = self.local_use(place.root) else {
            return;
        };
        let name = place.root.name.clone();
        if self.global_name(def).is_some() {
            self.report(MoveError::GlobalByValue { name }, place.root.span);
            return;
        }
        if self.path_through_reference(expr) {
            let type_name = self.type_name_of(expr);
            self.report(MoveError::MoveOutOfReference { type_name }, expr.span());
            return;
        }
        if self.guard_bindings.contains(&def) {
            self.report(MoveError::GuardMove { name }, place.root.span);
            return;
        }
        if self
            .closure_locals
            .as_ref()
            .is_some_and(|locals| !locals.contains(&def))
        {
            self.report(MoveError::CapturedMove { name }, place.root.span);
            return;
        }
        if let Some(moved_at) = self.moved_overlap(def, &place.fields) {
            self.report(MoveError::UseAfterMove { name, moved_at }, place.root.span);
            return;
        }
        if self.is_drop_self(expr) && !self.decomposed.contains(&expr.id()) {
            let type_name = self.type_name_of(expr);
            self.report(MoveError::DropSelfMove { type_name }, place.root.span);
            return;
        }
        self.refuse_move_out_of_drop(expr);
        let moved = self.event(place.root.span);
        self.flow
            .moved
            .entry((def, place.owned_fields()))
            .or_default()
            .push(moved);
    }

    fn type_name_of(&self, expr: &Expr) -> String {
        let ty = self
            .sem()
            .expression_type(expr.id())
            .expect("an affine read has a type");
        self.sem().types.name(ty)
    }

    /// Refuse a move of the field `expr` names out of a holder whose type
    /// implements `Drop`, at any depth. The `self` of a `Drop::drop` body is the
    /// one holder a field may leave: what `drop` leaves behind drops field by
    /// field.
    fn refuse_move_out_of_drop(&mut self, mut expr: &Expr) {
        while let Some((holder, _)) = self.field_step(expr) {
            if !self.is_drop_self(holder) && self.implements_drop(holder) {
                let type_name = self.type_name_of(holder);
                self.report(MoveError::DropPartialMove { type_name }, expr.span());
            }
            expr = holder;
        }
    }

    fn implements_drop(&self, expr: &Expr) -> bool {
        self.sem()
            .expression_type(expr.id())
            .is_some_and(|ty| self.type_implements_drop(ty))
    }

    /// Whether `ty`, or the type a newtype over it represents, implements
    /// `Drop`: a newtype inherits its base's.
    fn type_implements_drop(&self, ty: TypeId) -> bool {
        let types = &self.sem().types;
        let head = types.representation_head(ty);
        types
            .nominal_def(head)
            .is_some_and(|def| self.checker.drops.implements(self.sem(), def))
    }

    /// Refuse a by-value `pattern` that moves an affine part out of a value
    /// whose type implements `Drop`, at any depth, as
    /// [`Self::refuse_move_out_of_drop`] refuses the field move. `scrutinee`
    /// is what the pattern matches, where an expression names it: the `self`
    /// of a `Drop::drop` body may still give up its own fields.
    fn refuse_destructured_drop(&mut self, pattern: &Pattern, scrutinee: Option<&Expr>) {
        let own_self = scrutinee.is_some_and(|expr| self.is_drop_self(expr));
        self.refuse_destructured_drop_at(pattern, own_self);
    }

    fn is_drop_self(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Ident(id) if self.drop_self.is_some_and(
            |param| self.sem().referenced_symbol(id.id) == Some(param)
        ))
    }

    fn refuse_destructured_drop_at(&mut self, pattern: &Pattern, own_self: bool) {
        match pattern {
            Pattern::Struct { fields, span, .. } => {
                if let Some(first) = fields.first()
                    && !own_self
                    && fields.iter().any(|field| self.binds_affine(&field.pattern))
                {
                    self.refuse_destructured_part(first.id, *span);
                }
                for field in fields {
                    self.refuse_destructured_drop_at(&field.pattern, false);
                }
            }
            Pattern::Variant {
                name_id,
                bindings,
                span,
                ..
            } => {
                if !own_self && bindings.iter().any(|binding| self.binds_affine(binding)) {
                    self.refuse_destructured_part(*name_id, *span);
                }
                for binding in bindings {
                    self.refuse_destructured_drop_at(binding, false);
                }
            }
            Pattern::Tuple(elements, _) => {
                for element in elements {
                    self.refuse_destructured_drop_at(element, false);
                }
            }
            Pattern::Or(alternatives) => {
                for alternative in alternatives {
                    self.refuse_destructured_drop_at(alternative, own_self);
                }
            }
            Pattern::Typed { pattern, .. } => self.refuse_destructured_drop_at(pattern, own_self),
            Pattern::Ident { .. }
            | Pattern::MutIdent { .. }
            | Pattern::Literal(_)
            | Pattern::Wildcard
            | Pattern::Range { .. }
            | Pattern::Equal { .. }
            | Pattern::Error(_) => {}
        }
    }

    /// Refuse the part a pattern node at `span` moves out of the type it takes
    /// apart, which the walk recorded at `site`, where that type implements
    /// `Drop`.
    fn refuse_destructured_part(&mut self, site: AstId, span: Span) {
        let Some(ty) = self.sem().destructured_type(site) else {
            return;
        };
        if self.type_implements_drop(ty) {
            let type_name = self.sem().types.name(ty);
            self.report(MoveError::DropPartialMove { type_name }, span);
        }
    }

    /// Whether `pattern` binds an affine value by value.
    fn binds_affine(&self, pattern: &Pattern) -> bool {
        let mut affine = false;
        for_each_pattern_binding(pattern, &mut |id| affine |= self.is_affine_local(id));
        affine
    }

    /// An assignment at `at` to `place` refills the moves inside it and drops
    /// the old objects below it. A reference taken before into either names
    /// an object the local no longer holds: one into a refilled place at or
    /// below where it moved, or one below `place`. One above a move names an
    /// object the assignment writes in place.
    fn assign_place(&mut self, place: &PlacePath<'_>, at: Span) {
        let Some(def) = self.sem().referenced_symbol(place.root.id) else {
            return;
        };
        let mut refilled = Vec::new();
        self.flow.moved.retain(|(moved_def, moved_path), events| {
            let inside = *moved_def == def
                && moved_path.len() >= place.fields.len()
                && paths_overlap(moved_path, &place.fields);
            if inside {
                refilled.extend(events.iter().map(|event| (moved_path.clone(), *event)));
            }
            !inside
        });
        let instance = self.instance(def);
        // A value formed on this path is read through as one held is.
        let owner_sets = self
            .flow
            .holders
            .values_mut()
            .chain(self.flow.formed.values_mut());
        for (owner, site) in owner_sets.flat_map(|owners| owners.iter_mut()) {
            if owner.def != def || owner.instance != instance || site.gone.is_some() {
                continue;
            }
            let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
            site.gone = refilled
                .iter()
                .find(|(moved, event)| {
                    moved.len() <= path.len()
                        && paths_overlap(moved, &path)
                        && !site.elsewhere.contains(&event.serial)
                })
                .map(|(_, event)| Gone::Moved(event.span))
                .or_else(|| {
                    (owner.path.len() > place.fields.len()
                        && paths_overlap(&owner.path, &place.fields))
                    .then_some(Gone::Replaced(at))
                });
        }
    }

    /// Visit `expr` in the mode its position has.
    fn visit_at(&mut self, expr: &Expr) {
        self.visit(expr, self.modes.of(expr));
    }

    /// Visit `expr` in a position of `mode`, whose value is read.
    fn visit(&mut self, expr: &Expr, mode: OperandMode) {
        self.walk_value(expr, mode);
        if let Some(construct) = block_form(expr) {
            self.refuse_dangling_value(expr, construct);
        }
    }

    /// Visit `expr`, whose value nothing reads: an expression statement's.
    fn visit_discarded(&mut self, expr: &Expr) {
        self.walk_value(expr, self.modes.of(expr));
    }

    /// Walk `expr` in a position of `mode`. A place the modes move moves
    /// unless `mode` reads it, and is read anywhere else; drop elaboration
    /// takes ownership at the same places.
    fn walk_value(&mut self, expr: &Expr, mode: OperandMode) {
        let consumes = mode == OperandMode::Consume;
        if let Some(place) = self.place_path(expr) {
            if consumes && self.modes.moves(expr, &self.facts()) {
                self.consume(expr, &place);
            } else {
                self.read(&place);
            }
            return;
        }
        let affine = self.expr_is_affine(expr.id());
        if affine {
            let innermost = |scope: bool| {
                self.regions
                    .iter()
                    .rev()
                    .find(|region| (region.kind == RegionKind::Scope) == scope)
                    .copied()
            };
            let walked_in = WalkedIn {
                statement: innermost(false),
                scope: innermost(true),
            };
            self.checker.walked_in.insert(expr.id(), walked_in);
        }
        if consumes
            && affine
            && let Some(base) = self.out_of_reference(expr)
        {
            self.visit(base, OperandMode::Borrow);
            let type_name = self.type_name_of(expr);
            self.report(MoveError::MoveOutOfReference { type_name }, expr.span());
            return;
        }
        match expr {
            Expr::Block(block) => {
                self.visit_block(block);
            }
            Expr::LabeledBlock(lb) => {
                self.visit_labeled_block(&lb.label, &lb.block);
            }
            Expr::If(if_expr) => {
                self.visit_if(
                    &if_expr.condition,
                    &if_expr.then_block,
                    if_expr.else_block.as_ref(),
                );
            }
            Expr::Match(m) => {
                self.visit_match(&m.expr, &m.arms);
            }
            Expr::Closure(closure) => self.visit_closure(closure),
            Expr::Assign(a) => self.visit_assign(a),
            Expr::Call(call) => {
                self.visit_operands(expr);
                self.store_through_call(expr);
                // A closure writes through to what it captures.
                if matches!(call.callee, Expr::Ident(_)) {
                    self.disturb(&call.callee);
                }
            }
            Expr::MethodCall(_) | Expr::StaticMethodCall(_) => {
                if let Expr::MethodCall(mc) = expr {
                    self.refuse_self_out_of_reference(mc);
                }
                self.visit_operands(expr);
                self.store_through_call(expr);
            }
            Expr::WithHandler(w) => {
                self.visit_operands(expr);
                self.visit_block(&w.body);
            }
            Expr::StructLiteral(s) => {
                if let Some(spread) = s.spreads.first()
                    && self.implements_drop(expr)
                {
                    let type_name = self.type_name_of(expr);
                    self.report(MoveError::DropSpread { type_name }, spread.expr.span());
                }
                self.visit_operands(expr);
            }
            Expr::Unary(_)
            | Expr::Binary(_)
            | Expr::CompoundAssign(_)
            | Expr::ComparisonChain(_)
            | Expr::Index(_)
            | Expr::FieldAccess(_)
            | Expr::Cast(_)
            | Expr::Spread(..)
            | Expr::TryOp(_)
            | Expr::TupleLiteral(_)
            | Expr::TupleComprehension(_)
            | Expr::TemplateString(_)
            | Expr::TaggedTemplate(_)
            | Expr::Range(_)
            | Expr::Matches(_)
            | Expr::Ident(_)
            | Expr::Literal(_)
            | Expr::Error(_) => self.visit_operands(expr),
        }
    }

    /// Refuse a by-value `self` that `call` reads out of the reference its
    /// receiver is: a move of an affine referent, or a copy of any other out
    /// past a `&mut` at any depth. A copy out of `&`s alone stands: nothing
    /// can tell it from the referent.
    fn refuse_self_out_of_reference(&mut self, call: &ast::MethodCallExpr) {
        let types = &self.sem().types;
        let refusal = self
            .sem()
            .references_self_is_read_out_of(call.id)
            .find_map(|receiver| {
                let (kinds, referent) = types.reference_path(receiver);
                if self.is_affine(referent) {
                    Some(MoveError::MoveOutOfReference {
                        type_name: types.name(referent),
                    })
                } else if kinds.contains(&RefKind::Mut) {
                    Some(MoveError::SelfCopiedOutOfMutReference {
                        method: call.method.clone(),
                        receiver: types.name(receiver),
                    })
                } else {
                    None
                }
            });
        if let Some(refusal) = refusal {
            self.report(refusal, call.receiver.span());
        }
    }

    /// The base an affine value read by value from `expr` would leave its
    /// owner in: a reference, or a container whose `&self` hands out an
    /// element.
    fn out_of_reference<'e>(&self, expr: &'e Expr) -> Option<&'e Expr> {
        if let Expr::Unary(u) = expr
            && u.op == ast::UnaryOp::Deref
        {
            return Some(&u.expr);
        }
        if let Some((base, _)) = self.field_step(expr)
            && (self.path_through_reference(expr) || self.roots_in_element(base))
        {
            return Some(base);
        }
        self.roots_in_element(expr).then_some(expr)
    }

    /// Visit each operand of `expr` in the mode of its position.
    fn visit_operands(&mut self, expr: &Expr) {
        for operand in ownership::operands(expr) {
            self.visit_at(operand);
        }
    }

    /// A closure body is a body of its own, which captures by reference: it
    /// sees what the frame moved before it, and moves only its own locals.
    fn visit_closure(&mut self, closure: &ClosureExpr) {
        let locals: IndexSet<AstId> = closure.params.iter().map(|p| p.id).collect();
        let outside_params = self
            .checker
            .mut_ref_params(closure.params.iter().map(|p| (p.id, &p.name)));
        let mut inner = self.sub_walker();
        inner.closure_locals = Some(locals);
        inner.own_regions_from = inner.checker.regions_opened;
        inner.in_region(RegionKind::Statement, |inner| {
            inner.visit_at(&closure.body);
            if !matches!(closure.body, Expr::Block(_)) {
                inner.refuse_returned(&closure.body);
            }
        });
        let mut outside = outside_params;
        outside.extend(
            inner
                .captures
                .iter()
                .map(|(def, name)| (*def, name.clone())),
        );
        inner.refuse_escapes(&outside);

        let MoveWalker {
            flow: Flow { mut holders, .. },
            captures,
            closure_locals,
            disturbed_captures,
            ..
        } = inner;
        let locals = closure_locals.expect("a closure body has locals");
        let mut owners = Owners::default();
        for (def, name) in captures {
            // What the body stored in the capture outlives the call.
            let stored: Owners = holders
                .shift_remove(&def)
                .unwrap_or_default()
                .into_iter()
                .filter(|(owner, _)| !locals.contains(&owner.def))
                .collect();
            if !stored.is_empty() {
                merge_owners(self.flow.holders.entry(def).or_default(), stored);
            }
            if let Some(held) = self.flow.holders.get(&def) {
                merge_owners(&mut owners, held.clone());
            }
            let writes = disturbed_captures.contains(&def);
            let site = OwnerSite {
                affine: self.owns_drop_glue(def),
                name: format!("`{name}`"),
                region: None,
                span: closure.span,
                writes,
                gone: None,
                elsewhere: IndexSet::default(),
            };
            if site.matters() {
                owners.insert(self.owner(def, Vec::new()), site);
            }
            if !self.is_own_local(def) {
                self.captures.insert(def, name);
                if writes {
                    self.disturbed_captures.insert(def);
                }
            }
        }
        self.flow.formed.insert(closure.id, owners);
    }

    fn is_affine_local(&self, def: AstId) -> bool {
        self.sem()
            .local_type(def)
            .is_some_and(|ty| self.is_affine(ty))
    }

    /// Whether a reference into a value of `ty` is guarded: dropping or moving
    /// the value acts on something, so a reference into it may outlive what it
    /// read.
    fn carries_drop_glue(&self, ty: TypeId) -> bool {
        self.checker
            .drops
            .carried_by(self.sem(), ty, self.affine_params)
    }

    fn owns_drop_glue(&self, def: AstId) -> bool {
        self.sem()
            .local_type(def)
            .is_some_and(|ty| self.carries_drop_glue(ty))
    }

    fn visit_assign(&mut self, a: &AssignExpr) {
        let destructuring = matches!(a.target, AssignTarget::Destructuring { .. });
        match self.checker.fallbacks.get(&a.span) {
            // An `index_swap` in every walk reads no element out: the right
            // side names the places the targets write.
            None if destructuring => {}
            site => {
                let noted = site.and_then(|site| match &site.cause {
                    Some(DestructuringFallback::ReferenceReadable) | None => None,
                    Some(cause) => Some(NotedFallback {
                        at: a.span,
                        target_reads: site.target_reads.clone(),
                        note: cause.note(),
                    }),
                });
                let enclosing = std::mem::replace(&mut self.checker.in_fallback, noted);
                self.visit_at(&a.value);
                self.checker.in_fallback = enclosing;
            }
        }
        let places = a.places();
        let owners: Vec<Owners> = match (&a.value, &a.target) {
            (Expr::TupleLiteral(value), AssignTarget::Destructuring { .. })
                if value.elements.len() == places.len() =>
            {
                value
                    .elements
                    .iter()
                    .map(|element| self.owners_of(element))
                    .collect()
            }
            _ => vec![self.owners_of(&a.value); places.len()],
        };
        for (place, owners) in places.iter().zip(owners) {
            self.write_place(place, owners);
        }
    }

    fn write_place(&mut self, place: &Expr, owners: Owners) {
        match place {
            Expr::Ident(ident) => {
                if let Some(def) = self.note_capture(ident) {
                    self.rebind(def, owners);
                }
            }
            target => {
                for def in self.write_targets(target) {
                    self.store(def, &owners);
                }
            }
        }
        match self.place_path(place) {
            Some(path) => self.assign_place(&path, place.span()),
            None => self.visit_at(place),
        }
    }

    /// A whole binding takes a new value, referring into `owners` alone.
    fn rebind(&mut self, def: AstId, owners: Owners) {
        if self.refuse_global_store(def, &owners) {
            return;
        }
        if owners.is_empty() {
            self.flow.holders.shift_remove(&def);
        } else {
            self.flow.holders.insert(def, owners);
        }
    }

    /// The binding `def` may now refer into `owners` too, other than itself.
    fn store(&mut self, def: AstId, owners: &Owners) {
        if owners.is_empty() || self.refuse_global_store(def, owners) {
            return;
        }
        let into = self.flow.holders.entry(def).or_default();
        for (owner, site) in owners {
            if owner.def != def {
                into.entry(owner.clone()).or_insert_with(|| site.clone());
            }
        }
    }

    /// Refuse a store of a reference into an affine local in a global, which
    /// outlives every local. True where `def` is a global.
    fn refuse_global_store(&mut self, def: AstId, owners: &Owners) -> bool {
        let Some(global) = self.global_name(def) else {
            return false;
        };
        if let Some(site) = owners.values().find(|site| site.affine) {
            let span = site.span;
            self.report(
                MoveError::GlobalHoldsReference {
                    global,
                    owner: site.name.clone(),
                },
                span,
            );
        }
        true
    }

    /// The name of `def`, where it is a global.
    fn global_name(&self, def: AstId) -> Option<String> {
        self.sem()
            .symbol_at(def)
            .filter(|s| matches!(s.kind, SymbolKind::Global(_)))
            .map(|s| s.name.clone())
    }

    /// The locals a write through `target` may land in: its root, and what the
    /// root refers into.
    fn write_targets(&self, target: &Expr) -> IndexSet<AstId> {
        let mut targets = IndexSet::default();
        let Some(root) = write_root(target) else {
            return targets;
        };
        let Some(def) = self.sem().referenced_symbol(root.id) else {
            return targets;
        };
        targets.insert(def);
        let mut at = 0;
        while at < targets.len() {
            if let Some(owners) = self.flow.holders.get(&targets[at]) {
                for owner in owners.keys() {
                    targets.insert(owner.def);
                }
            }
            at += 1;
        }
        targets
    }

    /// A call may store what its operands hand it through each `&mut` it
    /// takes.
    fn store_through_call(&mut self, call: &Expr) {
        let (method, args) = call_operands(call);
        let mut through: Vec<(Operand, &Expr)> = Vec::new();
        if let Some(mc) = method
            && (self.sem().method_call_takes_mut_receiver(mc.id)
                || self.sem().method_call_consumes_receiver(mc.id) && self.is_mut_ref(&mc.receiver))
        {
            through.push((Operand::Receiver, &mc.receiver));
        }
        for (i, arg) in args.iter().enumerate() {
            if self.is_mut_ref(arg) {
                through.push((Operand::Arg(i), arg));
            }
        }
        let stores: Vec<(IndexSet<AstId>, Owners)> = through
            .iter()
            .map(|(operand, target)| {
                let owners = self.operands_owners(call, Destination::Through(*operand));
                (self.write_targets(target), owners)
            })
            .collect();
        for (_, target) in &through {
            self.disturb(target);
        }
        for (targets, owners) in stores {
            for def in targets {
                if self
                    .sem()
                    .local_type(def)
                    .is_none_or(|ty| self.sem().may_hold_reference(ty))
                {
                    self.store(def, &owners);
                }
            }
        }
    }

    fn is_mut_ref(&self, expr: &Expr) -> bool {
        self.sem()
            .expression_type(expr.id())
            .is_some_and(|ty| self.sem().types.represents_mut_ref(ty))
    }

    /// What the value of `expr` refers into.
    fn owners_of(&self, expr: &Expr) -> Owners {
        let may_hold = self
            .sem()
            .expression_type(expr.id())
            .is_some_and(|ty| self.sem().may_hold_reference(ty));
        if !may_hold {
            return Owners::default();
        }
        let mut owners = Owners::default();
        match expr {
            Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_) => match place_root(expr) {
                // The value is formed at this read, which a `&mut` use through
                // the holder before it does not disturb.
                Some(root) => {
                    if let Some(def) = self.sem().referenced_symbol(root.id)
                        && let Some(held) = self.flow.holders.get(&def)
                    {
                        owners = self.settle(held.clone(), def);
                    }
                }
                None => match expr {
                    Expr::FieldAccess(fa) => owners = self.owners_of(&fa.expr),
                    Expr::Index(ix) => owners = self.owners_of(&ix.expr),
                    _ => unreachable!("an identifier is a place root"),
                },
            },
            Expr::Unary(u) => match u.op {
                ast::UnaryOp::Ref => owners = self.reference_owners(&u.expr, false),
                ast::UnaryOp::MutRef => owners = self.reference_owners(&u.expr, true),
                _ => owners = self.owners_of(&u.expr),
            },
            Expr::Call(call) => {
                owners = self.owners_of(&call.callee);
                merge_owners(&mut owners, self.operands_owners(expr, Destination::Result));
            }
            Expr::MethodCall(_) | Expr::StaticMethodCall(_) => {
                owners = self.operands_owners(expr, Destination::Result);
            }
            Expr::Cast(c) => owners = self.owners_of(&c.expr),
            Expr::TryOp(t) => owners = self.owners_of(&t.expr),
            Expr::Spread(inner, _) => owners = self.owners_of(inner),
            Expr::StructLiteral(s) => {
                for spread in &s.spreads {
                    merge_owners(&mut owners, self.owners_of(&spread.expr));
                }
                for field in &s.fields {
                    merge_owners(&mut owners, self.owners_of(&field.value));
                }
            }
            Expr::TupleLiteral(t) => {
                for el in &t.elements {
                    merge_owners(&mut owners, self.owners_of(el));
                }
            }
            Expr::TupleComprehension(c) => {
                owners = self.owners_of(&c.iterable);
                merge_owners(&mut owners, self.owners_of(&c.body));
            }
            // A hole is referenced where it stands.
            Expr::TaggedTemplate(t) => {
                for hole in t.template.interpolations() {
                    merge_owners(&mut owners, self.reference_owners(hole, false));
                }
            }
            Expr::Range(r) => {
                owners = self.owners_of(&r.start);
                merge_owners(&mut owners, self.owners_of(&r.end));
            }
            Expr::Block(block) => owners = self.block_owners(block),
            Expr::LabeledBlock(lb) => owners = self.block_owners(&lb.block),
            Expr::WithHandler(w) => owners = self.block_owners(&w.body),
            Expr::If(if_expr) => {
                owners = self.if_owners(&if_expr.then_block, if_expr.else_block.as_ref());
            }
            Expr::Match(m) => owners = self.arms_owners(&m.arms),
            Expr::Closure(c) => {
                owners = self.flow.formed.get(&c.id).cloned().unwrap_or_default();
            }
            Expr::Binary(_)
            | Expr::Assign(_)
            | Expr::CompoundAssign(_)
            | Expr::TemplateString(_)
            | Expr::Matches(_)
            | Expr::ComparisonChain(_)
            | Expr::Literal(_)
            | Expr::Error(_) => {}
        }
        owners
    }

    /// What the operands of `call` hand `destination`. A borrow written as an
    /// operand counts only where the callee may put it there; what the
    /// borrowed place holds counts either way.
    fn operands_owners(&self, call: &Expr, destination: Destination) -> Owners {
        let reaches = |operand| self.sem().borrow_reaches(call, operand, destination);
        let (method, args) = call_operands(call);
        let mut owners = Owners::default();
        if let Some(mc) = method {
            // A receiver that is a reference is handed on, not borrowed.
            let held = if self.sem().method_call_consumes_receiver(mc.id)
                || self.is_reference(&mc.receiver)
            {
                self.owners_of(&mc.receiver)
            } else if reaches(Operand::Receiver) {
                let writes = self.sem().method_call_takes_mut_receiver(mc.id);
                self.reference_owners(&mc.receiver, writes)
            } else {
                self.contents_owners(&mc.receiver)
            };
            merge_owners(&mut owners, held);
        }
        for (i, arg) in args.iter().enumerate() {
            let held = match arg {
                Expr::Unary(u)
                    if matches!(u.op, ast::UnaryOp::Ref | ast::UnaryOp::MutRef)
                        && !reaches(Operand::Arg(i)) =>
                {
                    self.contents_owners(&u.expr)
                }
                _ => self.owners_of(arg),
            };
            merge_owners(&mut owners, held);
        }
        owners
    }

    /// What a reference to the place or temporary `expr` refers into; `writes`
    /// for a `&mut`.
    fn reference_owners(&self, expr: &Expr, writes: bool) -> Owners {
        self.borrow_owners(expr, Some(writes))
    }

    /// What the place or temporary `expr` holds references into, leaving out
    /// the place itself.
    fn contents_owners(&self, expr: &Expr) -> Owners {
        self.borrow_owners(expr, None)
    }

    /// `borrow` carries `writes` where a reference to `expr` itself is taken.
    fn borrow_owners(&self, expr: &Expr, borrow: Option<bool>) -> Owners {
        match expr {
            Expr::Unary(u) if u.op == ast::UnaryOp::Deref => self.owners_of(&u.expr),
            Expr::Index(ix) => self.borrow_owners(&ix.expr, borrow),
            Expr::FieldAccess(fa) if self.place_path(expr).is_none() => {
                self.borrow_owners(&fa.expr, borrow)
            }
            // A cast converts for free, so a borrow of one borrows its operand.
            Expr::Cast(c) => self.borrow_owners(&c.expr, borrow),
            _ => {
                let Some(place) = self.place_path(expr) else {
                    // Any other value no place holds is a temporary.
                    let mut owners = self.owners_of(expr);
                    if let Some(writes) = borrow
                        && self
                            .sem()
                            .expression_type(expr.id())
                            .is_some_and(|ty| self.carries_drop_glue(ty))
                    {
                        let (owner, site) = self.temporary_owner(expr, writes);
                        owners.insert(owner, site);
                    }
                    return owners;
                };
                let Some(def) = self.sem().referenced_symbol(place.root.id) else {
                    return Owners::default();
                };
                let mut owners = self.flow.holders.get(&def).cloned().unwrap_or_default();
                if let Some(writes) = borrow
                    && self.sem().local_type(def).is_some()
                {
                    let site = OwnerSite {
                        name: format!("`{}`", place.root.name),
                        region: None,
                        span: expr.span(),
                        // A place reached through a reference is the referent's,
                        // which the local does not own.
                        affine: self.owns_drop_glue(def) && !self.path_through_reference(expr),
                        writes,
                        gone: None,
                        elsewhere: IndexSet::default(),
                    };
                    if site.matters() {
                        owners.insert(self.owner(def, place.owned_fields()), site);
                    }
                }
                owners
            }
        }
    }

    /// The temporary `expr` as the owner of a borrow of it, living as long as
    /// the innermost statement or loop iteration it was walked in, or the
    /// innermost scope where a `let` keeps the borrow.
    fn temporary_owner(&self, expr: &Expr, writes: bool) -> (Owner, OwnerSite) {
        let walked_in = self
            .checker
            .walked_in
            .get(&expr.id())
            .expect("a temporary is walked before a borrow of it is traced");
        let region = if self.modes.extended(expr) {
            walked_in.scope
        } else {
            walked_in.statement
        }
        .expect("a temporary is borrowed inside a statement of a scope");
        let span = expr.span();
        let owner = Owner {
            def: expr.id(),
            path: Vec::new(),
            instance: region.serial,
            since: self.checker.events,
        };
        let site = OwnerSite {
            name: format!("the temporary at {}:{}", span.line, span.column),
            region: Some(region),
            span,
            affine: true,
            writes,
            gone: None,
            elsewhere: IndexSet::default(),
        };
        (owner, site)
    }

    /// Why a temporary living as long as `region` no longer holds what a value
    /// reads through it, if it does not.
    fn temporary_gone(&self, region: Region) -> Option<Gone> {
        if self.regions.iter().any(|r| r.serial == region.serial) {
            return None;
        }
        Some(match region.kind {
            RegionKind::Statement => Gone::StatementEnded,
            RegionKind::Iteration => Gone::IterationEnded,
            RegionKind::Scope => Gone::Ended,
        })
    }

    /// What the value a block ends with refers into.
    fn block_owners(&self, block: &Block) -> Owners {
        if let Some(formed) = self.flow.formed.get(&block.id) {
            return formed.clone();
        }
        match block.stmts.last() {
            Some(Stmt::Expr(e)) => self.owners_of(&e.expr),
            Some(Stmt::If(s)) => self.if_owners(&s.then_block, s.else_block.as_ref()),
            Some(Stmt::Match(m)) => self.arms_owners(&m.arms),
            Some(Stmt::LabeledBlock(lb)) => self.block_owners(&lb.block),
            _ => Owners::default(),
        }
    }

    fn if_owners(&self, then_block: &Block, else_block: Option<&Block>) -> Owners {
        let mut owners = self.block_owners(then_block);
        if let Some(eb) = else_block {
            merge_owners(&mut owners, self.block_owners(eb));
        }
        owners
    }

    fn arms_owners(&self, arms: &[ast::MatchArm]) -> Owners {
        let mut owners = Owners::default();
        for arm in arms {
            let arm_owners = match self.flow.formed.get(&arm.body.id()) {
                Some(formed) => formed.clone(),
                None => self.owners_of(&arm.body),
            };
            merge_owners(&mut owners, arm_owners);
        }
        owners
    }

    /// `pattern` binds afresh to what `value` refers into.
    fn bind_to(&mut self, pattern: &Pattern, value: &Expr) {
        self.refuse_destructured_drop(pattern, Some(value));
        self.bind_pattern(pattern);
        let owners = self.owners_of(value);
        self.hold_bindings(pattern, &owners);
    }

    /// Bind each of `pattern`'s bindings that may hold a reference to `owners`.
    fn hold_bindings(&mut self, pattern: &Pattern, owners: &Owners) {
        if owners.is_empty() {
            return;
        }
        let mut ids = Vec::new();
        for_each_pattern_binding(pattern, &mut |id| ids.push(id));
        for id in ids {
            if self
                .sem()
                .local_type(id)
                .is_some_and(|ty| self.sem().may_hold_reference(ty))
            {
                self.flow.holders.insert(id, owners.clone());
            }
        }
    }

    /// Whether `def` is a binding of this body rather than a capture.
    fn is_own_local(&self, def: AstId) -> bool {
        self.closure_locals
            .as_ref()
            .is_none_or(|locals| locals.contains(&def))
    }

    /// Refuse a returned value referring into an affine local of the body.
    fn refuse_returned(&mut self, value: &Expr) {
        if let Some(site) = self.affine_own_local(&self.owners_of(value)) {
            self.report(
                MoveError::ReturnsLocalReference { owner: site.name },
                site.span,
            );
        }
    }

    /// The site of an affine local or temporary of this body among `owners`,
    /// if any.
    fn affine_own_local(&self, owners: &Owners) -> Option<OwnerSite> {
        owners
            .iter()
            .find(|(owner, site)| {
                let own = match site.region {
                    Some(region) => region.serial >= self.own_regions_from,
                    None => self.is_own_local(owner.def),
                };
                site.affine && own
            })
            .map(|(_, site)| site.clone())
    }

    /// At the end of the body, refuse each of `outside` that refers into an
    /// affine local of it.
    fn refuse_escapes(&mut self, outside: &[(AstId, String)]) {
        for (holder, holder_name) in outside {
            let Some(owners) = self.flow.holders.get(holder) else {
                continue;
            };
            if let Some(site) = self.affine_own_local(owners) {
                self.report(
                    MoveError::ReferenceEscapes {
                        holder: holder_name.clone(),
                        owner: site.name,
                    },
                    site.span,
                );
            }
        }
    }

    /// Runs `walk` in a region that the temporaries it borrows live as long as.
    fn in_region<R>(&mut self, kind: RegionKind, walk: impl FnOnce(&mut Self) -> R) -> R {
        let serial = self.checker.regions_opened;
        self.checker.regions_opened += 1;
        self.regions.push(Region { serial, kind });
        let result = walk(self);
        self.regions.pop();
        result
    }

    /// Runs `walk` in a scope of its own: the bindings it makes end with it.
    fn in_scope<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        self.scopes.push(Vec::new());
        let result = self.in_region(RegionKind::Scope, walk);
        for id in self.scopes.pop().expect("the scope pushed above") {
            let instance = self.instance(id);
            self.ended.insert(id, instance);
        }
        result
    }

    /// Runs `walk`, whose values nothing reads once it ends.
    fn forming_nothing<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        let before: IndexSet<AstId> = self.flow.formed.keys().copied().collect();
        let result = walk(self);
        self.flow.formed.retain(|id, _| before.contains(id));
        result
    }

    fn visit_block(&mut self, block: &Block) -> bool {
        self.in_scope(|walker| {
            let mut stmts = block.stmts.iter();
            let tail = block.stmts.last().map(Stmt::id);
            let diverged = stmts.by_ref().any(|stmt| {
                if Some(stmt.id()) == tail {
                    return walker.visit_stmt(stmt);
                }
                // What a statement forms is read by the end of it, except the
                // tail's, which is the block's value.
                walker.forming_nothing(|walker| walker.visit_stmt(stmt))
            });
            if diverged {
                walker.visit_unreachable(|dead| {
                    for stmt in stmts {
                        dead.visit_stmt(stmt);
                    }
                });
            }
            diverged
        })
    }

    /// Checks code no path reaches, from the state where the path left. What it
    /// does reaches nothing: `walk` runs a walker of its own, which reports
    /// into the checker and is dropped, and its jumps land nowhere.
    fn visit_unreachable(&mut self, walk: impl FnOnce(&mut MoveWalker<'_, '_>)) {
        let closure_locals = self.closure_locals.clone();
        let captures = self.captures.clone();
        let disturbed_captures = self.disturbed_captures.clone();
        let mut dead = self.sub_walker();
        dead.closure_locals = closure_locals;
        dead.captures = captures;
        dead.disturbed_captures = disturbed_captures;
        walk(&mut dead);
    }

    /// Walks `stmt`, answering whether control never reaches past it.
    fn visit_stmt(&mut self, stmt: &Stmt) -> bool {
        let walked = self.in_region(RegionKind::Statement, |walker| walker.walk_stmt(stmt));
        walked || divergence::stmt_head_always_exits(self, stmt)
    }

    /// Answers the divergence of the paths `stmt` chooses between; what it
    /// evaluates first is [`divergence::stmt_head_always_exits`]'s to answer.
    fn walk_stmt(&mut self, stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Let(l) => {
                let before = self.flow.clone();
                if let Some(value) = &l.value {
                    self.note_decomposed(value, [&l.pattern]);
                    self.visit_at(value);
                }
                // A `let ... else` whose pattern fails consumes nothing; its
                // else block diverges, so the continuation keeps the state
                // the match left.
                if let Some(eb) = &l.else_block {
                    let matched = std::mem::replace(&mut self.flow, before);
                    self.visit_block(eb);
                    self.flow = matched;
                }
                match &l.value {
                    Some(value) => self.bind_to(&l.pattern, value),
                    None => self.bind_pattern(&l.pattern),
                }
                false
            }
            Stmt::Expr(e) => {
                self.visit_discarded(&e.expr);
                false
            }
            Stmt::Return(r) => {
                if let Some(value) = &r.value {
                    self.visit_at(value);
                    self.refuse_returned(value);
                }
                true
            }
            Stmt::TaskReturn(t) => {
                self.visit_at(&t.value);
                false
            }
            Stmt::If(s) => self.visit_if(&s.condition, &s.then_block, s.else_block.as_ref()),
            Stmt::While(s) => self.visit_loop(&LoopHead::Condition(&s.condition), &s.body, None),
            Stmt::Loop(s) => self.visit_loop(&LoopHead::None, &s.body, None),
            Stmt::For(s) => self.in_scope(|walker| {
                let head = match &s.condition {
                    Some(cond) => LoopHead::Condition(cond),
                    None => LoopHead::None,
                };
                if s.init.as_ref().is_some_and(|init| walker.visit_stmt(init)) {
                    walker.visit_unreachable(|dead| {
                        dead.visit_loop(&head, &s.body, s.update.as_ref());
                    });
                    return true;
                }
                walker.visit_loop(&head, &s.body, s.update.as_ref())
            }),
            // The loop owns what it walks (WEP: Affine Types).
            Stmt::ForOf(s) => {
                self.visit_at(&s.iterable);
                // Each turn's `next` writes through the `&mut` of the place.
                if self.sem().walks_in_place(s.id) {
                    self.disturb(&s.iterable);
                }
                let owners = self.owners_of(&s.iterable);
                self.visit_loop(&LoopHead::Binding(&s.binding, owners), &s.body, None)
            }
            Stmt::Match(m) => self.visit_match(&m.expr, &m.arms),
            Stmt::Break(b) => {
                // A jump with no target is a type error the language service
                // still walks.
                let labeled = b
                    .label
                    .as_ref()
                    .and_then(|label| self.labels.iter().rposition(|(name, ..)| name == label));
                if let Some(value) = &b.value {
                    self.visit_at(value);
                    if let Some(at) = labeled {
                        let block = self.labels[at].1;
                        self.form(block, |walker| walker.owners_of(value));
                    }
                }
                let flow = self.flow.clone();
                let target = match (&b.label, labeled) {
                    (Some(_), at) => at.map(|at| &mut self.labels[at].2),
                    (None, _) => self.loops.last_mut().map(|jumps| &mut jumps.breaks),
                };
                if let Some(target) = target {
                    reach(target, flow);
                }
                true
            }
            Stmt::Assert(a) => {
                self.visit_at(&a.condition);
                if let Some(msg) = &a.message {
                    self.visit_at(msg);
                }
                false
            }
            Stmt::LabeledBlock(lb) => self.visit_labeled_block(&lb.label, &lb.block),
            Stmt::Continue(_) => {
                let flow = self.flow.clone();
                if let Some(jumps) = self.loops.last_mut() {
                    reach(&mut jumps.continues, flow);
                }
                true
            }
            Stmt::Item(item) => {
                self.checker.check_item(item);
                false
            }
            Stmt::Error(_) => false,
        }
    }

    /// A loop as at most two iterations. The second starts where the loop
    /// entered or the first left, and its reports replace the first's. Two
    /// suffice: an iteration's effect on what is moved or held is the same
    /// from any start, so a third adds nothing the second did not see. A first
    /// iteration that leaves the state it entered with, apart from what it
    /// knows of the bindings it bound, is the second already: a second
    /// rebinds them before reading what is known of them. Walking every level
    /// of a nest twice would cost two to the power of its depth.
    /// Each iteration runs the head, the body, then `update`, as a C-style
    /// `for` does.
    /// A loop whose head can end it may also run no iteration, so it ends
    /// where its head does, in the state it entered with or any an iteration
    /// left; every loop ends where each `break` lands.
    fn visit_loop(&mut self, head: &LoopHead, body: &Block, update: Option<&Expr>) -> bool {
        let entry = self.flow.clone();
        self.loops.push(LoopJumps::default());
        let reported = self.checker.out.len();
        let bound_from = self.bound.len();
        self.visit_iteration(head, body, update);
        self.flow.merge(entry.clone());
        let rebound: IndexSet<AstId> = self.bound[bound_from..].iter().copied().collect();
        if !self.flow.settled(&entry, &rebound) {
            self.checker.out.truncate(reported);
            self.visit_iteration(head, body, update);
        }
        let jumps = self.loops.pop().expect("pushed above");
        let end = (!head.is_endless()).then(|| {
            let mut ended = std::mem::take(&mut self.flow);
            ended.merge(entry);
            ended
        });
        self.continue_from(end, jumps.breaks)
    }

    /// The iteration's end is reached by a body that does not diverge and by
    /// each `continue`; one reached by neither leaves the next iteration the
    /// state this one began with.
    fn visit_iteration(&mut self, head: &LoopHead, body: &Block, update: Option<&Expr>) {
        let start = self.flow.clone();
        self.in_region(RegionKind::Iteration, |walker| {
            walker.in_scope(|walker| {
                // An iteration's value is never read.
                walker.forming_nothing(|walker| {
                    match head {
                        LoopHead::None => {}
                        LoopHead::Condition(condition) => walker.visit_condition(condition),
                        LoopHead::Binding(pattern, owners) => {
                            walker.refuse_destructured_drop(pattern, None);
                            walker.bind_pattern(pattern);
                            walker.hold_bindings(pattern, owners);
                        }
                    }
                    let diverged = walker.visit_block(body);
                    let jumps = walker.loops.last_mut().expect("the loop pushed its jumps");
                    let mut end = (!diverged).then(|| walker.flow.clone());
                    if let Some(continued) = jumps.continues.take() {
                        reach(&mut end, continued);
                    }
                    walker.flow = end.unwrap_or(start);
                });
                if let Some(update) = update {
                    walker.in_region(RegionKind::Statement, |walker| walker.visit_at(update));
                }
            });
        });
    }

    /// A labeled block ends where its body does and where each `break` naming
    /// it lands.
    fn visit_labeled_block(&mut self, label: &str, block: &Block) -> bool {
        self.labels.push((label.to_string(), block.id, None));
        let diverged = self.visit_block(block);
        if !diverged {
            self.form(block.id, |walker| walker.block_owners(block));
        }
        let (_, _, broken) = self.labels.pop().expect("pushed above");
        let end = (!diverged).then(|| std::mem::take(&mut self.flow));
        self.continue_from(end, broken)
    }

    /// Continues from where the construct falls through, `end`, joined with
    /// where its `break`s land. Answers whether neither is reached.
    fn continue_from(&mut self, mut end: Option<Flow>, broken: Option<Flow>) -> bool {
        if let Some(broken) = broken {
            reach(&mut end, broken);
        }
        match end {
            Some(end) => {
                self.flow = end;
                false
            }
            None => true,
        }
    }

    /// The bindings `pattern` makes hold new values, none of them moved, and
    /// none of them referring into anything yet.
    fn bind_pattern(&mut self, pattern: &Pattern) {
        for_each_pattern_binding(pattern, &mut |id| {
            self.flow.moved.retain(|(def, _), _| *def != id);
            self.flow.holders.shift_remove(&id);
            *self.instances.entry(id).or_default() += 1;
            self.bound.push(id);
            if let Some(scope) = self.scopes.last_mut() {
                scope.push(id);
            }
            if let Some(locals) = &mut self.closure_locals {
                locals.insert(id);
            }
        });
    }

    /// An `if` whose `let`s consume their scrutinees on the matched path only:
    /// a refutable pattern that fails consumes nothing, so the `else` still
    /// holds them.
    fn visit_if(
        &mut self,
        condition: &Condition,
        then_block: &Block,
        else_block: Option<&Block>,
    ) -> bool {
        let before = self.flow.clone();
        self.suppress += 1;
        self.visit_condition_reading(condition);
        self.suppress -= 1;
        let unmatched = std::mem::replace(&mut self.flow, before);
        let then_div = self.in_scope(|walker| {
            walker.visit_condition(condition);
            walker.visit_block(then_block)
        });
        self.form(then_block.id, |walker| walker.block_owners(then_block));
        let then_flow = std::mem::replace(&mut self.flow, unmatched);
        let else_div = else_block.is_some_and(|eb| self.visit_block(eb));
        if let Some(eb) = else_block {
            self.form(eb.id, |walker| walker.block_owners(eb));
        }
        match (then_div, else_div) {
            (false, false) => self.flow.merge(then_flow),
            (false, true) => self.flow = then_flow,
            (true, _) => {}
        }
        then_div && else_div
    }

    /// Note `value` as decomposed where none of `patterns` keeps it whole.
    fn note_decomposed<'p>(
        &mut self,
        value: &Expr,
        patterns: impl IntoIterator<Item = &'p Pattern>,
    ) {
        if !patterns.into_iter().any(keeps_whole) {
            self.decomposed.insert(value.id());
        }
    }

    fn visit_match(&mut self, scrutinee: &Expr, arms: &[ast::MatchArm]) -> bool {
        self.note_decomposed(scrutinee, arms.iter().map(|arm| &arm.pattern));
        self.visit_at(scrutinee);
        let owners = self.owners_of(scrutinee);
        let base = std::mem::take(&mut self.flow);
        let mut merged = base.clone();
        let mut all_diverge = true;
        for arm in arms {
            self.flow.clone_from(&base);
            let diverged = self.in_scope(|walker| {
                walker.refuse_destructured_drop(&arm.pattern, Some(scrutinee));
                walker.bind_pattern(&arm.pattern);
                walker.hold_bindings(&arm.pattern, &owners);
                if let Some(guard) = &arm.guard {
                    let saved = walker.guard_bindings.clone();
                    for_each_pattern_binding(&arm.pattern, &mut |id| {
                        walker.guard_bindings.insert(id);
                    });
                    walker.visit_at(guard);
                    walker.guard_bindings = saved;
                }
                walker.visit_expr_diverges(&arm.body)
            });
            if !diverged {
                self.form(arm.body.id(), |walker| walker.owners_of(&arm.body));
                all_diverge = false;
                merged.merge(std::mem::take(&mut self.flow));
            }
        }
        self.flow = merged;
        all_diverge
    }

    fn visit_expr_diverges(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Block(block) => self.visit_block(block),
            Expr::LabeledBlock(lb) => self.visit_labeled_block(&lb.label, &lb.block),
            other => {
                self.visit_at(other);
                divergence::expr_always_exits(self, other)
            }
        }
    }

    /// A condition on the path where its `let`s matched: each consumes its
    /// scrutinee and binds its pattern afresh.
    fn visit_condition(&mut self, condition: &Condition) {
        match condition {
            Condition::Expr(e) => self.visit_at(e),
            Condition::LetChain { elements, .. } => {
                for element in elements {
                    match element {
                        ConditionElement::Let { pattern, expr, .. } => {
                            self.note_decomposed(expr, [&**pattern]);
                            self.visit_at(expr);
                            self.bind_to(pattern, expr);
                        }
                        ConditionElement::Expr(e) => self.visit_at(e),
                    }
                }
            }
        }
    }

    /// A condition on the path where it failed. A `let` that failed consumed
    /// nothing, but one with an element after it may have matched before that
    /// element failed, and then its scrutinee is in a binding.
    fn visit_condition_reading(&mut self, condition: &Condition) {
        match condition {
            Condition::Expr(e) => self.visit_at(e),
            Condition::LetChain { elements, .. } => {
                let last = elements.len() - 1;
                for (i, element) in elements.iter().enumerate() {
                    match element {
                        ConditionElement::Let { expr, .. } if i == last => {
                            self.visit(expr, OperandMode::Borrow);
                        }
                        ConditionElement::Let { .. } | ConditionElement::Expr(_) => {
                            self.visit_at(element.expr());
                        }
                    }
                }
            }
        }
    }
}

/// Whether a value `pattern` matches stays whole: bound to one name, or dropped
/// at once by `_`. A destructuring pattern takes it apart field by field.
fn keeps_whole(pattern: &Pattern) -> bool {
    match pattern {
        Pattern::Ident { .. } | Pattern::MutIdent { .. } | Pattern::Wildcard => true,
        Pattern::Typed { pattern, .. } => keeps_whole(pattern),
        Pattern::Or(alternatives) => alternatives.iter().any(keeps_whole),
        Pattern::Tuple(..)
        | Pattern::Variant { .. }
        | Pattern::Struct { .. }
        | Pattern::Literal(_)
        | Pattern::Range { .. }
        | Pattern::Equal { .. }
        | Pattern::Error(_) => false,
    }
}

/// What `expr` is named in a diagnostic, if it is a form whose value its last
/// statement computes, after that statement's temporaries drop.
fn block_form(expr: &Expr) -> Option<&'static str> {
    match expr {
        Expr::Block(_) => Some("block"),
        Expr::LabeledBlock(_) => Some("labeled block"),
        Expr::If(_) => Some("`if`"),
        Expr::Match(_) => Some("`match`"),
        Expr::WithHandler(_) => Some("`with`"),
        Expr::Ident(_)
        | Expr::Literal(_)
        | Expr::Binary(_)
        | Expr::Unary(_)
        | Expr::Assign(_)
        | Expr::CompoundAssign(_)
        | Expr::ComparisonChain(_)
        | Expr::Call(_)
        | Expr::MethodCall(_)
        | Expr::StaticMethodCall(_)
        | Expr::FieldAccess(_)
        | Expr::Index(_)
        | Expr::Matches(_)
        | Expr::Closure(_)
        | Expr::TemplateString(_)
        | Expr::TaggedTemplate(_)
        | Expr::Cast(_)
        | Expr::StructLiteral(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::TryOp(_)
        | Expr::Spread(..)
        | Expr::Range(_)
        | Expr::Error(_) => None,
    }
}

/// The binding a place of `expr` is rooted in, through fields and elements.
fn place_root(expr: &Expr) -> Option<&IdentExpr> {
    match expr {
        Expr::Ident(ident) => Some(ident),
        Expr::FieldAccess(fa) => place_root(&fa.expr),
        Expr::Index(ix) => place_root(&ix.expr),
        _ => None,
    }
}

/// The binding a write through `expr` starts from: through fields, elements,
/// references, and the receivers of calls that may hand back a reference
/// into them.
fn write_root(expr: &Expr) -> Option<&IdentExpr> {
    match expr {
        Expr::Ident(ident) => Some(ident),
        Expr::FieldAccess(fa) => write_root(&fa.expr),
        Expr::Index(ix) => write_root(&ix.expr),
        Expr::Unary(u) => write_root(&u.expr),
        Expr::Cast(c) => write_root(&c.expr),
        Expr::MethodCall(mc) => write_root(&mc.receiver),
        _ => None,
    }
}

/// Whether one field path holds the other: they agree as far as the shorter
/// one goes.
fn paths_overlap(moved: &[String], read: &[&str]) -> bool {
    moved.iter().zip(read).all(|(m, r)| m == r)
}
