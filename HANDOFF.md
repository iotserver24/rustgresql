# Handoff: rustgresSQL (PostgreSQL-compatible engine in Rust)

Everything an agent needs to continue. Measured facts, not intentions.

---

## 1. What we are building

**rustgres** — a PostgreSQL-compatible database engine written in Rust. Same
wire protocol, same SQL semantics, new storage/execution architecture built for
speed. The goal is a drop-in replacement for PostgreSQL so applications can
switch without code changes, eventually 3x (stretch 8x) faster.

- Repo (local): `/mnt/main-ssd/home-data/codes/rustgresSQL`
- GitHub: `iotserver24/rustgresql`, branch `main`
- Language: Rust, ~15,349 lines in `src/` (no third-party SQL engine)
- License: MITNC-1.0, "Copyright (c) 2026 R3AP3R Editz"
- **All commits must be authored as** `iotserver24 <147928812+iotserver24@users.noreply.github.com>`

User's master roadmap (in order):
1. Full PostgreSQL compatibility + correctness  ← **current phase**
2. Heavy optimization — storage + engine, target 3x vs PostgreSQL, stretch 8x
3. >80% test coverage, remove dead/duplicate code, better builds
4. Release 1.0.0 with a Docker image
5. SQL→Rust native compilation (AOT), targeting 8x vs PG, 0 errors, highest
   concurrency, lowest RAM/CPU

Standing user rules:
- Never stop working until it is done; report after each achievement.
- Use web search when confidence < 0.85.
- **Never** silently ignore unsupported syntax — unsupported must error.
- **Never** hardcode expected test output or edit PostgreSQL's expected results.
- **Never** sacrifice transaction correctness or durability for benchmark speed.
- Update `README.md` after each benchmark run.
- Builds/tests run in the **e2b cloud sandbox**, never on the user's laptop.

---

## 2. Where the code lives (sandbox)

| Thing | Location |
|---|---|
| e2b sandbox id | `il8h1i26odo1k4v4werel` (16 GB RAM, 16 cores) |
| Rust source in sandbox | `/home/user/rustgres` |
| PostgreSQL 18 source (REL_18_STABLE) | `/home/user/pg-tests` |
| PostgreSQL 18 binaries (`psql`, `pg_regress`, `pg_dump`) | `/home/user/pg-test-tools/bin` |
| Regression run output | `/home/user/regress-run/` (`results/*.out`, `failures.txt`, `results-summary.txt`) |
| Server log for the run | `/home/user/regress-server.log` |

The run script copies the whole local tree into the sandbox each time, so edit
locally and let the harness ship it.

---

## 3. How to build and test

All of these are run **from the local repo** and orchestrate the sandbox:

```bash
# Full loop: ship → cargo build → unit tests → 61 migrations → differential suite
node scripts/sbx-full.mjs

# Official PostgreSQL 18 regression suite (the real scoreboard)
node scripts/run-official-regress.mjs

# Official suite, one group (fast iteration)
node scripts/run-official-regress.mjs select
node scripts/run-official-regress.mjs partition_join

# Compiler errors only (fast build check)
node scripts/sbx-build.mjs

# Differential suite with full failure detail
node scripts/sbx-diff-only.mjs

# Probe one SQL statement against BOTH engines (best diagnostic tool)
#   edit the `run "..."` lines at the bottom of scripts/sbx-probe.mjs
node scripts/sbx-probe.mjs
```

Key scripts:

| Script | Purpose |
|---|---|
| `scripts/sbx-full.mjs` | unit + migrations + differential, one shot |
| `scripts/run-official-regress.mjs` | runs `scripts/pg-official-regress.sh` in the sandbox |
| `scripts/pg-official-regress.sh` | the real runner: real `parallel_schedule`, real SQL, per-group timeout, restarts the engine on death |
| `scripts/difftest.mjs` + `scripts/difftest-cases.sql` | differential suite (93 case groups) against live PostgreSQL 18 |
| `scripts/sbx-probe.mjs` | ad-hoc A/B probe of one statement |
| `scripts/sbx-build.mjs` | compiler-error-only build |

Manual psql against the engine (inside the sandbox):

```bash
cd /home/user/rustgres && ./target/release/rustgres --data /tmp/d 5433 &
psql -X "host=127.0.0.1 port=5433 dbname=test" -c "SELECT 1"
```

**Note on the 4 GB cap:** `scripts/sbx-full.mjs` sets `ulimit -v 4000000`
(4 GB) because the user asked to keep builds lean. The official regression
runner sets 8 GB because a few groups need it.

---

## 4. Current measured state

| Suite | Result |
|---|---|
| PostgreSQL 18 official regression | **PASS 9 / FAIL 212 / BLOCKED 5 / TIMEOUT 5** of 231 groups |
| Differential vs live PostgreSQL 18 | **156 / 157 case groups match** |
| Application migrations (real Drizzle schema) | **61 / 61 pass** |
| Unit tests | **53 / 53 pass** |

**Read the two compatibility numbers correctly.** They measure different things:

