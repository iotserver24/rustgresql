// Full regression: 61 migrations (release binary) + index benchmark.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });

const script = [
  '#!/bin/bash',
  'pkill -x rustgres; sleep 0.5',
  'cd /home/user/rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'PASS=0; FAIL=0; WEDGE=0',
  ': > /tmp/failed.txt',
  'for f in test-db/migrations/*.sql; do',
  '  timeout 10 psql -q "host=127.0.0.1 port=5433 dbname=test" -v ON_ERROR_STOP=1 -f "$f" > /tmp/mig.out 2>&1',
  '  rc=$?',
  '  if [ $rc -eq 124 ]; then',
  '    WEDGE=$((WEDGE+1)); echo "WEDGED: $f (psql timeout)" >> /tmp/failed.txt; continue',
  '  fi',
  '  cpu=$(top -b -n1 -p $(pgrep -x rustgres | head -1) | tail -1 | awk \'{print $9}\')',
  '  cpuint=${cpu%%.*}',
  '  if [ "$cpuint" = "100" ]; then',
  '    WEDGE=$((WEDGE+1)); echo "WEDGED: $f (cpu 100)" >> /tmp/failed.txt; break',
  '  fi',
  '  if [ $rc -eq 0 ] && ! grep -q ERROR /tmp/mig.out; then',
  '    PASS=$((PASS+1))',
  '  else',
  '    FAIL=$((FAIL+1)); echo "FAIL: $f :: $(grep -m1 ERROR /tmp/mig.out)" >> /tmp/failed.txt',
  '  fi',
  'done',
  'echo "PASSED=$PASS FAILED=$FAIL WEDGED=$WEDGE TOTAL=$(ls test-db/migrations/*.sql | wc -l)"',
  'cat /tmp/failed.txt',
  'echo MIG_DONE',
].join('\n');

await sbx.files.write('/home/user/regression.sh', script);
await sbx.commands.run('chmod +x /home/user/regression.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/regression.sh > /home/user/reg.result 2>&1 < /dev/null &', 15000);

let done = false;
for (let i = 0; i < 100; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('grep -c MIG_DONE /home/user/reg.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('cat /home/user/reg.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
await sbx.close?.();
