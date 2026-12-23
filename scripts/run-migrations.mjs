// Run every test-db migration through rustgres via psql, count pass/fail per file.
// Usage: node scripts/run-migrations.mjs <sandboxId>
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 600000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const dir = 'test-db/migrations';
const files = readdirSync(dir).filter(f => f.endsWith('.sql')).sort();

// Upload server binary sources + build
await sbx.commands.run('mkdir -p /home/user/rustgres/src', { timeoutMs: 60000 });
for (const f of ['src/main.rs','src/lexer.rs','src/parser.rs','src/ast.rs','src/storage.rs','src/executor.rs','src/protocol.rs','Cargo.toml']) {
  await sbx.files.write('/home/user/rustgres/' + f, readFileSync(f));
}
await run('sh -c "cd /home/user/rustgres && cargo build 2>&1 | tail -1"');
await run('sh -c "pkill -x rustgres; sleep 0.3; cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1"');

let pass = 0, fail = 0;
const failed = [];
for (const f of files) {
  const sql = readFileSync(join(dir, f), 'utf8');
  await sbx.files.write('/home/user/mig.sql', sql);
  const r = await sbx.commands.run(
    'sh -c "psql -q \'host=127.0.0.1 port=5433 dbname=test\' -v ON_ERROR_STOP=1 -f /home/user/mig.sql > /tmp/mig.out 2>&1; echo PSQL_EXIT:$?"',
    { timeoutMs: 120000 });
  const out = r.stdout ?? '';
  const errOut = await sbx.commands.run('cat /tmp/mig.out', { timeoutMs: 30000 });
  const hasError = /ERROR/.test(errOut.stdout ?? '');
  const exitZero = out.includes('PSQL_EXIT:0');
  if (exitZero && !hasError) { pass++; }
  else {
    fail++;
    const e = await sbx.commands.run('grep -m2 -E "ERROR|error" /tmp/mig.out | head -2', { timeoutMs: 30000 });
    failed.push(`${f} [exit=${out.trim()}]: ${(e.stdout ?? '').trim()}`);
  }
}
console.log(`\n=== MIGRATIONS: ${pass} passed, ${fail} failed of ${files.length} ===`);
for (const f of failed) console.log('FAIL', f);
await sbx.close?.();
