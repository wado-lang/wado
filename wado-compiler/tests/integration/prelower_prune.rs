//! `lower` translates only what the program can call. A comparison or a tag
//! reader of a type the program merely holds is not among it.

use crate::common::{block_on, in_memory_host};
use wado_compiler::{OptLevel, dump_with_host};

/// The functions of `source` that reach the optimizer, by name.
fn lowered_functions(source: &str) -> Vec<String> {
    let host = in_memory_host(&[]);
    let dump = block_on(dump_with_host(
        source,
        &host,
        Some("entry.wado"),
        OptLevel::O0,
    ))
    .expect("dump succeeds");
    let text = dump.lowered_nir_text.expect("the dump keeps lowered NIR");
    text.lines()
        .filter_map(|line| {
            line.split_once("fn \"")?
                .1
                .split_once("\"(")
                .map(|(n, _)| n)
        })
        .map(str::to_string)
        .collect()
}

fn holds(functions: &[String], needle: &str) -> bool {
    functions.iter().any(|name| name.contains(needle))
}

const POINT: &str = r"
struct Point { x: i32 }

impl Eq for Point {
    fn eq(&self, other: &Self) -> bool { return self.x == other.x; }
}
";

const POINT_EQ: &str = "Point^core:prelude/traits.wado/Eq::eq";

#[test]
fn an_impl_of_eq_is_lowered_only_where_something_compares() {
    let held = lowered_functions(&format!(
        "{POINT}export fn run() {{ let p = Point {{ x: 1 }}; assert p.x == 1; }}"
    ));
    assert!(!held.is_empty());
    assert!(!holds(&held, POINT_EQ), "{held:#?}");

    let compared = lowered_functions(&format!(
        "{POINT}export fn run() {{ let p = Point {{ x: 1 }}; assert p == p; }}"
    ));
    assert!(holds(&compared, POINT_EQ), "{compared:#?}");
}

#[test]
fn a_tag_reader_is_lowered_only_where_something_reads_the_tag() {
    let held = lowered_functions(
        "export fn run() { let o: Option<i32> = Some(1); if let Some(v) = o { assert v == 1; } }",
    );
    assert!(!held.is_empty());
    assert!(!holds(&held, "$variant_tag$"), "{held:#?}");

    let inspected = lowered_functions(
        "export fn run() { let o: Option<i32> = Some(1); assert `${o:?}`.len() > 0; }",
    );
    assert!(
        holds(
            &inspected,
            "$variant_tag$core:prelude/option.wado/Option<i32>"
        ),
        "{inspected:#?}"
    );
}
