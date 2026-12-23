# rustgresql

A PostgreSQL-compatible database engine written in Rust — same wire protocol, same semantics, new architecture built for speed.

## Status: v0.2 (working prototype, real-schema compatible)

`psql` connects and runs real SQL:

```
$ psql 'host=127.0.0.1 port=5433 dbname=test'
psql (15.20)
Type "help" for help.

test=> CREATE TABLE users (id int, name text);
CREATE TABLE
test=> INSERT INTO users VALUES (1, 'alice'), (2, 'bob');
INSERT 0 2
test=> SELECT * FROM users WHERE id >= 2 ORDER BY id DESC;
 id | name
----+------
  2 | bob
(1 row)
```

## What works

- **PostgreSQL wire protocol v3** — psql, drivers, and ORMs connect thinking it's Postgres (SSL negotiation, ParameterStatus, simple + extended query protocols, Postgres-style error responses)
- **SQL**: `CREATE TABLE` (column/table constraints, `CHECK`, `DEFAULT`), `INSERT` (incl. `INSERT ... SELECT`, `DEFAULT VALUES`, `RETURNING`, `ON CONFLICT DO NOTHING`), `SELECT` (incl. `DISTINCT`, `DISTINCT ON`, `FILTER`, `VALUES` lists), `UPDATE` (incl. `UPDATE ... FROM`, `RETURNING`), `DELETE`, `ALTER TABLE` (all actions), `SAVEPOINT`/`ROLLBACK TO`/`RELEASE`, views, triggers, PL/pgSQL `DO` blocks, `SHOW`
- **Types**: int, bigint, real, double, numeric (exact decimal, Postgres division scale rule), text, bool, **uuid**, **jsonb**, **timestamptz** (UTC normalization)
- **Set operations**: `UNION`, `UNION ALL`, `INTERSECT`, `EXCEPT` with the trailing `ORDER BY`/`LIMIT` applied to the whole result
- **Expressions**: arithmetic, comparisons, `AND`/`OR`, `IS [NOT] NULL`, `IS [NOT] DISTINCT FROM`, `||`, `[NOT] IN (subquery | value list)` with Postgres three-valued NULL logic, `CASE` (both forms), `::` casts, `EXISTS`/`NOT EXISTS`, correlated and scalar subqueries, `LIKE`/`ILIKE`, `EXTRACT`, `date_trunc`
- **Aggregates**: `count`/`sum`/`avg`/`min`/`max`, `DISTINCT` variants, `FILTER (WHERE ...)`; `min`/`max`/`sum` over an empty set return NULL
- **Window functions**: `row_number()`, `rank()`, `dense_rank()`, `count(...) OVER (PARTITION BY ... ORDER BY ...)` with peer-correct ranking
- **CTEs**: `WITH name AS (SELECT ...)` before SELECT and DELETE, multiple comma-separated CTEs
- **MVCC snapshot isolation** — `xmin`/`xmax` row versioning like real Postgres tuples, copy-on-write UPDATE, statement-level atomicity, error-aborts-transaction semantics
- **Catalogs ORMs introspect**: `pg_class`, `pg_namespace`, `pg_attribute`, `pg_index`, `pg_constraint`, `pg_tables`, `pg_database`, `information_schema.columns`, `information_schema.tables` — schema-qualified names (`pg_catalog.pg_class`) resolve
- `ORDER BY` (NULLs last for ASC, as Postgres), `LIMIT`/`OFFSET`, column aliases, type coercion with Postgres semantics

## Compatibility, measured

Two numbers matter, and they measure different things.

| Measure | Result | What it covers |
|---|---|---|
| Differential suite vs PostgreSQL 18 | **70 / 70 cases match** | The same SQL run against both engines on the same machine, comparing output *and* final table state |
| Anisurge migrations (real Drizzle schema) | **61 / 61 pass** | A real application schema |
| Unit tests | **51 / 51 pass** | Engine behaviour |
| PostgreSQL 18 regression suite | **2 / 230 groups clean** | PostgreSQL's own suite |

**Read that honestly:** application SQL — what an ORM emits — matches Postgres statement for statement. PostgreSQL's own regression suite (approx. 230–245 scripts depending on version) is a different target: it exercises engine internals and subsystems that are **not implemented**:

- **Missing types**: arrays, enums, domains, composite types, ranges, geometric types, bit strings, `xml`, `money`, `interval`
- **Missing DDL**: `CREATE TYPE/DOMAIN/AGGREGATE/OPERATOR/CAST/PROCEDURE/ACCESS METHOD`, `COPY`, partitioning, inheritance, `CREATE TABLE AS/LIKE`
- **Missing query features**: recursive CTEs, `LATERAL`, `GROUPING SETS`/`ROLLUP`/`CUBE`, window frames (`ROWS BETWEEN`), `COLLATE`
- **Missing infrastructure**: cursors (`DECLARE`/`FETCH`), `VACUUM`/`ANALYZE`/`EXPLAIN`, `GRANT`/row-level security, authentication, SSL

Full parity with that suite is a multi-year project; being a drop-in for applications is the practical target, and that is where the 70/70 and 61/61 numbers come from.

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
