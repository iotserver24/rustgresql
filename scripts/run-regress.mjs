import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';
const sbx = await Sandbox.connect('il8h1i26odo1k4v4werel', { timeoutMs: 3_600_000 });
function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out); else out.push(p);
  }
  return out;
}
await Promise.all(walk(process.cwd()).map(f =>
  sbx.files.write(`/home/user/rustgres/${relative(process.cwd(), f)}`, readFileSync(f))));
const script = `#!/bin/bash
cd /home/user/rustgres
cargo build --release > /home/user/rb.log 2>&1 || { echo BUILD_FAILED; tail -15 /home/user/rb.log; echo REGRESS_DONE; exit 0; }
bash scripts/pg-regress.sh ${process.argv[2] || ''}
`;
await sbx.files.write('/home/user/run-regress.sh', script);
await sbx.commands.run('chmod +x /home/user/run-regress.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/run-regress.sh > /home/user/regress.result 2>&1 < /dev/null &', 15000);
let last = '';
for (let i = 0; i < 400; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/regress.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('REGRESS_DONE')) break;
}
const fails = await sbx.commands.run('head -60 /home/user/regress-fails.txt 2>/dev/null', 20000).catch(() => null);
console.log(last);
console.log('--- failures ---');
console.log(fails?.stdout || '');
try { await sbx.close(); } catch {}
