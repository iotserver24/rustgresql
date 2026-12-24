// Rebuild + test + run the index benchmark after unique enforcement and
// count(*) fast path. Poll result file (e2b timeoutMs gotcha: never trust
// commands.run for slow work).
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });

const script = [
  '#!/bin/bash',
  'cd /home/user/rustgres',
  'ulimit -v 4000000',
  'rm -rf target/release/rustgres target/release/.fingerprint/rustgres*',
  'cargo build --release > /home/user/build.log 2>&1',
  'echo BUILD_RC=$?',
  'cargo test --release > /home/user/test.log 2>&1',
  'echo TEST_RC=$?',
  'echo TEST_SUMMARY=$(grep -E "test result" /home/user/test.log | tr "\\n" ";")',
  '# restart rustgres for the benchmark',
  'pkill -x rustgres; sleep 0.5',
  'cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'node /home/user/rustgres/scripts/idxbench.mjs i9kttimyqgofwo0uijk6m > /home/user/idx.result 2>&1 || node /home/user/idxbench.mjs > /home/user/idx.result 2>&1 || true',
  'grep -E "_MS=|_ERRS=|RSS" /home/user/idx.result 2>/dev/null || cat /home/user/idx.result 2>/dev/null | tail -20',
  'echo VERIFY_DONE',
].join('\n');

await sbx.files.write('/home/user/verify-idx.sh', script);
await sbx.commands.run('chmod +x /home/user/verify-idx.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/verify-idx.sh > /home/user/verify.result 2>&1 < /dev/null &', 15000);

let done = false;
for (let i = 0; i < 120; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('grep -c VERIFY_DONE /home/user/verify.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('cat /home/user/verify.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
const bl = await sbx.commands.run('tail -3 /home/user/build.log 2>/dev/null; grep -E "test result" /home/user/test.log 2>/dev/null', 30000).catch(() => null);
console.log(bl?.stdout || '');
await sbx.close?.();
