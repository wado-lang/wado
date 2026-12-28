#!/usr/bin/env -S mise x -- node
// Denies a `code-review` of a branch that conflicts with origin/main. Resolving
// a conflict changes the code, so that review reads code nobody will merge.

import { spawnSync } from "node:child_process";
import { join } from "node:path";

import { denial } from "./shell-commands.mts";
import { type HookPayload, callsSkill, readPayload } from "./skill-invocation.mts";

const CHECK = join(import.meta.dirname, "../../tools/merge-conflicts.sh");

const LEVELS = new Set(["low", "medium", "high", "xhigh", "max"]);

/** Whether the call reviews the checked-out branch: it names HEAD, or nothing. */
export function reviewsBranch(payload: HookPayload | null): boolean {
  if (payload?.hook_event_name !== "PreToolUse" || !callsSkill(payload, "code-review")) {
    return false;
  }
  const args = payload.tool_input?.args;
  const words = typeof args === "string" ? args.split(/\s+/).filter(Boolean) : [];
  const target = words.filter(
    (word, i) =>
      !word.startsWith("--") && !LEVELS.has(word) && words[i - 1] !== "--max-findings",
  );
  return target.length === 0 || target.some((word) => /\bHEAD\b/.test(word));
}

/** Why the review may not start, given how the conflict check ended. */
export function refusal(status: number | null, output: string): string | null {
  if (status === 0) return null;
  const why =
    status === 1
      ? "This branch conflicts with origin/main. Merge it with the `git-upstream-sync` skill" +
        " and commit the resolution, then start the review."
      : "tools/merge-conflicts.sh failed, so whether this branch conflicts with origin/main is" +
        " unknown. Fix that, then start the review.";
  return `${why}\n\n${output}`.trim();
}

if (import.meta.main) {
  if (reviewsBranch(await readPayload())) {
    const { status, stdout, stderr, error } = spawnSync(CHECK, { encoding: "utf8" });
    const reason = refusal(status, error ? error.message : stdout + stderr);
    if (reason) process.stdout.write(denial(reason));
  }
}
