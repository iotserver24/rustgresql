// Benchmark rustgres (5433) vs PostgreSQL 18 (5434) — fully sandbox-side.
// One script does everything; results land in /home/user/b18.result.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'st=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=5433 dbname=test" -f bench.sql > /tmp/rg.out 2>&1',
  'en=$(date +%s%N)',
  'echo RUSTGRES_MS=$(( (en-st)/1000000 ))',
  'echo RUSTGRES_ERRS=$(grep -c ERROR /tmp/rg.out)',
  'st=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=bench18" -f bench.sql > /tmp/pg18.out 2>&1',
  'en=$(date +%s%N)',
  'echo PG18_MS=$(( (en-st)/1000000 ))',
  'echo PG18_ERRS=$(grep -c ERROR /tmp/pg18.out)',
  'tail -10 /tmp/rg.out > /tmp/a; tail -10 /tmp/pg18.out > /tmp/b',
  'diff /tmp/a /tmp/b > /dev/null && echo TAILS_MATCH || { echo TAILS_DIFFER; diff /tmp/a /tmp/b | head -6; }',
].join('\n');
await sbx.files.write('/home/user/b18run.sh', script);
await sbx.commands.run('chmod +x /home/user/b18run.sh', 15000);

// Launch fully detached; the wrapper RPC returns immediately.
await sbx.commands.run('setsid nohup /home/user/b18run.sh > /home/user/b18.result 2>&1 < /dev/null &', 15000);

// Poll for the result file.
let out = null;
for (let i = 0; i < 40; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const check = await sbx.commands.run('grep -E "MS=|ERRS=|TAILS" /home/user/b18.result 2>/dev/null', 20000).catch(() => null);
  if (check?.stdout && check.stdout.includes('TAILS_')) { out = check.stdout; break; }
}
console.log(out || 'POLL_TIMEOUT');
await sbx.close?.();
