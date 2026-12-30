//! `#[cm(..., linearity = "unrestricted")]` and `resource extends`.
//! See `docs/wep-2026-04-28-resource-inheritance.md`.

use crate::common::{
    check_diagnostics as diagnostics, diagnostic_messages, in_memory_host, runtime,
};
use wado_compiler::semantics::semantics;
use wado_compiler::{Diagnostic, check_affine_moves_semantic};

/// The move errors in `source`, which must compile otherwise: a source rejected
/// before the move check runs says nothing about what the move check decides.
fn move_errors(source: &str) -> Vec<String> {
    let host = in_memory_host(&[]);
    let sem = runtime().block_on(semantics(source, &host, Some("entry.wado")));
    let rejected = diagnostic_messages(&host);
    assert!(
        rejected.is_empty(),
        "the source must reach the move check, got {rejected:?}"
    );
    check_affine_moves_semantic(&sem)
        .into_iter()
        .map(|e| Diagnostic::from(e).message)
        .collect()
}

const USE_TWICE: &str = r#"
fn consume(h: Handle) {}

fn use_twice(h: Handle) {
    consume(h);
    consume(h);
}

export fn run() {}
"#;

#[test]
fn a_plain_resource_is_move_only() {
    let source = format!("resource Handle {{}}\n{USE_TWICE}");
    let errors = move_errors(&source);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("affine value `h` used after it was moved")),
        "expected a use-after-move error, got {errors:?}"
    );
}

#[test]
fn an_unrestricted_resource_is_copyable() {
    let source = format!(
        "#[cm(\"test:dom/handle\", linearity=\"unrestricted\", repr=\"externref\")]\nresource Handle {{}}\n{USE_TWICE}"
    );
    let errors = move_errors(&source);
    assert!(
        errors.is_empty(),
        "an unrestricted resource is copyable, got {errors:?}"
    );
}

#[test]
fn an_affine_resource_stays_move_only() {
    let source = format!(
        "#[cm(\"wasi:demo/handle\", linearity=\"affine\")]\nresource Handle {{}}\n{USE_TWICE}"
    );
    let errors = move_errors(&source);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("affine value `h` used after it was moved")),
        "an affine handle keeps the move-only discipline, got {errors:?}"
    );
}

/// `Stream<u8>` is the generic-resource arm's affine side. For the side a
/// program cannot reach, see "Known gap: a generic resource a user module
/// declares" in `docs/wep-2026-05-21-resource-ownership.md`.
#[test]
fn a_generic_resource_stays_move_only() {
    let source = "fn consume(s: Stream<u8>) {}\n\
         fn use_twice(s: Stream<u8>) { consume(s); consume(s); }\n\
         export fn run() {}\n";
    let errors = move_errors(source);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("affine value `s` used after it was moved")),
        "a generic resource declaring no linearity is affine, got {errors:?}"
    );
}

const UNRESTRICTED: &str =
    "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]";

#[test]
fn extends_links_two_unrestricted_resources() {
    let source = format!(
        "{UNRESTRICTED}\nresource EventTarget {{}}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {{}}\n\
         export fn run() {{}}\n"
    );
    assert!(
        diagnostics(&source).is_empty(),
        "a well-formed chain reports nothing, got {:?}",
        diagnostics(&source)
    );
}

#[test]
fn extends_requires_an_extern_handle_on_both_sides() {
    let source = "resource EventTarget {}
         resource Node extends EventTarget {}
         export fn run() {}
";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("repr = \"externref\"")),
        "expected a representation-mismatch error, got {d:?}"
    );
}

#[test]
fn extends_parent_must_be_a_resource() {
    let source = "struct EventTarget {}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("is not a resource")),
        "expected a parent-kind error, got {d:?}"
    );
}

#[test]
fn extends_rejects_a_cycle() {
    let source = "#[cm(\"test:dom/a\", linearity = \"unrestricted\", repr = \"externref\")]
         resource A extends B {}
         #[cm(\"test:dom/b\", linearity = \"unrestricted\", repr = \"externref\")]
         resource B extends A {}
         export fn run() {}
";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.to_lowercase().contains("cycle")),
        "expected a cycle error, got {d:?}"
    );
}

