import assert from 'node:assert/strict';
import { test } from 'node:test';
import { decide } from './queue_run.ts';

/** GitHub as it answers when run 7 of the queue tested `head`. */
const github =
  ({ test = 'success', artifacts = ['prebuilt-wado'], passed = ['base'] } = {}) =>
  (path: string): any => {
    if (path.includes('event=push')) return { workflow_runs: passed.map((head_sha) => ({ head_sha })) };
    if (path.includes('event=merge_group')) return { workflow_runs: path.includes('head_sha=head') ? [{ id: 7 }] : [] };
    if (path.includes('/jobs')) return { jobs: [{ name: 'Test', conclusion: test }] };
    if (path.includes('/artifacts')) return { artifacts: artifacts.map((name) => ({ name })) };
    throw new Error(path);
  };
const changes = (...paths: string[]) => () => paths;

test("the queue's run for the same commit is taken over", () => {
  assert.deepEqual(decide(github(), changes('wado-compiler/src/lib.rs'), 'head', 'before'), { base: 'base', run: 7 });
});

test("a commit that came around the queue is main's to test", () => {
  assert.deepEqual(decide(github(), changes('a.rs'), 'other', 'before'), { base: 'base' });
  assert.deepEqual(decide(github({ test: 'failure' }), changes('a.rs'), 'head', 'before'), { base: 'base' });
});

test("the comparison starts from main's last passed run, not the last push", () => {
  const compared: string[] = [];
  const changedSince = (base: string) => (compared.push(base), base === 'base' ? ['Cargo.lock'] : ['a.rs']);
  assert.deepEqual(decide(github(), changedSince, 'head', 'before'), { base: 'base' });
  assert.deepEqual(compared, ['base']);
  assert.deepEqual(decide(github({ passed: [] }), changes('a.rs'), 'head', 'before'), { base: 'before', run: 7 });
});

test('a change to what a cache only main saves is keyed by runs everything', () => {
  for (const path of ['wado-run-webgpu/Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml', '.github/workflows/ci.yml', 'tools/fetch-pjrt-plugin.sh', 'wado-run-pjrt/src/main.rs']) {
    assert.deepEqual(decide(github(), changes(path), 'head', 'before'), { base: 'base' }, path);
  }
});

test('a queue run that built nothing is not taken over', () => {
  assert.deepEqual(decide(github({ artifacts: [] }), changes('a.rs', 'b.md'), 'head', 'before'), { base: 'base' });
});

test('a base that cannot be read runs everything', () => {
  assert.deepEqual(decide(github(), () => null, 'head', 'before'), { base: 'base' });
});
