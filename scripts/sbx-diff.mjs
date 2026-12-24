// Run the difftest harness in the sandbox against a freshly shipped tree.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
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
await Promise.all(walk(process.cwd()).map(f =>
  sbx.files.write(`/home/user/rustgres/${relative(process.cwd(), f)}`, readFileSync(f))));
const script = [
  '#!/bin/bash',
  'cd /home/user/rustgres',
  'cargo build --release > /home/user/build.log 2>&1 || { echo BUILD_FAILED; tail -20 /home/user/build.log; echo DIFF_DONE; exit 0; }',
  'pkill -x rustgres; sleep 0.5',
  'setsid nohup ./target/release/rustgres 5433 > /tmp/rg-diff.log 2>&1 < /dev/null &',
  'sleep 1.5',
  'node scripts/difftest.mjs',
  'echo RUN_DIFF_DONE',
].join('\n');
await sbx.files.write('/home/user/run-diff.sh', script);
await sbx.commands.run('chmod +x /home/user/run-diff.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/run-diff.sh > /home/user/diff.result 2>&1 < /dev/null &', 15000);
let last = '';
for (let i = 0; i < 200; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/diff.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('RUN_DIFF_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
