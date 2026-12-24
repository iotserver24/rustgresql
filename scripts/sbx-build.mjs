// Ship the workspace and build, failing loudly if either step breaks.
// The previous version passed *relative* paths to files.write, which the SDK
// silently ignored, so a build could "pass" against a stale snapshot.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, relative, resolve } from 'node:path';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });
const root = resolve(process.cwd());

function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

const files = walk(root);
const failed = [];
await Promise.all(
  files.map(async (f) => {
    try {
      await sbx.files.write(`/home/user/rustgres/${relative(root, f)}`, readFileSync(f));
    } catch (e) {
      failed.push(`${f}: ${e.message}`);
    }
  }),
);
if (failed.length) {
  console.error('SHIP_FAILED', failed.length, failed.slice(0, 5));
  process.exit(1);
}

// Confirm the copy matches: a silent stale tree is how a broken build passes.
const local = createHash('md5').update(readFileSync(join(root, 'src/executor.rs'))).digest('hex');
const remote = await sbx.commands.run('md5sum /home/user/rustgres/src/executor.rs', 30_000);
if (!remote.stdout.includes(local)) {
  console.error('SHIP_MISMATCH local=', local, 'remote=', remote.stdout.trim());
  process.exit(1);
}

const script = `#!/bin/bash
cd /home/user/rustgres
ulimit -v 4000000
cargo build --release --message-format short 2>&1 | grep -E "^(error|warning: unused)" | head -40
echo "BUILD_STATUS=\${PIPESTATUS[0]}"
echo ALL_DONE`;
await sbx.files.write('/home/user/b.sh', script);
await sbx.commands.run('chmod +x /home/user/b.sh', 15_000);
await sbx.commands.run('setsid nohup /home/user/b.sh > /home/user/b2.result 2>&1 < /dev/null &', 15_000);

let last = '';
for (let i = 0; i < 200; i++) {
  await new Promise((r) => setTimeout(r, 3000));
  const c = await sbx.commands.run('cat /home/user/b2.result 2>/dev/null', 30_000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('ALL_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
