// Crash-recovery e2e: start server with --data dir, insert rows, kill -9,
// restart, verify rows survived + WAL replay worked. Compare vs PG18 not
// needed (this is our-own durability test).
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });

const script = [
  '#!/bin/bash',
  'set -u',
  'cd /home/user',
  'rm -rf /home/user/rgdata && mkdir -p /home/user/rgdata',
  'pkill -x rustgres; sleep 0.5',
  'setsid nohup /home/user/rustgres/target/release/rustgres --port 5435 --data /home/user/rgdata > /tmp/rg-crash.log 2>&1 &',
  'sleep 1',
  'psql -q "host=127.0.0.1 port=5435 dbname=test" -c "CREATE TABLE crash_t (id int, note text);" -c "INSERT INTO crash_t SELECT g, \'row-\' || g FROM generate_series(1, 100) g;" > /dev/null 2>&1 || {',
  '  # generate_series may not exist; insert manually',
  '  psql -q "host=127.0.0.1 port=5435 dbname=test" -c "INSERT INTO crash_t VALUES (1, \'a\'), (2, \'b\'), (3, \'c\');" > /dev/null 2>&1',
  '}',
  'BEFORE=$(psql -t -A "host=127.0.0.1 port=5435 dbname=test" -c "SELECT count(*) FROM crash_t;" 2>/dev/null)',
  'echo "BEFORE_KILL=$BEFORE"',
  '# kill -9 (no clean shutdown)',
  'kill -9 $(pgrep -x rustgres)',
  'sleep 0.5',
  '# restart with the same data dir',
  'setsid nohup /home/user/rustgres/target/release/rustgres --port 5435 --data /home/user/rgdata > /tmp/rg-crash2.log 2>&1 &',
  'sleep 1',
  'AFTER=$(psql -t -A "host=127.0.0.1 port=5435 dbname=test" -c "SELECT count(*) FROM crash_t;" 2>/dev/null)',
  'SAMPLE=$(psql -t -A "host=127.0.0.1 port=5435 dbname=test" -c "SELECT note FROM crash_t WHERE id = 2;" 2>/dev/null)',
  'echo "AFTER_RESTART=$AFTER"',
  'echo "SAMPLE=$SAMPLE"',
  'if [ "$BEFORE" = "$AFTER" ] && [ -n "$AFTER" ] && [ "$AFTER" != "0" ]; then echo CRASH_RECOVERY=PASS; else echo CRASH_RECOVERY=FAIL; fi',
  'cat /tmp/rg-crash2.log | grep rustgres || true',
  'echo CRASH_DONE',
].join('\n');

await sbx.files.write('/home/user/crash-test.sh', script);
await sbx.commands.run('chmod +x /home/user/crash-test.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/crash-test.sh > /home/user/crash.result 2>&1 < /dev/null &', 15000);

let done = false;
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await sbx.commands.run('grep -c CRASH_DONE /home/user/crash.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('cat /home/user/crash.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
await sbx.close?.();