#[test]
fn extends_rejects_a_generic_parent_written_with_arguments() {
    let source = "#[cm(\"test:dom/base\", linearity = \"unrestricted\", repr = \"externref\")]
         resource Base<T> {}
         #[cm(\"test:dom/leaf\", linearity = \"unrestricted\", repr = \"externref\")]
         resource Leaf extends Base<i32> {}
         export fn run() {}
";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("generic")),
        "a generic parent must be reported, got {d:?}"
    );
}

/// Two unrestricted resources in a chain, plus whatever the case needs.
fn chain(rest: &str) -> String {
    chain_with_method("", rest)
}

#[test]
fn a_child_passes_where_the_parent_is_expected() {
    let source = chain(
        "fn takes(t: EventTarget) -> EventTarget { return t; }\n\
         fn give(n: Node) -> EventTarget { return takes(n); }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "upcast is implicit, got {d:?}");
}

#[test]
fn a_parent_does_not_pass_where_the_child_is_expected() {
    let source = chain(
        "fn takes(n: Node) -> Node { return n; }\n\
         fn give(t: EventTarget) -> Node { return takes(t); }",
    );
    let d = diagnostics(&source);
    assert!(!d.is_empty(), "downcast is never implicit");
}

#[test]
fn a_place_lent_to_read_is_covariant() {
    let source = chain(
        "fn takes(t: &EventTarget) -> i32 { return 1; }\n\
         fn give(n: &Node) -> i32 { return takes(&n); }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "&Child is usable as &Parent, got {d:?}");
}

#[test]
fn a_place_lent_to_write_is_invariant() {
    let source = chain(
        "fn takes(t: &mut EventTarget) -> i32 { return 1; }\n\
         fn give(n: &mut Node) -> i32 { return takes(&mut n); }",
    );
    let d = diagnostics(&source);
    assert!(
        d.iter().any(|e| e.contains("type mismatch")),
        "&mut is invariant, got {d:?}"
    );
}

#[test]
fn a_container_is_invariant() {
    let source = chain(
        "fn takes(t: List<EventTarget>) -> i32 { return t.len(); }\n\
         fn give(n: List<Node>) -> i32 { return takes(n); }",
    );
    let d = diagnostics(&source);
    assert!(!d.is_empty(), "List<Child> is not List<Parent>");
}

#[test]
fn unrelated_resources_are_incomparable() {
    let source = chain(
        "#[cm(\"test:dom/other\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Other {}\n\
         fn takes(t: EventTarget) -> EventTarget { return t; }\n\
         fn give(o: Other) -> EventTarget { return takes(o); }",
    );
    let d = diagnostics(&source);
    assert!(!d.is_empty(), "an unrelated resource is not a subtype");
}

/// A parent carrying one instance method, plus whatever the case needs.
fn chain_with_method(parent_body: &str, rest: &str) -> String {
    format!(
        "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {{\n{parent_body}\n}}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {{}}\n\
         {rest}\n\
         export fn run() {{}}\n"
    )
}

#[test]
fn a_child_calls_an_inherited_method() {
    let source = chain_with_method(
        "    fn tag(&self) -> String;",
        "fn use_it(n: Node) -> String with Node { return n.tag(); }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "an inherited method is callable, got {d:?}");
}

#[test]
fn a_static_method_does_not_inherit() {
    let source = chain_with_method(
        "    fn make() -> EventTarget;",
        "fn use_it() -> EventTarget { return Node::make(); }",
    );
    let d = diagnostics(&source);
    assert!(!d.is_empty(), "a static method is not inherited");
}

#[test]
fn self_stays_the_declaring_resource() {
    let source = chain_with_method(
        "    fn me(&self) -> Self;",
        "fn widen(n: Node) -> EventTarget with Node { return n.me(); }",
    );
    let d = diagnostics(&source);
    assert!(
        d.is_empty(),
        "an inherited `Self` is the declaring resource, got {d:?}"
    );

    let narrowed = chain_with_method(
        "    fn me(&self) -> Self;",
        "fn narrow(n: Node) -> Node { return n.me(); }",
    );
    let d = diagnostics(&narrowed);
    assert!(!d.is_empty(), "`Self` does not follow the receiver's type");
}

/// `Self` on a resource method is the declaring resource, so a `-> Self`
/// return is checked like any other.
#[test]
fn an_inherited_return_type_is_checked() {
    let source = chain_with_method(
        "    fn me(&self) -> EventTarget;",
        "fn narrow(n: Node) -> Node { return n.me(); }",
    );
    let d = diagnostics(&source);
    assert!(
        !d.is_empty(),
        "a parent's return type does not narrow to the child"
    );
}

#[test]
fn a_self_return_is_checked() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn me(&self) -> Self;\n}\n\
         #[cm(\"test:dom/other\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Other {}\n\
         fn narrow(e: EventTarget) -> Other { return e.me(); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        !d.is_empty(),
        "`Self` is the declaring resource, not `Other`"
    );
}

#[test]
fn a_child_cannot_redeclare_an_inherited_method() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn tag(&self) -> String;\n}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {\n    fn tag(&self) -> String;\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("tag")),
        "expected an override error naming the method, got {d:?}"
    );
}

