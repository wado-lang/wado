#!/usr/bin/env -S mise x -- node
// Hands the findings of a review run, /code-review or /eddy, to the skill that
// answers them.

import { type HookPayload, invokesSkill, readPayload } from "./skill-invocation.mts";

const REVIEWERS = ["code-review", "eddy"];

const REMINDER =
  "The findings of this review are claims to answer, not a task list. Once the review" +
  " reports, invoke the `code-review-response` skill and follow its steps from step 1.";

export function followUpContext(payload: HookPayload | null): string | null {
  return REVIEWERS.some((skill) => invokesSkill(payload, skill)) ? REMINDER : null;
}

if (import.meta.main) {
  const payload = await readPayload();
  const context = followUpContext(payload);
  if (context) {
    process.stdout.write(
      JSON.stringify({
        hookSpecificOutput: {
          hookEventName: payload.hook_event_name,
          additionalContext: context,
        },
      }),
    );
  }
}
