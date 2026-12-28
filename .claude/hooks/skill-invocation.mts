// A skill reaches a session two ways: the user types `/name` (UserPromptSubmit),
// or the model calls it (PreToolUse and PostToolUse > Skill). Both name the
// skill here.

export type HookPayload = {
  hook_event_name?: string;
  session_id?: string;
  stop_hook_active?: boolean;
  prompt?: string;
  tool_name?: string;
  tool_input?: { skill?: string; args?: string };
};

export type Invocation = { skill: string; args: string };

// A typed name runs to the end of its word, so `/distill/foo` names no skill.
const TYPED = /^\s*\/([\w:.-]+)(?=\s|$)([^]*)/;

// The payload is parsed JSON, so a declared field is a claim about its shape.
// Anything but a string names no skill, and a plugin prefix is not part of one.
function invoked(skill: unknown, args: unknown): Invocation | null {
  if (typeof skill !== "string") return null;
  return { skill: skill.replace(/^.*:/, ""), args: typeof args === "string" ? args.trim() : "" };
}

/** The skill a payload starts or has started, or null when it names none. */
export function invocation(payload: HookPayload | null): Invocation | null {
  switch (payload?.hook_event_name) {
    case "UserPromptSubmit": {
      if (typeof payload.prompt !== "string") return null;
      const [, skill, args] = TYPED.exec(payload.prompt) ?? [];
      return invoked(skill, args);
    }
    case "PreToolUse":
    case "PostToolUse":
      if (payload.tool_name !== "Skill") return null;
      return invoked(payload.tool_input?.skill, payload.tool_input?.args);
    default:
      return null;
  }
}

/** Whether the user typed `skill`, or the model's call of it has run. */
export function invokesSkill(payload: HookPayload | null, skill: string): boolean {
  return payload?.hook_event_name !== "PreToolUse" && invocation(payload)?.skill === skill;
}

export async function readPayload(): Promise<HookPayload> {
  let input = "";
  for await (const chunk of process.stdin) input += chunk;
  try {
    return JSON.parse(input) ?? {};
  } catch {
    return {};
  }
}
