// Full verification in the sandbox: unit tests, 61 migrations, differential harness.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });
function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out); else out.push(p);
  }
  return out;
}
const ROOT = resolve(process.cwd());
await Promise.all(walk(ROOT).map(f =>
  sbx.files.write(`/home/user/rustgres/${relative(ROOT, f)}`, readFileSync(f))));
// test-db is skipped by walk() (it holds a live data directory), but the
// migrations are part of the suite, so they are shipped on their own.
const migDir = join(ROOT, 'test-db/migrations');
const migrations = readdirSync(migDir).filter(f => f.endsWith('.sql'));
await sbx.commands.run('mkdir -p /home/user/test-db/migrations', 15000);
await Promise.all(migrations.map(f =>
  sbx.files.write(`/home/user/test-db/migrations/${f}`, readFileSync(join(migDir, f)))));
console.log(`SHIPPED_MIGRATIONS ${migrations.length}`);
const script = `#!/bin/bash
cd /home/user/rustgres
ulimit -v 4000000
cargo build --release > /home/user/b.log 2>&1 || { echo BUILD_FAILED; tail -20 /home/user/b.log; echo ALL_DONE; exit 0; }
timeout 200 cargo test --release > /home/user/t.out 2>&1
grep -E "^test result" /home/user/t.out
grep -E "FAILED" /home/user/t.out | head -5
sudo -n -u postgres psql -c "CREATE DATABASE difftest;" >/dev/null 2>&1
pkill -x rustgres; sleep 1
setsid nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 < /dev/null &
for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "SELECT 1" >/dev/null 2>&1 && break; sleep 0.5; done
P=0; F=0; : > /home/user/f.txt
for f in /home/user/test-db/migrations/*.sql; do
  timeout 10 psql -q "host=127.0.0.1 port=5433 dbname=test" -v ON_ERROR_STOP=1 -f "$f" > /tmp/m.out 2>&1
  rc=$?
  if [ $rc -eq 0 ] && ! grep -q ERROR /tmp/m.out; then P=$((P+1)); else F=$((F+1)); echo "FAIL: $(basename $f)" >> /home/user/f.txt; fi
done
echo "MIGRATIONS=$P/$((P+F))"
cat /home/user/f.txt
echo "--- differential ---"
node scripts/difftest.mjs --rgport 5433 2>&1 | grep -E "DIFF_RESULT|CASE .* DIFFERS|PG out|RG out" | head -30
echo ALL_DONE`;
await sbx.files.write('/home/user/full.sh', script);
await sbx.commands.run('chmod +x /home/user/full.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/full.sh > /home/user/full.result 2>&1 < /dev/null &', 15000);
let last = '';
for (let i = 0; i < 200; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('cat /home/user/full.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('ALL_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
