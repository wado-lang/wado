#!/usr/bin/env node
// Whether HEAD only bumps the version of a base commit, as the release pull
// request tagpr keeps open does. CI runs no test for such a change.
//
//   release_pr.ts <base>
import { execFileSync } from 'node:child_process';

const VERSION_FILES = [
  'Cargo.toml',
  'Cargo.lock',
  'wado-run-webgpu/Cargo.lock',
  'wado-workspace.toml',
];
const CHANGELOG = 'CHANGELOG.md';

/** A file's text on either side, null where the file is not there. */
export type Change = { path: string; before: string | null; after: string | null };

function workspaceVersion(manifest: string): string {
  const version = manifest.match(/^version = "([^"]+)"$/m);
  if (!version) throw new Error('wado-workspace.toml states no version');
  return version[1];
}

/** Whether `changes` move the workspace to another version and do nothing else. */
export function isVersionBump(changes: Change[]): boolean {
  const workspace = changes.find((c) => c.path === 'wado-workspace.toml');
  if (!workspace?.before || !workspace.after) return false;
  const before = `version = "${workspaceVersion(workspace.before)}"`;
  const after = `version = "${workspaceVersion(workspace.after)}"`;
  return changes.every((change) => {
    if (change.path === CHANGELOG) return true;
    if (!VERSION_FILES.includes(change.path)) return false;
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

function changesSince(base: string): Change[] {
  const lines = git('diff', '--name-status', '--no-renames', base, 'HEAD').split('\n').filter(Boolean);
  return lines.map((line) => {
    const [status, path] = line.split('\t');
    return {
      path,
      before: status === 'A' ? null : git('show', `${base}:${path}`),
      after: status === 'D' ? null : git('show', `HEAD:${path}`),
    };
  });
}

if (import.meta.main) {
  const base = process.argv[2];
  if (!base) throw new Error('usage: release_pr.ts <base>');
  console.log(isVersionBump(changesSince(base)));
}
