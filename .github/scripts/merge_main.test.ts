import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { outcomeOf } from './merge_main.ts';

const back = process.cwd();
const repo = mkdtempSync(join(tmpdir(), 'merge-main-'));

function git(...args: string[]): string {
  return execFileSync('git', args, { cwd: repo, encoding: 'utf8' }).trim();
}

/** Commits `files` on a new branch, from `base` where there is one. */
function branch(name: string, base: string | null, files: Record<string, string>): string {
  git('checkout', '--quiet', '-b', name, ...(base === null ? [] : [base]));
  for (const [path, text] of Object.entries(files)) writeFileSync(join(repo, path), text);
  git('add', '.');
  git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', name);
  return git('rev-parse', 'HEAD');
}

let base: string;
let main: string;

before(() => {
  git('init', '--quiet');
  base = branch('base', null, {
    '.gitattributes': 'golden merge=regenerated\n',
    golden: 'base\n',
    source: 'base\n',
    other: 'base\n',
  });
  main = branch('main', base, { golden: 'main\n', source: 'main\n' });
  process.chdir(repo);
});

after(() => {
  process.chdir(back);
  rmSync(repo, { recursive: true });
});

test('a conflict in regenerated files alone takes the copy of main', () => {
  const outcome = outcomeOf(branch('golden', base, { golden: 'head\n', other: 'head\n' }), main);
  assert(outcome.kind === 'merge');
  const text = (path: string) => git('show', `${outcome.tree}:${path}`);
  assert.deepEqual(['golden', 'source', 'other'].map(text), ['main', 'main', 'head']);
});

test('a regenerated file main deleted stays deleted', () => {
  git('checkout', '--quiet', '-b', 'deleted', main);
  git('rm', '--quiet', 'golden');
  git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'delete');
  const outcome = outcomeOf(branch('changed', base, { golden: 'head\n' }), 'deleted');
  assert(outcome.kind === 'merge');
  assert.equal(git('ls-tree', '--name-only', outcome.tree), '.gitattributes\nother\nsource');
});

test('a conflict in a source is left to a person', () => {
  const head = branch('source', base, { golden: 'head\n', source: 'head\n' });
  assert.deepEqual(outcomeOf(head, main), { kind: 'conflict' });
});

test('a branch GitHub can merge is left alone', () => {
  assert.deepEqual(outcomeOf(branch('clean', base, { other: 'head\n' }), main), { kind: 'clean' });
});
