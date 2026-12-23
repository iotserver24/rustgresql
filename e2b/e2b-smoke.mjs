// Smoke-test the rustgres-build template: create a sandbox, ship the repo,
// build, and run the binary. Usage: node e2b/e2b-smoke.mjs
import { Sandbox } from 'e2b';
import { readFileSync, writeFileSync } from 'node:fs';
import { execSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const ROOT = '/home/user/rustgresSQL';
const sbx = await Sandbox.create('rustgres-build', { timeoutMs: 21_600_000 });
try {
  const run = (cmd, opts = {}) =>
    sbx.commands.run(cmd, {
      cwd: ROOT,
      timeoutMs: 600_000,
      onStdout: (d) => process.stdout.write(d),
      onStderr: (d) => process.stderr.write(d),
      ...opts,
    });

  console.log('>> shipping source');
  const tar = join(tmpdir(), 'rustgres-src.tar.gz');
  execSync(`git archive --format=tar.gz -o ${tar} HEAD`);
  await sbx.commands.run(`mkdir -p ${ROOT}`, { cwd: '/home/user', timeoutMs: 60_000 });
  await sbx.files.write(`${ROOT}/src.tar.gz`, readFileSync(tar));
  await run('tar xzf src.tar.gz && rm src.tar.gz');

  console.log('>> cargo build');
  const b = await run('cargo build 2>&1 | tail -3');
  if (b.exitCode !== 0) process.exit(1);

  console.log('>> run binary');
  const out = await run('./target/debug/rustgres');
  console.log('binary output:', String(out.stdout).trim());

  const meta = await run('sha256sum target/debug/rustgres | cut -d" " -f1');
  console.log('binary sha256:', String(meta.stdout).trim());
  console.log('SMOKE OK');
} finally {
  await sbx.kill();
}
