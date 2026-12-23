// Debug <> behavior: SELECT with WHERE a <> 2.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, timeoutMs = 300000) =>
  sbx.commands.run(cmd, { timeoutMs, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const sql = [
  "CREATE TABLE t (a int, b text);",
  "INSERT INTO t VALUES (1, 'x'), (2, 'y'), (3, 'z');",
  "SELECT b, a FROM t WHERE a <> 2;",
  "SELECT b FROM t WHERE a <> 2;",
  "SELECT b FROM t WHERE a = 1 OR a = 3;",
].join('\n');
await sbx.files.write('/home/user/debug.sql', sql);

await run('sh -c "pkill -x rustgres; sleep 0.3; cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 & sleep 1"');
const q = await run('sh -c "psql \'host=127.0.0.1 port=5433 dbname=test\' -f /home/user/debug.sql 2>&1"');
console.log('DEBUG_EXIT=' + q.exitCode);
await sbx.close?.();