- **156/157 differential** = the SQL an application/ORM actually emits. This is
  the number that decides whether someone can switch. It is essentially done;
  the single remaining difference is `current_setting('TimeZone')`, where this
  engine reports its fixed `UTC` and the test cluster reports `Etc/UTC`.
- **9/231 official** = PostgreSQL's own suite, which tests engine internals and
  whole subsystems. A group passes only with **zero** errors out of 30–900
  statements, so a group rarely flips until every feature it touches exists.

`COMPATIBILITY.md` holds the per-group root causes, error tallies, the
progression log, and documented blockers. Keep it updated.

---

## 5. What is already working

Wire protocol v3 (simple + extended, SSL negotiation, ParameterStatus,
`COPY FROM STDIN` inline data). DDL: `CREATE TABLE` with constraints/`CHECK`/
`DEFAULT`/`PRIMARY KEY`/`UNIQUE`/`REFERENCES`, `CREATE SEQUENCE`,
`CREATE TYPE ... AS ENUM`, `CREATE DOMAIN`, `CREATE INDEX`, `CREATE VIEW`,
`CREATE FUNCTION`/`TRIGGER` (basic PL/pgSQL), `ALTER TABLE` (all actions incl.
`ATTACH`/`DETACH PARTITION`), `TRUNCATE`, `COMMENT ON`, `DROP ...`.
DML: `INSERT` (incl. `INSERT ... SELECT`, `DEFAULT VALUES`, `RETURNING`,
`ON CONFLICT DO NOTHING`), `SELECT` (inner/left/right/full joins, comma joins,
correlated + scalar subqueries, `DISTINCT`, `DISTINCT ON`, `FILTER`, `VALUES`
lists, set operations), `UPDATE` (incl. `FROM`, `RETURNING`), `DELETE`
(incl. alias), `COPY FROM STDIN`/`TO STDOUT` (text + CSV).
Types: int, bigint, real, double, exact `numeric`, text, bool, uuid, jsonb,
timestamptz, arrays (subscripting, `ANY`/`ALL`), enums, domains, `serial`.
Expressions: arithmetic, `AND`/`OR`/`NOT`, `IS [NOT] NULL`/`TRUE`/`FALSE`,
`IS [NOT] DISTINCT FROM`, `||`, `[NOT] IN`, `CASE` (both forms), `::` casts,
`EXISTS`, `LIKE`/`ILIKE`, `~`/`!~` regex, `EXTRACT`, `date_trunc`.
Aggregates with `DISTINCT`/`FILTER`, empty-set → NULL, `HAVING` with or without
`GROUP BY`. Window: `row_number`, `rank`, `dense_rank`, `count OVER`.
Transactions: `BEGIN`/`COMMIT`/`ROLLBACK`, `SAVEPOINT`/`ROLLBACK TO`/`RELEASE`,
error-aborts-transaction (25P02). MVCC (`xmin`/`xmax`, copy-on-write UPDATE).
WAL with CRC32 framing + crash recovery. Declarative partitioning (RANGE/LIST/
HASH/DEFAULT) with real row routing and transparent parent reads. Catalogs:
`pg_class`, `pg_namespace`, `pg_attribute`, `pg_index`, `pg_constraint`,
`pg_tables`, `pg_database`, `pg_depend`, `pg_shdepend`, `pg_init_privs`,
`information_schema.columns`/`tables`, schema-qualified names resolve.
Utility: `EXPLAIN [ANALYZE]` (describes the real plan), `VACUUM`/`ANALYZE`,
`GRANT`/`REVOKE`, `SHOW`, `SET`, cursors (`DECLARE`/`FETCH`/`CLOSE`).

---

## 6. What is left, ordered by impact

Error tallies across the failing suite (each is a statement that could not run):

| Category | Count |
|---|---|
| Unparseable statement | 8,347 |
| `25P02` aborted-txn cascades | 4,006 |
| Missing functions | 3,869 |
| Missing relations/catalogs | 3,589 |
| Lexer-level failures | 1,683 |

Most frequent unparseable statements: index/operator-class DDL (1,968),
partitioning depth (409), `MERGE` (311), bit-string/custom operators `&` (204),
`REINDEX` (114), `INHERITS` (113), `GROUPING SETS` (90), `LOCK` (60),
`COLLATE` (50), `REFRESH MATERIALIZED VIEW` (44).

### Priority list

1. **STABILITY FIRST — one group kills the engine.** `psql` group dies with
   `memory allocation of 1152 bytes failed` (address-space exhaustion). The
   runner now restarts and retries, so this is isolated, but the underlying
   leak/growth is unfixed. Investigate: statement cache in `src/protocol.rs`
   (`stmt_cache`, no eviction), and row/dead-tuple growth across 226 groups.
   **Fixing this makes the scoreboard trustworthy across the whole suite.**
2. **`CREATE OPERATOR` / `CREATE ACCESS METHOD` / operator classes** (~528 stmts)
3. **Partitioning depth**: partition pruning, `ATTACH` with validation,
   `pg_class.relispartition`, partition-bound catalogs (~409)
