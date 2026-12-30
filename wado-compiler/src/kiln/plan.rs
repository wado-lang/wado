//! DAG construction, topological ordering, and cycle detection for Kiln
//! invocations.
//!
//! An edge `A -> B` means A depends on B: B must run first so A sees B's
//! output directory populated. See WEP 2026-04-12 §"Build integration".

use super::invocation::{DeclSite, Invocation};
use wado_path_pattern::WadoPath;

/// A scheduling plan for a set of invocations.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Invocations in execution order (parents before dependents).
    pub order: Vec<Invocation>,
}

/// Error from [`build_plan`].
#[derive(Debug)]
pub enum PlanError {
    /// A cycle was detected. The reported cycle lists every invocation
    /// involved with its decl site for diagnostics.
    Cycle { participants: Vec<DeclSite> },
    /// Two invocations share a `from` path but disagree on configuration
    /// (module / inputs / options / `output_dir`). Identical tuples merge;
    /// non-matching tuples raise this error.
    DuplicateGenerator { from: String, sites: Vec<DeclSite> },
}

impl core::fmt::Display for PlanError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PlanError::Cycle { participants } => {
                write!(f, "kiln cycle detected among generators:")?;
                for p in participants {
                    write!(f, "\n  - {p}")?;
                }
                Ok(())
            }
            PlanError::DuplicateGenerator { from, sites } => {
                write!(
                    f,
                    "duplicate kiln generator for schema {from:?} with conflicting configuration:"
                )?;
                for s in sites {
                    write!(f, "\n  - {s}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// Deduplicate, then topologically sort `invocations`.
///
/// Dedup rule: two invocations with matching `identity_tuple` are merged
/// (the first decl site wins). Two that share `from` but have different
/// identity tuples raise [`PlanError::DuplicateGenerator`].
pub fn build_plan(invocations: Vec<Invocation>) -> Result<Plan, PlanError> {
    let deduped = dedup_invocations(invocations)?;
    topo_sort(deduped)
}

/// Apply WEP's dedup semantics and return the surviving invocation list.
///
/// Preserves declaration order of the first occurrence.
fn dedup_invocations(invocations: Vec<Invocation>) -> Result<Vec<Invocation>, PlanError> {
    // Each package names its files from its own root, so a `from` is one file
    // only within one package.
    let mut by_from: Vec<(&str, &str, Vec<usize>)> = Vec::new();
    for (i, inv) in invocations.iter().enumerate() {
        let (package, from) = (inv.package.as_str(), inv.from.as_str());
        if let Some(entry) = by_from
            .iter_mut()
            .find(|(p, f, _)| *p == package && *f == from)
        {
            entry.2.push(i);
        } else {
            by_from.push((package, from, vec![i]));
        }
    }

    let mut keep = vec![true; invocations.len()];
    for (_, from, indices) in &by_from {
        if indices.len() < 2 {
            continue;
        }
        let first = &invocations[indices[0]];
        let mut sites = vec![first.decl_site().clone()];
        let mut all_equal = true;
        for &i in &indices[1..] {
            let other = &invocations[i];
            sites.push(other.decl_site().clone());
            if other.identity_tuple() != first.identity_tuple() {
                all_equal = false;
            }
        }
        if !all_equal {
            return Err(PlanError::DuplicateGenerator {
                from: (*from).to_string(),
                sites,
            });
        }
        for &i in &indices[1..] {
            keep[i] = false;
        }
    }

    Ok(invocations
        .into_iter()
        .enumerate()
        .filter_map(|(i, inv)| if keep[i] { Some(inv) } else { None })
        .collect())
}

/// Kahn-style topological sort. Edge `A -> B` exists iff one of A's declared
/// input paths lies lexically inside B's output directory — here `primary` and
/// `inputs` only, the driver threading prior-reads in when it composes the full
/// graph. The FIFO queue preserves declaration order among invocations no edge
/// pins, which the lockfile writer relies on.
fn topo_sort(invocations: Vec<Invocation>) -> Result<Plan, PlanError> {
    use std::collections::VecDeque;

    let n = invocations.len();
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree: Vec<usize> = vec![0; n];
    for (i, a) in invocations.iter().enumerate() {
        for (j, b) in invocations.iter().enumerate() {
            if i == j {
                continue;
            }
            if depends_on(a, b) {
                edges[j].push(i);
                indegree[i] += 1;
            }
        }
    }

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| if d == 0 { Some(i) } else { None })
        .collect();

    let mut order_idx: Vec<usize> = Vec::with_capacity(n);
    let mut processed: Vec<bool> = vec![false; n];
    while let Some(i) = queue.pop_front() {
        order_idx.push(i);
        processed[i] = true;
        for &succ in &edges[i] {
            indegree[succ] -= 1;
            if indegree[succ] == 0 {
                queue.push_back(succ);
            }
        }
    }

    if order_idx.len() != n {
        // Every node Kahn could not process is reported. This over-reports
        // when a node is merely downstream of a cycle (not part of it); SCC
        // detection would narrow it but is not worth the extra code until a
        // real cycle report fires in practice.
        let participants: Vec<DeclSite> = (0..n)
            .filter(|&i| !processed[i])
            .map(|i| invocations[i].decl_site().clone())
            .collect();
        return Err(PlanError::Cycle { participants });
    }

    let mut slots: Vec<Option<Invocation>> = invocations.into_iter().map(Some).collect();
    let order: Vec<Invocation> = order_idx
        .into_iter()
        .map(|i| slots[i].take().expect("each index is taken exactly once"))
        .collect();
    Ok(Plan { order })
}

/// Does `a`'s inputs (primary + declared inputs) fall inside `b`'s output
/// directory?
///
/// Path comparison is purely lexical, on where each input lies
/// ([`Invocation::read_path`]): `b.output_dir` is treated as a prefix.
/// "Inside" means the input path equals `b.output_dir` or is a child. An
/// `output_dir` of `.` holds every source beside the manifest, so it orders
/// nothing: taking it as a prefix of each would make two such clauses a cycle.
#[must_use]
pub fn depends_on(a: &Invocation, b: &Invocation) -> bool {
    a.files()
        .any(|(path, _, _)| path_inside(a.read_path(path), b.output_dir.as_str()))
}

fn path_inside(candidate: &str, dir: &str) -> bool {
    dir != "."
        && match (WadoPath::parse(dir), WadoPath::parse(candidate)) {
            (Ok(dir), Ok(candidate)) => dir.contains(&candidate),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AttrEntry, AttrObject, AttrValue};
    use crate::hashmap::IndexMap;
    use crate::kiln::invocation::{DeclSite, GeneratorModule, InvocationInput, InvocationPath};
    use crate::kiln::options_check::CanonicalOptions;
    use crate::token::Span;

    fn inv(name: &str, from: &str, inputs: &[&str], out: &str) -> Invocation {
        Invocation {
            decl_sites: vec![DeclSite {
                module: format!("src/{name}.wado"),
                source: InvocationPath::normalize(from),
                synthetic_id: format!("kiln-{name}"),
            }],
            module: GeneratorModule::Spec(format!("ns:{name}@1.0.0").into()),
            invoked_as: format!("ns:{name}@1.0.0"),
            package: String::new(),
            use_type: None,
            from: InvocationPath::normalize(from),
            integrity: None,
            inputs: inputs
                .iter()
                .map(|p| InvocationInput {
                    path: InvocationPath::normalize(p),
                    use_type: None,
                    integrity: None,
                })
                .collect(),
            located: IndexMap::default(),
            output_dir: InvocationPath::normalize(out),
            options: CanonicalOptions::default(),
            raw_options: None,
            options_span: Span::default(),
        }
    }

    #[test]
    fn path_inside_direct_child() {
        assert!(path_inside("./build/kiln/a/out.wado", "./build/kiln/a"));
    }

    #[test]
    fn path_inside_equal() {
        assert!(path_inside("./build/kiln/a", "./build/kiln/a"));
    }

    #[test]
    fn path_inside_rejects_prefix_without_slash() {
        assert!(!path_inside("./build/kiln/abc", "./build/kiln/a"));
    }

    #[test]
    fn two_clauses_writing_beside_the_manifest_are_no_cycle() {
        let a = inv("a", "schema_a.g4", &[], "./");
        let b = inv("b", "schema_b.g4", &[], "./");
        let plan = build_plan(vec![a, b]).expect("no cycle");
        assert_eq!(plan.order.len(), 2);
    }

    #[test]
    fn path_inside_rejects_unrelated() {
        assert!(!path_inside("./src/main.wado", "./build/kiln/a"));
    }

    #[test]
    fn no_edges_when_outputs_disjoint() {
        let a = inv("a", "s1.proto", &[], "build/kiln/a");
        let b = inv("b", "s2.proto", &[], "build/kiln/b");
        assert!(!depends_on(&a, &b));
        assert!(!depends_on(&b, &a));
    }

    #[test]
    fn a_depends_on_b_when_a_reads_b_output() {
        let a = inv("a", "build/kiln/b/schema.proto", &[], "build/kiln/a");
        let b = inv("b", "s2.proto", &[], "build/kiln/b");
        assert!(depends_on(&a, &b));
    }

    #[test]
    fn plan_preserves_independent_order() {
        let a = inv("a", "s1.proto", &[], "build/kiln/a");
        let b = inv("b", "s2.proto", &[], "build/kiln/b");
        let plan = build_plan(vec![a, b]).unwrap();
        assert_eq!(plan.order.len(), 2);
    }

    #[test]
    fn plan_orders_dependent_after_producer() {
        let consumer = inv(
            "consumer",
            "build/kiln/producer/out.proto",
            &[],
            "build/kiln/consumer",
        );
        let producer = inv("producer", "s.proto", &[], "build/kiln/producer");
        let plan = build_plan(vec![consumer, producer]).unwrap();
        let positions: Vec<_> = plan
            .order
            .iter()
            .map(|i| i.decl_site().synthetic_id.clone())
            .collect();
        let producer_pos = positions.iter().position(|s| s == "kiln-producer").unwrap();
        let consumer_pos = positions.iter().position(|s| s == "kiln-consumer").unwrap();
        assert!(producer_pos < consumer_pos);
    }

    #[test]
    fn plan_detects_cycle() {
        let a = inv("a", "build/kiln/b/x.proto", &[], "build/kiln/a");
        let b = inv("b", "build/kiln/a/y.proto", &[], "build/kiln/b");
        let err = build_plan(vec![a, b]).unwrap_err();
        match err {
            PlanError::Cycle { participants } => {
                assert_eq!(participants.len(), 2);
            }
            other => panic!("expected cycle, got {other:?}"),
        }
    }

    #[test]
    fn dedup_merges_identical_duplicates() {
        let a1 = inv("a", "s.proto", &[], "build/kiln/a");
        let a2 = inv("a", "s.proto", &[], "build/kiln/a");
        let plan = build_plan(vec![a1, a2]).unwrap();
        assert_eq!(plan.order.len(), 1);
    }

    #[test]
    fn dedup_rejects_conflicting_duplicates() {
        let a1 = inv("a", "s.proto", &[], "build/kiln/a");
        let mut a2 = inv("a", "s.proto", &[], "build/kiln/a");
        let mut written = AttrObject::default();
        written.insert(
            "k".to_string(),
            AttrEntry {
                key_span: Span::default(),
                value_span: Span::default(),
                value: AttrValue::Bool(true),
            },
        );
        a2.raw_options = Some(AttrValue::Object(written));
        let err = build_plan(vec![a1, a2]).unwrap_err();
        match err {
            PlanError::DuplicateGenerator { from, sites } => {
                assert_eq!(from, "./s.proto");
                assert_eq!(sites.len(), 2);
            }
            other => panic!("expected duplicate, got {other:?}"),
        }
    }

    /// `name`'s clause in the package `package`, rooted at `root`: its
    /// `from` is named from there, and lies where the build's root spells it.
    fn in_package(name: &str, package: &str, root: &str, from: &str, out: &str) -> Invocation {
        let mut invocation = inv(name, from, &[], out);
        invocation.package = package.to_string();
        invocation
            .located
            .insert(invocation.from.clone(), format!("{root}/{from}"));
        invocation
    }

    /// Two packages' clauses on their own `src/s.proto` are two files and two
    /// requests, though both name it alike.
    #[test]
    fn a_name_shared_by_two_packages_is_no_duplicate() {
        let ours = inv("a", "src/s.proto", &[], "build/kiln/a");
        let theirs = in_package(
            "b",
            "acme:lib@0.1.0",
            "../lib",
            "src/s.proto",
            "build/kiln/b",
        );
        let plan = build_plan(vec![ours, theirs]).expect("no duplicate");
        assert_eq!(plan.order.len(), 2);
    }

    /// A clause of another package reads where its file lies, so a path its
    /// package names alike to an output directory is no edge.
    #[test]
    fn a_dependency_is_read_where_its_file_lies() {
        let producer = inv("producer", "s.proto", &[], "build/kiln/producer");
        let theirs = in_package(
            "theirs",
            "acme:lib@0.1.0",
            "../lib",
            "build/kiln/producer/out.proto",
            "build/kiln/theirs",
        );
        assert!(!depends_on(&theirs, &producer));
    }

    fn names(plan: &Plan) -> Vec<String> {
        plan.order
            .iter()
            .map(|i| i.decl_site().synthetic_id.clone())
            .collect()
    }

    #[test]
    fn topo_sort_respects_declaration_order_among_independent_invocations() {
        let alpha = inv("alpha", "a.proto", &[], "build/kiln/alpha");
        let beta = inv("beta", "b.proto", &[], "build/kiln/beta");
        let plan = build_plan(vec![alpha, beta]).unwrap();
        assert_eq!(names(&plan), vec!["kiln-alpha", "kiln-beta"]);
    }

    #[test]
    fn topo_sort_order_is_deterministic_across_runs() {
        let build_diamond = || {
            let producer = inv("producer", "s.proto", &[], "build/kiln/producer");
            let left = inv(
                "left",
                "build/kiln/producer/l.proto",
                &[],
                "build/kiln/left",
            );
            let right = inv(
                "right",
                "build/kiln/producer/r.proto",
                &[],
                "build/kiln/right",
            );
            let sink = inv(
                "sink",
                "build/kiln/left/x.proto",
                &["build/kiln/right/y.proto"],
                "build/kiln/sink",
            );
            vec![producer, left, right, sink]
        };
        let a = build_plan(build_diamond()).unwrap();
        let b = build_plan(build_diamond()).unwrap();
        assert_eq!(names(&a), names(&b));
        let positions = names(&a);
        let pos = |name: &str| positions.iter().position(|s| s == name).unwrap();
        assert!(pos("kiln-producer") < pos("kiln-left"));
        assert!(pos("kiln-producer") < pos("kiln-right"));
        assert!(pos("kiln-left") < pos("kiln-sink"));
        assert!(pos("kiln-right") < pos("kiln-sink"));
    }
}
