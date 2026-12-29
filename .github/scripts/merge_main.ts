#!/usr/bin/env node
// Merges `main` into each open pull request that conflicts with it only in
// files CI's tidy job writes again. GitHub runs no custom merge driver, so it
// refuses such a conflict, though nobody has a decision to make in it.
//
// `.gitattributes` names those files: they merge as `regenerated`, which takes
// main's copy. The push starts tidy, which writes them for the merged sources.
//
//   merge_main.ts          print what it would merge
//   merge_main.ts --push   push each merge to its pull request's branch
import { execFileSync, spawnSync } from 'node:child_process';

const MAIN = 'origin/main';

// What GitHub does, and what `mise run setup-git` configures.
const AS_TEXT = 'git merge-file %A %O %B';
const TAKE_MAIN = 'cp %B %A';

export type Outcome = { kind: 'clean' | 'conflict' } | { kind: 'merge'; tree: string };

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8' }).trim();
}

/** The tree of `main` merged into `head`, or null where they conflict. */
function mergeTree(head: string, main: string, regenerated: string): string | null {
  const args = ['-c', `merge.regenerated.driver=${regenerated}`, 'merge-tree', '--write-tree', '--no-messages'];
  const { status, stdout, stderr } = spawnSync('git', [...args, head, main], {
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  });
  if (status === 0) return stdout.trim();
  if (status === 1) return null;
  throw new Error(`git merge-tree ${head} ${main}: ${stderr}`);
}

/** What `head` needs from `main`: nothing, the merge given, or a person. */
export function outcomeOf(head: string, main: string): Outcome {
  if (mergeTree(head, main, AS_TEXT) !== null) return { kind: 'clean' };
  const tree = mergeTree(head, main, TAKE_MAIN);
  return tree === null ? { kind: 'conflict' } : { kind: 'merge', tree };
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
