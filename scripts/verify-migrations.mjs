// Verify migrations genuinely created schema: count tables via psql against
// rustgres, and check whether information_schema exists at all.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 120000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const sql = [
  "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public';",
  "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1 LIMIT 8;",
  "SELECT count(*) FROM \"users\";",
  "SELECT count(*) FROM \"chat_rooms\";",
].join('\n');
await sbx.files.write('/home/user/verify.sql', sql);
const r = await run('sh -c "psql \'host=127.0.0.1 port=5433 dbname=test\' -f /home/user/verify.sql 2>&1"');
console.log('VERIFY_EXIT=' + (r.exitCode ?? ''));
// Check a migration with DO block truly errored or silently skipped
await sbx.files.write('/home/user/probe.sql', "DO $$ BEGIN RAISE NOTICE 'x'; END $$;");
const r2 = await run('sh -c "psql \'host=127.0.0.1 port=5433 dbname=test\' -f /home/user/probe.sql 2>&1"');
await sbx.close?.();