#[test]
fn a_child_may_declare_its_own_method_names() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn tag(&self) -> String;\n}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {\n    fn text(&self) -> String;\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "a distinct name is fine, got {d:?}");
}

#[test]
fn a_trait_impl_colliding_with_a_resource_method_is_ambiguous() {
    let source = "#[cm(\"test:dom/element\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Element {\n    fn id(&self) -> String;\n}\n\
         trait Identified {\n    fn id(&self) -> String;\n}\n\
         impl Identified for Element {\n    fn id(&self) -> String { return \"x\"; }\n}\n\
         fn use_it(e: Element) -> String { return e.id(); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("ambiguous")),
        "expected an ambiguity error, got {d:?}"
    );
}

#[test]
fn a_trait_impl_without_a_collision_is_fine() {
    let source = "#[cm(\"test:dom/element\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Element {\n    fn id(&self) -> String;\n}\n\
         trait Named {\n    fn name(&self) -> String;\n}\n\
         impl Named for Element {\n    fn name(&self) -> String { return \"x\"; }\n}\n\
         fn use_it(e: Element) -> String { return e.name(); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "distinct names do not collide, got {d:?}");
}

#[test]
fn a_cycle_above_the_child_terminates() {
    // `A extends B` is well-formed on its own; the cycle is between its
    // ancestors, so the override walk must not follow it forever.
    let source = "#[cm(\"test:dom/a\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource A extends B {\n    fn tag(&self) -> String;\n}\n\
         #[cm(\"test:dom/b\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource B extends C {\n    fn tag(&self) -> String;\n}\n\
         #[cm(\"test:dom/c\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource C extends B {\n    fn tag(&self) -> String;\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.to_lowercase().contains("cycle")),
        "expected the cycle reported, got {d:?}"
    );
}

#[test]
fn branches_agree_on_the_ancestor() {
    let source = chain(
        "fn pick(flag: bool, n: Node, t: EventTarget) -> EventTarget {\n\
         \x20   let x = if flag { n } else { t };\n\
         \x20   return x;\n\
         }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "an if joins on the ancestor, got {d:?}");
}

#[test]
fn match_arms_agree_on_the_ancestor() {
    let source = chain(
        "fn pick(flag: bool, n: Node, t: EventTarget) -> EventTarget {\n\
         \x20   return match flag {\n\
         \x20       true => n,\n\
         \x20       false => t,\n\
         \x20   };\n\
         }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "match arms join on the ancestor, got {d:?}");
}

#[test]
fn probe_the_declaring_resource_qualifies_its_own_method() {
    let source = chain_with_method(
        "    fn tag(&self) -> String;",
        "fn via_parent(n: Node) -> String with Node { return EventTarget::tag(&n); }",
    );
    let d = diagnostics(&source);
    assert!(d.is_empty(), "probe: parent-qualified, got {d:?}");
}

#[test]
fn probe_a_resource_qualifies_its_own_method() {
    let source = "#[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node {\n    fn tag(&self) -> String;\n}\n\
         fn own(n: Node) -> String with Node { return Node::tag(&n); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "probe: own method qualified, got {d:?}");
}

#[test]
fn the_qualified_form_reaches_an_inherited_method() {
    let source = chain_with_method(
        "    fn tag(&self) -> String;",
        "fn via_child(n: Node) -> String with Node { return Node::tag(&n); }",
    );
    let d = diagnostics(&source);
    assert!(
        d.is_empty(),
        "the child qualifies an inherited method, got {d:?}"
    );
}

// The rules the WEP states, each against every construct that reaches them.

#[test]
fn extends_rejects_an_unknown_parent() {
    let source = "#[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends Nope {}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("Nope")),
        "an unknown parent must be reported, got {d:?}"
    );
}

#[test]
fn extends_rejects_a_type_parameter_as_parent() {
    let source = "#[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node<T> extends T {}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(!d.is_empty(), "a type parameter is not a resource");
}

#[test]
fn extends_rejects_a_generic_parent_named_without_arguments() {
    let source = "#[cm(\"test:dom/base\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Base<T> {\n    fn get(&self) -> T;\n}\n\
         #[cm(\"test:dom/leaf\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Leaf extends Base {}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("generic")),
        "the declaration's arity decides, not the spelling, got {d:?}"
    );
}

