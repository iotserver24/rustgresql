# rustgresql

A PostgreSQL-compatible database engine written in Rust — same wire protocol, same semantics, new architecture built for speed.

## Status: v0.1 (working prototype)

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
- **SQL**: `CREATE TABLE`, `INSERT`, `SELECT`, `UPDATE`, `DELETE`, `BEGIN`/`COMMIT`/`ROLLBACK`, `SHOW`
- **Expressions**: arithmetic, comparisons (`=`, `<>`, `<`, `<=`, `>`, `>=`), `AND`/`OR`, `IS [NOT] NULL`, `||`, `count(*)`, `upper`/`lower`/`length`/`abs`
- **MVCC snapshot isolation** — `xmin`/`xmax` row versioning like real Postgres tuples, copy-on-write UPDATE
- `ORDER BY`, `LIMIT`/`OFFSET`, column aliases, type coercion with Postgres semantics

## What's next

`uuid`/`jsonb`/`timestamptz` types, `ALTER TABLE`, UNIQUE + indexes, foreign keys, JOINs, prepared statements, WAL crash recovery, then the performance work: vectorized execution and io_uring-based I/O.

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
