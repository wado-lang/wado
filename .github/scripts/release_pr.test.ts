import assert from 'node:assert/strict';
import { test } from 'node:test';
import { type Job, type Run, isVersionBump, recheckOf, whyUntested } from './release_pr.ts';

const workspace = {
  path: 'wado-workspace.toml',
  before: 'members = []\nversion = "0.0.1"\n',
  after: 'members = []\nversion = "0.0.2"\n',
};

test('a version bump touches version lines and the changelog', () => {
  const lock = {
    path: 'Cargo.lock',
    before: 'name = "wado-cli"\nversion = "0.0.1"\nname = "glob"\nversion = "1.0.0"\n',
    after: 'name = "wado-cli"\nversion = "0.0.2"\nname = "glob"\nversion = "1.0.0"\n',
  };
  const changelog = { path: 'CHANGELOG.md', before: '', after: '# v0.0.2\n' };
  assert.equal(isVersionBump([workspace, lock, changelog]), true);
  const dependency = { ...lock, after: lock.after.replace('1.0.0', '1.0.1') };
  assert.equal(isVersionBump([workspace, dependency]), false);
  const added = { ...lock, after: `${lock.after}name = "new"\n` };
  assert.equal(isVersionBump([workspace, added]), false);
  const source = { path: 'wado-cli/src/main.rs', before: '', after: '' };
  assert.equal(isVersionBump([workspace, source]), false);
  assert.equal(isVersionBump([workspace, { ...lock, after: null }]), false);
  assert.equal(isVersionBump([changelog]), false);
});

const run = (id: number, conclusion: string | null): Run =>
  ({ id, head_sha: `sha${id}`, status: 'completed', conclusion });
const tests = (conclusions: Record<number, string>) => (r: Run): Job[] =>
  [{ name: 'Test (Rust)', status: 'completed', conclusion: conclusions[r.id] }];

test('the base passes when the run on it ran the tests and passed', () => {
  const runs = [run(3, 'failure'), run(2, 'success'), run(1, 'failure')];
  assert.equal(whyUntested('sha2', runs, tests({ 2: 'success' })), null);
  assert.match(whyUntested('sha3', runs, tests({})) ?? '', /failure for sha3/);
  assert.match(whyUntested('sha9', runs, tests({})) ?? '', /no recent run/);
  const pending = { ...run(4, null), status: 'in_progress' };
  assert.match(whyUntested('sha4', [pending], tests({})) ?? '', /in_progress/);
});

test('a run that skipped its tests defers to the commit before it', () => {
  const jobs = tests({ 2: 'skipped', 1: 'success' });
  assert.equal(whyUntested('sha2', [run(2, 'success'), run(1, 'success')], jobs), null);
  assert.match(whyUntested('sha2', [run(2, 'success'), run(1, 'failure')], jobs) ?? '', /sha1/);
  assert.match(whyUntested('sha2', [run(2, 'success')], jobs) ?? '', /ran the tests/);
});

const build = { name: 'Build (wado)', status: 'completed', conclusion: 'success' };
const gate = { name: 'Test', status: 'completed', conclusion: 'failure' };
const skipped = { name: 'Test (Rust)', status: 'completed', conclusion: 'skipped' };

test('only a run whose gate alone failed is rerun', () => {
  const failed = run(1, 'failure');
  assert.equal(recheckOf(failed, [build, skipped, gate]), 'rerun');
  assert.equal(recheckOf(failed, [build, { ...skipped, conclusion: 'failure' }, gate]), 'leave');
  assert.equal(recheckOf(failed, [build, skipped]), 'leave');
  assert.equal(recheckOf(run(1, 'cancelled'), [build, skipped, gate]), 'leave');
});

test('a run whose gate may have read main already is waited for', () => {
  const going = { ...run(1, null), status: 'in_progress' };
  const running = { ...gate, status: 'in_progress', conclusion: null };
  assert.equal(recheckOf(going, [build, skipped, running]), 'wait');
  assert.equal(recheckOf(going, [build, skipped, gate]), 'wait');
  assert.equal(recheckOf(going, [build, { ...running, status: 'queued' }]), 'leave');
  assert.equal(recheckOf(going, [build]), 'leave');
});
