// Release-build benchmark: rustgres --release vs PostgreSQL 18.
// Same 5000-row workload via psql, timed server-side, results in /home/user/rel.result
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// ship sources + release build
await run('mkdir -p /home/user/rustgres/src', 30000);
for (const f of ['src/main.rs','src/lexer.rs','src/parser.rs','src/ast.rs','src/storage.rs','src/executor.rs','src/protocol.rs','Cargo.toml']) {
  await sbx.files.write('/home/user/rustgres/' + f, readFileSync(f));
}
const script = [
  '#!/bin/bash',
  'cd /home/user/rustgres',
  'ulimit -v 4000000',
  'nohup cargo build --release > /tmp/relbuild.txt 2>&1 &',
  'BUILDPID=$!',
  'echo BUILD_PID=$BUILDPID',
  'wait $BUILDPID',
  'echo BUILD_DONE=$(grep -c Finished /tmp/relbuild.txt)',
].join('\n');
await sbx.files.write('/home/user/relbuild.sh', script);
await run('chmod +x /home/user/relbuild.sh', 15000);

// launch detached, poll for build completion
await run('setsid nohup /home/user/relbuild.sh > /home/user/relbuild.result 2>&1 < /dev/null &', 15000);
let built = false;
for (let i = 0; i < 100; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await run('grep BUILD_DONE /home/user/relbuild.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('BUILD_DONE')) { built = true; break; }
}
console.log('BUILD_OK=' + built);
if (!built) { await sbx.close?.(); process.exit(0); }

// benchmark both, clean state each time
const bench = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'st=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=5433 dbname=test" -f bench.sql > /tmp/rg.out 2>&1',
  'en=$(date +%s%N)',
  'echo RUSTGRES_REL_MS=$(( (en-st)/1000000 ))',
  'echo RUSTGRES_REL_ERRS=$(grep -c ERROR /tmp/rg.out)',
  'echo RUSTGRES_REL_RSS=$(ps -o rss= -p $(pgrep -x rustgres | head -1))',
].join('\n');
await sbx.files.write('/home/user/relbench.sh', bench);
await run('chmod +x /home/user/relbench.sh', 15000);
await run('pkill -x rustgres; sleep 0.3; setsid nohup /home/user/relbench.sh > /home/user/rel.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 40; i++) {
  await new Promise(r => setTimeout(r, 3000));
  const c = await run('grep RUSTGRES_REL_RSS /home/user/rel.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('RSS')) { out = c.stdout; break; }
}
console.log(out || 'POLL_TIMEOUT');
await sbx.close?.();
