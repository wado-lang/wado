//! Derivation as impl generation: a declaration whose members all satisfy a
//! structural trait contributes `impl<Pi: Tr, …> Tr for D<P1..Pn>`.

use super::holds::{admits, at_defaults, at_self, holds};
use super::program::ParamBound;
use super::program::{
    Declaration, Env, ImplDef, ImplId, ImplOrigin, ParamDef, Program, SolverType, TraitDeclId,
    TypeDeclId, WrittenArgs,
};
use crate::hashmap::IndexSet;

/// Add to `program` the impls of `trait_` that `declarations` derive, in order:
/// each but those another impl reaches at every instance.
pub fn derive(program: &mut Program, trait_: TraitDeclId, declarations: &[Declaration]) {
    let has_impl = covered_heads(program, trait_);
    program.traits.entry(trait_).or_default().structural = true;
    let mut standing: Vec<(&Declaration, ImplId)> = Vec::new();
    program.declare(declarations);
    for decl in declarations {
        if has_impl.contains(&decl.id) || !sourced(program, trait_, decl) {
            continue;
        }
        let bounds = derived_bounds(trait_, decl, program);
        let id = program.push_impl(ImplDef {
            trait_: Some(trait_),
            trait_args: WrittenArgs::default(),
            target: SolverType::Decl(decl.id, decl_params(decl).into()),
            params: bounds.iter().cloned().map(ParamDef::bounded).collect(),
            origin: ImplOrigin::Derived,
        });
        standing.push((decl, id));
    }
    // Removing an impl or asking more of its parameters only fails more, so the
    // round order does not change the fixpoint.
    loop {
        let mut unsatisfied: IndexSet<ImplId> = IndexSet::default();
        let mut narrowed: Vec<(ImplId, ImplDef)> = Vec::new();
        for &(decl, id) in &standing {
            let def = &program.impls()[&id];
            match copyable_params(program, trait_, decl, &def.params) {
                None => {
                    unsatisfied.insert(id);
                }
                Some(copyable) if def.params.iter().map(|p| p.copyable).ne(copyable.clone()) => {
                    let mut def = def.clone();
                    for (param, copyable) in def.params.iter_mut().zip(copyable) {
                        param.copyable = copyable;
                    }
                    narrowed.push((id, def));
                }
                Some(_) => {}
            }
        }
        if unsatisfied.is_empty() && narrowed.is_empty() {
            break;
        }
        for (id, def) in narrowed {
            program.replace_impl(id, def);
        }
        program.remove_impls(&unsatisfied);
        standing.retain(|(_, id)| !unsatisfied.contains(id));
    }
}

/// Which of `params`, the parameters of the impl of `trait_` derived for
/// `decl`, must be copyable for every member to hold `trait_`: those already
/// so, and each whose members fail without it. `None` where a member fails
/// however copyable the parameters are.
fn copyable_params(
    program: &Program,
    trait_: TraitDeclId,
    decl: &Declaration,
    params: &[ParamDef],
) -> Option<Vec<bool>> {
    let members_hold = |copyable: &[bool]| {
        let bounds = params.iter().zip(copyable).map(|(param, &copyable)| {
            let marker = program.copyable.filter(|_| copyable);
            let marker = marker.map(ParamBound::bare);
            param.bounds.iter().cloned().chain(marker).collect()
        });
        let env = Env {
<<<<<<< HEAD
            param_bounds: bounds.collect(),
            param_assoc: Vec::new(),
||||||| 049adc9de
            param_bounds: bounds
                .iter()
                .map(|b| {
                    b.iter()
                        .copied()
                        .chain(program.copyable)
                        .map(ParamBound::bare)
                        .collect()
                })
                .collect(),
            param_assoc: Vec::new(),
=======
            param_bounds: bounds
                .iter()
                .map(|b| {
                    b.iter()
                        .copied()
                        .chain(program.copyable)
                        .map(ParamBound::bare)
                        .collect()
                })
                .collect(),
>>>>>>> origin/main
            param_fn_bounds: Vec::new(),
        };
        // A projected member is asked at each instance instead.
        decl.members
            .iter()
            .filter(|member| !member.projects_param(&program.projecting))
            .all(|member| holds(program, &env, member, trait_).settled().is_some())
    };
    let known: Vec<bool> = params.iter().map(|param| param.copyable).collect();
    if members_hold(&known) {
        return Some(known);
    }
    let all = vec![true; params.len()];
    if !members_hold(&all) {
        return None;
    }
    let needed = (0..params.len()).map(|index| {
        let mut without = all.clone();
        without[index] = false;
        known[index] || !members_hold(&without)
    });
    Some(needed.collect())
}

