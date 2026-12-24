//! The affine move check (WEP: Affine Types): a body reads an affine value at
//! most once, and a named declaration says whether it is affine. It runs on the
//! `Semantics` layer and needs no instantiation: a generic body is checked
//! once, over the TIR reify emits, with its `affine` parameters affine.

use crate::ast::{AstId, AstVisitor, ImplBlock, Item, walk_item};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::tir::TypeId;
use crate::token::Span;
use crate::unparse::unparse_type_into;

mod body;

pub(crate) use body::judged_bodies;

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
    /// A binding, named as `value`, read after a by-value use of an affine
    /// value or a written `move` moved it.
    UseAfterMove { value: String, moved_at: Span },
    /// A value of the type named as `moved`, moved through a reference, which
    /// leaves it with its owner: the read would be a second owner.
    MoveOutOfReference { moved: String },
    /// An affine value taken out of `place` with no `move` written.
    UnwrittenMove { place: String },
    /// A `move` of a value no variable holds.
    MovesNoVariable,
    /// A `move` of a global holding a copyable value.
    MovesGlobal { name: String },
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
            MoveError::UseAfterMove { value, moved_at } => (
                Code::TypeMismatch,
                format!(
                    "{value} used after it was moved (moved at {}:{})",
                    moved_at.line, moved_at.column,
                ),
            ),
            MoveError::MoveOutOfReference { moved } => (
                Code::TypeMismatch,
                format!("cannot move {moved} out of a reference"),
            ),
            MoveError::UnwrittenMove { place } => (
                Code::TypeMismatch,
                format!(
                    "`{place}` holds an affine value, which is not copied: write `move {place}` \
                     to give it away, or `&{place}` to lend it"
                ),
            ),
            MoveError::MovesNoVariable => (
                Code::TypeMismatch,
                "`move` takes a variable or a field of one, and this is neither: a value no \
                 variable holds is given away as it is"
                    .to_string(),
            ),
            MoveError::MovesGlobal { name } => (
                Code::TypeMismatch,
                format!("cannot move global `{name}`, which every body reads"),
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

/// The declarations of every module outside the snapshots, and the bodies the
/// TIR holds of them: on an incomplete analysis, every body reify reached. The
/// errors come in source order, the modules in `sem.modules`'s.
#[must_use]
pub fn check_affine_moves_semantic(sem: &Semantics) -> Vec<AffineMoveError> {
    let drops = Drops::of(sem);
    let mut out = Vec::new();
    for (src, module) in &sem.modules {
        if sem.snapshot_modules.contains(src) {
            continue;
        }
        let mut checker = Checker {
            sem,
            module: src,
            drops: &drops,
            out: &mut out,
        };
        for item in &module.items {
            checker.visit_item(item);
        }
    }
    out.extend(body::check_bodies(sem, &drops));
    sort_in_source_order(sem, &mut out, |error| (&error.module, error.span));
    out
}

/// Sort `errors` by where each is, `at` answering its module's path and its
/// span: the modules in `sem.modules`'s order, then by position.
pub(crate) fn sort_in_source_order<E>(
    sem: &Semantics,
    errors: &mut [E],
    at: impl Fn(&E) -> (&String, Span),
) {
    let module_order: IndexMap<String, usize> = sem
        .modules
        .keys()
        .enumerate()
        .map(|(order, source)| (source.source_path(), order))
        .collect();
    errors.sort_by_key(|error| {
        let (module, span) = at(error);
        (module_order[module], span.start)
    });
}

/// The `Drop` trait and the declarations of the types implementing it.
pub(crate) struct Drops {
    /// `None` in `Semantics::empty`, which the language service checks after
    /// a failed load: it declares nothing, so nothing implements `Drop`.
    trait_id: Option<AstId>,
    implementors: IndexSet<AstId>,
}

impl Drops {
    pub(crate) fn of(sem: &Semantics) -> Drops {
        let mut drops = Drops {
            trait_id: sem
                .types
                .compiler_item_def(CompilerItem::Drop)
                .map(|def| sem.types.defs().ast_id(def)),
            implementors: IndexSet::default(),
        };
        drops.implementors = sem
            .modules
            .values()
            .flat_map(|module| &module.items)
            .filter_map(|item| match item {
                Item::Impl(b) if drops.implemented_by(b, sem) => {
                    sem.declaration_of(&b.ty).map(Item::id)
                }
                _ => None,
            })
            .collect();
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

/// The checks of a module's declarations, those local to a body included.
struct Checker<'a> {
    sem: &'a Semantics,
    module: &'a ModuleSource,
    drops: &'a Drops,
    out: &'a mut Vec<AffineMoveError>,
}

impl Checker<'_> {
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

impl<'ast> AstVisitor<'ast> for Checker<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        self.check_affine_declaration(item);
        if let Item::Impl(b) = item {
            self.check_impl_trait(b);
        }
        walk_item(self, item);
    }
}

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
