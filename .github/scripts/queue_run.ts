// Decides what a push to main leaves to CI. The merge queue has tested the
// commit main moves to, so main's run takes over what the queue's run made
// instead of making it again, unless that run lacks something main must save.
//
// Usage: node .github/scripts/queue_run.ts
//
// Reads REPO, GITHUB_SHA and BEFORE_SHA, and prints step outputs:
//
//   base=<sha>  what main's run compares the commit with
//   run=<id>    the queue's run to take over; absent where main runs CI itself

import { execFileSync } from 'node:child_process';

type Gh = (path: string) => any;
/** The paths that differ between `base` and the pushed commit, or null where `base` cannot be read. */
type ChangedSince = (base: string) => string[] | null;

// What the caches that only main saves are keyed by: the Rust caches, and the
// PJRT plugins. ci.yml names each cache and its commands.
const CACHE_KEYS =
  /(^|\/)(Cargo\.(toml|lock)|rust-toolchain\.toml)$|^(\.cargo\/config\.toml|\.github\/workflows\/ci\.yml|tools\/fetch-pjrt-plugin\.sh|wado-run-pjrt\/src\/main\.rs)$/;

export function decide(gh: Gh, changedSince: ChangedSince, head: string, before: string): { base: string; run?: number } {
  // Not the commit before this push: GitHub cancels a run that waits when a
  // newer push arrives, and what it would have done is then this run's to do.
  const passed = gh(`actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=1`).workflow_runs;
  const base: string = passed[0]?.head_sha ?? before;
  const changed = changedSince(base);
  if (changed === null || changed.some((path) => CACHE_KEYS.test(path))) return { base };
  for (const { id } of gh(`actions/workflows/ci.yml/runs?event=merge_group&head_sha=${head}`).workflow_runs) {
    // The queue merges on this job, before its run is marked completed.
    const jobs: { name: string; conclusion: string }[] = gh(`actions/runs/${id}/jobs?per_page=100`).jobs;
    if (!jobs.some((job) => job.name === 'Test' && job.conclusion === 'success')) continue;
    // A run that built nothing compared the commit with the entry ahead of it
    // alone, and has nothing of what that entry changed.
    const artifacts: { name: string }[] = gh(`actions/runs/${id}/artifacts?per_page=100`).artifacts;
    if (artifacts.some((artifact) => artifact.name === 'prebuilt-wado')) return { base, run: id };
  }
  return { base };
}

if (import.meta.main) {
  const { REPO, GITHUB_SHA, BEFORE_SHA } = process.env as Record<string, string>;
  const gh: Gh = (path) => JSON.parse(execFileSync('gh', ['api', `repos/${REPO}/${path}`], { encoding: 'utf8', maxBuffer: 1 << 28 }));
  const changedSince: ChangedSince = (base) => {
    try {
      execFileSync('git', ['fetch', '--quiet', '--no-tags', '--depth=1', 'origin', base], { stdio: ['ignore', 'ignore', 'inherit'] });
    } catch {
      return null;
    }
    return execFileSync('git', ['diff', '--name-only', '-z', base, GITHUB_SHA], { encoding: 'utf8', maxBuffer: 1 << 28 }).split('\0').filter(Boolean);
  };
  const { base, run } = decide(gh, changedSince, GITHUB_SHA, BEFORE_SHA);
  console.log(`base=${base}`);
  if (run !== undefined) console.log(`run=${run}`);
}