#[test]
fn extends_rejects_a_generic_child() {
    let source = "#[cm(\"test:dom/parent\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Parent {}\n\
         #[cm(\"test:dom/child\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Child<T> extends Parent {}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("generic")),
        "a generic child has no subtype relation to give, got {d:?}"
    );
}

#[test]
fn another_attributes_linearity_field_is_its_own_business() {
    let source = "#[wire(linearity = \"unrestricted\")]\n\
         struct Wrapper { a: i32 }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        !d.iter().any(|e| e.contains("resource")),
        "only #[cm] names a linearity, got {d:?}"
    );
}

#[test]
fn a_child_may_declare_a_static_the_parent_also_declares() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn make() -> EventTarget;\n}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {\n    fn make() -> Node;\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.is_empty(),
        "a static is not inherited, so it shadows nothing, got {d:?}"
    );
}

/// Branches that read a lent child and a lent parent, for a case to write in
/// either order.
fn lent_branches(body: &str) -> String {
    chain(&format!(
        "fn pick(flag: bool, n: &Node, t: &EventTarget) -> i32 {{\n{body}\n}}\n\
         fn size(e: &EventTarget) -> i32 {{ return 1; }}"
    ))
}

#[test]
fn lent_name_branches_join_in_both_orders() {
    for body in [
        "    let x = if flag { n } else { t };\n    return size(&x);",
        "    let x = if flag { t } else { n };\n    return size(&x);",
    ] {
        let d = diagnostics(&lent_branches(body));
        assert!(d.is_empty(), "`if` joins Child with Parent, got {d:?}");
    }
}

#[test]
fn lent_name_match_arms_join_in_both_orders() {
    for body in [
        "    let x = match flag { true => n, false => t };\n    return size(&x);",
        "    let x = match flag { true => t, false => n };\n    return size(&x);",
    ] {
        let d = diagnostics(&lent_branches(body));
        assert!(d.is_empty(), "`match` joins Child with Parent, got {d:?}");
    }
}

#[test]
fn if_let_branches_join_on_the_ancestor() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {}\n\
         fn pick(maybe: Option<Node>, t: EventTarget) -> EventTarget {\n\
         \x20   let x = if let Option::Some(n) = maybe { n } else { t };\n\
         \x20   return x;\n\
         }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "`if let` joins on the ancestor, got {d:?}");
}

#[test]
fn a_block_tail_if_joins_on_the_ancestor() {
    let source = chain(
        "fn pick(flag: bool, n: Node, t: EventTarget) -> EventTarget {\n\
         \x20   let x = blk: { if flag { n } else { t } };\n\
         \x20   return x;\n\
         }",
    );
    let d = diagnostics(&source);
    assert!(
        d.is_empty(),
        "a block tail `if` joins on the ancestor, got {d:?}"
    );
}

#[test]
fn the_ambiguity_names_the_resource_declaring_the_instance_method() {
    // `Node::id` is a static, so it is not what `n.id()` reaches; the
    // colliding declaration is the one it inherits.
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn id(&self) -> String;\n}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {\n    fn id() -> String;\n}\n\
         trait Identified {\n    fn id(&self) -> String;\n}\n\
         impl Identified for Node {\n    fn id(&self) -> String { return \"x\"; }\n}\n\
         fn use_it(n: Node) -> String { return n.id(); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.iter().any(|e| e.contains("'EventTarget'")),
        "expected the declaring resource named, got {d:?}"
    );
}

