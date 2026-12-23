// Clean full benchmark: fresh rustgres + fresh PG db, both zero-error, timed.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const script = [
  '#!/bin/bash',
  'cd /home/user',
  '# fresh rustgres',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'st=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=5433 dbname=test" -f bench.sql > /tmp/rg.out 2>&1',
  'en=$(date +%s%N)',
  'echo RUSTGRES_MS=$(( (en-st)/1000000 ))',
  'echo RUSTGRES_ERRS=$(grep -c ERROR /tmp/rg.out)',
  '# fresh pg18 db',
  "psql -q 'host=127.0.0.1 port=5434 user=postgres password=bench dbname=postgres' -c 'DROP DATABASE IF EXISTS bench18 WITH (FORCE);' -c 'CREATE DATABASE bench18;' > /dev/null 2>&1",
  'st=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=bench18" -f bench.sql > /tmp/pg18.out 2>&1',
  'en=$(date +%s%N)',
  'echo PG18_MS=$(( (en-st)/1000000 ))',
  'echo PG18_ERRS=$(grep -c ERROR /tmp/pg18.out)',
  'echo RG_RSS=$(ps -o rss= -p $(pgrep -x rustgres | head -1))',
  'tail -3 /tmp/rg.out > /tmp/a; tail -3 /tmp/pg18.out > /tmp/b',
  'diff /tmp/a /tmp/b > /dev/null && echo FINAL_TAIL_MATCH || { echo FINAL_TAIL_DIFFER; diff /tmp/a /tmp/b | head -4; }',
].join('\n');
await sbx.files.write('/home/user/cleanbench.sh', script);
await run('chmod +x /home/user/cleanbench.sh', 15000);
await run('setsid nohup /home/user/cleanbench.sh > /home/user/clean.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 40; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await run('grep -E "FINAL_TAIL" /home/user/clean.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('FINAL_TAIL')) { out = c.stdout; break; }
}
const full = await run('grep -E "_MS=|_ERRS=|RSS" /home/user/clean.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || out || 'POLL_TIMEOUT');
await sbx.close?.();
