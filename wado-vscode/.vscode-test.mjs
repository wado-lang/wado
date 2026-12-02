import { defineConfig } from '@vscode/test-cli';
import * as fs from 'fs';
import * as path from 'path';
import { fileURLToPath } from 'url';

const here = path.dirname(fileURLToPath(import.meta.url));
const fixtureWorkspace = path.join(here, 'src', 'test', 'fixtures', 'workspace');
const { engines } = JSON.parse(fs.readFileSync(path.join(here, 'package.json'), 'utf8'));
const engine = /^\^(\d+\.\d+\.\d+)$/.exec(engines.vscode);
if (!engine) {
  throw new Error(`engines.vscode must be a caret range, not ${engines.vscode}`);
}

export default defineConfig({
  // The oldest VS Code the extension accepts, so the suite tests what it
  // promises; a newer release cannot break CI on its own.
  version: engine[1],
  files: 'out/test/suite/**/*.test.js',
  workspaceFolder: fixtureWorkspace,
  mocha: {
    ui: 'tdd',
    timeout: 20000,
  },
});
