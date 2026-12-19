//! A `&mut self` call whose receiver passes through a subscript resolves each
//! operand of the receiver once, so a key holding another such call costs no
//! more than the call itself. No fixture can state how long a compile takes.

use std::time::{Duration, Instant};

use crate::common::compile_source;

/// `xs[xs[…xs[i].child.key()…].child.key()].child.key()`, `depth` calls deep.
fn nested_receivers(depth: usize) -> String {
    let mut receiver = "xs[i]".to_string();
    for _ in 1..depth {
        receiver = format!("xs[{receiver}.child.key()]");
    }
    format!(
        "struct Child {{ n: i32 }}\n\
         struct Holder {{ child: Child }}\n\
         impl Child {{\n    fn key(&mut self) -> i32 {{\n        self.n += 1;\n        return 0;\n    }}\n}}\n\
         export fn run() {{\n    \
             let mut xs: List<Holder> = [Holder {{ child: Child {{ n: 0 }} }}];\n    \
             let i = 0;\n    \
             let k = {receiver}.child.key();\n    \
             assert k == 0 && xs[0].child.n == {depth};\n\
         }}\n"
    )
}

#[test]
fn nested_mut_receivers_resolve_in_linear_time() {
    // Resolving a receiver twice per level doubles the work per level:
    // 2^22 walks take minutes, one walk per level takes milliseconds.
    let source = nested_receivers(22);
    let started = Instant::now();
    compile_source(&source).expect("the nested receivers compile");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(30),
        "compiling 22 nested receivers took {elapsed:?}"
    );
}
