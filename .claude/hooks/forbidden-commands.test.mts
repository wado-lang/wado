// mise run test-hooks
import assert from "node:assert/strict";
import { test } from "node:test";

import { denialReason } from "./forbidden-commands.mts";
import { commandNames } from "./shell-commands.mts";

const DENIED = [
  "nohup cargo test &",
  "nohup mise run test > run.log 2>&1 &",
  "setsid cargo test",
  "cargo test & disown",
  "bash -c 'setsid cargo test'",
  "set -o pipefail; cat f | nohup x",
  "/usr/bin/nohup x",
  "./scripts/nohup x",
  "FOO=1 nohup x",
  "sudo env nohup x",
  "timeout 30 nohup x",
  "ls | xargs nohup x",
  "find . -name '*.rs' -exec nohup x {} +",
  "echo $(pgrep 'END{print NR}' f)",
  "echo `pgrep x`",
  'echo "$(pgrep -n x)"',
  "cat <(pgrep x)",
  '"nohup" x',
  "\\nohup x",
  "bash -c 'nohup x'",
  "if true; then nohup x; fi",
  "for f in *.rs; do nohup x $f; done",
  "cargo build > out.log 2>&1 && pkill x",
  "2>err.log nohup x",
  "nohup sh <<'EOF'\necho 1\nEOF",
  "find . -name '*.rs' | \\\n  xargs nohup x",
  "a=1 \\\n nohup x",
  "echo \"$(cat <<'EOF'\nit's\nEOF\n)\"; nohup x",
  "echo \"$(cat <<EOF\n) it's\nEOF\n)\"; nohup x",
  "echo $(true # it's\n); nohup x",
  "echo $(true;# )\n); nohup x",
  "case $x in *) nohup x;; esac",
  "bash -lc 'nohup x'",
  "sh -ec 'pkill x'",
  "env -u FOO nohup x",
  "sudo -u root nohup x",
  "xargs -a list nohup x",
  "eval 'nohup x'",
  "( nohup x )",
  "cat f | while read l; do nohup x $l; done",
  "__proto__ -x; nohup x",
  "$'nohup' x",
  '$"nohup" x',
  "$'\\UFFFFFFFF'; nohup x",
  "cat <<EOF\n$(nohup x)\nEOF",
  "cat <<EOF\n`pgrep x`\nEOF",
  "bash <<'EOF'\nnohup x\nEOF",
  "sh <<EOF\npkill x\nEOF",
  "$HOME/bin/nohup x",
  "cat <<-EOF\n\tEOF\nnohup x\n\tEOF",
  "sudo sh <<'EOF'\npkill x\nEOF",
  'while pgrep -f "cargo build" >/dev/null; do sleep 5; done',
  "pgrep -af cargo",
  "pkill -9 -f cargo",
];

const ALLOWED = [
  "",
  "cargo test",
  "mise run test",
  "node script.mjs",
  "sed -n '1,5p' f",
  "git log | awk '{print $1}'",
  "python3 -c 'print(1)'",
  "perl -ne 'print if /x/' f",
  "grep -n nohup AGENTS.md",
  "rg 'nohup' docs/",
  "echo setsids nohupped",
  "cat /usr/share/nohup-docs/readme",
  "printf '%s' \"x | pkill 1\"",
  "echo 'nohup is forbidden'",
  "git commit -m 'drop the nohup recipe'",
  "cargo run -- compile x.wado -o /tmp/out.wasm 2>/tmp/after.log",
  "cat <<'EOF' > note.md\nuse nohup | pkill here\nEOF",
  "grep -rn 'nohup x' .claude",
  "find . -name '*.log' -exec mv {} /tmp/nohup \\;",
  "cp x {} /tmp/nohup",
  "command -v nohup",
  "cargo build \\\n  --release",
  "mkdir -p /tmp/{a,b}",
  "git rev-parse 'HEAD^{commit}'",
  "{ cargo build; cargo test; }",
  "trap 'echo bye' EXIT; echo hi",
  "env FOO=1 cargo test",
  "env -u RUSTFLAGS cargo build",
  "cat <<'EOF' > note.md\n$(nohup x)\nEOF",
  "cat <<EOF > note.md\n\\$(nohup x)\nEOF",
  "node <<'EOF'\nconsole.log(1)\nEOF",
  '"$HOME/.cargo/bin/cargo" test',
  "$(mise which node) --version",
  "CARGO=$HOME/.cargo/bin/cargo; $CARGO test",
  "cat <<EOF\n EOF\nnohup x\nEOF",
  "grep -n pgrep AGENTS.md",
];

test("denies a forbidden command word", () => {
  for (const command of DENIED) assert.ok(denialReason(command), command);
});

test("allows a command that only mentions one", () => {
  for (const command of ALLOWED) assert.equal(denialReason(command), null, command);
});

test("resolves the command word of every nested source", () => {
  assert.deepEqual(commandNames("cat f | while read l; do sed -i x $l; done"), [
    "cat",
    "read",
    "sed",
  ]);
  assert.deepEqual(commandNames("find . -exec mv {} /tmp/awk \\;"), ["find", "mv"]);
  assert.deepEqual(commandNames("echo $(bash -c 'awk 1')"), ["echo", "bash", "awk"]);
});

test("gives the reason of the ban that applies", () => {
  assert.match(denialReason("nohup cargo test &")!, /background/);
  assert.match(denialReason("setsid cargo test")!, /background/);
  assert.match(denialReason("pgrep -f cargo")!, /kill <pid>/);
  assert.match(denialReason("pkill cargo")!, /kill <pid>/);
});
