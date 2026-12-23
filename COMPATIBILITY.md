# RustgreSQL compatibility report

Measured, not estimated. Regenerate with:

```
node scripts/run-official-regress.mjs          # official suite
node scripts/sbx-full.mjs                      # unit + migrations + differential
```

Reference: PostgreSQL 18 (`REL_18_STABLE`), built in the sandbox at
`/home/user/pg-test-tools` from the official source tree. The test SQL and
`parallel_schedule` come from that tree, so the expectations are PostgreSQL's
own and are never edited.

## Scoreboard

| Suite | Result |
|---|---|
| PostgreSQL 18 official regression (`src/test/regress`) | **PASS 4 / FAIL 221 / BLOCKED 5 / TIMEOUT 1** (231 groups) |
| Differential suite vs live PostgreSQL 18 | 86 / 86 cases match |
| Application migrations (real Drizzle schema) | 61 / 61 pass |
| Unit tests | 52 / 52 pass |

A group is **PASS** only when it runs to completion with zero server errors.
Groups needing the C-language support library (`regress.so`) are **BLOCKED**,
never counted as passing. A group that hangs past the 60 s launcher is
**TIMEOUT**. Skipped or blocked tests are never reported as passes.

## Root causes, ordered by number of blocked groups

Counts are error counts within the failing group, so one missing feature in a
setup statement can dominate.

| Root cause | Groups affected | Status |
|---|---|---|
| `CREATE TYPE` (enum, composite, shell) | domain, enum, equivclass, rowtypes, rowtypes_alter, polymorphism | missing |
| `CREATE SEQUENCE` / `nextval` / `currval` | sequence, alter_table, serial | missing |
| `TRUNCATE` | truncate, copy2 | missing |
| `EXPLAIN` | explain, memoize, predicate, select_views | missing |
| Cursor `DECLARE` / `FETCH` / `CLOSE` | rowtypes_alter, portals | missing |
| `COPY FROM` / `COPY TO` | copy, copy2, copyselect, copydml, jsonb | missing |
| Table partitioning (`PARTITION BY`, `ATTACH`) | partition_join, partition_prune, partition_aggregate, partition_info, indexing, hash_part | missing |
| `GRANT` / `REVOKE` / roles | event_trigger_login, create_role, privileges | missing |
| PL/pgSQL dollar-quoted bodies (`AS $$ ... $$`) | plpgsql, rangefuncs, create_function_sql, plancache | partial |
| `COMMENT ON` | alter_table, comments | missing |
| JSON/JSONPath (`json`, `jsonb`, `jsonpath`, SQL/JSON) | 7 groups | partial |
| Full-text search (`tsvector`, `tsquery`, `pg_ts_*`) | tsearch, tsdicts | missing |
| Catalogs still absent (`pg_ts_parser`, `pg_prepared_statements`, `pg_tablespace`) | prepare, tablespace, tsearch | partial |
| Window aggregates (`sum(x) OVER`) | window | partial |
| Misc builtins (`getdatabaseencoding`, `lo_create`, `pg_advisory_*`) | json_encoding, largeobject, advisory_lock | missing |
| C-language functions (`:libdir/regress`) | 5 groups | BLOCKED (infrastructure) |

## Documented blockers

These cannot pass and are not counted as failures of SQL semantics:

- **C-language support library.** `regress.c` must be compiled to a shared
  object and loaded via `:libdir`/`dlsuffix`. RustgreSQL does not implement
  `LANGUAGE C`. Affected: `create_function_c`, `triggers`, `misc_functions`,
  `event_trigger`, `fast_default`, plus C-function setup inside `conversion`,
  `foreign_data`, `indirect_toast`, `attribute_version`, `compression_pglz`.

## What genuinely works today

Application-facing SQL matches PostgreSQL: DDL with constraints, INSERT
(including `INSERT ... SELECT`, `RETURNING`, `ON CONFLICT DO NOTHING`,
`DEFAULT VALUES`), SELECT (joins, subqueries including correlated, aggregates
with `DISTINCT` and `FILTER`, window functions, `DISTINCT ON`, `VALUES` lists,
set operations, `EXTRACT`, `date_trunc`, arrays with subscripting and
`ANY`/`ALL`), UPDATE (including `FROM`), DELETE, transactions with
`SAVEPOINT`/`ROLLBACK TO`/`RELEASE`, views, triggers, MVCC snapshot isolation,
and the catalogs ORMs introspect (`pg_class`, `pg_namespace`, `pg_attribute`,
`pg_index`, `pg_constraint`, `pg_tables`, `information_schema.columns`).

## Progress log

| Date | PASS | Notes |
|---|---|---|
| 2026-12-23 | 2/231 | Harness corrected: psql prefixes errors as `psql:file:LINE: ERROR:`, so a naive `^ERROR` match reported 225 false passes. Now counts server errors correctly and treats empty output as failure. |
| 2026-12-23 | 3/231 | `SERIAL` now expands to a real sequence-backed default (was a bare integer, so every documented INSERT failed NOT NULL). Added `~` / `!~` regex match. `delete` group passes. |
| 2026-12-23 | 4/231 | `IS [NOT] TRUE/FALSE` (with boolean type checking), `HAVING` without `GROUP BY`, `ORDER BY` on expressions and positional references, `VACUUM`/`ANALYZE` accepted, `DELETE ... AS alias`, `TRUNCATE`, `CREATE SEQUENCE` with `nextval`/`currval`, `COMMENT ON`, `EXPLAIN`, `GRANT`, cursors. `select_having` group passes. |

### Fixed this pass (each previously blocked whole groups)

`CREATE SEQUENCE` + `nextval`/`currval`, `SERIAL`/`bigserial`, `TRUNCATE
[RESTART IDENTITY]`, `COMMENT ON`, `EXPLAIN [ANALYZE]`, `GRANT`/`REVOKE`,
`DECLARE`/`FETCH`/`CLOSE` cursors, `VACUUM`/`ANALYZE`, `ORDER BY` expressions
and positional refs, `IS [NOT] TRUE|FALSE`, `IS [NOT] DISTINCT FROM`,
`HAVING` without `GROUP BY`, `~`/`!~` regex matching, `DELETE ... AS alias`,
schema-qualified table names (`pg_catalog.pg_class`), `VALUES` lists, arrays
(type, literals, subscripting, `ANY`/`ALL`), `EXTRACT`, `date_trunc`,
`DISTINCT ON`, `RETURNING`, `ON CONFLICT DO NOTHING`, `DEFAULT VALUES`,
`SAVEPOINT`, `INTERSECT`/`EXCEPT`, correlated subqueries.

## Rules this report follows

- Expected outputs are never edited, and no expected value is hardcoded into
  the server.
- Unsupported syntax always errors; it is never silently ignored.
- Blocked and timed-out groups are listed separately from passes.
- Transaction correctness and durability are not traded for benchmark numbers.
