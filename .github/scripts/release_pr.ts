#!/usr/bin/env node
// CI for the release pull request tagpr keeps open. It changes nothing but the
// version, so it takes the result of the `main` commit it stands on instead of
// running the tests again.
//
//   release_pr.ts is-bump <base>   print whether HEAD only bumps the version of <base>
//   release_pr.ts check <base>     fail unless CI passed on the `main` commit <base>
//   release_pr.ts recheck          rerun a release pull request's failed `check`
import { execFileSync } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';

const VERSION_FILES = [
  'Cargo.toml',
  'Cargo.lock',
  'wado-run-webgpu/Cargo.lock',
  'wado-workspace.toml',
];
const CHANGELOG = 'CHANGELOG.md';
const RELEASE_BRANCH = 'tagpr-from-';

// The jobs of ci.yml this reads, by the names it gives them.
const GATE_JOB = 'Test';
const TEST_JOB = 'Test (Rust)';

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

export type Run = { id: number; head_sha: string; status: string; conclusion: string | null };
export type Job = { name: string; status: string; conclusion: string | null };

/**
 * Why `base` is not known to pass, or null when it is. `runs` are CI's on
 * `main`, newest first. A run that skipped its tests, for a change to Markdown
 * alone, leaves the answer to the commit before it.
 */
export function whyUntested(base: string, runs: Run[], jobsOf: (run: Run) => Job[]): string | null {
  const start = runs.findIndex((run) => run.head_sha === base);
  if (start < 0) return `CI has no recent run on main for ${base}`;
  for (const run of runs.slice(start)) {
    if (run.conclusion !== 'success') {
      return `CI on main is ${run.conclusion ?? run.status} for ${run.head_sha}`;
    }
    const tests = jobsOf(run).find((job) => job.name === TEST_JOB);
    if (!tests) throw new Error(`run ${run.id} has no job named ${TEST_JOB}`);
    if (tests.conclusion === 'success') return null;
  }
  return `no recent run on main up to ${base} ran the tests`;
}

/** What a pass on `main` asks of the release pull request's `run`. */
export function recheckOf(run: Run, jobs: Job[]): 'rerun' | 'wait' | 'leave' {
  if (run.conclusion === null) {
    // A gate that has started may have read `main` before the pass. One that
    // has not reads the pass itself.
    const gate = jobs.find((job) => job.name === GATE_JOB);
    return gate?.status === 'in_progress' || gate?.status === 'completed' ? 'wait' : 'leave';
  }
  if (run.conclusion !== 'failure') return 'leave';
  // Only where `check` is all that failed, so that the rerun repeats no test.
  const failed = jobs.filter((j) => j.conclusion !== 'success' && j.conclusion !== 'skipped');
  const gateAlone = failed.length === 1 && failed[0].name === GATE_JOB && failed[0].conclusion === 'failure';
  return gateAlone ? 'rerun' : 'leave';
}

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
}

function api<T>(path: string, ...args: string[]): T {
  const repo = process.env.GITHUB_REPOSITORY;
  const out = execFileSync('gh', ['api', `repos/${repo}/${path}`, ...args], {
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  });
  return (out.trim() === '' ? null : JSON.parse(out)) as T;
}

function jobsOf(run: Run): Job[] {
  return api<{ jobs: Job[] }>(`actions/runs/${run.id}/jobs?per_page=100`).jobs;
}

function ciRuns(query: string): Run[] {
  return api<{ workflow_runs: Run[] }>(`actions/workflows/ci.yml/runs?${query}`).workflow_runs;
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

/** The newest CI run on `sha` if it is to be rerun, once it need not be waited for. */
async function runToRerun(sha: string): Promise<Run | null> {
  for (;;) {
    const [run] = ciRuns(`event=pull_request&head_sha=${sha}&per_page=1`);
    const action = run ? recheckOf(run, jobsOf(run)) : 'leave';
    if (action !== 'wait') return action === 'rerun' ? run : null;
    await sleep(5_000); // the workflow job's timeout bounds the wait
  }
}

async function recheck(): Promise<void> {
  type Pull = { number: number; head: { ref: string; sha: string; repo: { full_name: string } | null } };
  const releases = api<Pull[]>('pulls?state=open&base=main&per_page=100').filter((pull) =>
    pull.head.ref.startsWith(RELEASE_BRANCH)
    && pull.head.repo?.full_name === process.env.GITHUB_REPOSITORY);
  for (const pull of releases) {
    const run = await runToRerun(pull.head.sha);
    if (run) {
      api(`actions/runs/${run.id}/rerun-failed-jobs`, '-X', 'POST');
      console.log(`#${pull.number}: rerunning ${GATE_JOB}`);
    } else {
      console.log(`#${pull.number}: nothing to rerun`);
    }
  }
}

async function main(command: string | undefined, base: string | undefined): Promise<void> {
  if (command === 'is-bump' && base) {
    console.log(isVersionBump(changesSince(base)));
  } else if (command === 'check' && base) {
    const why = whyUntested(base, ciRuns('event=push&branch=main&per_page=100'), jobsOf);
    if (why) {
      console.error(`${why}. This check reruns once CI passes on main.`);
      process.exit(1);
    }
    console.log(`CI passed on main for ${base}`);
  } else if (command === 'recheck') {
    await recheck();
  } else {
    throw new Error('usage: release_pr.ts is-bump <base> | check <base> | recheck');
  }
}

if (import.meta.main) await main(process.argv[2], process.argv[3]);
