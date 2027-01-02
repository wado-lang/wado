//! What a call certainly writes: the places its callee writes on every path that
//! returns, through the calls that one makes too.

use super::evaluation::{self, Access, Given, Rest, Run, arguments};
use super::moved;
use super::place::{Named, Place, Storage, named, names_one_cell};
use crate::ast::{AstId, ClosureExpr, Expr, Function, Param};
use crate::hashmap::{IndexMap, IndexSet};
use crate::semantics::Semantics;
use std::rc::Rc;

pub(super) struct CertainWrites<'a> {
    sem: &'a Semantics,
    /// By function, the places it writes, each in a `global` or in the cell a
    /// parameter leads to. A function still being read has none, so a recursive
    /// call adds nothing.
    of: IndexMap<AstId, Rc<IndexSet<Place>>>,
}

impl<'a> CertainWrites<'a> {
    pub(super) fn new(sem: &'a Semantics) -> Self {
        Self {
            sem,
            of: IndexMap::default(),
        }
    }

    /// The places the callee of `call` writes, as the caller names them. What it
    /// writes through a lend is not among them: lending by `&mut` is itself the
    /// write.
    pub(super) fn written(&mut self, call: &'a Expr) -> Vec<Place> {
        let Some(callee) = self.sem.callee_body_at(call) else {
            return Vec::new();
        };
        let args = arguments(self.sem, call);
        let places = self.of(callee);
        places
            .iter()
            .filter_map(|place| {
                let param = (callee.params.iter()).position(|param| param.id == place.root);
                match param {
                    Some(param) => in_cell_given(self.sem, args.get(param)?, place),
                    None => Some(place.clone()),
                }
            })
            .collect()
    }

    fn of(&mut self, function: &'a Function) -> Rc<IndexSet<Place>> {
        if let Some(places) = self.of.get(&function.id) {
            return Rc::clone(places);
        }
        self.of.insert(function.id, Rc::default());
        let Some(body) = &function.body else {
            return Rc::default();
        };
        let mut walk = Walk {
            params: &function.params,
            writes: self,
            reach: Reach::Certain,
            places: IndexSet::default(),
        };
        evaluation::block(&mut walk, body);
        let places = Rc::new(walk.places);
        self.of.insert(function.id, Rc::clone(&places));
        places
    }
}

/// `place`, in the cell a parameter given `arg` leads to, as the caller names it.
fn in_cell_given(sem: &Semantics, arg: &Given<'_>, place: &Place) -> Option<Place> {
    let given = moved(arg.expr).unwrap_or(arg.expr);
    match named(sem, given)? {
        Named::Variable(base) => names_one_cell(sem, given, &base).then(|| {
            Place {
                storage: Storage::Cell,
                ..base
            }
            .holding(place)
        }),
        // A cell inside a cell may have been replaced.
        Named::Held { .. } => None,
    }
}

/// Whether what the walk is at runs whenever the function returns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Certain,
    /// In what may not run.
    Branch,
    /// Past a point some path leaves the function at.
    Left,
}

struct Walk<'w, 'a> {
    params: &'a [Param],
    writes: &'w mut CertainWrites<'a>,
    reach: Reach,
    places: IndexSet<Place>,
}

impl Walk<'_, '_> {
    /// Record `place`, where a caller can name it: in the cell a parameter leads
    /// to, or in a `global`.
    fn write(&mut self, place: Place) {
        let from_param = self.params.iter().any(|param| param.id == place.root);
        let named_by_caller = if from_param {
            place.storage == Storage::Cell
        } else {
            place.is_in_global(self.writes.sem)
        };
        if named_by_caller {
            self.places.insert(place);
        }
    }
}

impl<'a> Run<'a> for Walk<'_, 'a> {
    fn sem(&self) -> &'a Semantics {
        self.writes.sem
    }

    fn place(&mut self, expr: &'a Expr, access: Access) {
        if access == Access::Read || self.reach != Reach::Certain {
            return;
        }
        match named(self.writes.sem, expr) {
            Some(
                Named::Variable(place)
                | Named::Held {
                    held: Some(place), ..
                },
            ) => self.write(place),
            Some(Named::Held { held: None, .. }) | None => {}
        }
    }

    fn call(&mut self, call: &'a Expr) {
        if self.reach != Reach::Certain {
            return;
        }
        for place in self.writes.written(call) {
            self.write(place);
        }
    }

    fn closure(&mut self, _closure: &'a ClosureExpr) {}

    /// A path that leaves from inside `rest` leaves out what follows.
    fn branch(&mut self, rest: Rest<'_, Self>) {
        let outer = self.reach;
        if outer == Reach::Certain {
            self.reach = Reach::Branch;
        }
        rest(self);
        if self.reach != Reach::Left {
            self.reach = outer;
        }
    }

    fn leave(&mut self) {
        self.reach = Reach::Left;
    }
}
