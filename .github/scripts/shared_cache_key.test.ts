import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const workflows = new URL('../workflows/', import.meta.url);

/** What rust-cache keys a cache by: every variable whose name starts so. */
const keyed = /^(CARGO|CC|CFLAGS|CXX|CMAKE|RUST)/;

/** The names the `env` of a workflow and of its jobs set, a step's left out. */
function envNames(yaml: string): string[] {
  const names: string[] = [];
  let within: number | null = null;
  for (const line of yaml.split('\n')) {
    const indent = line.search(/[^ ]/);
    if (indent < 0 || line[indent] === '#') continue;
    if (within !== null && indent <= within) within = null;
    if (within !== null) names.push(line.trim().split(':')[0]);
    if (/^(| {4})env:$/.test(line)) within = indent;
  }
  return names;
}

test('no variable keeps a job from the shared Rust cache', () => {
  // cargo-cache.yml fills it with this one set.
  const filled = ['CARGO_TERM_COLOR'];
  const readers = readdirSync(workflows).filter((file) => readFileSync(new URL(file, workflows), 'utf8').includes('uses: ./.github/actions/setup'));
  assert.ok(readers.includes('ci.yml'));
  for (const file of readers) {
    const names = envNames(readFileSync(new URL(file, workflows), 'utf8'));
    assert.deepEqual([...new Set(names.filter((name) => keyed.test(name)))], filled, file);
  }
});
