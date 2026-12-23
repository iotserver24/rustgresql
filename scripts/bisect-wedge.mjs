// Sandbox-side bisect: run migrations one at a time, detect which one wedges
// the rustgres server (100% CPU infinite loop).
import { Sandbox } from 'e2b';
import { readFileSync, readdirSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const lines = [
  '#!/bin/bash',
  'cd /home/user',
  'pkill -x rustgres 2>/dev/null; sleep 0.5',
  'cd rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 &',
  'sleep 1',
  'cd /home/user',
  'for f in test-db/migrations/*.sql; do',
  "  timeout 6 psql -q 'host=127.0.0.1 port=5433 dbname=test' -f \"$f\" > /dev/null 2>&1",
  "  cpu=$(top -b -n1 -p $(pgrep -x rustgres | head -1) | tail -1 | awk '{print $9}')",
  '  if [ "${cpu%%.*}" = "100" ]; then echo "WEDGED: $f"; exit 42; fi',
  'done',
  'echo ALL_OK',
];
await sbx.files.write('/home/user/bisect.sh', lines.join('\n'));
await sbx.commands.run('chmod +x /home/user/bisect.sh; mkdir -p /home/user/test-db/migrations /home/user/rustgres/src', { timeoutMs: 30000 });
// ship current sources (wedge fix may be needed, so ship latest code)
for (const f of ['src/main.rs','src/lexer.rs','src/parser.rs','src/ast.rs','src/storage.rs','src/executor.rs','src/protocol.rs','Cargo.toml']) {
  await sbx.files.write('/home/user/rustgres/' + f, readFileSync(f));
}
const files = readdirSync('test-db/migrations').filter(f => f.endsWith('.sql')).sort();
for (const f of files) await sbx.files.write('/home/user/test-db/migrations/' + f, readFileSync('test-db/migrations/' + f));
const r = await sbx.commands.run('/home/user/bisect.sh', { timeoutMs: 900_000 });
console.log('BISECT:', (r.stdout || '').trim(), 'exit', r.exitCode);
await sbx.close?.();
