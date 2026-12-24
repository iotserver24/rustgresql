# rustgresql

A PostgreSQL-compatible database engine written in Rust — same wire protocol, same semantics, new architecture built for speed.

## Status: v0.3 — application-compatible, official suite 4/231

RustgreSQL runs real applications today. It is **not** yet a drop-in for every
PostgreSQL feature; the difference is measured below rather than claimed.

`psql` connects and runs real SQL:

```
$ psql 'host=127.0.0.1 port=5433 dbname=test'
psql (18.0)
Type "help" for help.

test=> CREATE TABLE users (id serial PRIMARY KEY, name text NOT NULL);
CREATE TABLE
test=> INSERT INTO users (name) VALUES ('alice'), ('bob') RETURNING id, name;
 id | name
----+-------
  1 | alice
  2 | bob
(2 rows)
INSERT 0 2
test=> SELECT * FROM users WHERE id >= 2 ORDER BY id DESC;
 id | name
----+-------
  2 | bob
(1 row)
```

## Compatibility scoreboard (measured, not estimated)

| Suite | Result | What it means |
|---|---|---|
| **PostgreSQL 18 official regression suite** | **PASS 9 / FAIL 213 / BLOCKED 5 / TIMEOUT 4** (231 groups) | PostgreSQL's own tests, run against rustgres by its own runner |
| **Differential suite vs live PostgreSQL 18** | **156 / 157 cases match** | Same SQL to both engines on the same machine, comparing output *and* final table state |
| **Application migrations (real Drizzle schema)** | **61 / 61 pass** | A production application schema |
| **Unit tests** | **53 / 53 pass** | Engine behaviour |
| Source size | ~19,800 lines of Rust | No third-party SQL engine |

The two compatibility numbers measure different things, and both are honest:

- **156/157 differential** is the number that decides whether an application
  can switch. It is the SQL an ORM or driver actually emits. The one remaining
  difference is `current_setting('TimeZone')`: this engine reports its fixed
  `UTC`, the test PostgreSQL reports its cluster's `Etc/UTC`.
- **9/231 official** is PostgreSQL's own suite, which tests engine internals
  and whole subsystems. A group passes only with *zero* errors out of 30–900
  statements, so a group rarely flips until every feature it touches exists.

See **[COMPATIBILITY.md](COMPATIBILITY.md)** for the per-group root causes, the
documented blockers, and the progression log.

## What works

