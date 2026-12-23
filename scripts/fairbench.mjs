// Fair benchmark: persistent connections, many queries each.
// Measures server speed, not psql process startup.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// generate the query workload: 200 SELECTs + 200 filtered + 100 updates
const gen = `
rows = [(i, f"user_{i}", f"u{i}@x.com", "true" if i%2==0 else "false", i*7%1000) for i in range(2000)]
print("CREATE TABLE fb (id int, name text, email text, active boolean, score int);")
for i in range(0, 2000, 250):
    print(f"INSERT INTO fb VALUES " + ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+250]) + ";")
for i in range(200):
    print("SELECT count(*) FROM fb;")
for i in range(200):
    print("SELECT id, name FROM fb WHERE score > 500 AND active = true ORDER BY id LIMIT 20;")
for i in range(100):
    print("UPDATE fb SET score = score + 1 WHERE active = false;")
`;
await sbx.files.write('/home/user/gen.py', gen);
await run('python3 /home/user/gen.py > /home/user/fair.sql', 60000);
await run('wc -l /home/user/fair.sql', 20000);

const script = [
  '#!/bin/bash',
  'cd /home/user',
  '# rustgres: one persistent connection, N queries',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  "psql -q 'host=127.0.0.1 port=5433 dbname=test' -c 'DROP TABLE IF EXISTS fb;' > /dev/null 2>&1",
  'cd /home/user',
  'st=$(date +%s%N)',
  'psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/fair.sql > /tmp/rg.out 2>&1',
  'en=$(date +%s%N)',
  'echo RG_FAIR_MS=$(( (en-st)/1000000 ))',
  'echo RG_ERRS=$(grep -c ERROR /tmp/rg.out)',
  'echo RG_RSS=$(ps -o rss= -p $(pgrep -x rustgres | head -1))',
  '# pg18: fresh db, same file',
  "psql -q 'host=127.0.0.1 port=5434 user=postgres password=bench dbname=postgres' -c 'DROP DATABASE IF EXISTS fair WITH (FORCE);' -c 'CREATE DATABASE fair;' > /dev/null 2>&1",
  'st=$(date +%s%N)',
  'psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f /home/user/fair.sql > /tmp/pg.out 2>&1',
  'en=$(date +%s%N)',
  'echo PG18_FAIR_MS=$(( (en-st)/1000000 ))',
  'echo PG18_ERRS=$(grep -c ERROR /tmp/pg.out)',
  '# verify identical results',
  'tail -1 /tmp/rg.out | head -c 100 > /tmp/a; tail -1 /tmp/pg.out | head -c 100 > /tmp/b',
  'diff /tmp/a /tmp/b > /dev/null && echo FAIR_LAST_MATCH || { echo FAIR_LAST_DIFFER; diff /tmp/a /tmp/b | head -3; }',
].join('\n');
await sbx.files.write('/home/user/fairbench.sh', script);
await run('chmod +x /home/user/fairbench.sh', 15000);
await run('setsid nohup /home/user/fairbench.sh > /home/user/fair.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await run('grep -E "FAIR_LAST" /home/user/fair.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('FAIR_LAST')) { out = c.stdout; break; }
}
const full = await run('grep -E "_MS=|_ERRS=|RSS" /home/user/fair.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || out || 'POLL_TIMEOUT');
await sbx.close?.();
