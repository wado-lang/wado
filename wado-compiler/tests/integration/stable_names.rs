//! A standard library function lowers to the same text whichever program
//! reaches it: nothing it calls is named after the program.

use std::collections::BTreeMap;

use crate::common::{block_on, in_memory_host};
use wado_compiler::{OptLevel, dump_with_host};

/// The bodied functions of `source`, compiled as `file`, that name nothing of
/// the program: each header with its body.
fn library_functions(file: &'static str, source: &str) -> BTreeMap<String, String> {
    let host = in_memory_host(&[]);
    let dump =
        block_on(dump_with_host(source, &host, Some(file), OptLevel::O0)).expect("dump succeeds");
    let text = dump.lowered_nir_text.expect("the dump keeps lowered NIR");
    let mut functions = BTreeMap::new();
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        if !header.contains("fn ") || !header.ends_with('{') {
            continue;
        }
        let body: Vec<&str> = lines.by_ref().take_while(|line| *line != "}").collect();
        let of_program = header.contains(file)
            || ["fn run(", "$cm_export__", "$initialize_module"]
                .iter()
                .any(|own| header.contains(own));
        if !of_program {
            functions.insert(header.to_string(), body.join("\n"));
        }
    }
    functions
}

const PLAIN: &str = r#"
use { println, Stdout } from "core:cli";
use { MonotonicClock } from "wasi:clocks";
export fn run() with (Stdout, MonotonicClock) {
    MonotonicClock::wait_for(1);
    let bytes: List<u8> = [1, 2];
    println(`${bytes.len()} ${Option::Some("a"):?}`);
}
"#;

/// Reaches what `PLAIN` does, and names builtins and closures of its own.
const BUSY: &str = r#"
use { println, Stdout } from "core:cli";
use { MonotonicClock } from "wasi:clocks";
fn apply(f: fn(i32) -> i32) -> i32 { return f(1); }
export fn run() with (Stdout, MonotonicClock) {
    MonotonicClock::wait_for(1);
    let base = apply(|x| x + 1) + apply(|x| x + 2);
    let raw = builtin::array_new::<u8>(base);
    println(`${builtin::array_len::<u8>(&raw)}`);
    let bytes: List<u8> = [1, 2];
    println(`${bytes.len()} ${Option::Some("a"):?}`);
}
"#;

#[test]
fn a_library_function_names_nothing_of_the_program() {
    let plain = library_functions("plain.wado", PLAIN);
    let busy = library_functions("busy.wado", BUSY);
    for needed in [
        "fn println(",
        "$value_copy$core:prelude/format.wado/Formatter",
        "fn \"$cm_binding__wasi:cli/stdout",
        "Array<u8>::len",
        "/$Closure_0@$cm_binding__wasi:clocks/monotonic-clock",
    ] {
        assert!(
            plain.keys().any(|header| header.contains(needed)),
            "`{needed}` is not reached: {:#?}",
            plain.keys()
        );
    }
    let differing: Vec<String> = (plain.iter())
        .filter_map(|(header, body)| {
            let other = busy.get(header).map_or("(absent)", String::as_str);
            (body != other).then(|| format!("{header}\n{body}\n--- in busy.wado\n{other}"))
        })
        .collect();
    assert!(differing.is_empty(), "{}", differing.join("\n\n"));
}
