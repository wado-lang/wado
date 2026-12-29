#!/usr/bin/env node
// Merges `main` into each open pull request that conflicts with it only in
// files CI's tidy job writes again. GitHub runs no custom merge driver, so it
// refuses such a conflict, though nobody has a decision to make in it.
//
// `.gitattributes` names those files: they merge as `regenerated`. The merge
// takes what main has, and the push starts tidy, which writes them for the
// merged sources.
//
//   merge_main.ts          print what it would merge
//   merge_main.ts --push   push each merge to its pull request's branch
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const MAIN = 'origin/main';

// Merges a regenerated file as text, as GitHub does, whatever driver the clone
// configures.
const AS_TEXT = 'merge.regenerated.driver=git merge-file %A %O %B';

export type Outcome = { kind: 'clean' | 'conflict' } | { kind: 'merge'; tree: string };

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8' }).trim();
}

/** The fields `git` prints ended by NUL. */
function fields(args: string[], input = '', env = process.env): string[] {
  return execFileSync('git', args, { encoding: 'utf8', input, env, maxBuffer: 256 * 1024 * 1024 })
    .split('\0').slice(0, -1);
}

/** `main` merged into `head`: the tree, the paths left in conflict, and whether
 * it is clean, since a directory rename can conflict in no one path. */
function mergeTree(head: string, main: string): { clean: boolean; tree: string; conflicts: string[] } {
  const args = ['-c', AS_TEXT, 'merge-tree', '--write-tree', '--no-messages', '--name-only', '-z', head, main];
  const { status, stdout, stderr } = spawnSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  if (status !== 0 && status !== 1) throw new Error(`git merge-tree ${head} ${main}: ${stderr}`);
  const [tree, ...conflicts] = stdout.split('\0').filter(Boolean);
  return { clean: status === 0, tree, conflicts };
}

function areRegenerated(paths: string[]): boolean {
  const attributes = fields(['check-attr', '-z', '--stdin', 'merge'], paths.map((path) => `${path}\0`).join(''));
  // Each path prints as itself, the attribute's name and its value.
  return attributes.every((value, i) => i % 3 !== 2 || value === 'regenerated');
}

/** `tree` with each of `paths` as `main` has it, absent where main has none. */
function takeMain(tree: string, main: string, paths: string[]): string {
  const taken = new Set(paths);
  const removed = paths.map((path) => `0 ${'0'.repeat(40)}\t${path}`);
  const kept = fields(['ls-tree', '-r', '-z', main]).filter((entry) => taken.has(entry.slice(entry.indexOf('\t') + 1)));
  const dir = mkdtempSync(join(tmpdir(), 'merge-main-index-'));
  try {
    const env = { ...process.env, GIT_INDEX_FILE: join(dir, 'index') };
    fields(['read-tree', tree], '', env);
    fields(['update-index', '-z', '--index-info'], [...removed, ...kept].map((entry) => `${entry}\0`).join(''), env);
    // A blobless clone lacks most blobs, and would fetch them one by one.
    return execFileSync('git', ['write-tree', '--missing-ok'], { encoding: 'utf8', env }).trim();
  } finally {
    rmSync(dir, { recursive: true });
  }
}

/** What `head` needs from `main`: nothing, the merge given, or a person. */
export function outcomeOf(head: string, main: string): Outcome {
  const { clean, tree, conflicts } = mergeTree(head, main);
  if (clean) return { kind: 'clean' };
  if (conflicts.length === 0 || !areRegenerated(conflicts)) return { kind: 'conflict' };
  return { kind: 'merge', tree: takeMain(tree, main, conflicts) };
}

type Pull = { number: number; head: { ref: string; sha: string; repo: { full_name: string } | null } };

function openPulls(): Pull[] {
  const repo = process.env.GITHUB_REPOSITORY;
  const path = `repos/${repo}/pulls?state=open&base=main&per_page=100`;
  const pulls: Pull[] = JSON.parse(execFileSync('gh', ['api', path], {
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  }));
  // A fork's branch cannot be pushed to from here.
  return pulls.filter((pull) => pull.head.repo?.full_name === repo);
}

function main(push: boolean): void {
  for (const { number, head } of openPulls()) {
    git('fetch', '--quiet', '--no-recurse-submodules', 'origin', head.sha);
    const outcome = outcomeOf(head.sha, MAIN);
    if (outcome.kind !== 'merge') {
      console.log(`#${number}: ${outcome.kind}`);
      continue;
    }
    const message = `Merge branch 'main' into ${head.ref}`;
    const commit = git('commit-tree', outcome.tree, '-p', head.sha, '-p', MAIN, '-m', message);
    console.log(`#${number}: merge ${commit}`);
    if (!push) continue;
    // Rejected where the branch has moved on, as somebody is working on it.
    const pushed = spawnSync('git', ['push', 'origin', `${commit}:refs/heads/${head.ref}`], { stdio: 'inherit' });
    if (pushed.status !== 0) {
      console.log(`::error::#${number}: could not push the merge`);
      process.exitCode = 1;
    }
  }
}

if (import.meta.main) main(process.argv.includes('--push'));
