// Profile: time each part of the benchmark workload separately.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  '# 1: DDL',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE TABLE bench_users (id int, name text, email text, active boolean, score int);" ; en=$(date +%s%N); echo DDL_MS=$(( (en-st)/1000000 ))',
  '# 2: 10 INSERT batches of 500',
  'st=$(date +%s%N)',
  'for i in $(seq 0 9); do',
  '  head -$((i+2)) bench.sql | tail -1 | head -c 0; done',
  'python3 - <<PYEOF > /tmp/inserts.sql',
  'rows = [(i, f"user_{i}", f"u{i}@example.com", "true" if i%2==0 else "false", i*7%1000) for i in range(5000)]',
  'print("CREATE TABLE t2 (id int, name text, email text, active boolean, score int);")',
  'for i in range(0, 5000, 500):',
  '    batch = ", ".join(str(r).replace(chr(34), "") for r in rows[i:i+500])',
  '    print(f"INSERT INTO t2 VALUES {batch};")',
  'PYEOF',
  'en=$(date +%s%N); echo GEN_MS=$(( (en-st)/1000000 ))',
  'st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/inserts.sql > /tmp/i.out 2>&1; en=$(date +%s%N); echo INSERTS_MS=$(( (en-st)/1000000 ))',
  'echo INSERT_ERRS=$(grep -c ERROR /tmp/i.out)',
  '# 3: single SELECT count',
  'st=$(date +%s%N); for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "SELECT count(*) FROM t2;" > /dev/null; done; en=$(date +%s%N); echo COUNT20_MS=$(( (en-st)/1000000 ))',
  '# 4: filtered select x20',
  'st=$(date +%s%N); for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "SELECT id, name FROM t2 WHERE score > 500 AND active = true ORDER BY id LIMIT 20;" > /dev/null; done; en=$(date +%s%N); echo FILTER20_MS=$(( (en-st)/1000000 ))',
  '# 5: UPDATE x20',
  'st=$(date +%s%N); for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "UPDATE t2 SET score = score + 1 WHERE active = false;" > /dev/null; done; en=$(date +%s%N); echo UPDATE20_MS=$(( (en-st)/1000000 ))',
  'echo RG_RSS=$(ps -o rss= -p $(pgrep -x rustgres | head -1))',
].join('\n');
await sbx.files.write('/home/user/profile.sh', script);
await run('chmod +x /home/user/profile.sh', 15000);
await run('setsid nohup /home/user/profile.sh > /home/user/profile.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await run('grep RG_RSS /home/user/profile.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('RG_RSS')) { out = c.stdout; break; }
}
const full = await run('cat /home/user/profile.result | grep -E "_MS=|_ERRS=|RG_RSS"', 30000).catch(() => null);
console.log(full?.stdout || out || 'POLL_TIMEOUT');
await sbx.close?.();
