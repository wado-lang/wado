// A stack-machine bytecode interpreter running a counted loop. One indirect
// branch per instruction: what a `match` dispatch loop costs.

#[path = "../common/bench.rs"]
mod bench;

use std::hint::black_box;

#[derive(Clone, Copy)]
enum Op {
    Push(i64),
    Load(usize),
    Store(usize),
    Add,
    Mul,
    And,
    Lt,
    JumpIfFalse(usize),
    Jump(usize),
    Halt,
}

fn execute(code: &[Op]) -> i64 {
    let mut stack = [0i64; 256];
    let mut regs = [0i64; 8];
    let mut sp = 0;
    let mut pc = 0;
    loop {
        let op = code[pc];
        pc += 1;
        match op {
            Op::Push(v) => {
                stack[sp] = v;
                sp += 1;
            }
            Op::Load(r) => {
                stack[sp] = regs[r];
                sp += 1;
            }
            Op::Store(r) => {
                sp -= 1;
                regs[r] = stack[sp];
            }
            Op::Add => {
                sp -= 1;
                stack[sp - 1] += stack[sp];
            }
            Op::Mul => {
                sp -= 1;
                stack[sp - 1] *= stack[sp];
            }
            Op::And => {
                sp -= 1;
                stack[sp - 1] &= stack[sp];
            }
            Op::Lt => {
                sp -= 1;
                stack[sp - 1] = (stack[sp - 1] < stack[sp]) as i64;
            }
            Op::JumpIfFalse(target) => {
                sp -= 1;
                if stack[sp] == 0 {
                    pc = target;
                }
            }
            Op::Jump(target) => pc = target,
            Op::Halt => return stack[sp - 1],
        }
    }
}

fn main() {
    let n: i64 = black_box(1_000_000);
    use Op::*;
    // i = 0; acc = 0; while i < n { acc = (acc * 31 + i) & 0xFFFFFFFF; i += 1; }
    let code = [
        Push(0), Store(0), Push(0), Store(1),
        Load(0), Push(n), Lt, JumpIfFalse(21),
        Load(1), Push(31), Mul, Load(0), Add, Push(0xFFFF_FFFF), And, Store(1),
        Load(0), Push(1), Add, Store(0), Jump(4),
        Load(1), Halt,
    ];
    let acc = bench::run(17.0 * n as f64 + 10.0, "instrs", || execute(black_box(&code)));
    println!("  result: {acc}");
}
