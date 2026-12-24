// Ship the workspace, install node (apt) once, start rustgres, run the
// differential harness inside the sandbox.
// usage: node scripts/run-difftest.mjs
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });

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
await Promise.all(files.map(f =>
  sbx.files.write(`/home/user/rustgres/${relative(process.cwd(), f)}`, readFileSync(f))
));
console.log(`SHIPPED ${files.length} files`);

const script = [
  '#!/bin/bash',
  'set -u',
  // Node for the harness; psql for both servers (already installed).
  'if ! command -v node >/dev/null 2>&1; then',
  '  (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq nodejs) > /home/user/node-install.log 2>&1',
  'fi',
  'command -v node && node --version',
  // Databases: make sure PG is up and create the scratch db.
  'sudo -n -u postgres psql -c "CREATE DATABASE difftest;" > /dev/null 2>&1 || true',
  'pkill -x rustgres; sleep 0.5',
  'cd /home/user/rustgres && setsid nohup ./target/release/rustgres 5433 > /tmp/rg-diff.log 2>&1 < /dev/null &',
  'sleep 1.5',
  'cd /home/user/rustgres',
  'node scripts/difftest.mjs',
  'echo RUN_DIFF_DONE',
].join('\n');
await sbx.files.write('/home/user/run-difftest.sh', script);
await sbx.commands.run('chmod +x /home/user/run-difftest.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/run-difftest.sh > /home/user/diff.result 2>&1 < /dev/null &', 15000);

let last = '';
for (let i = 0; i < 180; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/diff.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('RUN_DIFF_DONE') || last.includes('DIFF_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
