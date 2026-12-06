// Binary-trees: build and walk many short-lived perfect binary trees beside
// one long-lived tree. Allocation-bound: each node is its own Box.

#[path = "../common/bench.rs"]
mod bench;

use std::hint::black_box;

struct Node {
    children: Option<(Box<Node>, Box<Node>)>,
}

fn create(depth: i32) -> Box<Node> {
    let children = (depth > 0).then(|| (create(depth - 1), create(depth - 1)));
    Box::new(Node { children })
}

fn check(node: &Node) -> i64 {
    match &node.children {
        Some((left, right)) => 1 + check(left) + check(right),
        None => 1,
    }
}

// Every node allocated, counted by walking the trees.
fn binary_trees(max_depth: i32) -> i64 {
    let min_depth = 4;
    let mut total = check(&create(max_depth + 1));
    let long_lived = create(max_depth);
    for depth in (min_depth..=max_depth).step_by(2) {
        let iterations = 1 << (max_depth - depth + min_depth);
        for _ in 0..iterations {
            total += check(&create(depth));
        }
    }
    total + check(&long_lived)
}

fn main() {
    let depth = 14;
    let nodes = binary_trees(depth);
    let nodes = bench::run(nodes as f64, "nodes", || binary_trees(black_box(depth)));
    println!("  result: {nodes}");
}
