#!/usr/bin/env node
// Whether HEAD only bumps the version of a base commit, as the release pull
// request tagpr keeps open does. CI runs no test for such a change.
//
//   release_pr.ts <base>
import { execFileSync } from 'node:child_process';

const WORKSPACE = 'wado-workspace.toml';
const VERSION_FILES = [
  'Cargo.toml',
  'Cargo.lock',
  'wado-run-webgpu/Cargo.lock',
  WORKSPACE,
];
const CHANGELOG = 'CHANGELOG.md';

/** A file's text on either side, null where the file is not there. */
export type Change = { before: string | null; after: string | null };

function workspaceVersion(manifest: string): string {
  const version = manifest.match(/^version = "([^"]+)"$/m);
  if (!version) throw new Error('wado-workspace.toml states no version');
  return version[1];
}

/**
 * Whether the change to `paths` moves the workspace to another version and does
 * nothing else. It reads no path a release does not touch: a submodule's has no
 * text to read.
 */
export function isVersionBump(paths: string[], read: (path: string) => Change): boolean {
  if (!paths.includes(WORKSPACE)) return false;
  if (!paths.every((path) => path === CHANGELOG || VERSION_FILES.includes(path))) return false;
  const workspace = read(WORKSPACE);
  if (!workspace.before || !workspace.after) return false;
  const before = `version = "${workspaceVersion(workspace.before)}"`;
  const after = `version = "${workspaceVersion(workspace.after)}"`;
  return paths.filter((path) => path !== CHANGELOG).every((path) => {
    const change = read(path);
    if (change.before === null || change.after === null) return false;
    const old = change.before.split('\n');
    const now = change.after.split('\n');
    return old.length === now.length
      && old.every((line, i) => line === now[i] || (line === before && now[i] === after));
  });
}

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
}

/** The text of `path` at `commit`, null where it is not there. */
function textAt(commit: string, path: string): string | null {
  return git('ls-tree', '--name-only', commit, path) === '' ? null : git('show', `${commit}:${path}`);
}

if (import.meta.main) {
  const base = process.argv[2];
  if (!base) throw new Error('usage: release_pr.ts <base>');
  const paths = git('diff', '--name-only', '--no-renames', base, 'HEAD').split('\n').filter(Boolean);
  console.log(isVersionBump(paths, (path) => ({ before: textAt(base, path), after: textAt('HEAD', path) })));
}
