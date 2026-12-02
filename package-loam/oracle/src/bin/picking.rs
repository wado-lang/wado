//! Writes an example's decoder with its greedy pick appended, as
//! [`loam_oracle::edit::picking`] says, and prints its path, for the
//! benchmark's C++ arms.
//!
//!   cargo run --bin picking -- <example> <export> <blocks|topk>

use loam_oracle::edit::{Pick, picking};
use loam_oracle::greedy::decoder;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [example, export, pick] = args.as_slice() else {
        panic!("usage: picking <example> <export> <blocks|topk>");
    };
    let d = decoder(example, Some(export));
    println!(
        "{}",
        picking(&d.model, d.vocab, Pick::named(pick)).display()
    );
}