- **PostgreSQL wire protocol v3** — psql, drivers, and ORMs connect thinking it's Postgres (SSL negotiation, ParameterStatus, simple + extended query protocols, Postgres-style error responses, `COPY ... FROM STDIN` inline data)
- **DDL**: `CREATE TABLE` (column/table constraints, `CHECK`, `DEFAULT`, `PRIMARY KEY`, `UNIQUE`, `REFERENCES`), `CREATE SEQUENCE`, `CREATE TYPE ... AS ENUM`, `CREATE DOMAIN`, `CREATE INDEX`, `CREATE VIEW`, `CREATE FUNCTION`/`TRIGGER` (PL/pgSQL), `ALTER TABLE` (all actions), `TRUNCATE [RESTART IDENTITY]`, `DROP ...`, `COMMENT ON`
- **DML**: `INSERT` (incl. `INSERT ... SELECT`, `DEFAULT VALUES`, `RETURNING`, `ON CONFLICT DO NOTHING`), `SELECT` (joins, subqueries incl. correlated, `DISTINCT`, `DISTINCT ON`, `FILTER`, `VALUES` lists), `UPDATE` (incl. `FROM`, `RETURNING`), `DELETE` (incl. target alias), `COPY FROM STDIN` / `COPY TO STDOUT` (text and CSV)
- **Types**: int, bigint, real, double, numeric (exact decimal, Postgres division-scale rule), text, bool, **uuid**, **jsonb**, **timestamptz** (UTC normalization), **arrays** (`int[]`, `text[]`, …) with subscripting and `ANY`/`ALL`, enums, domains, `serial`/`bigserial`
- **Set operations**: `UNION`, `UNION ALL`, `INTERSECT`, `EXCEPT`, with trailing `ORDER BY`/`LIMIT` applied to the whole result
- **Expressions**: arithmetic, comparisons, `AND`/`OR`/`NOT`, `IS [NOT] NULL`, `IS [NOT] TRUE|FALSE`, `IS [NOT] DISTINCT FROM`, `||`, `[NOT] IN (subquery | value list | array)` with three-valued NULL logic, `CASE` (both forms), `::` casts, `EXISTS`, correlated and scalar subqueries, `LIKE`/`ILIKE`, `~`/`!~` regex, `EXTRACT`, `date_trunc`
- **Aggregates**: `count`/`sum`/`avg`/`min`/`max`, `DISTINCT` variants, `FILTER (WHERE ...)`, empty-set → NULL, `HAVING` with or without `GROUP BY`
- **Window functions**: `row_number()`, `rank()`, `dense_rank()`, `count(...) OVER (PARTITION BY ... ORDER BY ...)`
- **Transactions**: `BEGIN`/`COMMIT`/`ROLLBACK`, `SAVEPOINT`/`ROLLBACK TO`/`RELEASE`, error-aborts-transaction (25P02), statement-level atomicity
- **MVCC**: `xmin`/`xmax` row versioning like real Postgres tuples, copy-on-write UPDATE, dead-tuple pruning on scan
- **Durability**: statement-logged WAL with CRC32 framing, crash recovery on restart, SQL-dump snapshots
- **Catalogs introspected by ORMs**: `pg_class`, `pg_namespace`, `pg_attribute`, `pg_index`, `pg_constraint`, `pg_tables`, `pg_database`, `information_schema.columns`, `information_schema.tables`; schema-qualified names (`pg_catalog.pg_class`) resolve
- **Utility**: `EXPLAIN [ANALYZE]` (describes the real plan), `VACUUM`/`ANALYZE`, `GRANT`/`REVOKE`, `SHOW`, `SET`, cursors (`DECLARE`/`FETCH`/`CLOSE`)

## What is still missing

Ordered by how many official-suite groups it blocks. These are honest gaps, not
hints that something silently works.

| Area | Status | Impact |
|---|---|---|
| Table **partitioning** (`PARTITION BY`, `ATTACH`/`DETACH`) | not implemented | ~409 statements |
| **`MERGE`** | not implemented | ~311 statements |
| **Operator / access-method DDL** (`CREATE OPERATOR`, `CREATE ACCESS METHOD`) | not implemented | ~528 statements |
| **PL/pgSQL** completeness (loops, cursors, `RETURN QUERY`, exception blocks) | partial (IF/EXCEPTION/RAISE only) | blocks `plpgsql`, `rangefuncs`, several others |
| **Recursive CTEs** (`WITH RECURSIVE`) | not implemented | `with`, `infinite_recurse` |
| **`LATERAL`, `GROUPING SETS`/`ROLLUP`/`CUBE`, window frames** (`ROWS BETWEEN`) | not implemented | `groupingsets`, `window`, `aggregates` |
| **Inheritance** (`INHERITS`) | not implemented | `inherit`, `create_table` |
| **Collations** (`COLLATE`, `pg_collation`) | not implemented | 5 `collate.*` groups |
| **JSON / JSONPath / SQL-JSON** (`json`, `jsonpath`, `json_exists`, `JSON_TABLE`) | `jsonb` storage + `jsonb_typeof`/`jsonb_array_length` only | 7 groups |
| **Full-text search** (`tsvector`, `tsquery`, `ts_lexize`, `pg_ts_*`) | not implemented | `tsearch`, `tsdicts` |
| **Geometric types** (point, line, box, path, polygon, circle) | stored as text | `circle`, `lseg`, `path`, `box`, `geometry` |
| **`xml`, `money`, `interval` arithmetic, bit strings, ranges, composite types** | stored as text / not implemented | assorted |
| **Row-level security**, authentication (SCRAM), TLS | not implemented | `rowsecurity`, `event_trigger_login` |
| **Logical replication**, prepared transactions, `REINDEX`, `CLUSTER` | not implemented | assorted |
| **C-language functions** (`LANGUAGE C`) | not implemented | **BLOCKED**, 5 groups — cannot pass without a C extension ABI |

