// Debug: run one migration file and show the real psql output + exit code.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 120000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const sql = readFileSync('test-db/migrations/0000_perpetual_blur.sql', 'utf8');
await sbx.files.write('/home/user/mig.sql', sql);
const r = await run('sh -c "psql -q \'host=127.0.0.1 port=5433 dbname=test\' -v ON_ERROR_STOP=1 -f /home/user/mig.sql; echo PSQL_EXIT:$?"');
console.log('--- direct exit check ---');
const r2 = await run('sh -c "cat /home/user/mig.sql | head -12"');
await sbx.close?.();
