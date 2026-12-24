// Round-4 validation in sandbox: build + test + migrations + join/group bench.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });

function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

let n = 0;
for (const f of walk(process.cwd())) {
  const rel = relative(process.cwd(), f);
  await sbx.files.write(`/home/user/rustgres/${rel}`, readFileSync(f));
  n++;
}
console.log(`SHIPPED ${n} files`);

const script = [
  '#!/bin/bash',
  'cd /home/user/rustgres',
  'ulimit -v 4000000',
  'rm -rf target/release/rustgres target/release/.fingerprint/rustgres*',
  'cargo build --release > /home/user/build.log 2>&1',
  'echo BUILD_RC=$?',
  'cargo test --release > /home/user/test.log 2>&1',
  'echo TEST_RC=$? $(grep "test result" /home/user/test.log)',
  '# restart server with new binary',
  'pkill -x rustgres; sleep 0.5',
  'nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'pgrep -x rustgres > /dev/null && echo SERVER_UP || (echo SERVER_DOWN; cat /tmp/rg.log)',
  '# join/group-by functional check via psql against BOTH engines',
  'cd /home/user',
  'cat > /home/user/join_check.sql << "EOSQL"',
  'DROP TABLE IF EXISTS dept;',
  'DROP TABLE IF EXISTS emp;',
  'DROP TABLE IF EXISTS s;',
  'CREATE TABLE dept (id int, name text);',
  'CREATE TABLE emp (name text, dept_id int, salary int);',
  'INSERT INTO dept VALUES (1, \'eng\'), (2, \'sales\'), (3, \'hr\');',
  'INSERT INTO emp VALUES (\'a\', 1, 100), (\'b\', 2, 200), (\'c\', 9, 300);',
  "SELECT emp.name, dept.name FROM emp JOIN dept ON emp.dept_id = dept.id ORDER BY emp.name;",
  "SELECT dept.name, count(*), sum(emp.salary) FROM emp JOIN dept ON emp.dept_id = dept.id GROUP BY dept.name HAVING sum(emp.salary) > 50 ORDER BY dept.name;",
  "SELECT region, count(*), sum(amount) FROM (SELECT 'e' AS region, 10 AS amount UNION ALL SELECT 'e', 20 UNION ALL SELECT 'w', 5) s GROUP BY region ORDER BY region;",
  'EOSQL',
  'psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/join_check.sql > /home/user/rg_join.out 2>&1',
  'echo RG_JOIN_ERRS=$(grep -c ERROR /home/user/rg_join.out)',
  'psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f /home/user/join_check.sql > /home/user/pg_join.out 2>&1',
  'echo PG_JOIN_ERRS=$(grep -c ERROR /home/user/pg_join.out)',
  '# byte-for-byte output diff (excluding version-specific headers)',
  'if diff <(grep -v "^SET\\|^Timing\\|^Time" /home/user/rg_join.out) <(grep -v "^SET\\|^Timing\\|^Time" /home/user/pg_join.out) > /home/user/join.diff; then',
  '  echo JOIN_DIFF=IDENTICAL',
  'else',
  '  echo JOIN_DIFF=DIFFERS; cat /home/user/join.diff',
  'fi',
  'echo VERIFY_DONE',
].join('\n');

await sbx.files.write('/home/user/verify-round4.sh', script);
await sbx.commands.run('chmod +x /home/user/verify-round4.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/verify-round4.sh > /home/user/r4.result 2>&1 < /dev/null &', 15000);

let done = false;
for (let i = 0; i < 120; i++) {
  await new Promise(r => setTimeout(r, 5000));
  const c = await sbx.commands.run('grep -c VERIFY_DONE /home/user/r4.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.trim() === '1') { done = true; break; }
}
const full = await sbx.commands.run('cat /home/user/r4.result 2>/dev/null', 30000).catch(() => null);
console.log(full?.stdout || (done ? 'done' : 'POLL_TIMEOUT'));
await sbx.close?.();
