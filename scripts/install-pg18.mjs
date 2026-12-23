// Benchmark: rustgres (5433) vs real PostgreSQL 18 (5434) — Debian bookworm PGDG.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, t = 900000) =>
  sbx.commands.run(cmd, { timeoutMs: t, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

// 1. Point PGDG at bookworm (sandbox base distro) and install PG18
const repo = await run([
  'sudo -n true && echo HAVE_SUDO',
  "echo 'deb [signed-by=/usr/share/postgresql-common/pgdg/apt.postgresql.org.gpg] https://apt.postgresql.org/pub/repos/apt bookworm-pgdg main' | sudo tee /etc/apt/sources.list.d/pgdg.list",
  'sudo apt-get update -qq',
  'apt-cache policy postgresql-18 | head -3',
].join(' && '));
console.log('REPO:', repo.stdout?.trim().slice(-200));

const inst = await run('sudo apt-get install -y postgresql-18 2>&1 | tail -2; ls /usr/lib/postgresql/', 900000);
console.log('INSTALL:', inst.stdout?.trim().slice(-300));

// 2. Start PG18 on its own cluster/port 5434
const start = await run([
  'sudo pg_createcluster 18 main --port=5434 2>&1 | tail -1',
  'sudo pg_ctlcluster 18 main start 2>&1 | tail -1',
  'pg_lsclusters | grep 18',
  "sudo -u postgres psql -p 5434 -c \"ALTER USER postgres PASSWORD 'bench';\" 2>&1 | tail -1",
  'sudo -u postgres createdb -p 5434 bench18 2>&1 | tail -1',
].join(' && '), 300000);
console.log('START:', start.stdout?.trim().slice(-300));
await sbx.close?.();
