// What every C++ arm shares with generate.wado: the prompt, the step count,
// the warmup and timed runs, and the record `core:benchmark` prints.
#pragma once

#include "../../benchmark/record.h"

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <sstream>
#include <string>
#include <vector>

namespace harness {

inline const char* const PROMPT = "Hello, my name is";
inline constexpr int STEPS = 32;
inline constexpr int WARMUP = 1;
inline constexpr int ITERATIONS = 3;

// The ids the JSON file `oracle` records for PROMPT: the `ids` list of the
// entry that holds the string PROMPT.
inline std::vector<int64_t> prompt_ids(const std::string& oracle) {
    std::ifstream file(oracle);
    if (!file) {
        std::fprintf(stderr, "cannot read %s\n", oracle.c_str());
        std::exit(1);
    }
    std::stringstream buf;
    buf << file.rdbuf();
    const std::string text = buf.str();
    // An entry is a flat object, so it spans the braces around the string.
    const std::size_t at = text.find("\"" + std::string(PROMPT) + "\"");
    const std::size_t from = at == std::string::npos ? at : text.rfind('{', at);
    const std::size_t to = text.find('}', at);
    const std::size_t open = text.find('[', text.find("\"ids\"", from));
    const std::size_t close = text.find(']', open);
    if (from == std::string::npos || to == std::string::npos || open > to || close > to) {
        std::fprintf(stderr, "%s records no ids for \"%s\"\n", oracle.c_str(), PROMPT);
        std::exit(1);
    }
    std::vector<int64_t> ids;
    std::stringstream list(text.substr(open + 1, close - open - 1));
    std::string item;
    while (std::getline(list, item, ',')) ids.push_back(std::stoll(item));
    return ids;
}

// The index of the greatest of `vocab` logits.
template <class Token>
Token greatest(const float* logits, Token vocab) {
    Token best = 0;
    for (Token v = 1; v < vocab; v++) {
        if (logits[v] > logits[best]) best = v;
    }
    return best;
}

// Runs `continued`, which generates STEPS tokens, WARMUP times untimed and
// ITERATIONS times timed, and prints the record of `benchmark` and the last
// run's tokens.
template <class Continued>
void time(const char* benchmark, Continued continued) {
    for (int i = 0; i < WARMUP; i++) continued();
    const auto started = std::chrono::steady_clock::now();
    auto generated = continued();
    for (int i = 1; i < ITERATIONS; i++) generated = continued();
    const auto elapsed = std::chrono::steady_clock::now() - started;
    report(benchmark, "generate", STEPS, ITERATIONS,
           std::chrono::duration_cast<std::chrono::nanoseconds>(elapsed).count(), "tokens");
    std::printf("generated = [");
    for (std::size_t i = 0; i < generated.size(); i++) {
        std::printf(i ? ", %lld" : "%lld", static_cast<long long>(generated[i]));
    }
    std::printf("]\n");
}

}  // namespace harness
