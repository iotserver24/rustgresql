// Run individual SQL probes against PostgreSQL and rustgres, printing raw output.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';
const sbx = await Sandbox.connect('il8h1i26odo1k4v4werel', { timeoutMs: 3_600_000 });
function walk(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'node_modules', '.git', 'test-db'].includes(e.name)) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) walk(p, out); else out.push(p);
  }
  return out;
}
await Promise.all(walk(process.cwd()).map(f =>
  sbx.files.write(`/home/user/rustgres/${relative(process.cwd(), f)}`, readFileSync(f))));
const script = `#!/bin/bash
cd /home/user/rustgres
ulimit -v 4000000
cargo build --release --message-format short 2>&1 | grep -E "^error" | head -20
pkill -x rustgres; sleep 1
setsid nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 < /dev/null &
for i in $(seq 1 20); do psql -q "host=127.0.0.1 port=5433 dbname=test" -c "SELECT 1" >/dev/null 2>&1 && break; sleep 0.5; done
sudo -n -u postgres psql -q -d difftest -c "CREATE DATABASE probe;" >/dev/null 2>&1
RG='psql -X -q -A -t -v ON_ERROR_STOP=0 -h 127.0.0.1 -p 5433 -d test'
PG='sudo -n -u postgres psql -X -q -A -t -v ON_ERROR_STOP=0 -d probe'
run() {
  echo "=== SQL: $1"
  echo "--- PG:"
  $PG -c "$1" 2>&1 | grep -v "^$" | head -8
  echo "--- RG:"
  $RG -c "$1" 2>&1 | grep -v "^$" | head -8
}
$RG -c "CREATE TABLE em (v int);" >/dev/null 2>&1
$PG -c "CREATE TABLE em (v int);" >/dev/null 2>&1
$RG -c "CREATE TABLE cx (v int); INSERT INTO cx VALUES (1),(5),(10);" >/dev/null 2>&1
$PG -c "CREATE TABLE cx (v int); INSERT INTO cx VALUES (1),(5),(10);" >/dev/null 2>&1
$RG -c "CREATE TABLE nl (a int, b int); INSERT INTO nl VALUES (1,NULL),(2,2),(NULL,3);" >/dev/null 2>&1
$PG -c "CREATE TABLE nl (a int, b int); INSERT INTO nl VALUES (1,NULL),(2,2),(NULL,3);" >/dev/null 2>&1
$RG -c "CREATE TABLE wf (g text, v int); INSERT INTO wf VALUES ('a',1),('a',2),('b',3);" >/dev/null 2>&1
$PG -c "CREATE TABLE wf (g text, v int); INSERT INTO wf VALUES ('a',1),('a',2),('b',3);" >/dev/null 2>&1
$RG -c "CREATE TABLE hv (g text, v int); INSERT INTO hv VALUES ('a',1),('a',2),('b',5),('c',1);" >/dev/null 2>&1
$PG -c "CREATE TABLE hv (g text, v int); INSERT INTO hv VALUES ('a',1),('a',2),('b',5),('c',1);" >/dev/null 2>&1
$RG -c "CREATE TABLE ua (v int); CREATE TABLE ub (v int);" >/dev/null 2>&1
$RG -c "INSERT INTO ua VALUES (1),(2),(3); INSERT INTO ub VALUES (2),(3),(4);" >/dev/null 2>&1
$PG -c "CREATE TABLE ua (v int); CREATE TABLE ub (v int);" >/dev/null 2>&1
$PG -c "INSERT INTO ua VALUES (1),(2),(3); INSERT INTO ub VALUES (2),(3),(4);" >/dev/null 2>&1
$RG -c "CREATE TABLE bl (v int); INSERT INTO bl VALUES (1),(NULL),(3);" >/dev/null 2>&1
$PG -c "CREATE TABLE bl (v int); INSERT INTO bl VALUES (1),(NULL),(3);" >/dev/null 2>&1
run "SELECT v FROM ua UNION SELECT v FROM ub ORDER BY v"
run "SELECT v FROM ua INTERSECT SELECT v FROM ub ORDER BY v"
run "SELECT v FROM ua EXCEPT SELECT v FROM ub ORDER BY v"
run "SELECT v FROM bl ORDER BY v"
run "SELECT v FROM bl ORDER BY v DESC"
run "SELECT CASE v WHEN 1 THEN 'a' WHEN 2 THEN 'b' ELSE 'o' END FROM bl ORDER BY v"
echo ALL_DONE`;
await sbx.files.write('/home/user/probe.sh', script);
await sbx.commands.run('chmod +x /home/user/probe.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/probe.sh > /home/user/probe.result 2>&1 < /dev/null &', 15000);
let last = '';
for (let i = 0; i < 200; i++) {
  await new Promise(r => setTimeout(r, 4000));
  const c = await sbx.commands.run('cat /home/user/probe.result 2>/dev/null', 30000).catch(() => null);
  last = c?.stdout || '';
  if (last.includes('ALL_DONE')) break;
}
console.log(last);
try { await sbx.close(); } catch {}
