// Measure per-connection overhead: fresh psql connection vs reused.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 600000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const script = [
  '#!/bin/bash',
  'cd /home/user',
  '# ensure server up',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  '# fresh connection per query (20x): SELECT 1',
  'st=$(date +%s%N)',
  'for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "SELECT 1;" > /dev/null; done',
  'en=$(date +%s%N)',
  'echo FRESH20_MS=$(( (en-st)/1000000 ))',
  '# one connection, 20 queries via -f with multiple statements',
  'python3 - <<PYEOF > /tmp/multi.sql',
  'for i in range(20): print("SELECT 1;")',
  'PYEOF',
  'st=$(date +%s%N)',
  'psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/multi.sql > /dev/null',
  'en=$(date +%s%N)',
  'echo ONECONN20_MS=$(( (en-st)/1000000 ))',
  '# same for PG18 for comparison',
  'st=$(date +%s%N)',
  'for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5432 user=postgres password=bench dbname=bench2" -c "SELECT 1;" > /dev/null; done',
  'en=$(date +%s%N)',
  'echo PG18_FRESH20_MS=$(( (en-st)/1000000 ))',
].join('\n');
await sbx.files.write('/home/user/connbench.sh', script);
await run('chmod +x /home/user/connbench.sh', 15000);
await run('/home/user/connbench.sh > /home/user/conn.result 2>&1', 600000);
const r = await run('grep -E "20_MS" /home/user/conn.result', 30000);
console.log(r.stdout || 'timeout');
await sbx.close?.();
