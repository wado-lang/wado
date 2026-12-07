// Binary-trees: build and walk many short-lived perfect binary trees beside
// one long-lived tree. Allocation-bound: each node is its own malloc.

#include <stdio.h>
#include <stdlib.h>

#include "../common/bench.h"

typedef struct Node {
    struct Node *left, *right;
} Node;

static Node *create(int depth) {
    Node *node = malloc(sizeof(Node));
    if (depth > 0) {
        node->left = create(depth - 1);
        node->right = create(depth - 1);
    } else {
        node->left = node->right = NULL;
    }
    return node;
}

static long check(const Node *node) {
    return node->left ? 1 + check(node->left) + check(node->right) : 1;
}

static void destroy(Node *node) {
    if (node->left) {
        destroy(node->left);
        destroy(node->right);
    }
    free(node);
}

static long tree_nodes(int depth) {
    Node *tree = create(depth);
    long nodes = check(tree);
    destroy(tree);
    return nodes;
}

// Every node allocated, counted by walking the trees.
BENCH_FN static long binary_trees(int max_depth) {
    const int min_depth = 4;
    long total = tree_nodes(max_depth + 1);
    Node *long_lived = create(max_depth);
    for (int depth = min_depth; depth <= max_depth; depth += 2) {
        int iterations = 1 << (max_depth - depth + min_depth);
        for (int i = 0; i < iterations; i++) total += tree_nodes(depth);
    }
    total += check(long_lived);
    destroy(long_lived);
    return total;
}

int main(void) {
    volatile int depth = 14;
    long nodes = binary_trees(depth);
    BENCH_RUN((double)nodes, "nodes", nodes, binary_trees(depth));
    printf("  result: %ld\n", nodes);
    return 0;
}
