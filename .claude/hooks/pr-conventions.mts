#!/usr/bin/env -S mise x -- node
// PreToolUse hook for the GitHub MCP pull request tools and for Bash: holds a
// pull request title to Conventional Commits wherever it is set, whether or not
// the model invoked the pull-request skill. The allowed types and the reminder
// are read from that skill, so the hook never drifts from it. A valid title
// passes with the skill body as a reminder; anything else is denied, including
// an input or a skill this hook cannot read.

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { type Arg, type Command, commands, denial, payloadCommand, readStdin } from "./shell-commands.mts";

const SKILL = join(dirname(fileURLToPath(import.meta.url)), "../skills/pull-request/SKILL.md");

type Decision = { allow: true; context: string } | { allow: false; reason: string };

/** The skill body, frontmatter stripped. */
export function conventions(skill: string): string {
  return skill.replace(/^---\n[\s\S]*?\n---\n/, "").trim();
}

/** The `- \`type\`` bullets of the skill's `## Title` section only, so a bullet
 * elsewhere never becomes a type. */
export function titleTypes(skill: string): string[] {
  const section = skill.split(/^## /m).find((s) => s.startsWith("Title\n")) ?? "";
  return [...section.matchAll(/^- `([a-z]+)!?`/gm)].map((m) => m[1]);
}

/** A title the call sets, or why the hook cannot tell which one it sets. */
type Title = { title: string } | { problem: string };

const ONE_TITLE = "Spell the title as one `--title <value>` of fixed text, the only form this hook reads.";

const SETS_TITLE = ["create", "new", "edit"];

/** What `gh pr create|new|edit` sets as its title, or null when it sets none.
 * gh's flag grammar (short clusters, `=` forms, the last repeat winning) is not
 * modelled: any spelling but one `--title <value>` written as fixed text, after
 * `gh pr [--repo <repo>]`, is refused instead. */
function ghTitle({ name, args }: Command): Title | null {
  if (name !== "gh" || args[0]?.value !== "pr") return null;
  let s = 1;
  while (args[s]?.value === "-R" || args[s]?.value === "--repo") s += 2;
  const sub = args[s]?.value ?? "";
  if (!SETS_TITLE.includes(sub)) {
    // A flag where the subcommand belongs leaves which one it is unknown.
    const unknown = sub.startsWith("-") && args.some((a) => SETS_TITLE.includes(a.value));
    return unknown ? { problem: ONE_TITLE } : null;
  }
  const rest = args.slice(s + 1);
  const other = rest.some(({ value }) => value.startsWith("--title=") || /^-[A-Za-z]*t/.test(value));
  const at = rest.flatMap((a, i) => (a.value === "--title" ? [i] : []));
  if (other || at.length > 1) return { problem: ONE_TITLE };
  if (at.length === 0) {
    return sub === "edit" ? null : { problem: `\`gh pr ${sub}\` without --title. ${ONE_TITLE}` };
  }
  const value = rest[at[0] + 1];
  if (value && expands(value)) return { problem: ONE_TITLE };
  return { title: value?.value ?? "" };
}

/** Whether the shell may expand part of `arg`, whose text is then unknown until
 * it runs. */
function expands({ raw }: Arg): boolean {
  return /[$`]/.test(raw) && !/^(title=)?'[^']*'$/.test(raw);
}

const ONE_FIELD =
  "Spell the title as one `-f title=<value>` or `--raw-field title=<value>` of fixed text, the only form this hook reads.";

/** What a `gh api` call to a pull request endpoint sets as its title, or null
 * when it sets none. As in `ghTitle`, a spelling this does not read is refused. */
function ghApiTitle({ name, args }: Command): Title | null {
  if (name !== "gh" || args[0]?.value !== "api") return null;
  const values = args.map((a) => a.value);
  const endpoint = values.find((v) => /^\/?repos\/.+\/pulls(\/[^/]+)?$/.test(v));
  if (!endpoint) return null;
  const method = values.flatMap((v, i) => {
    if (v === "-X" || v === "--method") return [values[i + 1] ?? ""];
    const joined = /^(?:-X|--method=)(.+)$/.exec(v);
    return joined ? [joined[1]] : [];
  });
  const input = values.some((v) => v === "--input" || v.startsWith("--input="));
  // `gh api` posts once it is given a field, unless told its method.
  const field = values.some((v) => /^(-[fF]|--(raw-)?field)/.test(v));
  if (method.length === 0 ? !field && !input : method.at(-1)?.toUpperCase() === "GET") return null;
  if (input) return { problem: `\`--input\` hides the title. ${ONE_FIELD}` };

  const set = args.flatMap((a, i) => (/^(-[fF]|--(raw-)?field=)?title=/.test(a.value) ? [i] : []));
  if (set.length === 0) {
    return endpoint.endsWith("/pulls") ? { problem: `A pull request without a title. ${ONE_FIELD}` } : null;
  }
  const at = set[0];
  const read = ["-f", "--raw-field"].includes(values[at - 1]) && values[at].startsWith("title=");
  if (set.length > 1 || !read || expands(args[at])) return { problem: ONE_FIELD };
  return { title: values[at].slice("title=".length) };
}

/** Every title the tool call would set. */
export function titles(input: string): Title[] {
  const payload = JSON.parse(input);
  if (payload.tool_name === "Bash") {
    return commands(payloadCommand(input))
      .map((command) => ghTitle(command) ?? ghApiTitle(command))
      .filter((t): t is Title => t !== null);
  }
  const fields = payload.tool_input ?? {};
  // An update that leaves the title alone sets none.
  if (payload.tool_name === "mcp__github__update_pull_request" && !("title" in fields)) return [];
  return [{ title: fields.title ?? "" }];
}

export function decide(set: Title[], skill: string): Decision {
  const types = titleTypes(skill);
  if (types.length === 0) {
    return { allow: false, reason: `pr-conventions.mts parsed no title types from ${SKILL}; fix the hook or the skill's list.` };
  }
  // The value excludes every JavaScript line terminator, so a title is one line.
  const pattern = new RegExp(`^(${types.join("|")})(\\([^)]+\\))?!?: [^\\r\\n\\u2028\\u2029]+$`);
  for (const t of set) {
    if ("problem" in t) return { allow: false, reason: `${t.problem}\n\n${conventions(skill)}` };
    if (!pattern.test(t.title)) {
      return {
        allow: false,
        reason: `PR title is not a one-line Conventional Commit: "${t.title}".\n\n${conventions(skill)}`,
      };
    }
  }
  return { allow: true, context: conventions(skill) };
}

if (import.meta.main) {
  const input = await readStdin();
  // A guard that throws must not let the pull request through. The skill is
  // read only for a call that sets a title, so a missing one blocks no other.
  let decision: Decision | null;
  try {
    const set = titles(input);
    decision = set.length === 0 ? null : decide(set, readFileSync(SKILL, "utf8"));
  } catch (error) {
    decision = { allow: false, reason: `pr-conventions.mts failed (${(error as Error).message}), so the call is denied.` };
  }
  if (decision?.allow) {
    process.stdout.write(
      JSON.stringify({ hookSpecificOutput: { hookEventName: "PreToolUse", additionalContext: decision.context } }),
    );
  } else if (decision) {
    process.stdout.write(denial(decision.reason));
  }
}
