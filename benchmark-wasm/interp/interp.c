// A stack-machine bytecode interpreter running a counted loop. One indirect
// branch per instruction: what a `switch` dispatch loop costs.

#include <stdint.h>
#include <stdio.h>

#include "../common/bench.h"

typedef enum { PUSH, LOAD, STORE, ADD, MUL, AND, LT, JUMP_IF_FALSE, JUMP, HALT } OpCode;

typedef struct {
    OpCode op;
    int64_t arg;
} Instr;

BENCH_FN static int64_t execute(const Instr *code) {
    int64_t stack[256], regs[8];
    int sp = 0;
    for (int pc = 0;;) {
        Instr in = code[pc++];
        switch (in.op) {
        case PUSH: stack[sp++] = in.arg; break;
        case LOAD: stack[sp++] = regs[in.arg]; break;
        case STORE: regs[in.arg] = stack[--sp]; break;
        case ADD: sp--; stack[sp - 1] += stack[sp]; break;
        case MUL: sp--; stack[sp - 1] *= stack[sp]; break;
        case AND: sp--; stack[sp - 1] &= stack[sp]; break;
        case LT: sp--; stack[sp - 1] = stack[sp - 1] < stack[sp]; break;
        case JUMP_IF_FALSE: if (stack[--sp] == 0) pc = (int)in.arg; break;
        case JUMP: pc = (int)in.arg; break;
        case HALT: return stack[sp - 1];
        }
    }
}

int main(void) {
    volatile int64_t n_in = 1000000;
    int64_t n = n_in;
    // i = 0; acc = 0; while (i < n) { acc = (acc * 31 + i) & 0xFFFFFFFF; i += 1; }
    Instr code[] = {
        {PUSH, 0}, {STORE, 0}, {PUSH, 0}, {STORE, 1},
        {LOAD, 0}, {PUSH, n}, {LT, 0}, {JUMP_IF_FALSE, 21},
        {LOAD, 1}, {PUSH, 31}, {MUL, 0}, {LOAD, 0}, {ADD, 0}, {PUSH, 0xFFFFFFFF}, {AND, 0}, {STORE, 1},
        {LOAD, 0}, {PUSH, 1}, {ADD, 0}, {STORE, 0}, {JUMP, 4},
        {LOAD, 1}, {HALT, 0},
    };
    int64_t acc = 0;
    // Escaped, so each run reads the program as data rather than a constant
    // to specialize on.
    BENCH_RUN(17.0 * (double)n + 10.0, "instrs", acc, (bench_escape(code), execute(code)));
    printf("  result: %lld\n", (long long)acc);
    return 0;
}
