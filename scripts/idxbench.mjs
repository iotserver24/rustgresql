// Index benchmark: point lookups + range scans, indexed vs not, both engines.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

// workload: 20k rows, indexed id column, 300 point lookups + 100 range scans
const gen = `
rows = [(i, f"user_{i}", f"u{i}@x.com", "true" if i%2==0 else "false", i*7%1000) for i in range(20000)]
print("CREATE TABLE ib (id int, name text, email text, active boolean, score int);")
for i in range(0, 20000, 1000):
    print(f"INSERT INTO ib VALUES " + ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+1000]) + ";")
with open('/home/user/idx_ddl.sql', 'w') as f:
    f.write("CREATE TABLE ib (id int, name text, email text, active boolean, score int);\\n")
    for i in range(0, 20000, 1000):
        f.write(f"INSERT INTO ib VALUES " + ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+1000]) + ";\\n")
    f.write("CREATE INDEX ib_id_idx ON ib (id);\\n")
with open('/home/user/idx_lookups.sql', 'w') as f:
    for i in range(300):
        f.write(f"SELECT name FROM ib WHERE id = {i * 60 % 20000};\\n")
with open('/home/user/idx_ranges.sql', 'w') as f:
    for i in range(100):
        f.write(f"SELECT count(*) FROM ib WHERE id >= {i * 100} AND id < {i * 100 + 500};\\n")
`;
await sbx.files.write('/home/user/gen2.py', gen);

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'python3 /home/user/gen2.py > /dev/null',
  '# rustgres',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  "psql -q 'host=127.0.0.1 port=5433 dbname=test' -c 'DROP TABLE IF EXISTS ib;' > /dev/null 2>&1",
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/idx_ddl.sql > /tmp/rg.out 2>&1; en=$(date +%s%N)',
  'echo RG_DDL_MS=$(( (en-st)/1000000 ))',
  'echo RG_DDL_ERRS=$(grep -c ERROR /tmp/rg.out)',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/idx_lookups.sql > /tmp/rg.out 2>&1; en=$(date +%s%N)',
  'echo RG_LOOKUP_MS=$(( (en-st)/1000000 ))',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/idx_ranges.sql > /tmp/rg.out 2>&1; en=$(date +%s%N)',
  'echo RG_RANGE_MS=$(( (en-st)/1000000 ))',
  'echo RG_RSS=$(ps -o rss= -p $(pgrep -x rustgres | head -1))',
  '# pg18',
  "psql -q 'host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair' -c 'DROP TABLE IF EXISTS ib;' > /dev/null 2>&1",
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f /home/user/idx_ddl.sql > /tmp/pg.out 2>&1; en=$(date +%s%N)',
  'echo PG_DDL_MS=$(( (en-st)/1000000 ))',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f /home/user/idx_lookups.sql > /tmp/pg.out 2>&1; en=$(date +%s%N)',
  'echo PG_LOOKUP_MS=$(( (en-st)/1000000 ))',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f /home/user/idx_ranges.sql > /tmp/pg.out 2>&1; en=$(date +%s%N)',
  'echo PG_RANGE_MS=$(( (en-st)/1000000 ))',
  'echo IDX_DONE',
].join('\n');
await sbx.files.write('/home/user/idxbench.sh', script);
await sbx.commands.run('chmod +x /home/user/idxbench.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/idxbench.sh > /home/user/idx.result 2>&1 < /dev/null &', 15000);
let done = false;
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await sbx.commands.run('grep -c IDX_DONE /home/user/idx.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('grep -E "_MS=|_ERRS=|RSS" /home/user/idx.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
await sbx.close?.();
