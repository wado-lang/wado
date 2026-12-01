// The contract on `run`'s options, shared with runner.js so a page refuses a
// malformed one as `run` does, without loading the compiler.

const isText = (v) => typeof v === "string" || v instanceof Uint8Array;
const isRelativePath = (p) => p.split("/").every((s) => s !== "" && s !== "." && s !== "..");
/** `a/b/c` → `["a", "a/b"]`. */
function parentDirs(p) {
  const segments = p.split("/");
  return segments.slice(1).map((_, i) => segments.slice(0, i + 1).join("/"));
}

const RUN_OPTIONS = {
  source: (v) => typeof v === "string",
  stdin: isText,
  args: (v) => Array.isArray(v) && v.every((a) => typeof a === "string"),
  files: (v) =>
    typeof v === "object" &&
    v !== null &&
    Object.entries(v).every(([p, data]) => isRelativePath(p) && isText(data) && !parentDirs(p).some((d) => Object.hasOwn(v, d))),
  onEvent: (v) => typeof v === "function",
};

/** Throw a `TypeError` naming each option `run` refuses. */
export function checkRunOptions(options) {
  const invalid = Object.entries(RUN_OPTIONS).filter(([key, valid]) => !valid(options[key]));
  if (invalid.length) throw new TypeError(`run: invalid ${invalid.map(([key]) => key).join(", ")}`);
}
