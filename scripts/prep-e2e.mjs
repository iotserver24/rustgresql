// Prepared-statement e2e — fully sandbox-side script.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const setup = [
  '#!/bin/bash',
  'cd /home/user/rustgres && ulimit -v 4000000 && cargo build 2>&1 | tail -1',
  'pkill -x rustgres; sleep 0.5',
  'cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE TABLE IF NOT EXISTS ptest (id int, name text);" > /dev/null 2>&1',
  'cat > /home/user/prep.sql << "EOF"',
  'PREPARE ins (int, text) AS INSERT INTO ptest VALUES ($1, $2);',
  'EXECUTE ins (1, \'alice\');',
  'EXECUTE ins (2, \'bob\');',
  'PREPARE get (int) AS SELECT name FROM ptest WHERE id = $1;',
  'EXECUTE get (1);',
  'EXECUTE get (2);',
  'EXECUTE get (99);',
  'DEALLOCATE ALL;',
  'EOF',
  'timeout 60 psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/prep.sql > /home/user/prep.out 2>&1; echo "PREPARE_EXIT:$?" >> /home/user/prep.out',
  'echo SETUP_DONE',
].join('\n');
await sbx.files.write('/home/user/setup-prep.sh', setup);
await sbx.commands.run('chmod +x /home/user/setup-prep.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/setup-prep.sh > /home/user/prep.result 2>&1 < /dev/null &', 15000);
let done = false;
for (let i = 0; i < 30; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await sbx.commands.run('grep -c SETUP_DONE /home/user/prep.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const out = await sbx.commands.run('cat /home/user/prep.out 2>/dev/null', 30000).catch(() => null);
console.log(out?.stdout || (done ? 'done-no-out' : 'POLL_TIMEOUT'));
await sbx.close?.();