#[test]
fn an_ancestor_qualified_call_passes_every_check() {
    // The ambiguity diagnostic tells the user to write exactly this, so the
    // form it names must pass every check, not only the elaborator's.
    let source = chain_with_method(
        "    fn id(&self) -> String;",
        "fn follow(n: Node) -> String with Node { return EventTarget::id(&n); }",
    );
    let d = diagnostics(&source);
    assert!(
        d.is_empty(),
        "the ancestor-qualified form passes, got {d:?}"
    );
}

#[test]
fn the_qualified_form_checks_its_arguments() {
    let cases = [
        (
            "EventTarget::tag()",
            "takes the receiver as its first argument",
        ),
        ("EventTarget::tag(&n, 1)", "expected 1 arguments, found 2"),
        ("EventTarget::tag(1)", "type mismatch"),
    ];
    for (call, expected) in cases {
        let source = chain_with_method(
            "    fn tag(&self) -> String;",
            &format!("fn bad(n: Node) -> String {{ return {call}; }}"),
        );
        let d = diagnostics(&source);
        assert!(
            d.iter().any(|e| e.contains(expected)),
            "`{call}` must report `{expected}`, got {d:?}"
        );
    }
}

#[test]
fn a_lent_receiver_does_not_hide_the_ambiguity() {
    let source = chain_with_method(
        "    fn id(&self) -> String;",
        "trait Identified { fn id(&self) -> String; }\n\
         impl Identified for Node { fn id(&self) -> String { return \"x\"; } }\n\
         fn use_it(n: &Node) -> String { return n.id(); }",
    );
    let d = diagnostics(&source);
    assert!(
        d.iter()
            .any(|e| e.contains("Ambiguous") || e.contains("ambiguous")),
        "a trait impl must not hide the collision, got {d:?}"
    );
}

#[test]
fn the_linearity_is_declared_not_inferred_from_the_namespace() {
    // The linearity is whatever the declaration spells: it erases the resource
    // wherever it appears, so no namespace is privileged.
    let source = format!(
        "#[cm(\"wasi:demo/handle\", linearity = \"unrestricted\", repr = \"externref\")]\nresource Handle {{}}\n{USE_TWICE}"
    );
    assert_eq!(diagnostics(&source), Vec::<String>::new());
    assert!(
        move_errors(&source).is_empty(),
        "an unrestricted handle is copyable under any namespace"
    );
}

/// The chain answers for inherited instance methods only, so a static the
/// child declares itself must not be checked against a parent method that
/// merely shares its name.
#[test]
fn a_child_static_shadows_a_parent_instance_method_name() {
    let source = "#[cm(\"test:dom/event-target\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource EventTarget {\n    fn make(&self, tag: String) -> EventTarget;\n}\n\
         #[cm(\"test:dom/node\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Node extends EventTarget {\n    fn make() -> Node;\n}\n\
         fn build() -> Node with Node { return Node::make(); }\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.is_empty(),
        "the child's own static takes no arguments, got {d:?}"
    );
}

/// `extends` is a keyword only between a resource name and its parent.
#[test]
fn extends_stays_usable_as_an_identifier() {
    let source = "fn extends(x: i32) -> i32 { return x; }\n\
         export fn run() {\n    let extends = extends(1);\n    assert extends == 1;\n}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "`extends` is contextual, got {d:?}");
}

/// A resource operation takes a parameter default. The call site desugars it,
/// so the Component Model import behind the operation never sees one, which is
/// what lets a `WebIDL` `optional` argument carry its declared default.
#[test]
fn a_resource_operation_takes_a_parameter_default() {
    let source = "#[cm(\"test:dom/element\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Element {\n    fn poke(&self, n: i32 = 7);\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(
        d.is_empty(),
        "a default on an operation is allowed, got {d:?}"
    );
}

/// A parameter default does not change the scope its siblings resolve in:
/// `Self` still names the declaring resource.
#[test]
fn a_defaulted_operation_keeps_self_in_scope() {
    let source = "#[cm(\"test:dom/element\", linearity = \"unrestricted\", repr = \"externref\")]\n\
         resource Element {\n    fn attach(&self, other: Self, n: i32 = 7);\n}\n\
         export fn run() {}\n";
    let d = diagnostics(source);
    assert!(d.is_empty(), "`Self` resolves beside a default, got {d:?}");
}
