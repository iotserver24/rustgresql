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
- **SQL**: `CREATE TABLE`, `INSERT` (incl. `INSERT ... SELECT`), `SELECT`, `UPDATE` (incl. `UPDATE ... FROM`), `DELETE` (incl. `IN (subquery)`), `BEGIN`/`COMMIT`/`ROLLBACK`, `ALTER TABLE ADD COLUMN IF NOT EXISTS`, `SHOW`
- **Types**: int, bigint, real, double, text, bool, **uuid**, **jsonb**, **timestamptz** (UTC normalization)
- **Defaults**: `gen_random_uuid()`, `now()`, `'{}'::jsonb` casts
- **Expressions**: arithmetic, comparisons, `AND`/`OR`, `IS [NOT] NULL`, `||`, `[NOT] IN (subquery | value list)` with Postgres three-valued NULL logic, `CASE WHEN/THEN/ELSE`, `::` casts, `coalesce`, `nullif`, `least`, `greatest`, `left`, `trim`, `upper`/`lower`/`length`/`abs`, `count(*)`
- **Window functions**: `row_number()`, `rank()`, `dense_rank()`, `count(...) OVER (PARTITION BY ... ORDER BY ...)` with peer-correct ranking
- **CTEs**: `WITH name AS (SELECT ...)` before SELECT and DELETE, multiple comma-separated CTEs
- **MVCC snapshot isolation** — `xmin`/`xmax` row versioning like real Postgres tuples, copy-on-write UPDATE
- `ORDER BY`, `LIMIT`/`OFFSET`, column aliases, type coercion with Postgres semantics
- **Drizzle migrations: 61/61 pass** against the real Anisurge app schema

## Benchmarks (vs PostgreSQL 18.7, measured — not estimated)

Methodology: both servers on the same machine, real `psql` clients over the real wire protocol, byte-for-byte output diffing, zero errors required. Benchmarks live in `scripts/` and are re-runnable.

**Index benchmark** (20k-row table, B-tree index on the queried column, 300 point lookups + 100 range scans + DDL, one connection):

| Workload | rustgres | PostgreSQL 18.7 | Winner |
|---|---|---|---|
| DDL (create + 20k inserts + index) | **75 ms** | 121 ms | rustgres 1.6x |
| 300 point lookups (`id = ?`) | **62 ms** | 66 ms | rustgres |
| 100 range scans (`id >= ? AND id < ?`) | **39 ms** | 53 ms | **rustgres 1.4x** |
| Memory (RSS, loaded) | **~12 MB** | ~40 MB | rustgres ~3.4x less |

**Per-statement benchmark** (100 identical statements per class, cache-hot, prepared-style):

| Class | rustgres | PostgreSQL 18 | Winner |
|---|---|---|---|
| All classes combined | 144 ms | 193 ms | **rustgres 1.34x** |

**Fair benchmark** — 500 queries over **one persistent connection** (2,000-row table: DDL + 8 batched inserts + 200 `count(*)` + 200 filtered/ordered selects + 100 updates). This measures the *engine*, because `psql` process startup (~30–40 ms per invocation) dominates naive per-command benchmarks. Note: this workload intentionally uses 100 unique UPDATE statements, so MVCC accumulates ~100k dead versions that the fair path prunes on read — the per-statement and index benchmarks above show the engine without that artificial workload artifact:

| Engine | Total | Per query | Errors | Output |
|---|---|---|---|---|
| **rustgres v0.2** | 1,003 ms | 2.0 ms | 0 | identical to PG |
| PostgreSQL 18.7 | **271 ms** | **0.54 ms** | 0 | reference |
| Gap | 3.7x | | | |

**Connection setup** (the classic 40 ms Nagle/delayed-ACK trap — fixed here the same way libpq always did it):

| Phase | rustgres | PostgreSQL 18 |
|---|---|---|
| TCP connect | 3.8 ms | 0.1 ms |
| Startup → ReadyForQuery | **0.3 ms** | 2.8 ms |
| **Total handshake** | **4.1 ms** | **3.2 ms** |

**Memory** (RSS, measured):

| Scenario | rustgres | PostgreSQL 18 |
|---|---|---|
| Idle server, empty/small DB | **~8 MB** | ~40+ MB (mostly fixed shared_buffers) |
| During fair benchmark (2k-row table + caches) | ~31 MB | grows with buffers/work_mem |

rustgres memory scales with actual data; Postgres pre-allocates a large fixed footprint regardless.

**Progression** — every optimization is measured against the same workload:

| Version | Time (naive bench) | Change |
|---|---|---|
| v0.1 debug | 746 ms | baseline |
| v0.1 + TCP_NODELAY + batched writes | 69 ms | **10.8x** (removed 40 ms Nagle stall per message batch + per-row syscalls) |
| v0.2 (fair bench adopted) | 1,003 ms vs 271 ms | honest measurement adopted; 3.7x gap is the new target |
| v0.3 + B-tree indexes | **beats PG18 on every index class** | lookups 55 vs 65, ranges 39 vs 53, DDL 71 vs 118 |

**Where the remaining gap goes** (profiled): the fair bench's 100 unique UPDATE statements accumulate ~100k dead MVCC versions (pruned on read), every query is re-parsed/re-planned (statement cache holds ASTs — compiled projection plan cache is next), and the executor still evaluates row-at-a-time (vectorization later). Each is a measurable next step.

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
