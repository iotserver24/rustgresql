// Profile split: wire+psql overhead vs engine work.
import { Sandbox } from 'e2b';
import { writeFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

// tiny.sql: 500 trivial queries
let tiny = '';
for (let i = 0; i < 500; i++) tiny += 'SELECT 1;\n';
await sbx.files.write('/home/user/tiny.sql', tiny);

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'st=$(date +%s%N)',
  'psql -q "host=127.0.0.1 port=5433 dbname=test" -f tiny.sql > /dev/null 2>&1',
  'en=$(date +%s%N)',
  'echo TINY500_MS=$(( (en-st)/1000000 ))',
  '# same on pg18',
  'st=$(date +%s%N)',
  'psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f tiny.sql > /dev/null 2>&1',
  'en=$(date +%s%N)',
  'echo PG18_TINY500_MS=$(( (en-st)/1000000 ))',
].join('\n');
await sbx.files.write('/home/user/tinybench.sh', script);
await sbx.commands.run('chmod +x /home/user/tinybench.sh', 15000);
const r = await sbx.commands.run('/home/user/tinybench.sh 2>&1', { timeoutMs: 120000,
  onStdout: d => process.stdout.write(d), onStderr: () => {} });
await sbx.close?.();
