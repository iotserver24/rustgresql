// Start PG18 (background-safe), then benchmark rustgres vs postgres 18.
// Writes results to /home/user/bench18.result instead of streaming, so a slow
// SSH-free RPC can't lose them.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// Clean cluster start (pg_ctlcluster blocks until ready; 60s is plenty)
await run('sudo pg_createcluster 18 main --port=5434 2>/dev/null; sudo pg_ctlcluster 18 main start 2>&1 | tail -1; pg_lsclusters | grep -w 18', 120000)
  .catch(() => {});

const s = [
  '#!/bin/bash',
  'run_timed() {',
  '  local port=$1; local conn=$2; local out=$3',
  '  local st=$(date +%s%N)',
  '  timeout 120 psql -q "host=127.0.0.1 port=$port $conn" -f /home/user/bench.sql > "$out" 2>&1',
  '  local en=$(date +%s%N)',
  '  echo $(( (en - st) / 1000000 ))',
  '}',
  'echo RUSTGRES_MS=$(run_timed 5433 "dbname=test" /tmp/rg.out)',
  'echo RUSTGRES_ERRS=$(grep -c ERROR /tmp/rg.out)',
  'echo PG18_MS=$(run_timed 5434 "user=postgres password=bench dbname=bench18" /tmp/pg18.out)',
  'echo PG18_ERRS=$(grep -c ERROR /tmp/pg18.out)',
  'tail -10 /tmp/rg.out > /tmp/a; tail -10 /tmp/pg18.out > /tmp/b',
  'diff /tmp/a /tmp/b > /dev/null && echo TAILS_MATCH || { echo TAILS_DIFFER; diff /tmp/a /tmp/b | head -6; }',
].join('\n');
await sbx.files.write('/home/user/bench18.sh', s);
await sbx.commands.run('chmod +x /home/user/bench18.sh', 15000);
await run('pkill -x rustgres; sleep 0.5; cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1', 60000);

// Run detached and poll the result file — avoids RPC deadline on long runs.
await run('nohup bash -c "/home/user/bench18.sh > /home/user/bench18.result 2>&1; echo DONE >> /home/user/bench18.result" > /dev/null 2>&1 &', 15000);

let result = '';
for (let i = 0; i < 60; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const check = await run('cat /home/user/bench18.result 2>/dev/null', 30000).catch(() => null);
  if (check && /TAILS_|DIFFER|MATCH/.test(check.stdout)) {
    result = check.stdout;
    break;
  }
  if (check && check.stdout && !check.stdout.includes('DONE')) result = check.stdout;
}
console.log(result || 'TIMEOUT waiting for benchmark');
await sbx.close?.();
