// The WASI interfaces the browser backs, each with the shim that serves it.
// jco leaves every other import unresolved, which a blob module cannot load.
const SHIMS = {
  "wasi:cli/*": "cli.js",
  "wasi:random/*": "random.js",
  "wasi:clocks/*": "clocks.js",
};

/** jco's `map` option, resolving each shim against the page at `base`. */
export function shimMap(base) {
  return Object.fromEntries(
    Object.entries(SHIMS).map(([spec, file]) => [spec, `${new URL(`./shims/${file}`, base).href}#*`]),
  );
}
