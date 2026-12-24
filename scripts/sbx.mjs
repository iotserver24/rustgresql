// Ship workspace to the sandbox and run an arbitrary command there.
// usage: node scripts/sbx.mjs "<shell command>" [sandbox-id]
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';

const cmd = process.argv[2];
const id = process.argv[3] || 'i9kttimyqgofwo0uijk6m';
const sbx = await Sandbox.connect(id, { timeoutMs: 3_600_000 });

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
  'cd /home/user/rustgres',
  'ulimit -v 4000000',
  cmd,
  'echo "SBX_RC=$?"',
  'echo SBX_DONE',
].join('\n');
await sbx.files.write('/home/user/sbx-run.sh', script);
await sbx.commands.run('chmod +x /home/user/sbx-run.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/sbx-run.sh > /home/user/sbx.result 2>&1 < /dev/null &', 15000);

let last = '';
for (let i = 0; i < 240; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/sbx.result 2>/dev/null', 20000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('SBX_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
