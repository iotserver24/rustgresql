// Ship the rustgresSQL working tree into an E2B sandbox and build/test it there.
//   node e2b/e2b.mjs <sandboxId> [--test <filter>]
// Ships tracked HEAD + the working diff, builds, and reports the artifact path.
// Never runs cargo locally (user rule: all builds/tests in E2B).
import { Sandbox } from 'e2b';
import { readFileSync, writeFileSync } from 'node:fs';
import { execSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const sandboxId = process.argv[2];
if (!sandboxId) {
  console.error('usage: node e2b/e2b.mjs <sandboxId> [--test <filter>]');
  process.exit(1);
}
const testIdx = process.argv.indexOf('--test');
const testFilter = testIdx > 0 ? process.argv[testIdx + 1] : null;

const ROOT = '/home/user/rustgresSQL';
const BIN = `${ROOT}/target/debug/rustgres`;
const sbx = await Sandbox.connect(sandboxId, { timeoutMs: 21_600_000 });
const run = (cmd, opts = {}) =>
  sbx.commands.run(cmd, {
    cwd: ROOT,
    timeoutMs: 21_600_000,
    onStdout: (d) => process.stdout.write(d),
    onStderr: (d) => process.stderr.write(d),
    ...opts,
  });

async function ship() {
  const tar = join(tmpdir(), 'rustgres-src.tar.gz');
  execSync(`git archive --format=tar.gz -o ${tar} HEAD`);
  execSync('git diff > /tmp/rustgres-work.patch');
  await sbx.commands.run(`mkdir -p ${ROOT}`, { cwd: '/home/user', timeoutMs: 60_000 });
  await sbx.files.write(`${ROOT}/src.tar.gz`, readFileSync(tar));
  await sbx.files.write(`${ROOT}/work.patch`, readFileSync('/tmp/rustgres-work.patch'));

  // Untracked source files the diff cannot carry.
  const untracked = execSync('git ls-files --others --exclude-standard', { encoding: 'utf8' })
    .trim()
    .split('\n')
    .filter((f) => f.startsWith('src/') && f.endsWith('.rs'));

  const st = await run('tar tzf src.tar.gz >/dev/null 2>&1 && echo HAVE_SRC || echo NO_SRC');
  if (String(st.stdout).includes('HAVE_SRC')) {
    // Fresh tree: unpack, then make a base commit so the patch applies cleanly.
    await run('rm -rf src Cargo.toml Cargo.lock rust-toolchain.toml .git 2>/dev/null || true');
    await run('tar xzf src.tar.gz && rm src.tar.gz && git init -q && git add -A && ' +
      'git -c user.email=a@b -c user.name=a commit -qm base');
  } else {
    await run('git reset -q --hard && git clean -qfd -e target');
  }
  const applied = await run('git apply work.patch && echo APPLIED');
  for (const f of untracked) {
    await sbx.files.write(`${ROOT}/${f}`, readFileSync(f));
  }
  return String(applied.stdout ?? '').includes('APPLIED');
}

console.log('>> shipping source');
if (!(await ship())) {
  console.error('patch failed to apply');
  process.exit(1);
}

if (testFilter) {
  console.log(`>> cargo test ${testFilter}`);
  const t = await run(`cargo test ${testFilter} 2>&1 | tail -6`);
  if (t.exitCode !== 0) process.exit(1);
}

console.log('>> cargo build');
const b = await run('cargo build 2>&1 | tail -3');
if (b.exitCode !== 0) {
  console.error('build failed');
  process.exit(1);
}

const meta = await run(`sha256sum ${BIN} | cut -d' ' -f1`);
console.log('binary sha256:', String(meta.stdout).trim());