4. **`MERGE`** — `WHEN MATCHED` / `WHEN NOT MATCHED` (~311)
5. **PL/pgSQL completeness**: loops (`FOR`/`WHILE`/`LOOP`), `RETURN QUERY`,
   `RETURN NEXT`, `GET DIAGNOSTICS`, cursors in functions. Only `IF`,
   `EXCEPTION WHEN` and `RAISE` exist.
6. **Recursive CTEs** (`WITH RECURSIVE`)
7. **`LATERAL`, `GROUPING SETS`/`ROLLUP`/`CUBE`, window frames** (`ROWS BETWEEN`)
8. **Inheritance** (`INHERITS`)
9. **Collations** (`COLLATE`, `pg_collation`)
10. **JSONPath / SQL-JSON** (`json_exists`, `JSON_TABLE`), later full-text
    search (`tsvector`/`tsquery`), geometric types, `xml`/`money`/`interval`

### Documented blocker (cannot pass, do not count as failure)

`LANGUAGE C`: `regress.c` must compile to a shared object loaded via
`:libdir`/`dlsuffix`. There is no C extension ABI. Affects `create_function_c`,
`triggers`, `misc_functions`, `event_trigger`, `fast_default`, plus C-function
setup inside `conversion`, `foreign_data`, `indirect_toast`,
`attribute_version`, `compression_pglz`. These are reported **BLOCKED**.

---

## 7. Hard-won gotchas (these cost hours — read them)

**Harness honesty**
- psql prefixes server errors as `psql:/path:12: ERROR:`, so matching `^ERROR`
  counts every failure as a pass. It once reported **225/231 falsely**. Always
  match `^(psql:.*: )?(ERROR|FATAL):`.
- A **dead server produces no errors**, so silence looks like success. It once
  reported **111/231 falsely**. The runner now detects connection loss and
  dead processes, restarts, and retries the group.
- Never report a number you have not verified the harness computes correctly.

**Crash classes already fixed (do not reintroduce)**
- Infinite view recursion → stack overflow, process abort. Fixed with a
  `view_stack` cycle check on `Executor`.
- `cmp_values` returning `Equal` for values of *different* types made the
  ordering intransitive; Rust's sort **aborts the process**. It is now a total
  order (different kinds ordered by kind).
- Planned column index exceeding a row's width (`Proj::Idx`) → index panic.
- Scalar subquery returning zero columns indexed `columns[0]` → panic.
- `SELECT *` inside an aggregate query hit `unreachable!()`.
- Panics are contained per statement: `Executor::execute` wraps
  `execute_guarded` in `catch_unwind` and turns a panic into an XX000 error.
  (A stack overflow is **not** catchable — that is why recursion had to be
  fixed at the source.)

**Rust/engine traps**
- Writing `/* a /* b */ c */` in a Rust source *comment* starts a real nested
  comment and breaks the build. Describe nesting in prose.
- `eval` is a **free function** with no `Db` handle. Anything needing storage
  (sequences, subqueries) must be folded to literals in
  `Executor::resolve_subqueries` (which has `db`).
- The storage `Mutex` is **not reentrant**. Never re-lock inside a code path
  that already holds `st`; compute what you need on the same borrow, then
  `drop(st)`.
- The storage lock is held across a whole `select()`, which is why correlated
  subqueries route through a separate `select_correlated` path with the lock
  released between rows.
- `INSERT` moves the sequence table out with `std::mem::take` because a
  `DEFAULT nextval()` must advance it while the target table is mutably
  borrowed; it must be put back on **both** the success and error paths.
- `data_ty` / type parsing is lenient: unknown type names become `Text`
  (user-defined types), but genuinely unimplemented built-ins should still be
  rejected so nothing silently "succeeds".
- `PARTITION BY` vs `PARTITION OF` must be disambiguated by peeking two tokens.
- `ALTER TABLE` actions must be recognised **before** `skip_to_action_boundary`,
  which otherwise swallows them.

**e2b SDK traps**
- `commands.run` is unreliable past ~15 s: always
  `setsid nohup script > result.file &` then poll the file.
- `/tmp` writes can be denied — use `/home/user/`.
- `pkill -f <pattern>` is blocked by the tool harness (self-match); use
  `pkill -x rustgres`.

---

## 8. Definition of done

Being a drop-in for applications is the practical target and is nearly met.
Full parity with all 231 official groups is a much longer project; do not claim
it, and never report blocked/skipped/timed-out groups as passes.

Acceptance for any change:
1. `node scripts/sbx-full.mjs` → unit tests green, 61/61 migrations, 93/93
   differential (extend `scripts/difftest-cases.sql` with a case per new
   feature — always compare against real PostgreSQL, never hand-write expected
   output).
2. `node scripts/run-official-regress.mjs` → record the new PASS/FAIL numbers,
   update `COMPATIBILITY.md` and `README.md`.
3. Commit with a message stating what was verified and the measured numbers.
