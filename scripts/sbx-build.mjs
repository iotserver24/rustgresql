// Build only, printing the compiler errors.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';
const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });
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
await sbx.commands.run('chmod +x /dev/null 2>/dev/null; true', 10000);
const script = `#!/bin/bash
cd /home/user/rustgres
ulimit -v 4000000
cargo build --release --message-format short 2>&1 | grep -E "error" | head -30
echo ALL_DONE`;
await sbx.files.write('/home/user/b.sh', script);
await sbx.commands.run('chmod +x /home/user/b.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/b.sh > /home/user/b2.result 2>&1 < /dev/null &', 15000);
let last = '';
for (let i = 0; i < 100; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await sbx.commands.run('cat /home/user/b2.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('ALL_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