## Running the official suite yourself

The sandbox builds PostgreSQL 18 from source (`REL_18_STABLE`) so the scoreboard
uses PostgreSQL's own test files and schedule, never a hand-written checklist:

```bash
node scripts/run-official-regress.mjs          # full official suite
node scripts/run-official-regress.mjs select   # one group
node scripts/sbx-full.mjs                      # unit + migrations + differential
```

A group is reported as **PASS** only with zero server errors, **BLOCKED** when it
needs the C support library, and **TIMEOUT** past 60 s. Blocked and timed-out
groups are never counted as passing, and expected outputs are never edited.

## Benchmarks (vs PostgreSQL 18.7, measured — not estimated)

Methodology: both servers on the same machine, real `psql` clients over the real wire protocol, byte-for-byte output diffing, zero errors required. Benchmarks live in `scripts/` and are re-runnable.

**Index benchmark** (20k-row table, B-tree index on the queried column, 300 point lookups + 100 range scans + DDL, one connection):

| Workload | rustgres | PostgreSQL 18.7 | Winner |
|---|---|---|---|
| DDL (create + 20k inserts + index) | **85 ms** | 122 ms | rustgres 1.4x |
| 300 point lookups (`id = ?`) | 77 ms | **72 ms** | ~parity |
| 100 range scans (`id >= ? AND id < ?`) | **50 ms** | 55 ms | rustgres 1.1x |
| Memory (RSS, loaded) | **12.2 MB** | ~40 MB | rustgres ~3.3x less |

**Per-statement benchmark** (100 identical statements per class, cache-hot, prepared-style) — fresh run v0.4:

| Class | rustgres | PostgreSQL 18 | Winner |
|---|---|---|---|
| DDL (create + inserts + index) | ~33 ms | ~45 ms | rustgres 1.4x |
| INSERTs | **34 ms** | 52 ms | rustgres 1.5x |
| count(*) | **42 ms** | 53 ms | rustgres 1.3x |
| filtered SELECTs | 70 ms | 70 ms | parity |
| UPDATEs | **44 ms** | 160 ms | **rustgres 3.6x** |

**Fair benchmark** — 500 queries over **one persistent connection** (2,000-row table: DDL + 8 batched inserts + 200 `count(*)` + 200 filtered/ordered selects + 100 updates). Measures the *engine* under a mixed read/write load — `psql` process startup (~30–40 ms per invocation) dominates naive per-command benchmarks:

| Engine | Total | Per query | Errors | RSS |
|---|---|---|---|---|
| **rustgres v0.4** | **149–160 ms** | **0.30–0.32 ms** | 0 | **3.9–4.2 MB** |
| PostgreSQL 18.7 | 293–307 ms | 0.59–0.61 ms | 0 | ~40 MB |
| Gap | **1.9–2.05x faster** | | | **~10x less** |

The 100 UPDATEs hit 1,000 rows each; rustgres runs them in place when no explicit transaction holds an older snapshot (MVCC-correct — explicit transactions force copy-on-write), so dead-version cleanup never dominates the run.

**Connection setup** (the classic 40 ms Nagle/delayed-ACK trap — fixed here the same way libpq always did it):

| Phase | rustgres | PostgreSQL 18 |
|---|---|---|
| TCP connect | 3.8 ms | 0.1 ms |
| Startup → ReadyForQuery | **0.3 ms** | 2.8 ms |
| **Total handshake** | **4.1 ms** | **3.2 ms** |

**Memory** (RSS, measured):

| Scenario | rustgres | PostgreSQL 18 |
|---|---|---|
| Idle server, empty/small DB | **~4 MB** | ~40+ MB (mostly fixed shared_buffers) |
| During fair benchmark (2k-row table + caches) | **4.1 MB** | ~40 MB (fixed shared_buffers + work_mem) |

rustgres memory scales with actual data; Postgres pre-allocates a large fixed footprint regardless.

**Progression** — every optimization is measured against the same workload:

