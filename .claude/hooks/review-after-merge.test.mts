// mise run test-hooks
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { type HookPayload } from "./skill-invocation.mts";

const HOOK = join(import.meta.dirname, "review-after-merge.mts");

// `topic` is checked out and conflicts with `main`; `other` does not.
const root = mkdtempSync(join(tmpdir(), "review-after-merge-"));
after(() => rmSync(root, { recursive: true }));

function git(...args: string[]) {
  const who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
  execFileSync("git", [...who, ...args], { cwd: root, stdio: "pipe" });
}

function commit(file: string, text: string) {
  writeFileSync(join(root, file), text);
  git("add", file);
  git("commit", "-qm", text);
}

git("init", "-q", "-b", "main");
git("remote", "add", "origin", root);
commit("a.txt", "base");
git("checkout", "-qb", "other");
commit("b.txt", "other");
git("checkout", "-qb", "topic", "main");
commit("a.txt", "topic");
git("checkout", "-q", "main");
commit("a.txt", "main");
git("fetch", "-q", "origin");
git("remote", "set-head", "origin", "main");
git("checkout", "-q", "topic");

const called = (args?: unknown, skill = "code-review") =>
  ({
    hook_event_name: "PreToolUse",
    tool_name: "Skill",
    tool_input: { skill, args },
  }) as HookPayload;
const typed = (prompt: string): HookPayload => ({ hook_event_name: "UserPromptSubmit", prompt });

/** What the hook prints for the call, parsed, or null when it prints nothing. */
function run(payload: HookPayload) {
  const { status, stdout, stderr } = spawnSync(process.execPath, [HOOK], {
    cwd: root,
    input: JSON.stringify(payload),
    encoding: "utf8",
  });
  assert.equal(status, 0, stderr);
  return stdout === "" ? null : JSON.parse(stdout);
}

const CONFLICT = /conflicts with origin\/main[^]*a\.txt/;

test("a review of the conflicting branch is refused", () => {
  for (const args of [
    undefined,
    "",
    "high",
    "high origin/main...HEAD",
    "high origin/main...",
    "high origin/main...@",
    "high topic",
    "--fix HEAD~1",
    "high --max-findings 5",
    "high focus on the parser",
  ]) {
    const output = run(called(args))?.hookSpecificOutput;
    assert.equal(output?.permissionDecision, "deny", String(args));
    assert.match(output.permissionDecisionReason, CONFLICT);
  }
});

test("a review the user types is refused the same", () => {
  for (const prompt of ["/code-review", "/code-review high origin/main...HEAD"]) {
    const output = run(typed(prompt));
    assert.equal(output?.decision, "block", prompt);
    assert.match(output.reason, CONFLICT);
  }
});

test("a review of something else starts", () => {
  for (const args of [
    "3275",
    "https://github.com/o/r/pull/12",
    "high other",
    "high origin/HEAD...other",
  ]) {
    assert.equal(run(called(args)), null, args);
  }
  assert.equal(run(typed("/code-review high other")), null);
  assert.equal(run(called("high", "distill")), null);
  assert.equal(run(typed("run /code-review high")), null);
  assert.equal(run({ ...called("high"), hook_event_name: "PostToolUse" }), null);
});

test("a review waits for a check that failed, and starts once one passes", () => {
  git("remote", "set-url", "origin", join(root, "absent"));
  const failed = run(called("high"))?.hookSpecificOutput;
  assert.match(failed?.permissionDecisionReason, /merge-conflicts\.sh failed/);

  git("remote", "set-url", "origin", root);
  git("checkout", "-q", "other");
  assert.equal(run(called("high")), null);
});
