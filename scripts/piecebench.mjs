// Per-statement-class breakdown of the fair bench.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const gen = `
rows = [(i, f"user_{i}", f"u{i}@x.com", "true" if i%2==0 else "false", i*7%1000) for i in range(2000)]
import os
print("CREATE TABLE p (id int, name text, email text, active boolean, score int);")
for i in range(0, 2000, 250):
    print(f"INSERT INTO p VALUES " + ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+250]) + ";")
with open('/home/user/piece_ddl.sql', 'w') as f:
    f.write("CREATE TABLE p (id int, name text, email text, active boolean, score int);\\n")
with open('/home/user/piece_ins.sql', 'w') as f:
    for i in range(0, 2000, 250):
        f.write(f"INSERT INTO p VALUES " + ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+250]) + ";\\n")
with open('/home/user/piece_count.sql', 'w') as f:
    for i in range(100):
        f.write("SELECT count(*) FROM p;\\n")
with open('/home/user/piece_sel.sql', 'w') as f:
    for i in range(100):
        f.write("SELECT id, name FROM p WHERE score > 500 AND active = true ORDER BY id LIMIT 20;\\n")
with open('/home/user/piece_upd.sql', 'w') as f:
    for i in range(50):
        f.write("UPDATE p SET score = score + 1 WHERE active = false;\\n")
`;
await sbx.files.write('/home/user/gen.py', gen);
await sbx.commands.run('python3 /home/user/gen.py', 60000);

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  "psql -q 'host=127.0.0.1 port=5433 dbname=test' -c 'DROP TABLE IF EXISTS p;' > /dev/null 2>&1",
  'timed() { st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f $1 > /dev/null 2>&1; en=$(date +%s%N); echo $1=$(( (en-st)/1000000 )); }',
  'timed /home/user/piece_ddl.sql',
  'timed /home/user/piece_ins.sql',
  'timed /home/user/piece_count.sql',
  'timed /home/user/piece_sel.sql',
  'timed /home/user/piece_upd.sql',
  '# same pieces on pg18 for comparison',
  "psql -q 'host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair' -c 'DROP TABLE IF EXISTS p;' > /dev/null 2>&1",
  'timed_pg() { st=$(date +%s%N); psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f $1 > /dev/null 2>&1; en=$(date +%s%N); echo PG18_$1=$(( (en-st)/1000000 )); }',
  'timed_pg /home/user/piece_ddl.sql',
  'timed_pg /home/user/piece_ins.sql',
  'timed_pg /home/user/piece_count.sql',
  'timed_pg /home/user/piece_sel.sql',
  'timed_pg /home/user/piece_upd.sql',
  'echo PIECES_DONE',
].join('\n');
await sbx.files.write('/home/user/piecebench.sh', script);
await sbx.commands.run('chmod +x /home/user/piecebench.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/piecebench.sh > /home/user/pieces.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 40; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await sbx.commands.run('grep -c PIECES_DONE /home/user/pieces.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') break;
}
const full = await sbx.commands.run('grep -E "piece_" /home/user/pieces.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || 'POLL_TIMEOUT');
await sbx.close?.();
