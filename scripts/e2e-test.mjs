// End-to-end test: run a SQL script through real psql against rustgres.
// Usage: node scripts/e2e-test.mjs <sandboxId>
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, timeoutMs = 300000) =>
  sbx.commands.run(cmd, { timeoutMs, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const sql = [
  "CREATE TABLE users (id int, name text);",
  "INSERT INTO users VALUES (1, 'alice'), (2, 'bob');",
  "SELECT * FROM users;",
  "SELECT * FROM users WHERE id >= 2 ORDER BY id DESC;",
  "UPDATE users SET name = 'alice2' WHERE id = 1;",
  "SELECT * FROM users ORDER BY id;",
  "DELETE FROM users WHERE id = 2;",
  "SELECT * FROM users;",
  "BEGIN;",
  "INSERT INTO users VALUES (3, 'carol');",
  "ROLLBACK;",
  "SELECT count(*) FROM users;",
  "SHOW server_version;",
  "SELECT 1 + 2 * 3 AS math, 'a' || 'b' AS concat;",
].join('\n');
await sbx.files.write('/home/user/test.sql', sql);

// Ensure server is running (start if not)
await run('sh -c "cd /home/user/rustgres && (pgrep -f target/debug/rustgres || (nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1)) >/dev/null"');

const q = await run('sh -c "psql \'host=127.0.0.1 port=5433 user=postgres dbname=test\' -f /home/user/test.sql 2>&1"');
console.log('PSQL_E2E_EXIT=' + q.exitCode);
await sbx.close?.();