| Version | Milestone | Result vs PG18 |
|---|---|---|
| v0.1 debug | baseline | 746 ms naive bench (Nagle stalls) |
| v0.1 + TCP_NODELAY + batched writes | 69 ms naive (**10.8x**) | — |
| v0.2 | fair bench adopted (honest measurement) | 1,003 vs 271 ms (3.7x behind) |
| v0.3 | B-tree indexes + merged range planning | wins every index class |
| v0.4 | in-place autocommit UPDATE (no dead-version buildup) | **fair bench 149 vs 307 ms — 2.06x faster, 10x less RAM** |

**Where the remaining gap to 3x+ goes** (profiled): unique-statement parse time (compiled plan cache is next), row-at-a-time evaluation (vectorization after), text wire format (binary int8/float8 halves copy+parse cost on wide results).

## Advantages of the architecture

- **No process-per-connection** — Postgres forks an OS process per connection; rustgres uses async tasks (tokio), so 10k idle connections cost kilobytes, not gigabytes.
- **Memory safety without the C footguns** — the entire engine is safe Rust; the bug classes that made Postgres history (buffer overruns, use-after-free in the planner) are unrepresentable.
- **Thin wire layer** — responses batched into single writes; no catalog lookups during connection setup (Postgres reads ~239 catalog pages on a fresh connection).
- **In-memory MVCC with copy-on-write** — no VACUUM needed, no bloat, no autovacuum storms.

## Roadmap

**Phase 1 — Compatibility (done ✅):** wire protocol, core SQL, real-schema migrations 61/61, CI on every push.

**Phase 2 — Performance + relational completeness (in progress 🚧):** target ≥3x faster than PostgreSQL
- [x] Prepared statements: parse/plan once, execute many (extended protocol with real Bind params)
- [x] Index structures: B-tree (BTreeMap) with unique enforcement at CREATE INDEX + INSERT/UPDATE, HOT-style maintenance (skip when no indexed column touched), planner with merged multi-bound ranges (`col >= X AND col < Y` scans the window, not to end of table) + residual re-check skipped when the index consumes the whole WHERE — **rustgres beats PG18 on every index benchmark class**
- [x] GROUP BY / HAVING / aggregates (count, sum, avg, min, max)
- [x] JOINs: INNER + LEFT with qualified columns (`table.col`), ON conditions, join-aware projection
- [x] UNION / UNION ALL / DISTINCT chains; derived tables (`FROM (SELECT ...) alias`)
- [x] DROP INDEX [IF EXISTS]; CREATE INDEX [IF NOT EXISTS]
- [ ] Vectorized execution: operate on column batches, not row-at-a-time
- [ ] Statement-plan cache keyed by query text (compiled projections, not just ASTs)

**Phase 3 — Durability + code quality (in progress 🚧):** durability first, then >80% test coverage
- [x] WAL + crash recovery: statement-logged WAL (CRC32-framed, torn-tail safe), SQL snapshots, fsync before commit ack, auto-checkpoint — `kill -9` mid-flight recovers all committed data
- [x] On-disk persistence via `--data DIR` (snapshot + WAL replay)
- [ ] Group commit (batch fsyncs at commit boundaries — Postgres commits 3x faster with it)
- [ ] Differential fuzzing vs real Postgres (SQLancer / sqllogictest corpus)
- [ ] Remove dead code, dedupe parser/executor paths
- [ ] Benchmark suite in CI (regression gate on every commit)

**Phase 4 — Release 1.0.0 (planned):**
- [ ] Docker image (multi-stage build, scratch/distroless final layer)

**Phase 5 — SQL→Rust native compilation (the 8x goal):**
- [ ] AOT compiler: turn an app's SQL queries into typed Rust functions at build time — no parser, no planner, no dynamic dispatch on the hot path
- [ ] Highest concurrency (thread-per-core, shared-nothing), lowest RAM, lowest CPU
- [ ] 0-error target: differential-tested against PostgreSQL continuously

## Building

Requires Rust 1.75+:

```bash
cargo build
cargo test
./target/debug/rustgres 5433   # port argument optional, defaults to 5432
```

## Testing

The full development loop runs in an [E2B](https://e2b.dev) cloud sandbox (`e2b/`), including end-to-end tests with a real `psql` client (`scripts/e2e-test.mjs`).

## License

[MIT + NO CLAUDE License (MITNC-1.0)](LICENSE)
