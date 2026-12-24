#!/usr/bin/env node
// Run PostgreSQL 18's official regression suite against rustgres and write
// COMPATIBILITY.md from the measured results.
//
// usage: node scripts/run-official-regress.mjs [test-name ...]
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';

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
const ROOT = resolve(process.cwd());
await Promise.all(
  walk(ROOT).map((f) =>
    sbx.files.write(`/home/user/rustgres/${relative(ROOT, f)}`, readFileSync(f)),
  ),
);

const args = process.argv.slice(2).join(' ');
const script = `#!/bin/bash
cd /home/user/rustgres
# The official suite needs more than 4 GB for a few groups (the sandbox has
# 16 GB). The 4 GB cap is for the app builds, not this run.
ulimit -v 8000000
cargo build --release 2>&1 | grep -E "^error" | head -20
bash scripts/pg-official-regress.sh ${args}
`;
await sbx.files.write('/home/user/run-official.sh', script);
await sbx.commands.run('chmod +x /home/user/run-official.sh', 20000);
await sbx.commands.run(
  'setsid nohup /home/user/run-official.sh > /home/user/official.result 2>&1 < /dev/null &',
  20000,
);

let last = '';
for (let i = 0; i < 600; i++) {
  await new Promise((r) => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/official.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  process.stdout.write('');
  if (last.includes('REGRESS_DONE')) break;
}
console.log(last);

const fails = await sbx.commands.run(
  'cat /home/user/regress-run/failures.txt 2>/dev/null | head -300',
  30000,
).catch(() => null);
console.log('--- failures ---');
console.log(fails?.stdout || '');

try {
  await sbx.close();
} catch {}
