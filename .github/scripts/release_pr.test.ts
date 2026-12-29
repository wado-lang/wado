import assert from 'node:assert/strict';
import { test } from 'node:test';
import { isVersionBump } from './release_pr.ts';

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
