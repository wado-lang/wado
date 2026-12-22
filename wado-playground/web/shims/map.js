// The interfaces the browser backs, each with the module that serves it,
// relative to web/. jco leaves every other import unresolved, which a blob
// module cannot load.
export const SHIMS = {
  "core:message/*": "shims/message.js",
  "wasi:cli/*": "vendor/preview3-shim/cli.js",
  "wasi:filesystem/*": "vendor/preview3-shim/filesystem.js",
  "wasi:random/*": "shims/random.js",
  "wasi:clocks/*": "shims/clocks.js",
  "wasi:webgpu/*": "shims/webgpu.js",
};

/** jco's `map` option, resolving each shim against the page at `base`. */
export function shimMap(base) {
  return Object.fromEntries(Object.entries(SHIMS).map(([spec, file]) => [spec, `${new URL(file, base).href}#*`]));
}
