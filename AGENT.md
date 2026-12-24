# Agent runbook (read this after every compaction)

Compatibility first. Optimization is the user's later job. Do not stop between slices. Do not wait to be asked to continue.

## Identity and repo

- Local repo: `/mnt/main-ssd/home-data/codes/rustgresSQL`
- GitHub: `iotserver24/rustgresql`, branch `main`
- Every commit and push is authored as `iotserver24 <147928812+iotserver24@users.noreply.github.com>`
- Do not force-push. Do not leave `main` with a broken differential suite.

## Where tests run

All builds and suites run in e2b sandbox `i9kttimyqgofwo0uijk6m` (16 GB). The previous sandbox `il8h1i26odo1k4v4werel` is gone. This one has PostgreSQL 18.7 from apt, a Rust toolchain, and a sparse checkout of the PostgreSQL 18 source (`REL_18_STABLE`, `src/test/regress` only) at `/home/user/pg-tests`. The official suite runs against it now. Never compile the suite on the laptop; the local scripts drive the sandbox.

| Path in the sandbox | What |
|---|---|
| `/home/user/rustgres` | this engine |
| `/home/user/pg-tests` | PostgreSQL 18 source (`REL_18_STABLE`) — the spec |
| `/home/user/pg-test-tools/bin` | `psql`, `pg_regress`, `pg_dump` |
| `/home/user/regress-run/` | official-suite output |

Commands, from the local repo:

```bash
node scripts/sbx-build.mjs                     # compile only
node scripts/sbx-full.mjs                      # unit + 61 migrations + differential
node scripts/sbx-diff-only.mjs                 # differential failures in full
node scripts/sbx-probe.mjs                     # edit the run "..." lines; A/B one statement
node scripts/run-official-regress.mjs          # full official scoreboard
node scripts/run-official-regress.mjs <group>  # one group
```

e2b traps: `commands.run` is unreliable past about 15 seconds, so the scripts use `setsid nohup` and poll a file. Writes under `/tmp` can be denied; use `/home/user/`. Kill the server with `pkill -x rustgres` (a pattern kill matches the tool itself).

## How to fix a failing group

1. Read the first error in `ERRORS-REPORT.txt` (cheapest count first).
2. Open `/home/user/pg-tests/src/test/regress/sql/<group>.sql`. The matching `.out` is the oracle. Never edit it. Never hardcode its rows into Rust.
3. Read the PostgreSQL C that implements that statement or function (`src/backend`). Reimplement the observable behavior in this repo's Rust. Do not paste C in.
4. Add one case to `scripts/difftest-cases.sql`. The differential harness compares both engines. Do not write the expected text yourself.
5. `node scripts/sbx-full.mjs` must stay green.
6. `node scripts/run-official-regress.mjs <group>`.
7. Update the measured PASS/FAIL lines in `README.md` and `COMPATIBILITY.md` from harness output only.
8. Commit and push. Message states what was verified and the measured line.
9. Take the next cheapest group. A dead server is a failure, not a pass. Match errors with `^(psql:.*: )?(ERROR|FATAL):`, never `^ERROR`.

Unsupported syntax must return an error. Never ignore it. Never trade transaction correctness or WAL durability for speed.

## Engine traps already paid for

- The storage `Mutex` is not reentrant. Do not lock again while holding `st`.
- `eval` has no `Db`. Work that needs storage is folded in `Executor::resolve_subqueries`.
- `INSERT` takes the sequence table with `mem::take` and must put it back on both the success and the error path.
- `PARTITION BY` and `PARTITION OF` are disambiguated by peeking two tokens.
- `ALTER TABLE` actions must be recognized before `skip_to_action_boundary`.
- A Rust comment must not contain the character sequence that starts a nested block comment.
- `cmp_values` is a total order. Returning `Equal` for different types makes `sort` abort the process.
- View expansion uses `view_stack`. A stack overflow is not catchable by `catch_unwind`.
- Index entries are row positions. Any prune or delete that shifts rows must call `index_rebuild`.
- `stmt_cache` in `src/protocol.rs` is capped. Do not remove the cap.
- `sbx.files.write` silently ignores *relative* paths. The sandbox scripts shipped
  a stale tree that way and a build "passed" against code that never arrived.
  Ship absolute paths and verify a remote hash.
- pg_regress sets `PG_ABS_SRCDIR`, `PG_LIBDIR`, `PGTZ`, `PGDATESTYLE` and
  `LC_MESSAGES=C` before running psql. Without them, every group that reads a
  data file fails on a missing path instead of on engine behaviour.
- `pkill -f <pat>` self-matches the invoking shell, because the wrapper's argv
  contains the pattern. Use `pkill -x <basename>`, or build the pattern from
  concatenated parts inside a script file.
- `parse_expr` applies postfix operators (casts, subscripts, `IS NULL`,
  comparisons) only after the primary match produces a value. An early
  `return Ok(...)` inside a primary arm skips them, which is how every
  two-argument function call once became unusable in a predicate.

## Scoreboard

A group passes only with zero server errors. `BLOCKED`, `TIMEOUT`, and connection loss are not passes. Five groups need a real load of the suite's `regress.so` (`create_function_c`, `triggers`, `misc_functions`, `event_trigger`, `fast_default`). That loader is in scope later; it is not a reason to stop the SQL work.

Current order: finish the memory bound, then the cheapest groups in `ERRORS-REPORT.txt`, then operator and index DDL, partitioning depth, `MERGE`, PL/pgSQL loops and `RETURN QUERY`, recursive CTEs, `LATERAL`, grouping sets, window frames, inheritance, collations, JSONPath, then the C loader.