/// Add an impl of `trait_` at each of `derived`'s targets and bounds, where the
/// trait is derived together with another: each but those another impl of
/// `trait_` reaches at every instance, as [`derive`] leaves them.
pub fn derive_alongside(program: &mut Program, trait_: TraitDeclId, derived: Vec<ImplDef>) {
    let has_impl = covered_heads(program, trait_);
    for def in derived {
        if !matches!(&def.target, SolverType::Decl(head, _) if has_impl.contains(head)) {
            program.push_impl(ImplDef {
                trait_: Some(trait_),
                ..def
            });
        }
    }
}

/// The heads an impl of `trait_` already answers at every instance. An impl at
/// other arguments (`Add<String>`) leaves the defaults, where a derived impl
/// answers, to derive.
fn covered_heads(program: &Program, trait_: TraitDeclId) -> IndexSet<TypeDeclId> {
    program
        .impls_of(trait_)
        .filter_map(|(_, def)| covered_head(program, def))
        .collect()
}

/// The head `def` answers at every instance, at the trait's default
/// arguments; `None` where it answers fewer.
fn covered_head(program: &Program, def: &ImplDef) -> Option<TypeDeclId> {
    let SolverType::Decl(head, _) = def.target else {
        return None;
    };
    (def.covers_every_instance() && at_defaults(program, def)).then_some(head)
}

/// Whether a source of `trait_` holds of `decl` at its own parameters, which
/// the impl derived for it stands for. A trait with no sources needs none.
#[must_use]
pub fn sourced(program: &Program, trait_: TraitDeclId, decl: &Declaration) -> bool {
    let ty = SolverType::Decl(decl.id, decl_params(decl).into());
    program.sources.get(&trait_).is_none_or(|sources| {
        sources
            .iter()
            .any(|source| admits(program, &Env::default(), source, &ty))
    })
}

/// The declaration's own parameters, as its derived impl's target spells them.
fn decl_params(decl: &Declaration) -> Vec<SolverType> {
    (0..decl.params)
        .map(|index| {
            if decl.variadic && index + 1 == decl.params {
                SolverType::Pack(index)
            } else {
                SolverType::Param(index)
            }
        })
        .collect()
}

/// Each bound a written impl of `trait_` covering `head` ([`covered_head`])
/// puts on one of `head`'s arguments, by the argument's position: an instance
/// holds the trait only where its arguments meet them. A bound that writes the
/// trait's arguments is left out. `None` where no such impl is written.
#[must_use]
pub fn written_over(
    program: &Program,
    trait_: TraitDeclId,
    head: TypeDeclId,
) -> Option<Vec<(usize, TraitDeclId)>> {
    let def = program.impls_of(trait_).map(|(_, def)| def).find(|def| {
        def.origin == ImplOrigin::Written && covered_head(program, def) == Some(head)
    })?;
    let SolverType::Decl(_, args) = &def.target else {
        unreachable!("a covered head is a declaration's");
    };
    Some(
        args.iter()
            .enumerate()
            .filter_map(|(position, arg)| match arg {
                SolverType::Param(index) => Some((position, *index)),
                _ => None,
            })
            .flat_map(|(position, index)| {
                def.params[index as usize]
                    .bounds
                    .iter()
                    .filter(|b| b.args.is_empty())
                    .map(move |b| (position, b.trait_))
            })
            .collect(),
    )
}

/// State the comparison table (spec-traits.md §Derivation Policy): a written
/// `cmp` gives `==`, and a written `eq` gives no `Ord`. The `==` from `cmp` is
/// an impl at the target and with the bounds of the written `Ord`, which a
/// written `eq` or a marker reaching an instance takes the place of. A marker
/// of `Eq` at a written `Ord`'s target asks for that `==`, so it takes the
/// `Ord`'s bounds in place of the paired impl. What `Ord` a written `eq`
/// withholds is [`super::comparison_row`]'s to answer.
pub fn pair_comparisons(program: &mut Program, eq: TraitDeclId, ord: TraitDeclId) {
    program.comparisons = Some((eq, ord));
    let written_ords: Vec<ImplDef> = program
        .impls_of(ord)
        .map(|(_, def)| def)
        .filter(|def| at_self(program, def, ord, &[ImplOrigin::Written]))
        .cloned()
        .collect();
    for written_ord in written_ords {
        let paired = |origin| ImplDef {
            trait_: Some(eq),
            trait_args: WrittenArgs::default(),
            origin,
            ..written_ord.clone()
        };
        let markers: Vec<ImplId> = program
            .impls_of(eq)
            .filter(|(_, def)| def.origin == ImplOrigin::Marker && def.target == written_ord.target)
            .map(|(marker, _)| marker)
            .collect();
        if markers.is_empty() {
            program.push_impl(paired(ImplOrigin::Paired));
        }
        for marker in markers {
            program.replace_impl(marker, paired(ImplOrigin::Marker));
        }
    }
}

