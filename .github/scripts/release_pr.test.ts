import assert from 'node:assert/strict';
import { test } from 'node:test';
import { type Change, isVersionBump } from './release_pr.ts';

const workspace = {
  path: 'wado-workspace.toml',
  before: 'members = []\nversion = "0.0.1"\n',
  after: 'members = []\nversion = "0.0.2"\n',
};

function bumps(...changes: (Change & { path: string })[]): boolean {
  return isVersionBump(changes.map((c) => c.path), (path) => changes.find((c) => c.path === path)!);
}

test('a version bump touches version lines and the changelog', () => {
  const lock = {
    path: 'Cargo.lock',
    before: 'name = "wado-cli"\nversion = "0.0.1"\nname = "glob"\nversion = "1.0.0"\n',
    after: 'name = "wado-cli"\nversion = "0.0.2"\nname = "glob"\nversion = "1.0.0"\n',
  };
  const changelog = { path: 'CHANGELOG.md', before: '', after: '# v0.0.2\n' };
  assert.equal(bumps(workspace, lock, changelog), true);
  const dependency = { ...lock, after: lock.after.replace('1.0.0', '1.0.1') };
  assert.equal(bumps(workspace, dependency), false);
  const added = { ...lock, after: `${lock.after}name = "new"\n` };
  assert.equal(bumps(workspace, added), false);
  assert.equal(bumps(workspace, { ...lock, after: null }), false);
  assert.equal(bumps(changelog), false);
});

test('a path no release touches is not read', () => {
  // A submodule's commit is not in this repository, so reading it fails.
  const unreadable = () => assert.fail('read');
  assert.equal(isVersionBump(['wado-workspace.toml', 'vendor/wasmtime'], unreadable), false);
});
