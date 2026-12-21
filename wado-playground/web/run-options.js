// The contract on `run`'s options, shared with runner.js so a page refuses a
// malformed one as `run` does, without loading the compiler.

const isText = (v) => typeof v === "string" || v instanceof Uint8Array;
const isPlainObject = (v) =>
  typeof v === "object" && v !== null && [Object.prototype, null].includes(Object.getPrototypeOf(v));

/**
 * `{ "data/a.txt": … }` as the shim's tree of `{ dir }` and `{ source }`
 * entries, or null where `files` names no such tree: a value that is not
 * text, an empty, `.` or `..` segment, or a path that is also another's
 * directory.
 */
export function fileTree(files) {
  // Prototype-free, so a directory named `constructor` is not Object's.
  const newDir = () => ({ dir: Object.create(null) });
  const root = newDir();
  for (const [path, source] of Object.entries(files)) {
    const parts = path.split("/");
    if (!isText(source) || parts.some((s) => s === "" || s === "." || s === "..")) return null;
    const name = parts.pop();
    let dir = root.dir;
    for (const part of parts) {
      const entry = (dir[part] ??= newDir());
      if (!entry.dir) return null;
      dir = entry.dir;
    }
    if (name in dir) return null;
    dir[name] = { source };
  }
  return root;
}

/** The optimization levels, named as `wado`'s `-O` flag spells them. */
export const OPT_LEVELS = ["O0", "O1", "O2", "O3", "Os"];

const RUN_OPTIONS = {
  source: (v) => typeof v === "string",
  optLevel: (v) => OPT_LEVELS.includes(v),
  stdin: isText,
  args: (v) => Array.isArray(v) && v.every((a) => typeof a === "string"),
  files: (v) => isPlainObject(v) && fileTree(v) !== null,
  onEvent: (v) => typeof v === "function",
};

/** Throw a `TypeError` naming each option `run` refuses. */
export function checkRunOptions(options) {
  const invalid = Object.entries(RUN_OPTIONS).filter(([key, valid]) => !valid(options[key]));
  if (invalid.length) throw new TypeError(`run: invalid ${invalid.map(([key]) => key).join(", ")}`);
}
