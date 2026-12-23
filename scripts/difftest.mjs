// Differential compatibility harness: run the SAME case against PostgreSQL
// and rustgres on the same machine, compare statement outcomes and final
// table state. Runs inside the sandbox (node required).
//
// usage: node scripts/difftest.mjs [--cases FILE] [--pgport 5432] [--rgport 5433]
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';

const argv = process.argv.slice(2);
const arg = (n, d) => { const i = argv.indexOf(`--${n}`); return i >= 0 ? argv[i + 1] : d; };
const CASES = arg('cases', '/home/user/rustgres/scripts/difftest-cases.sql');
const PGPORT = arg('pgport', '5432');
const RGPORT = arg('rgport', '5433');
const PGDB = arg('pgdb', 'difftest');
const RGDB = arg('rgdb', 'test');

function run(cmd, args, input) {
  return new Promise(resolve => {
    const p = spawn(cmd, args, { stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '', err = '';
    p.stdout.on('data', d => (out += d));
    p.stderr.on('data', d => (err += d));
    p.on('close', code => resolve({ code, out, err }));
    p.stdin.end(input ?? '');
  });
}

// PostgreSQL runs as the `postgres` system user in this sandbox (peer auth
// on the unix socket); rustgres accepts TCP without credentials.
const q = (which, sql) =>
  which === 'pg'
    ? run('sudo', ['-n', '-u', 'postgres', 'psql', '-X', '-q', '-A', '-t',
        '-v', 'ON_ERROR_STOP=0', '-d', PGDB], sql)
    : run('psql', ['-X', '-q', '-A', '-t', '-v', 'ON_ERROR_STOP=0',
        '-h', '127.0.0.1', '-p', RGPORT, '-d', RGDB], sql);

// Normalise volatile values and prose so only the semantic outcome is
// compared: uuids, timestamps, file/line prefixes, whitespace.
function canon(s) {
  return s
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, '<uuid>')
    .replace(/\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(\.\d+)?([+-]\d{2})?/g, '<ts>')
    // One marker per failed statement. PG adds DETAIL/HINT/LINE/caret
    // context lines that rustgres does not; comparing prose would report
    // differences that are not behavioural.
    .replace(/^psql:.*?:\d+: (ERROR|WARNING|NOTICE):.*$/gm, '$1')
    .replace(/^(ERROR|FATAL|PANIC):.*$/gm, 'ERROR')
    .replace(/^(DETAIL|HINT|CONTEXT|STATEMENT|LINE [0-9]+):.*$/gm, '')
    .replace(/^\s*\^+\s*$/gm, '')
    .replace(/^psql: (error|warning):.*$/gim, 'CONNERR')
    .replace(/sudo: error initializing audit plugin.*/g, '')
    // EXPLAIN output is engine-internal (costs, timings, row estimates), so
    // plan lines are dropped for comparison. Acceptance is still verified:
    // the statement must not error.
    .replace(/^(Seq Scan|Index Scan|Nested Loop|Subquery Scan|Values Scan|Result|Aggregate|Sort|Unique|Limit|Group Key|Planning Time|Execution Time|Filter:|Sort Key:|->).*$/gm, '<plan>')
    .replace(/[ \t]+/g, ' ')
    .split('\n').map(l => l.trim()).filter(Boolean).join('\n');
}

async function reset(which) {
  // Each case starts from an empty schema. Both sides are cleared by asking
  // the database itself, so no side can leak state into the next case.
  const tSql = which === 'pg'
    ? `SELECT table_name FROM information_schema.tables WHERE table_schema='public' ORDER BY table_name;`
    : `SELECT relname FROM pg_class WHERE relkind='r' ORDER BY relname;`;
  const vSql = which === 'pg'
    ? `SELECT table_name FROM information_schema.views WHERE table_schema='public' ORDER BY table_name;`
    : `SELECT relname FROM pg_class WHERE relkind='v' ORDER BY relname;`;
  for (let pass = 0; pass < 3; pass++) {
    const v = await q(which, vSql);
    const views = v.out.split('\n').map(s => s.trim()).filter(Boolean);
    for (const t of views) await q(which, `DROP VIEW IF EXISTS "${t}" CASCADE;`);
    const r = await q(which, tSql);
    const tables = r.out.split('\n').map(s => s.trim()).filter(Boolean);
    if (tables.length === 0) break;
    for (const t of tables) await q(which, `DROP TABLE IF EXISTS "${t}" CASCADE;`);
  }
  // Sequences must be cleared too, otherwise a counter carries into the next
  // case and the expected values drift.
  const sSql = which === 'pg'
    ? `SELECT sequence_name FROM information_schema.sequences WHERE sequence_schema='public';`
    : `SELECT relname FROM pg_class WHERE relkind='S';`;
  const sq = await q(which, sSql);
  for (const n of sq.out.split('\n').map(s => s.trim()).filter(Boolean)) {
    await q(which, `DROP SEQUENCE IF EXISTS "${n}" CASCADE;`);
  }
  // Functions: the DO-block DROP-FUNCTION-ALL trick works on both sides.
  await q(which, `DO $$ DECLARE r record; BEGIN FOR r IN
    SELECT routine_name FROM information_schema.routines WHERE routine_schema='public'
    LOOP EXECUTE format('DROP FUNCTION IF EXISTS %I() CASCADE', r.routine_name); END LOOP;
  END $$;`);
}

async function dumpState(which) {
  const tSql = which === 'pg'
    ? `SELECT table_name FROM information_schema.tables WHERE table_schema='public' ORDER BY table_name;`
    : `SELECT relname FROM pg_class WHERE relkind='r' ORDER BY relname;`;
  const r = await q(which, tSql);
  const tables = r.out.split('\n').map(s => s.trim()).filter(Boolean);
  const parts = [];
  for (const t of tables) {
    const d = await q(which, `SELECT * FROM "${t}";`);
    const rows = canon(d.out).split('\n').filter(Boolean).sort();
    parts.push(`TABLE ${t} :: ${rows.join(' ')}`);
  }
  return parts.join('\n');
}

const src = readFileSync(CASES, 'utf8');
// A case may legitimately contain a literal '---' line inside SQL? None do;
// cases are separated by lines that are exactly '---'.
const cases = src.split(/^\s*---\s*$/m).map(s => s.trim()).filter(Boolean);

let pass = 0;
const failures = [];

for (let i = 0; i < cases.length; i++) {
  const sql = cases[i];
  await reset('pg');
  await reset('rg');

  const a = await q('pg', sql);
  const b = await q('rg', sql);
  const stateA = await dumpState('pg');
  const stateB = await dumpState('rg');

  const outA = canon(a.out + '\n' + a.err);
  const outB = canon(b.out + '\n' + b.err);
  const same = outA === outB && stateA === stateB;

  if (same) {
    pass++;
  } else {
    failures.push({ n: i + 1, sql, outA, outB, stateA, stateB });
  }
}

console.log(`DIFF_RESULT=${pass}/${cases.length} match`);
for (const f of failures) {
  console.log(`\n=== CASE ${f.n} DIFFERS ===`);
  console.log(`SQL: ${f.sql.replace(/\s+/g, ' ').slice(0, 220)}`);
  if (f.outA !== f.outB) {
    console.log(`  PG out:\n${f.outA.split('\n').slice(0, 12).map(l => '    ' + l).join('\n')}`);
    console.log(`  RG out:\n${f.outB.split('\n').slice(0, 12).map(l => '    ' + l).join('\n')}`);
  }
  if (f.stateA !== f.stateB) {
    console.log(`  PG state:\n${f.stateA.split('\n').slice(0, 10).map(l => '    ' + l).join('\n')}`);
    console.log(`  RG state:\n${f.stateB.split('\n').slice(0, 10).map(l => '    ' + l).join('\n')}`);
  }
}
console.log('DIFF_DONE');
