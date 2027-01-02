//! The place an expression names, as far as the source says which one it is.

use crate::ast::{AstId, Expr, IndexExpr, Literal, LiteralExpr};
use crate::elaborator::util::literal_subscript;
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::source_place;
use crate::symbol::SymbolKind;

/// A variable or what the cell it leads to holds, and the fields under it. A
/// subscript ends it, since a projection is lent the whole collection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Place {
    pub(super) root: AstId,
    pub(super) storage: Storage,
    pub(super) fields: Vec<String>,
    /// The place is in an element of what the fields name.
    pub(super) element: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Storage {
    Variable,
    /// The one cell on the way holds the place, and stays the same one.
    Cell,
    /// [`Self::Cell`], but another may replace the cell, so two uses are of one
    /// place only at one moment.
    ReplaceableCell,
}

impl Place {
    fn variable(root: AstId) -> Self {
        Self {
            root,
            storage: Storage::Variable,
            fields: Vec::new(),
            element: false,
        }
    }

    /// The place `field` names in this one, or an element of it for `None`.
    fn at(mut self, field: Option<String>) -> Self {
        if !self.element {
            match field {
                Some(field) => self.fields.push(field),
                None => self.element = true,
            }
        }
        self
    }

    /// The place `part` names, where its root is lent this place.
    pub(super) fn holding(self, part: &Self) -> Self {
        let fields = part.fields.iter().cloned().map(Some);
        let steps = fields.chain(part.element.then_some(None));
        steps.fold(self, Self::at)
    }

    /// Whether one of the two is the other or holds it, two elements of one
    /// collection counted as one.
    pub(super) fn overlaps(&self, other: &Self) -> bool {
        self.root == other.root
            && self.storage == other.storage
            && self.fields.iter().zip(&other.fields).all(|(a, b)| a == b)
    }

    /// Whether the place is the same one at any later moment.
    pub(super) fn stays(&self) -> bool {
        self.storage != Storage::ReplaceableCell
    }

    /// Whether code that does not name the variable may reach the place.
    pub(super) fn is_reached_anywhere(&self, sem: &Semantics) -> bool {
        self.storage != Storage::Variable || self.is_in_global(sem)
    }

    /// What the cell holds that `expr` names at this place, or `None` where a
    /// subscript leaves open which cell that is.
    pub(super) fn in_cell(&self, sem: &Semantics, expr: &Expr) -> Option<Self> {
        if self.element {
            return None;
        }
        let replaceable = !is_immutable(sem, self.root)
            || sem.lends(source_place::innermost(expr)) == Some(RefKind::Mut);
        let storage = if replaceable {
            Storage::ReplaceableCell
        } else {
            Storage::Cell
        };
        Some(Self {
            storage,
            ..self.clone()
        })
    }

    pub(super) fn is_in_global(&self, sem: &Semantics) -> bool {
        let symbol = sem.symbol_at(self.root);
        symbol.is_some_and(|symbol| matches!(symbol.kind, SymbolKind::Global(_)))
    }
}

/// What an expression names.
pub(super) enum Named {
    Variable(Place),
    /// What a cell holds.
    Held {
        /// What names the cell.
        holder: Place,
        /// The place in the cell, where the source says which cell it is.
        held: Option<Place>,
    },
}

/// What `expr`, a variable or a part of one, names.
pub(super) fn named(sem: &Semantics, expr: &Expr) -> Option<Named> {
    let (base, field) = match expr.past_vouched() {
        Expr::Ident(ident) => {
            let root = sem.referenced_symbol(ident.name_id())?;
            return Some(Named::Variable(Place::variable(root)));
        }
        Expr::FieldAccess(access) => (&access.expr, Some(access.field.clone())),
        Expr::Index(index) => (&index.expr, tuple_field(sem, index)),
        _ => return None,
    };
    let in_cell = sem
        .expression_type(base.id())
        .is_some_and(|ty| sem.types.is_cell(sem.types.peel_refs(ty)));
    Some(match named(sem, base)? {
        Named::Variable(holder) if in_cell => Named::Held {
            held: holder.in_cell(sem, base).map(|held| held.at(field)),
            holder,
        },
        Named::Variable(place) => Named::Variable(place.at(field)),
        Named::Held { holder, held } => Named::Held {
            holder,
            held: held.filter(|_| !in_cell).map(|held| held.at(field)),
        },
    })
}

/// Whether nothing assigns the variable at `root` anew.
pub(super) fn is_immutable(sem: &Semantics, root: AstId) -> bool {
    match sem.symbol_at(root).map(|symbol| &symbol.kind) {
        Some(SymbolKind::Variable(variable)) => !variable.is_mut,
        Some(SymbolKind::Global(global)) => !global.is_mut,
        _ => false,
    }
}

/// The field `t[1]` names of a tuple, which is `t.1`.
fn tuple_field(sem: &Semantics, index: &IndexExpr) -> Option<String> {
    let Expr::Literal(LiteralExpr {
        value: Literal::Number(repr),
        ..
    }) = index.index.past_casts()
    else {
        return None;
    };
    let ty = sem.expression_type(index.expr.id())?;
    sem.types
        .is_tuple(sem.types.peel_refs(ty))
        .then(|| literal_subscript(repr))?
        .map(|n| n.to_string())
}
