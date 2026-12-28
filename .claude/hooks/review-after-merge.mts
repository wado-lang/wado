#!/usr/bin/env -S mise x -- node
// Refuses a `code-review` of a branch that conflicts with origin/main.
// Resolving a conflict changes the code, so that review reads code nobody will
// merge.

import { spawnSync } from "node:child_process";
import { join } from "node:path";

import { denial } from "./shell-commands.mts";
import { invocation, readPayload } from "./skill-invocation.mts";

const CHECK = join(import.meta.dirname, "../../tools/merge-conflicts.sh");

const PULL_REQUEST = /^#?\d+$|\/pull\/\d+/;

const git = (...args: string[]) => spawnSync("git", args, { encoding: "utf8" });

/** Whether `word` names a pull request, or a commit the checked-out branch does
 * not hold. Of a range the later end counts, which is HEAD where left out. */
function namesOther(word: string): boolean {
  if (PULL_REQUEST.test(word)) return true;
  const end = word.split(/\.{2,3}/).at(-1) || "HEAD";
  const commit = git("rev-parse", "--verify", "--quiet", `${end}^{commit}`);
  if (commit.status !== 0) return false;
  return git("merge-base", "--is-ancestor", commit.stdout.trim(), "HEAD").status !== 0;
}

/** Whether a review with these arguments reads something other than the
 * checked-out branch. Words that name nothing leave it the target. */
function reviewsOther(args: string): boolean {
  return args
    .split(/\s+/)
    .filter((word, i, words) => !word.startsWith("-") && words[i - 1] !== "--max-findings")
    .some(namesOther);
}

/** Why the review may not start, or null when nothing conflicts. */
function refusal(): string | null {
  const { status, stdout, stderr, error } = spawnSync(CHECK, { encoding: "utf8" });
  if (status === 0) return null;
  const why =
    status === 1
      ? "This branch conflicts with origin/main. Merge it with the `git-upstream-sync` skill" +
        " and commit the resolution, then start the review."
      : "tools/merge-conflicts.sh failed, so whether this branch conflicts with origin/main is" +
        " unknown. Fix that, then start the review.";
  return `${why}\n\n${error?.message ?? stdout + stderr}`.trim();
}

const payload = await readPayload();
const starting = payload.hook_event_name !== "PostToolUse" ? invocation(payload) : null;
if (starting?.skill === "code-review" && !reviewsOther(starting.args)) {
  const reason = refusal();
  if (reason) {
    const typed = payload.hook_event_name === "UserPromptSubmit";
    process.stdout.write(typed ? JSON.stringify({ decision: "block", reason }) : denial(reason));
  }
}
