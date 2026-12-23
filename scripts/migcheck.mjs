// Migration suite + wedge detection — fully sandbox-side, single result file.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const script = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'PASS=0; FAIL=0; WEDGE=0',
  ': > /tmp/failed.txt',
  'for f in test-db/migrations/*.sql; do',
  '  timeout 10 psql -q "host=127.0.0.1 port=5433 dbname=test" -v ON_ERROR_STOP=1 -f "$f" > /tmp/mig.out 2>&1',
  '  rc=$?',
  '  if [ $rc -eq 124 ]; then',
  '    WEDGE=$((WEDGE+1)); echo "WEDGED: $f (psql timeout)" >> /tmp/failed.txt; continue',
  '  fi',
  '  cpu=$(top -b -n1 -p $(pgrep -x rustgres | head -1) | tail -1 | awk \'{print $9}\')',
  '  cpuint=${cpu%%.*}',
  '  if [ "$cpuint" = "100" ]; then',
  '    WEDGE=$((WEDGE+1)); echo "WEDGED: $f (cpu 100)" >> /tmp/failed.txt; break',
  '  fi',
  '  if [ $rc -eq 0 ] && ! grep -q ERROR /tmp/mig.out; then',
  '    PASS=$((PASS+1))',
  '  else',
  '    FAIL=$((FAIL+1)); echo "FAIL: $f :: $(grep -m1 ERROR /tmp/mig.out)" >> /tmp/failed.txt',
  '  fi',
  'done',
  'echo "PASSED=$PASS FAILED=$FAIL WEDGED=$WEDGE TOTAL=$(ls test-db/migrations/*.sql | wc -l)"',
  'cat /tmp/failed.txt',
].join('\n');
await sbx.files.write('/home/user/migcheck.sh', script);
await sbx.commands.run('chmod +x /home/user/migcheck.sh; mkdir -p /home/user/test-db/migrations /home/user/rustgres/src', 30000);

for (const f of ['src/main.rs','src/lexer.rs','src/parser.rs','src/ast.rs','src/storage.rs','src/executor.rs','src/protocol.rs','Cargo.toml']) {
  await sbx.files.write('/home/user/rustgres/' + f, readFileSync(f));
}
const files = readdirSync('test-db/migrations').filter(f => f.endsWith('.sql')).sort();
for (const f of files) await sbx.files.write('/home/user/test-db/migrations/' + f, readFileSync('test-db/migrations/' + f));

// build first (wait for it properly)
await sbx.commands.run('sh -c "cd /home/user/rustgres && ulimit -v 4000000 && cargo build 2>&1 | tail -1 > /tmp/build.txt; echo BUILD_DONE >> /tmp/build.txt"', 600000)
  .catch(e => console.error('build rpc timeout (build continues sandbox-side)'));

// launch suite detached
await sbx.commands.run('setsid nohup /home/user/migcheck.sh > /home/user/mig.result 2>&1 < /dev/null &', 15000);

// poll
let out = null;
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 4000));
  const check = await sbx.commands.run('cat /home/user/mig.result 2>/dev/null', 20000).catch(() => null);
  if (check?.stdout?.includes('TOTAL=')) { out = check.stdout; break; }
}
console.log(out || 'POLL_TIMEOUT');
await sbx.close?.();
