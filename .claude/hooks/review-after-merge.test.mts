// mise run test-hooks
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { refusal, reviewsBranch } from "./review-after-merge.mts";
import { type HookPayload } from "./skill-invocation.mts";

const CHECK = join(import.meta.dirname, "../../tools/merge-conflicts.sh");

const review = (args?: unknown, skill = "code-review") =>
  ({
    hook_event_name: "PreToolUse",
    tool_name: "Skill",
    tool_input: { skill, args },
  }) as HookPayload;

test("a review of the branch is checked", () => {
  for (const args of [
    undefined,
    "",
    "high",
    "high origin/main...HEAD",
    "--fix HEAD~2",
    "high --max-findings 5",
  ]) {
    assert.ok(reviewsBranch(review(args)), String(args));
  }
});

test("a review of something else is not", () => {
  for (const args of ["3275", "high some-branch", "wado-compiler/src/name.rs"]) {
    assert.equal(reviewsBranch(review(args)), false, args);
  }
  assert.equal(reviewsBranch(review("high", "distill")), false);
  assert.equal(reviewsBranch({ ...review("high"), hook_event_name: "PostToolUse" }), false);
});

test("only a check that passed lets the review start", () => {
  assert.equal(refusal(0, "oid"), null);
  assert.match(refusal(1, "oid\na.txt") ?? "", /conflicts with origin\/main[^]*a\.txt/);
  assert.match(refusal(2, "no route") ?? "", /failed[^]*no route/);
  assert.match(refusal(null, "ENOENT") ?? "", /failed/);
});

test("the check reports a conflict, a clean merge and its own failure apart", () => {
  const root = mkdtempSync(join(tmpdir(), "merge-conflicts-"));
  const git = (...args: string[]) =>
    execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.com", ...args], {
      cwd: root,
      stdio: "pipe",
    });
  const commit = (text: string) => {
    writeFileSync(join(root, "a.txt"), text);
    git("add", "a.txt");
    git("commit", "-qm", text);
  };
  const check = () => spawnSync(CHECK, { cwd: root, encoding: "utf8" });
  try {
    git("init", "-q", "-b", "main");
    git("remote", "add", "origin", root);
    commit("base");
    git("checkout", "-qb", "topic");
    commit("topic");
    assert.equal(check().status, 0);

    git("checkout", "-q", "main");
    commit("main");
    git("checkout", "-q", "topic");
    const conflict = check();
    assert.equal(conflict.status, 1);
    assert.match(conflict.stdout, /^a\.txt$/m);

    git("remote", "set-url", "origin", join(root, "absent"));
    assert.equal(check().status, 2);
  } finally {
    rmSync(root, { recursive: true });
  }
});
