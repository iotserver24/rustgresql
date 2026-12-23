// Ship current workspace to the sandbox, then run verify-idx.sh there.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

const sbx = await Sandbox.connect('il8h1i26odo1k4v4werel', { timeoutMs: 3_600_000 });

function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

const files = walk(process.cwd());
let n = 0;
for (const f of files) {
  const rel = relative(process.cwd(), f);
  await sbx.files.write(`/home/user/rustgres/${rel}`, readFileSync(f));
  n++;
}
console.log(`SHIPPED ${n} files`);

// Write the verify script (build + test + bench) and run it detached.
const script = [
  '#!/bin/bash',
  'cd /home/user/rustgres',
  'ulimit -v 4000000',
  'rm -rf target/release/rustgres target/release/.fingerprint/rustgres*',
  'cargo build --release > /home/user/build.log 2>&1',
  'echo BUILD_RC=$?',
  'cargo test --release > /home/user/test.log 2>&1',
  'echo TEST_RC=$?',
  'echo TEST_SUMMARY=$(grep -E "test result" /home/user/test.log | tr "\\n" ";")',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'node /home/user/rustgres/scripts/idxbench.mjs > /home/user/idx.result 2>&1 || true',
  'grep -E "_MS=|_ERRS=|RSS" /home/user/idx.result 2>/dev/null || tail -20 /home/user/idx.result',
  'echo VERIFY_DONE',
].join('\n');
await sbx.files.write('/home/user/verify-idx.sh', script);
await sbx.commands.run('chmod +x /home/user/verify-idx.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/verify-idx.sh > /home/user/verify.result 2>&1 < /dev/null &', 15000);

let done = false;
for (let i = 0; i < 150; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('grep -c VERIFY_DONE /home/user/verify.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('cat /home/user/verify.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
await sbx.close?.();
