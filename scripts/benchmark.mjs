// Timed benchmark: rustgres (5433) vs real Postgres (5432), identical workload.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 600000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// Workload: 5000 rows inserted in batches + 4 queries
const N = 5000;
const rows = [];
for (let i = 0; i < N; i++) {
  rows.push(`(${i}, 'user_${i}', 'u${i}@example.com', ${i % 2 === 0 ? 'true' : 'false'}, ${i * 7 % 1000})`);
}
let sql = 'CREATE TABLE bench_users (id int, name text, email text, active boolean, score int);\n';
for (let i = 0; i < N; i += 500) {
  sql += `INSERT INTO bench_users VALUES ${rows.slice(i, i + 500).join(',')};\n`;
}
sql += [
  'SELECT count(*) FROM bench_users;',
  'SELECT id, name FROM bench_users WHERE score > 500 AND active = true ORDER BY id LIMIT 20;',
  'UPDATE bench_users SET score = score + 1 WHERE active = false;',
  'SELECT count(*) FROM bench_users WHERE score > 500;',
].join('\n');
await sbx.files.write('/home/user/bench.sql', sql);

const timeit = [
  '#!/bin/bash',
  '# usage: timeit.sh <port> <conn-extra> <out-file>',
  'PORT=$1',
  'CONN=$2',
  'OUT=$3',
  'S=$(date +%s%N)',
  'timeout 120 psql -q "host=127.0.0.1 port=$PORT $CONN" -f /home/user/bench.sql > "$OUT" 2>&1',
  'E=$(date +%s%N)',
  'echo $(( (E - S) / 1000000 ))',
].join('\n');
await sbx.files.write('/home/user/timeit2.sh', timeit);
await run('chmod +x /home/user/timeit2.sh');

// clean state (FORCE terminates lingering connections)
await run("pkill -f 'psql.*bench' 2>/dev/null; psql -q 'host=127.0.0.1 port=5432 user=postgres password=bench dbname=postgres' -c 'DROP DATABASE IF EXISTS bench2 WITH (FORCE);' -c 'CREATE DATABASE bench2;'", 60000);
await run('pkill -x rustgres; sleep 0.5; cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1', 60000);

const rgMs = await run('/home/user/timeit2.sh 5433 "dbname=test" /tmp/rg.out', 180000);
const rgErrors = await run('grep -c ERROR /tmp/rg.out || true', 20000);
const pgMs = await run('/home/user/timeit2.sh 5432 "user=postgres password=bench dbname=bench2" /tmp/pg.out', 180000);
const pgErrors = await run('grep -c ERROR /tmp/pg.out || true', 20000);

console.log('=== BENCHMARK (5000-row workload, psql client, same machine) ===');
console.log('rustgres:  ', rgMs.stdout.trim(), 'ms | errors:', rgErrors.stdout.trim());
console.log('postgres:  ', pgMs.stdout.trim(), 'ms | errors:', pgErrors.stdout.trim());

// correctness: compare final query outputs (last SELECT)
const cmp = await run('tail -8 /tmp/rg.out > /tmp/a; tail -8 /tmp/pg.out > /tmp/b; diff /tmp/a /tmp/b > /dev/null && echo TAILS_MATCH || echo TAILS_DIFFER', 30000);
console.log(cmp.stdout.trim());
await sbx.close?.();
