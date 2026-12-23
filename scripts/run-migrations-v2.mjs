// Verify the wedge fix: run the migration chain, watch server CPU after each.
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 120000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// ship latest sources + rebuild + fresh server
await run('mkdir -p /home/user/rustgres/src', 30000);
for (const f of ['src/main.rs','src/lexer.rs','src/parser.rs','src/ast.rs','src/storage.rs','src/executor.rs','src/protocol.rs','Cargo.toml']) {
  await sbx.files.write('/home/user/rustgres/' + f, readFileSync(f));
}
await run('sh -c "cd /home/user/rustgres && ulimit -v 4000000 && cargo build 2>&1 | tail -1"', 600000);
await run('sh -c "pkill -x rustgres; sleep 0.5; cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1; pgrep -x rustgres | head -1"', 60000);

// ship migrations
await run('mkdir -p /home/user/test-db/migrations', 30000);
const files = readdirSync('test-db/migrations').filter(f => f.endsWith('.sql')).sort();
for (const f of files) await sbx.files.write('/home/user/test-db/migrations/' + f, readFileSync('test-db/migrations/' + f));

let pass = 0, fail = 0, wedged = 0;
const failed = [];
for (const f of files) {
  await sbx.files.write('/home/user/m.sql', readFileSync('test-db/migrations/' + f));
  await run('sh -c "psql -q \'host=127.0.0.1 port=5433 dbname=test\' -v ON_ERROR_STOP=1 -f /home/user/m.sql > /tmp/mig.out 2>&1; echo PSQL_EXIT:$? > /tmp/mig.rc"', 120000);
  const rc = await run('cat /tmp/mig.rc; cpu=$(top -b -n1 -p $(pgrep -x rustgres | head -1) | tail -1 | awk \'{print $9}\'); echo CPU:$cpu; grep -c ERROR /tmp/mig.out | xargs echo ERRS:', 60000);
  const out = rc.stdout ?? '';
  const cpu = /CPU:([\d.]+)/.exec(out)?.[1];
  if (cpu && cpu.startsWith('100')) { wedged++; failed.push(`${f}: WEDGED (100% CPU)`); break; }
  if (/PSQL_EXIT:0/.test(out) && !/ERRS:0/.test(out)) { fail++; failed.push(`${f}: errors in output`); continue; }
  if (/PSQL_EXIT:0/.test(out)) { pass++; continue; }
  fail++;
  failed.push(`${f}: ${out.split('\n').find(l => l.includes('PSQL_EXIT') || l.includes('ERRS'))?.trim()}`);
}
console.log(`\n=== MIGRATIONS: ${pass} passed, ${fail} failed, ${wedged} wedged of ${files.length} ===`);
for (const f of failed) console.log('FAIL', f);
await sbx.close?.();