/// The bound each parameter of the derived impl carries: `trait_` where a
/// member mentions it, none otherwise. A reference copies whatever it points
/// to, so for `Copyable` a mention behind one does not count. A projected
/// member is asked at each instance, so its mentions bound nothing.
fn derived_bounds(
    trait_: TraitDeclId,
    decl: &Declaration,
    program: &Program,
) -> Vec<Vec<TraitDeclId>> {
    let copyable = program.copyable == Some(trait_);
    (0..decl.params)
        .map(|index| {
            let mut unprojected = decl
                .members
                .iter()
                .filter(|m| !m.projects_param(&program.projecting));
            let mentioned = unprojected.any(|m| {
                if copyable {
                    m.owns_param(index)
                } else {
                    m.mentions_param(index)
                }
            });
            if mentioned { vec![trait_] } else { Vec::new() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::holds::owed;
    use super::super::program::{
<<<<<<< HEAD
        ArgDefault, AssocId, Fact, FnBound, ParamDef, Pin, RefRule, Source, TypeDef,
||||||| 049adc9de
        ArgDefault, AssocId, Fact, FnBound, ParamDef, Pin, Source, TypeDef,
=======
        ArgDefault, Asked, AssocId, Fact, FnBound, ParamDef, Source, TypeDef,
>>>>>>> origin/main
    };
    use super::super::testing::{Builder, bounded, concrete, decl, holds, ref_to};
    use super::*;

    const EQ: TraitDeclId = TraitDeclId(0);
    const POINT: TypeDeclId = TypeDeclId(0);
    const WRAPPER: TypeDeclId = TypeDeclId(1);
    const LIST: TypeDeclId = TypeDeclId(2);
    const I32: TypeDeclId = TypeDeclId(3);
    const OPAQUE: TypeDeclId = TypeDeclId(4);
    const NODE: TypeDeclId = TypeDeclId(5);
    const OPTION: TypeDeclId = TypeDeclId(6);

    /// An impl of `EQ` for `target` over `params`.
    fn covering(target: SolverType, params: Vec<ParamDef>) -> bool {
        ImplDef {
            params,
            ..concrete(EQ, target)
        }
        .covers_every_instance()
    }

    #[test]
    fn a_target_of_distinct_binders_covers_every_instance() {
        let target = SolverType::Decl(
            WRAPPER,
            vec![SolverType::Param(0), SolverType::Param(1)].into(),
        );
        assert!(covering(target, vec![ParamDef::default(); 2]));
    }

    #[test]
    fn a_target_writing_no_argument_covers_its_head() {
        assert!(covering(decl(I32), vec![]));
    }

    #[test]
    fn a_pack_binder_covers_every_arity() {
        let target = SolverType::Decl(
            WRAPPER,
            vec![SolverType::Param(0), SolverType::Pack(1)].into(),
        );
        assert!(covering(target, vec![ParamDef::default(); 2]));
    }

    /// `impl<T> Tr for Pair<T, T>` reaches only the instances whose two
    /// arguments agree.
    #[test]
    fn a_binder_written_twice_reaches_some_instances() {
        let target = SolverType::Decl(
            WRAPPER,
            vec![SolverType::Param(0), SolverType::Param(0)].into(),
        );
        assert!(!covering(target, vec![ParamDef::default()]));
    }

    #[test]
    fn a_concrete_argument_reaches_some_instances() {
        let target = SolverType::Decl(WRAPPER, vec![SolverType::Param(0), decl(I32)].into());
        assert!(!covering(target, vec![ParamDef::default()]));
    }

    /// `impl<T> Display for &Wrapper<T>` writes distinct binders for `Wrapper`,
    /// but its head is `&`, of which it reaches one kind of referent.
    #[test]
    fn a_reference_target_reaches_some_instances() {
        let target = ref_to(SolverType::Decl(WRAPPER, vec![SolverType::Param(0)].into()));
        assert!(!covering(target, vec![ParamDef::default()]));
    }

    /// `impl<F: fn(i32) -> i32> Eq for Wrapper<F>` reaches only the function
    /// instances.
    #[test]
    fn a_closure_bound_binder_reaches_some_instances() {
        let bounded = ParamDef {
            fn_bound: Some(FnBound {
                shape: decl(OPAQUE),
                admits: vec![OPAQUE],
            }),
            ..ParamDef::default()
        };
        let target = SolverType::Decl(WRAPPER, vec![SolverType::Param(0)].into());
        assert!(!covering(target, vec![bounded]));
    }

    fn declaration(id: TypeDeclId, params: u32, members: Vec<SolverType>) -> Declaration {
        Declaration {
            id,
            params,
            variadic: false,
            members,
        }
    }

    /// A program where `i32: Eq` and the prelude's `impl<T: Eq> Eq for List<T>`
    /// and `impl<T: Eq> Eq for Option<T>` exist.
    fn prelude() -> Program {
        let of = |head| SolverType::Decl(head, vec![SolverType::Param(0)].into());
        Builder::default()
            .concrete(EQ, decl(I32))
            .bounded(EQ, of(LIST), vec![EQ])
            .bounded(EQ, of(OPTION), vec![EQ])
            .build()
    }

    fn marker(p: &mut Program) {
        p.push_impl(ImplDef {
            origin: ImplOrigin::Marker,
            ..concrete(EQ, decl(POINT))
        });
    }

    /// The impls `derive` added to `prelude()`, in order.
    fn derived(program: Program, declarations: &[Declaration]) -> Vec<ImplDef> {
        let mut p = program;
        derive(&mut p, EQ, declarations);
        p.impls()
            .values()
            .filter(|def| def.origin == ImplOrigin::Derived)
            .cloned()
            .collect()
    }

    fn targets(impls: &[ImplDef]) -> Vec<SolverType> {
        impls.iter().map(|i| i.target.clone()).collect()
    }

    #[test]
    fn a_struct_of_eq_members_derives() {
        let d = derived(prelude(), &[declaration(POINT, 0, vec![decl(I32)])]);
        assert_eq!(targets(&d), vec![decl(POINT)]);
    }

    #[test]
    fn a_struct_with_a_member_that_is_not_eq_does_not_derive() {
        let d = derived(prelude(), &[declaration(POINT, 0, vec![decl(OPAQUE)])]);
        assert_eq!(d, vec![]);
    }

    /// A derived impl stands for its source, so only a declaration whose fact
    /// meets the source's pins derives: `KIND<Types = [..F], Inputs = [..F]>`
    /// refuses one binding `Inputs` to `!`, and one with no fact at all.
    #[test]
    fn only_a_declaration_a_source_holds_of_derives() {
        const KIND: TraitDeclId = TraitDeclId(1);
        const NEVER: TypeDeclId = TypeDeclId(7);
        let [types, inputs] = [AssocId(0), AssocId(1)];
        let fact = |input: SolverType| Fact {
            assoc: vec![
                (types, SolverType::Tuple(vec![decl(I32)].into())),
                (inputs, input),
            ],
        };
        let pinned = || Asked::Pin(SolverType::Tuple(vec![SolverType::Pack(1)].into()));
        let mut p = Builder::default()
            .concrete(EQ, decl(I32))
            .fact(POINT, KIND, fact(SolverType::Tuple(vec![decl(I32)].into())))
            .fact(OPAQUE, KIND, fact(decl(NEVER)))
            .build();
        p.sources.insert(
            EQ,
            vec![Source {
                bounds: vec![
                    ParamBound::bare(KIND)
                        .asking(types, pinned())
                        .asking(inputs, pinned()),
                ],
                params: 2,
            }],
        );
        let d = derived(
            p,
            &[
                declaration(POINT, 0, vec![decl(I32)]),
                declaration(OPAQUE, 0, vec![decl(I32)]),
                declaration(WRAPPER, 0, vec![decl(I32)]),
            ],
        );
        assert_eq!(targets(&d), vec![decl(POINT)]);
    }

    /// `variant Any<G: Holds> { F(G::T) }` derives with no bound on `G`, its
    /// member asked at each instance: `Any<Dev>` is `Eq` where `Dev` binds `T`
    /// to `List<i32>`, and `Any<Opaque>` is not where `Opaque` binds it to
    /// itself. `struct Node<G> { any: Any<G> }` reaches the projection through
    /// `Any`, so it is asked the same way.
    #[test]
    fn a_member_projected_off_a_parameter_is_asked_at_each_instance() {
        const HOLDS: TraitDeclId = TraitDeclId(2);
        const T: AssocId = AssocId(0);
        const DEV: TypeDeclId = TypeDeclId(8);
        let projected = SolverType::Projection {
            base: Box::new(SolverType::Param(0)),
            trait_: HOLDS,
            trait_args: Some(WrittenArgs::default()),
            assoc: T,
            args: vec![].into(),
        };
        let mut p = prelude();
        let dev = p.push_impl(concrete(HOLDS, decl(DEV)));
        let opaque = p.push_impl(concrete(HOLDS, decl(OPAQUE)));
        p.assoc_bindings.insert(
            dev,
            vec![(T, SolverType::Decl(LIST, vec![decl(I32)].into()))],
        );
        p.assoc_bindings.insert(opaque, vec![(T, decl(OPAQUE))]);
        let declarations = [
            declaration(WRAPPER, 1, vec![projected]),
            declaration(NODE, 1, vec![wrapper_of(SolverType::Param(0))]),
        ];
        let d = derived(p.clone(), &declarations);
        assert!(d.iter().all(|def| def.params == vec![ParamDef::default()]));
        derive(&mut p, EQ, &declarations);
        let at = |head, arg| {
            let ty = SolverType::Decl(head, vec![decl(arg)].into());
            holds(&p, &Env::default(), &ty, EQ).is_some()
        };
        assert!(at(WRAPPER, DEV) && at(NODE, DEV));
        assert!(!at(WRAPPER, OPAQUE) && !at(NODE, OPAQUE));
    }

    /// `struct Wrapper<A, B> { a: &A, b: B }`, where `impl<T: Eq> Eq for &T`
    /// admits no affine `T`: the derived impl admits none for `A`, and one for
    /// `B`. `struct Node<C> { inner: Wrapper<C, i32> }` reaches the condition
    /// through `Wrapper`.
    #[test]
    fn a_member_asking_a_copyable_parameter_asks_it_of_the_instance() {
        const COPYABLE: TraitDeclId = TraitDeclId(1);
        let mut p = Builder::default()
            .concrete(EQ, decl(I32))
            .concrete(COPYABLE, decl(I32))
            .concrete(EQ, decl(OPAQUE))
            .impl_(ImplDef {
                params: vec![ParamDef {
                    copyable: true,
                    ..ParamDef::bounded(vec![EQ])
                }],
                ..concrete(EQ, ref_to(SolverType::Param(0)))
            })
            .build();
        p.copyable = Some(COPYABLE);
        p.traits.entry(EQ).or_default().on_ref = RefRule::Never;
        let of = |a, b| SolverType::Decl(WRAPPER, vec![a, b]);
        let declarations = [
            declaration(NODE, 1, vec![of(SolverType::Param(0), decl(I32))]),
            declaration(
                WRAPPER,
                2,
                vec![ref_to(SolverType::Param(0)), SolverType::Param(1)],
            ),
        ];
        derive(&mut p, EQ, &declarations);
        let at = |ty: &SolverType| holds(&p, &Env::default(), ty, EQ).is_some();
        assert!(at(&of(decl(I32), decl(OPAQUE))));
        assert!(!at(&of(decl(OPAQUE), decl(I32))));
        assert!(at(&SolverType::Decl(NODE, vec![decl(I32)])));
        assert!(!at(&SolverType::Decl(NODE, vec![decl(OPAQUE)])));
    }

    /// A plain `enum` or `flags` has no members and derives unconditionally.
    #[test]
    fn a_declaration_with_no_members_derives() {
        let d = derived(prelude(), &[declaration(POINT, 0, vec![])]);
        assert_eq!(targets(&d), vec![decl(POINT)]);
    }

    /// `struct Wrapper { inner: List<Point> }`: the member reaches the
    /// prelude's blanket, whose bound `Point: Eq` is answered by `Point`'s own
    /// tentative impl. Derivation and impl search meet inside one query.
    #[test]
    fn a_member_that_routes_through_a_blanket_derives() {
        let d = derived(
            prelude(),
            &[
                declaration(POINT, 0, vec![decl(I32)]),
                declaration(
                    WRAPPER,
                    0,
                    vec![SolverType::Decl(LIST, vec![decl(POINT)].into())],
                ),
            ],
        );
        assert_eq!(targets(&d), vec![decl(POINT), decl(WRAPPER)]);
    }

    /// The refutation propagates: `Wrapper` loses its impl once `Point` does.
    #[test]
    fn a_member_that_stops_deriving_takes_its_container_with_it() {
        let d = derived(
            prelude(),
            &[
                declaration(
                    WRAPPER,
                    0,
                    vec![SolverType::Decl(LIST, vec![decl(POINT)].into())],
                ),
                declaration(POINT, 0, vec![decl(OPAQUE)]),
            ],
        );
        assert_eq!(d, vec![]);
    }

    /// `struct Wrapper<T> { inner: List<T> }` derives
    /// `impl<T: Eq> Eq for Wrapper<T>`: the bound on `T` is what answers the
    /// blanket's own bound.
    #[test]
    fn a_generic_struct_derives_bounded_on_the_parameters_its_members_mention() {
        let d = derived(
            prelude(),
            &[declaration(
                WRAPPER,
                1,
                vec![SolverType::Decl(LIST, vec![SolverType::Param(0)].into())],
            )],
        );
        assert_eq!(
            d,
            vec![ImplDef {
                trait_: Some(EQ),
                trait_args: WrittenArgs::default(),
                target: SolverType::Decl(WRAPPER, vec![SolverType::Param(0)].into()),
                params: vec![ParamDef::bounded(vec![EQ])],
                origin: ImplOrigin::Derived,
            }]
        );
    }

    /// A parameter no member mentions carries no bound: `struct H<T> { n: i32 }`
    /// is `Eq` whatever `T` is.
    #[test]
    fn a_parameter_no_member_mentions_is_unbounded() {
        let d = derived(prelude(), &[declaration(WRAPPER, 1, vec![decl(I32)])]);
        assert_eq!(d[0].params, vec![ParamDef::default()]);
    }

    /// An anonymous struct's head takes its field types as one tuple, and
    /// derives `impl<..F: Eq> Eq for Anon<..F>`: a shape answers by its fields.
    #[test]
    fn a_variadic_shape_derives_over_each_element_of_its_pack() {
        let shape = Declaration {
            variadic: true,
            ..declaration(WRAPPER, 1, vec![SolverType::Pack(0)])
        };
        let mut p = prelude();
        derive(&mut p, EQ, &[shape]);
        let of = |elems| SolverType::Decl(WRAPPER, vec![SolverType::Tuple(elems)].into());
        let at = |ty: &SolverType| holds(&p, &Env::default(), ty, EQ).is_some();
        assert!(at(&of(vec![decl(I32), decl(I32)].into())));
        assert!(at(&of(vec![].into())));
        assert!(!at(&of(vec![decl(I32), decl(OPAQUE)].into())));
    }

    /// The types whose bodies `ty: Eq` owes, after `derive` over `declarations`.
    fn owed_at(declarations: &[Declaration], ty: &SolverType) -> Vec<SolverType> {
        let mut p = prelude();
        derive(&mut p, EQ, declarations);
        let held = holds(&p, &Env::default(), ty, EQ).expect("the bound holds");
        let mut types: Vec<SolverType> = owed(&p, &Env::default(), held.requests)
            .into_iter()
            .map(|request| request.ty)
            .collect();
        types.sort();
        types
    }

    /// `Wrapper<Point>`'s body compares a `List<Point>`, whose written body
    /// compares each `Point`: the bound owes `Point`'s body though it asked
    /// only of `Wrapper`, and the written `List` owes none.
    #[test]
    fn a_derived_body_owes_its_members_bodies_through_a_written_impl() {
        let declarations = [
            declaration(POINT, 0, vec![decl(I32)]),
            declaration(
                WRAPPER,
                1,
                vec![SolverType::Decl(LIST, vec![SolverType::Param(0)].into())],
            ),
        ];
        let wrapper = SolverType::Decl(WRAPPER, vec![decl(POINT)].into());
        assert_eq!(
            owed_at(&declarations, &wrapper),
            vec![decl(POINT), wrapper.clone()]
        );
    }

    /// `Node` owes its own body once, however often its members reach it.
    #[test]
    fn a_recursive_type_owes_its_body_once() {
        let node = [declaration(
            NODE,
            0,
            vec![SolverType::Decl(OPTION, vec![decl(NODE)].into())],
        )];
        assert_eq!(owed_at(&node, &decl(NODE)), vec![decl(NODE)]);
    }

    /// A shape's members are its pack's elements, each owing its own body.
    #[test]
    fn a_variadic_shape_owes_each_elements_body() {
        let declarations = [
            declaration(POINT, 0, vec![decl(I32)]),
            Declaration {
                variadic: true,
                ..declaration(WRAPPER, 1, vec![SolverType::Pack(0)])
            },
        ];
        let shape = SolverType::Decl(
            WRAPPER,
            vec![SolverType::Tuple(vec![decl(POINT), decl(I32)].into())].into(),
        );
        assert_eq!(
            owed_at(&declarations, &shape),
            vec![decl(POINT), shape.clone()]
        );
    }

    /// `struct Node { next: Option<Node> }` reaches itself through a member.
    /// Assuming first is what lets it derive; refuting first would not.
    #[test]
    fn a_recursive_type_derives() {
        let d = derived(
            prelude(),
            &[declaration(
                NODE,
                0,
                vec![SolverType::Decl(OPTION, vec![decl(NODE)].into())],
            )],
        );
        assert_eq!(targets(&d), vec![decl(NODE)]);
    }

    /// Two declarations reaching each other derive together, and fall together
    /// when one of them carries a member that is not `Eq`.
    #[test]
    fn mutually_recursive_types_derive_or_fall_together() {
        let a_of = |members: Vec<SolverType>| declaration(POINT, 0, members);
        let b_of = |members: Vec<SolverType>| declaration(NODE, 0, members);
        let both = derived(
            prelude(),
            &[
                a_of(vec![SolverType::Decl(OPTION, vec![decl(NODE)].into())]),
                b_of(vec![SolverType::Decl(OPTION, vec![decl(POINT)].into())]),
            ],
        );
        assert_eq!(targets(&both), vec![decl(POINT), decl(NODE)]);

        let neither = derived(
            prelude(),
            &[
                a_of(vec![SolverType::Decl(OPTION, vec![decl(NODE)].into())]),
                b_of(vec![
                    SolverType::Decl(OPTION, vec![decl(POINT)].into()),
                    decl(OPAQUE),
                ]),
            ],
        );
        assert_eq!(neither, vec![]);
    }

    /// A written impl is the program's word on the pair; nothing is derived
    /// beside it, even where the members would allow it.
    #[test]
    fn a_written_impl_blocks_derivation() {
        let mut p = prelude();
        p.push_impl(concrete(EQ, decl(POINT)));
        let d = derived(p, &[declaration(POINT, 0, vec![decl(I32)])]);
        assert_eq!(d, vec![]);
    }

    /// A trait derived alongside another yields to a written impl the same
    /// way: `Point` writes its own, so only `Wrapper` takes one beside `Eq`.
    #[test]
    fn a_written_impl_blocks_derivation_alongside() {
        let mut p = prelude();
        p.push_impl(concrete(ORD, decl(POINT)));
        let derived = vec![concrete(EQ, decl(POINT)), concrete(EQ, decl(WRAPPER))];
        derive_alongside(&mut p, ORD, derived);
        let targets: Vec<SolverType> = p.impls_of(ORD).map(|(_, def)| def.target.clone()).collect();
        assert_eq!(targets, vec![decl(POINT), decl(WRAPPER)]);
    }

    /// `impl Eq for Wrapper<i32>` covers one instance: the rest still derive,
    /// and the derived impl yields where the written one reaches.
    #[test]
    fn a_written_impl_at_some_instances_leaves_the_rest_derived() {
        let wrapper_of = |arg| SolverType::Decl(WRAPPER, vec![arg].into());
        let mut p = prelude();
        p.push_impl(concrete(EQ, wrapper_of(decl(I32))));
        derive(
            &mut p,
            EQ,
            &[declaration(WRAPPER, 1, vec![SolverType::Param(0)])],
        );
        let asked = |ty| holds(&p, &Env::default(), &ty, EQ).map(|h| h.requests.len());
        assert_eq!(asked(wrapper_of(decl(I32))), Some(0));
        assert_eq!(
            asked(wrapper_of(SolverType::Decl(LIST, vec![decl(I32)].into()))),
            Some(1)
        );
    }

    /// A marker demands the derivation and answers for it, so nothing is
    /// derived beside it either.
    #[test]
    fn a_marker_blocks_derivation() {
        let mut p = prelude();
        marker(&mut p);
        let d = derived(p, &[declaration(POINT, 0, vec![decl(I32)])]);
        assert_eq!(d, vec![]);
    }

    /// For a derivable trait taking `Rhs = Self`, `impl Tr<i32> for Point`
    /// answers another argument than a derived impl would, so `Point` still
    /// derives `Tr<Self>`.
    #[test]
    fn an_impl_at_another_argument_leaves_the_defaults_to_derive() {
        let mut p = prelude();
        p.traits.entry(EQ).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        p.push_impl(ImplDef {
            trait_args: vec![decl(I32)].into(),
            ..concrete(EQ, decl(POINT))
        });
        let d = derived(p, &[declaration(POINT, 0, vec![decl(I32)])]);
        assert_eq!(targets(&d), vec![decl(POINT)]);
    }

    /// `impl<R> Tr<R> for Point` answers `Tr<Point>` too, so nothing is
    /// derived beside it.
    #[test]
    fn an_impl_leaving_the_argument_open_blocks_derivation() {
        let mut p = prelude();
        p.traits.entry(EQ).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        p.push_impl(ImplDef {
            trait_args: vec![SolverType::Param(0)].into(),
            params: vec![ParamDef::default()],
            ..concrete(EQ, decl(POINT))
        });
        let d = derived(p, &[declaration(POINT, 0, vec![decl(I32)])]);
        assert_eq!(d, vec![]);
    }

    const ORD: TraitDeclId = TraitDeclId(1);

    fn wrapper_of(arg: SolverType) -> SolverType {
        SolverType::Decl(WRAPPER, vec![arg].into())
    }

    /// `impl<T: Ord> Ord for Wrapper<T>` gives `impl<T: Ord> Eq for Wrapper<T>`,
    /// whatever `Wrapper`'s members are.
    #[test]
    fn a_written_ord_pairs_an_eq_at_its_target_and_bounds() {
        let mut p = prelude();
        let wrapper = wrapper_of(SolverType::Param(0));
        p.push_impl(bounded(ORD, wrapper.clone(), vec![ORD]));
        pair_comparisons(&mut p, EQ, ORD);
        let paired: Vec<&ImplDef> = p
            .impls()
            .values()
            .filter(|def| def.origin == ImplOrigin::Paired)
            .collect();
        assert_eq!(
            paired,
            vec![&ImplDef {
                origin: ImplOrigin::Paired,
                ..bounded(EQ, wrapper, vec![ORD])
            }]
        );
    }

    /// `impl<T: Ord> Ord for Node<T, i32>` decides `==` at the instances it
    /// reaches, in place of the members: `Node<Opaque, i32>` has no `==`, as
    /// `Opaque` writes `eq` and no `cmp`, though the members would give one.
    /// Every other instance compares its members.
    #[test]
    fn a_written_ord_at_some_instances_decides_eq_at_those() {
        let node_of = |a, b| SolverType::Decl(NODE, vec![a, b].into());
        let mut p = prelude();
        p.push_impl(concrete(EQ, decl(OPAQUE)));
        p.push_impl(bounded(
            ORD,
            node_of(SolverType::Param(0), decl(I32)),
            vec![ORD],
        ));
        p.push_impl(concrete(ORD, decl(I32)));
        pair_comparisons(&mut p, EQ, ORD);
        derive(
            &mut p,
            EQ,
            &[declaration(NODE, 2, vec![SolverType::Param(0)])],
        );
        let has_eq = |ty| holds(&p, &Env::default(), &ty, EQ).is_some();
        assert!(has_eq(node_of(decl(I32), decl(I32))));
        assert!(!has_eq(node_of(decl(OPAQUE), decl(I32))));
        assert!(has_eq(node_of(decl(OPAQUE), decl(OPTION))));
    }

    /// `impl Eq for Wrapper<i32>` withholds `Ord` there and nowhere else, and
    /// a newtype over `Wrapper<i32>` inherits the withholding unless it writes
    /// `cmp` itself.
    #[test]
    fn a_written_eq_withholds_ord_where_it_reaches() {
        const ALIAS: TypeDeclId = TypeDeclId(7);
        const ORDERED: TypeDeclId = TypeDeclId(8);
        let mut p = Builder::default()
            .concrete(EQ, decl(I32))
            .concrete(ORD, decl(I32))
            .build();
        for head in [ALIAS, ORDERED] {
            p.types.insert(
                head,
                TypeDef {
                    newtype_base: Some(wrapper_of(decl(I32))),
                },
            );
        }
        p.push_impl(concrete(EQ, wrapper_of(decl(I32))));
        p.push_impl(concrete(ORD, decl(ORDERED)));
        pair_comparisons(&mut p, EQ, ORD);
        derive(
            &mut p,
            ORD,
            &[declaration(WRAPPER, 1, vec![SolverType::Param(0)])],
        );
        let ordered = |ty| holds(&p, &Env::default(), &ty, ORD).is_some();
        assert!(!ordered(wrapper_of(decl(I32))));
        assert!(!ordered(decl(ALIAS)));
        assert!(ordered(decl(ORDERED)));
        assert!(ordered(wrapper_of(decl(ORDERED))));
    }

    /// `impl<T> Eq for Wrapper<T>;` beside `impl<T: Ord> Ord for Wrapper<T>`
    /// asks for the `==` that `cmp` gives, so it holds where the `Ord` does.
    #[test]
    fn a_marker_beside_a_written_ord_takes_its_bounds() {
        let mut p = prelude();
        p.push_impl(bounded(ORD, wrapper_of(SolverType::Param(0)), vec![ORD]));
        let marker = p.push_impl(ImplDef {
            origin: ImplOrigin::Marker,
            ..bounded(EQ, wrapper_of(SolverType::Param(0)), vec![])
        });
        pair_comparisons(&mut p, EQ, ORD);
        assert!(
            p.impls()
                .values()
                .all(|def| def.origin != ImplOrigin::Paired)
        );
        assert_eq!(
            p.impls()[&marker],
            ImplDef {
                origin: ImplOrigin::Marker,
                ..bounded(EQ, wrapper_of(SolverType::Param(0)), vec![ORD])
            }
        );
        assert_eq!(
            holds(&p, &Env::default(), &wrapper_of(decl(OPAQUE)), EQ),
            None
        );
    }

    /// The `==` a marker beside a written `cmp` asks for calls that `cmp`, so
    /// it owes no member's body.
    #[test]
    fn the_eq_from_cmp_owes_no_members() {
        let mut p = prelude();
        p.push_impl(bounded(ORD, wrapper_of(SolverType::Param(0)), vec![ORD]));
        p.push_impl(ImplDef {
            origin: ImplOrigin::Marker,
            ..bounded(EQ, wrapper_of(SolverType::Param(0)), vec![])
        });
        p.push_impl(concrete(ORD, decl(I32)));
        pair_comparisons(&mut p, EQ, ORD);
        derive(
            &mut p,
            EQ,
            &[declaration(WRAPPER, 1, vec![SolverType::Param(0)])],
        );
        let held = holds(&p, &Env::default(), &wrapper_of(decl(I32)), EQ)
            .expect("the written `Ord` holds at `i32`");
        assert!(held.requests.iter().all(|r| !r.structural));
    }

    /// A member that reaches a declaration through the marker's impl derives:
    /// the marker answers the bound the same as a written impl would.
    #[test]
    fn a_marker_answers_for_a_container_that_mentions_it() {
        let mut p = prelude();
        marker(&mut p);
        let d = derived(
            p,
            &[
                declaration(POINT, 0, vec![decl(I32)]),
                declaration(WRAPPER, 0, vec![decl(POINT)]),
            ],
        );
        assert_eq!(targets(&d), vec![decl(WRAPPER)]);
    }
}
