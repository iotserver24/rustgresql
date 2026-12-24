-- Differential cases: each block runs against PostgreSQL and rustgres.
-- Both must agree on results AND final table state.

CREATE TABLE t1 (id int PRIMARY KEY, v text);
INSERT INTO t1 VALUES (1, 'a'), (2, 'b');
SELECT * FROM t1 ORDER BY id;

---

-- UNIQUE constraint: enforced on INSERT and UPDATE, violated updates rejected
CREATE TABLE u1 (id int, code text);
ALTER TABLE u1 ADD CONSTRAINT u1_code_uniq UNIQUE (code);
INSERT INTO u1 VALUES (1, 'aa'), (2, 'bb');
INSERT INTO u1 VALUES (3, 'aa');
UPDATE u1 SET code = 'bb' WHERE id = 1;
UPDATE u1 SET code = 'cc' WHERE id = 1;
SELECT * FROM u1 ORDER BY id;

---

-- FK: child insert must fail when no parent exists
CREATE TABLE parent (id int PRIMARY KEY);
CREATE TABLE child (id int PRIMARY KEY, pid int REFERENCES parent(id));
INSERT INTO parent VALUES (1), (2);
INSERT INTO child VALUES (10, 1);
INSERT INTO child VALUES (11, 99);
SELECT * FROM child ORDER BY id;

---

-- FK: update that breaks the reference must fail; valid move succeeds
CREATE TABLE p2 (id int PRIMARY KEY);
CREATE TABLE c2 (id int, pid int REFERENCES p2(id));
INSERT INTO p2 VALUES (1), (2);
INSERT INTO c2 VALUES (10, 1);
UPDATE c2 SET pid = 99 WHERE id = 10;
UPDATE c2 SET pid = 2 WHERE id = 10;
SELECT * FROM c2 ORDER BY id;

---

-- FK: deleting a referenced parent must fail (NO ACTION)
CREATE TABLE p3 (id int PRIMARY KEY);
CREATE TABLE c3 (id int, pid int REFERENCES p3(id));
INSERT INTO p3 VALUES (1), (2);
INSERT INTO c3 VALUES (10, 1);
DELETE FROM p3 WHERE id = 1;
SELECT * FROM p3 ORDER BY id;
SELECT * FROM c3 ORDER BY id;

---

-- FK ON DELETE CASCADE: deleting parent removes children
CREATE TABLE p4 (id int PRIMARY KEY);
CREATE TABLE c4 (id int, pid int REFERENCES p4(id) ON DELETE CASCADE);
INSERT INTO p4 VALUES (1), (2);
INSERT INTO c4 VALUES (10, 1), (11, 1), (12, 2);
DELETE FROM p4 WHERE id = 1;
SELECT * FROM c4 ORDER BY id;

---

-- FK ON DELETE SET NULL: children survive with NULL
CREATE TABLE p5 (id int PRIMARY KEY);
CREATE TABLE c5 (id int, pid int REFERENCES p5(id) ON DELETE SET NULL);
INSERT INTO p5 VALUES (1), (2);
INSERT INTO c5 VALUES (10, 1), (12, 2);
DELETE FROM p5 WHERE id = 1;
SELECT * FROM c5 ORDER BY id;

---

-- Multi-column FK: composite reference enforcement
CREATE TABLE mc_p (a int, b int, PRIMARY KEY (a, b));
CREATE TABLE mc_c (id int, x int, y int, FOREIGN KEY (x, y) REFERENCES mc_p (a, b));
INSERT INTO mc_p VALUES (1, 10), (2, 20);
INSERT INTO mc_c VALUES (100, 1, 10);
INSERT INTO mc_c VALUES (101, 1, 99);
SELECT * FROM mc_c ORDER BY id;

---

-- Transactions: rollback discards writes, commit keeps them
CREATE TABLE tx1 (id int);
BEGIN;
INSERT INTO tx1 VALUES (1);
ROLLBACK;
SELECT * FROM tx1;
BEGIN;
INSERT INTO tx1 VALUES (2);
COMMIT;
SELECT * FROM tx1;

---

-- Transaction + constraint: failing statement aborts the row, txn continues
CREATE TABLE tx2 (id int UNIQUE);
BEGIN;
INSERT INTO tx2 VALUES (1);
INSERT INTO tx2 VALUES (1);
SELECT * FROM tx2;
COMMIT;
SELECT * FROM tx2;

---

-- Errors: division by zero, unknown column, unknown table
SELECT 1 / 0;
SELECT missing_col FROM information_schema.tables;
SELECT * FROM no_such_table;

---

-- UPDATE ... FROM semantics
CREATE TABLE uf1 (id int, val int);
CREATE TABLE uf2 (id int, bonus int);
INSERT INTO uf1 VALUES (1, 10), (2, 20);
INSERT INTO uf2 VALUES (1, 5), (2, 6);
UPDATE uf1 SET val = uf1.val + uf2.bonus FROM uf2 WHERE uf1.id = uf2.id;
SELECT * FROM uf1 ORDER BY id;

---

-- NULL semantics: NULL != NULL, IS NULL, COALESCE
CREATE TABLE nn (id int, x int);
INSERT INTO nn VALUES (1, NULL), (2, 5);
SELECT id, x IS NULL AS isnull, coalesce(x, -1) AS cx FROM nn ORDER BY id;
SELECT * FROM nn WHERE x = NULL;
SELECT * FROM nn WHERE x IS NOT NULL ORDER BY id;

---

-- Aggregates: GROUP BY + HAVING + count(*) semantics
CREATE TABLE agg (g text, v int);
INSERT INTO agg VALUES ('a', 1), ('a', 2), ('b', 3), (NULL, 4);
SELECT g, count(*), sum(v) FROM agg GROUP BY g ORDER BY g;
SELECT count(*) FROM agg;
SELECT count(v) FROM agg;

---

-- NUMERIC: exact decimal arithmetic, not binary float
CREATE TABLE num1 (id int, amount numeric);
INSERT INTO num1 VALUES (1, 19.99), (2, 0.01), (3, 1234567890123456789.55);
SELECT amount FROM num1 ORDER BY id;
SELECT sum(amount) FROM num1;
SELECT 0.1::numeric + 0.2::numeric;
SELECT 1.005::numeric * 3;
SELECT 10.00::numeric / 4;
SELECT 1::numeric / 3;
SELECT 1.5::numeric / 2.5;

---

-- NUMERIC: division by zero errors, comparison across scales
CREATE TABLE num2 (a numeric);
INSERT INTO num2 VALUES (1.0);
SELECT a = 1.00 FROM num2;
SELECT 1::numeric / 0;
SELECT * FROM num2 ORDER BY a;

---

-- LIKE / ILIKE patterns and escaping
CREATE TABLE lk (v text);
INSERT INTO lk VALUES ('apple'), ('banana'), ('avocado'), (NULL);
SELECT v FROM lk WHERE v LIKE 'a%' ORDER BY v;
SELECT v FROM lk WHERE v LIKE '_pple' ORDER BY v;
SELECT v FROM lk WHERE v ILIKE 'A%' ORDER BY v;
SELECT v FROM lk WHERE v NOT LIKE 'a%' AND v IS NOT NULL ORDER BY v;
SELECT count(*) FROM lk WHERE v LIKE '%an%';

---

-- Scalar functions: rounding, padding, searching, avg typing
SELECT round(2.567, 2);
SELECT round(2.5), round(-2.5);
SELECT ceil(2.1), floor(2.9);
SELECT power(2, 10);
SELECT lpad('7', 3, '0'), rpad('ab', 5, '.');
SELECT position('b' in 'abc');
SELECT length('abcdef'), reverse('abc');
SELECT 3.0, 1.5 + 1.5, 100.00, 3.0 * 2;
CREATE TABLE ag (g text, v int);
INSERT INTO ag VALUES ('east', 10), ('east', 20), ('west', 5), ('west', 15);
SELECT g, avg(v), sum(v), count(*) FROM ag GROUP BY g ORDER BY g;

---

-- Scalar subqueries, EXISTS, CAST
CREATE TABLE sq (id int, v int);
INSERT INTO sq VALUES (1, 10), (2, 20), (3, 30);
SELECT (SELECT 1);
SELECT (SELECT max(v) FROM sq);
SELECT id, (SELECT count(*) FROM sq) FROM sq ORDER BY id;
SELECT EXISTS (SELECT 1 FROM sq WHERE id > 100);
SELECT EXISTS (SELECT 1 FROM sq WHERE id = 2);
SELECT id FROM sq WHERE v > (SELECT avg(v) FROM sq) ORDER BY id;
SELECT CAST('5' AS int), CAST(5 AS text);
SELECT id FROM sq WHERE NOT EXISTS (SELECT 1 FROM sq s2 WHERE s2.v > 25 AND s2.id = sq.id) ORDER BY id;

---

-- Scalar subquery returning no row is NULL; CURRENT_DATE is a keyword
SELECT (SELECT id FROM sq WHERE id = 999);
SELECT CURRENT_DATE IS NOT NULL;

---

-- GROUP BY with HAVING, aggregate over expressions, DISTINCT rows
CREATE TABLE hv (g text, v int);
INSERT INTO hv VALUES ('a', 1), ('a', 2), ('b', 5), ('c', 1);
SELECT g, count(*) FROM hv GROUP BY g HAVING count(*) > 1 ORDER BY g;
SELECT DISTINCT v FROM hv ORDER BY v;
SELECT count(DISTINCT v) FROM hv;
SELECT g, sum(v * 2) FROM hv GROUP BY g ORDER BY g;

---

-- NULL semantics: comparisons, IS NULL, three-valued logic
CREATE TABLE nl (a int, b int);
INSERT INTO nl VALUES (1, NULL), (2, 2), (NULL, 3);
SELECT a FROM nl WHERE b IS NULL ORDER BY a;
SELECT a FROM nl WHERE b = 2 ORDER BY a;
SELECT a FROM nl WHERE b IS NOT NULL ORDER BY a;
SELECT count(*), count(b) FROM nl;
SELECT COALESCE(b, -1) FROM nl ORDER BY a NULLS LAST;

---

-- JOIN variants: inner, self, left with no match
CREATE TABLE jt (id int, pid int, name text);
INSERT INTO jt VALUES (1, NULL, 'root'), (2, 1, 'kid'), (3, 99, 'orphan');
SELECT j.name, p.name FROM jt j JOIN jt p ON j.pid = p.id ORDER BY j.name;
SELECT j.name, p.name FROM jt j LEFT JOIN jt p ON j.pid = p.id ORDER BY j.name;

---

-- String and numeric function coverage
SELECT upper('ab'), lower('AB'), initcap('a b'), trim('  x  ');
SELECT lpad('7', 3, '0'), rpad('7', 3, '.'), repeat('ab', 3);
SELECT length('héllo'), position('ll' IN 'hello'), substring('hello' FROM 2 FOR 3);
SELECT abs(-5), ceil(1.2), floor(1.8), round(2.5), power(2, 10);
SELECT mod(10, 3), sqrt(16), trunc(1.9);
SELECT replace('aXbXc', 'X', '-'), split_part('a,b,c', ',', 2);

---

-- Case expression and boolean logic
CREATE TABLE cx (v int);
INSERT INTO cx VALUES (1), (5), (10);
SELECT CASE WHEN v > 5 THEN 'big' WHEN v > 2 THEN 'mid' ELSE 'small' END FROM cx ORDER BY v;
SELECT v, v > 3 AND v < 8 AS in_range FROM cx ORDER BY v;
SELECT NOT (v = 1) FROM cx ORDER BY v;

---

-- ORDER BY / LIMIT / OFFSET behaviour
CREATE TABLE ol (v int);
INSERT INTO ol VALUES (5), (1), (3), (9), (7);
SELECT v FROM ol ORDER BY v;
SELECT v FROM ol ORDER BY v DESC;
SELECT v FROM ol ORDER BY v LIMIT 2;
SELECT v FROM ol ORDER BY v LIMIT 2 OFFSET 2;

---

-- Type coercion in INSERT: text to int, int to numeric, numeric rounding
CREATE TABLE ty (a int, b numeric, c text);
INSERT INTO ty VALUES ('42', 1.5, 7);
SELECT * FROM ty;
INSERT INTO ty VALUES (1.9, '2.25', 3);
SELECT a, b, c FROM ty ORDER BY a, b;

---

-- UNIQUE + NULL: NULLs never conflict, duplicates rejected
CREATE TABLE uq (v int UNIQUE);
INSERT INTO uq VALUES (1);
INSERT INTO uq VALUES (NULL);
INSERT INTO uq VALUES (NULL);
INSERT INTO uq VALUES (1);
SELECT count(*) FROM uq;

---

-- FK: reject orphan insert, allow parent delete when no children
CREATE TABLE par (id int PRIMARY KEY);
CREATE TABLE chi (id int, pid int REFERENCES par(id));
INSERT INTO par VALUES (1), (2);
INSERT INTO chi VALUES (10, 1);
INSERT INTO chi VALUES (11, 999);
DELETE FROM par WHERE id = 2;
SELECT count(*) FROM par;

---

-- Multi-row aggregate over empty table
CREATE TABLE em (v int);
SELECT count(*), sum(v), avg(v), min(v), max(v) FROM em;

---

-- Window function basics
CREATE TABLE wf (g text, v int);
INSERT INTO wf VALUES ('a', 1), ('a', 2), ('b', 3);
SELECT g, v, row_number() OVER (PARTITION BY g ORDER BY v) FROM wf ORDER BY g, v;

---

-- Subquery in FROM (derived table) and IN list
CREATE TABLE dv (v int);
INSERT INTO dv VALUES (1), (2), (3), (4);
SELECT s.v FROM (SELECT v FROM dv WHERE v > 1) s ORDER BY s.v;
SELECT v FROM dv WHERE v IN (1, 3) ORDER BY v;
SELECT v FROM dv WHERE v NOT IN (1, 3) ORDER BY v;

---

-- Transactions: rollback discards, commit keeps, error aborts the block
CREATE TABLE tx (v int);
BEGIN;
INSERT INTO tx VALUES (1);
ROLLBACK;
SELECT count(*) FROM tx;
BEGIN;
INSERT INTO tx VALUES (2);
COMMIT;
SELECT v FROM tx;

---

-- Error inside a transaction poisons the rest of it
CREATE TABLE tz (v int UNIQUE);
INSERT INTO tz VALUES (1);
BEGIN;
INSERT INTO tz VALUES (1);
INSERT INTO tz VALUES (2);
COMMIT;
SELECT v FROM tz ORDER BY v;

---

-- UNION / UNION ALL / INTERSECT / EXCEPT
CREATE TABLE ua (v int);
CREATE TABLE ub (v int);
INSERT INTO ua VALUES (1), (2), (3);
INSERT INTO ub VALUES (2), (3), (4);
SELECT v FROM ua UNION SELECT v FROM ub ORDER BY v;
SELECT v FROM ua UNION ALL SELECT v FROM ub ORDER BY v;
SELECT v FROM ua INTERSECT SELECT v FROM ub ORDER BY v;
SELECT v FROM ua EXCEPT SELECT v FROM ub ORDER BY v;

---

-- String predicates: LIKE, ILIKE, escape, NOT LIKE, anchored patterns
CREATE TABLE lk (s text);
INSERT INTO lk VALUES ('alpha'), ('Alphabet'), ('beta'), ('a_b'), ('50%');
SELECT s FROM lk WHERE s LIKE 'a%' ORDER BY s;
SELECT s FROM lk WHERE s ILIKE 'A%' ORDER BY s;
SELECT s FROM lk WHERE s NOT LIKE 'a%' ORDER BY s;
SELECT s FROM lk WHERE s LIKE 'a\_b' ORDER BY s;
SELECT s FROM lk WHERE s LIKE '%\%%' ORDER BY s;

---

-- ORDER BY multiple keys and mixed directions
CREATE TABLE ok (a int, b int);
INSERT INTO ok VALUES (1, 2), (1, 1), (2, 1), (2, 2);
SELECT a, b FROM ok ORDER BY a ASC, b DESC;
SELECT a, b FROM ok ORDER BY a DESC, b ASC;

---

-- CASE with no ELSE, nested CASE, CASE on value
CREATE TABLE cs (v int);
INSERT INTO cs VALUES (1), (2), (3);
SELECT CASE WHEN v = 1 THEN 'one' END FROM cs ORDER BY v;
SELECT CASE v WHEN 1 THEN 'a' WHEN 2 THEN 'b' ELSE 'other' END FROM cs ORDER BY v;

---

-- Boolean aggregates and comparison chains
CREATE TABLE bl (v int);
INSERT INTO bl VALUES (1), (NULL), (3);
SELECT count(*) FILTER (WHERE v > 1) FROM bl;
SELECT v IS DISTINCT FROM NULL FROM bl ORDER BY v;
SELECT v IS NOT DISTINCT FROM NULL FROM bl ORDER BY v;

---

-- ALTER TABLE: add column with default, drop column, rename type change
CREATE TABLE at (id int, name text);
INSERT INTO at VALUES (1, 'x');
ALTER TABLE at ADD COLUMN flag int DEFAULT 7;
SELECT id, name, flag FROM at;
ALTER TABLE at ADD COLUMN note text;
SELECT id, name, flag, note FROM at;

---

-- VIEW: create, query, and reflect later inserts
CREATE TABLE vb (v int);
INSERT INTO vb VALUES (1), (2);
CREATE VIEW vw AS SELECT v FROM vb WHERE v > 1;
SELECT * FROM vw ORDER BY v;
INSERT INTO vb VALUES (5);
SELECT * FROM vw ORDER BY v;
DROP VIEW vw;

---

-- UPDATE with expressions, arithmetic, and NULL assignment
CREATE TABLE up (v int, note text);
INSERT INTO up VALUES (1, 'a'), (2, 'b');
UPDATE up SET v = v * 10, note = note || '!' WHERE v = 2;
SELECT * FROM up ORDER BY v;
UPDATE up SET note = NULL WHERE v = 1;
SELECT v, note FROM up ORDER BY v;

---

-- DELETE with predicates, then count survivors
CREATE TABLE dl (v int);
INSERT INTO dl VALUES (1), (2), (3), (4);
DELETE FROM dl WHERE v % 2 = 0;
SELECT v FROM dl ORDER BY v;
DELETE FROM dl;
SELECT count(*) FROM dl;

---

-- Column type round-trip: bool, bigint, real, double, text, numeric, uuid
CREATE TABLE tg (b boolean, i bigint, r real, d double precision, s text, n numeric);
INSERT INTO tg VALUES (true, 9000000000, 1.5, 2.25, 'hi', 10.50);
SELECT b, i, r, d, s, n FROM tg;
INSERT INTO tg (b) VALUES ('yes');
SELECT count(*) FROM tg;

---

-- Date/time literals: date arithmetic and comparisons
CREATE TABLE dt (d date);
INSERT INTO dt VALUES ('2020-01-15'), ('2021-06-30');
SELECT d FROM dt ORDER BY d;
SELECT count(*) FROM dt WHERE d > '2020-06-01';

---

-- CHECK constraints: reject on insert, accept on pass, and on update
CREATE TABLE ck (v int CHECK (v > 0));
INSERT INTO ck VALUES (5);
INSERT INTO ck VALUES (-1);
SELECT v FROM ck;
UPDATE ck SET v = -5 WHERE v = 5;
SELECT v FROM ck;

---

-- NOT NULL enforcement
CREATE TABLE nn (v int NOT NULL);
INSERT INTO nn VALUES (1);
INSERT INTO nn VALUES (NULL);
SELECT count(*) FROM nn;

---

-- PRIMARY KEY uniqueness and NULL rejection
CREATE TABLE pk (id int PRIMARY KEY, v text);
INSERT INTO pk VALUES (1, 'a');
INSERT INTO pk VALUES (1, 'b');
INSERT INTO pk VALUES (NULL, 'c');
SELECT * FROM pk;

---

-- Self-referential FK and ON DELETE CASCADE
CREATE TABLE node (id int PRIMARY KEY, parent int REFERENCES node(id) ON DELETE CASCADE);
INSERT INTO node VALUES (1, NULL), (2, 1), (3, 2);
SELECT count(*) FROM node;
DELETE FROM node WHERE id = 1;
SELECT count(*) FROM node;

---

-- ON DELETE SET NULL
CREATE TABLE sp (id int PRIMARY KEY);
CREATE TABLE sc (id int, pid int REFERENCES sp(id) ON DELETE SET NULL);
INSERT INTO sp VALUES (1);
INSERT INTO sc VALUES (10, 1);
DELETE FROM sp WHERE id = 1;
SELECT id, pid FROM sc;

---

-- INSERT ... SELECT round-trip
CREATE TABLE src (v int);
INSERT INTO src VALUES (1), (2), (3);
CREATE TABLE dst (v int);
INSERT INTO dst SELECT v * 10 FROM src WHERE v > 1;
SELECT v FROM dst ORDER BY v;

---

-- NULLIF / COALESCE / GREATEST / LEAST chains
SELECT COALESCE(NULL, NULL, 'fallback');
SELECT NULLIF(5, 5), NULLIF(5, 6);
SELECT GREATEST(1, 5, 3), LEAST(1, 5, 3);

---

-- Text casting and concatenation
SELECT 'a' || 'b' || 'c';
SELECT 1 || 'x';
SELECT CAST(42 AS text), CAST('42' AS int);
SELECT upper('MiXeD'), length(''), length(NULL);

---

-- Subquery in WHERE with IN / NOT IN and NULL handling
CREATE TABLE si (v int);
INSERT INTO si VALUES (1), (2), (3), (NULL);
SELECT count(*) FROM si WHERE v IN (1, 3);
SELECT count(*) FROM si WHERE v NOT IN (1, 3);

---

-- Correlated subquery in SELECT list
CREATE TABLE co (id int, v int);
INSERT INTO co VALUES (1, 100), (2, 200), (3, 300);
SELECT id, (SELECT max(x.v) FROM co x WHERE x.id <= co.id) FROM co ORDER BY id;
SELECT id, (SELECT count(*) FROM co x WHERE x.v > co.v) AS bigger FROM co ORDER BY id;

---

-- Nested subquery three levels deep
SELECT v FROM (SELECT v FROM (SELECT v FROM si WHERE v IS NOT NULL) t1 WHERE v > 1) t2 ORDER BY v;

---

-- RETURNING on INSERT: rows come back as if selected
CREATE TABLE rt (id int, v text);
INSERT INTO rt VALUES (1, 'a') RETURNING id, v;
INSERT INTO rt VALUES (2, 'b') RETURNING *;
SELECT count(*) FROM rt;

---

-- RETURNING with an expression
CREATE TABLE rx (v int);
INSERT INTO rx VALUES (10) RETURNING v * 2 AS doubled;
SELECT v FROM rx;

---

-- INSERT ... SELECT ... RETURNING
CREATE TABLE is1 (v int);
CREATE TABLE is2 (v int);
INSERT INTO is1 VALUES (1), (2);
INSERT INTO is2 SELECT v * 5 FROM is1 RETURNING v;
SELECT v FROM is2 ORDER BY v;

---

-- ON CONFLICT DO NOTHING skips duplicates, keeps new rows
CREATE TABLE oc (id int PRIMARY KEY, v text);
INSERT INTO oc VALUES (1, 'first');
INSERT INTO oc VALUES (1, 'dup') ON CONFLICT DO NOTHING;
INSERT INTO oc VALUES (2, 'second') ON CONFLICT DO NOTHING;
SELECT id, v FROM oc ORDER BY id;

---

-- ON CONFLICT still lets non-uniqueness violations fail
CREATE TABLE ock (v int CHECK (v > 0));
INSERT INTO ock VALUES (5);
INSERT INTO ock VALUES (-1) ON CONFLICT DO NOTHING;
SELECT v FROM ock;

---

-- INSERT ... DEFAULT VALUES
CREATE TABLE dv2 (id int DEFAULT 42, note text DEFAULT 'd');
INSERT INTO dv2 DEFAULT VALUES;
SELECT id, note FROM dv2;

---

-- INSERT ... SELECT must enforce declared constraints
CREATE TABLE isu (v int UNIQUE);
INSERT INTO isu VALUES (1);
CREATE TABLE iss (v int);
INSERT INTO iss VALUES (1), (2);
INSERT INTO isu SELECT v FROM iss;
SELECT v FROM isu ORDER BY v;

---

-- EXTRACT over timestamps and dates
CREATE TABLE ex (t timestamptz);
INSERT INTO ex VALUES ('2020-03-15 13:45:30+00'), ('2021-12-31 23:59:59+00');
SELECT EXTRACT(YEAR FROM t), EXTRACT(MONTH FROM t), EXTRACT(DAY FROM t) FROM ex ORDER BY t;
SELECT EXTRACT(HOUR FROM t), EXTRACT(MINUTE FROM t), EXTRACT(SECOND FROM t) FROM ex ORDER BY t;
SELECT EXTRACT(DOW FROM t), EXTRACT(DOY FROM t), EXTRACT(QUARTER FROM t) FROM ex ORDER BY t;
SELECT EXTRACT(EPOCH FROM t) FROM ex ORDER BY t;

---

-- date_trunc at several units
CREATE TABLE dtr (t timestamptz);
INSERT INTO dtr VALUES ('2020-03-15 13:45:30.123+00');
SELECT date_trunc('year', t) FROM dtr;
SELECT date_trunc('month', t) FROM dtr;
SELECT date_trunc('day', t) FROM dtr;
SELECT date_trunc('hour', t) FROM dtr;
SELECT date_trunc('minute', t) FROM dtr;
SELECT date_trunc('second', t) FROM dtr;

---

-- DISTINCT ON: one row per key, first in ORDER BY order
CREATE TABLE don (g text, v int);
INSERT INTO don VALUES ('a', 1), ('a', 5), ('b', 2), ('b', 9);
SELECT DISTINCT ON (g) g, v FROM don ORDER BY g, v;
SELECT DISTINCT ON (g) g, v FROM don ORDER BY g, v DESC;

---

-- SAVEPOINT: rollback to a mark discards only later work
CREATE TABLE sv (v int);
BEGIN;
INSERT INTO sv VALUES (1);
SAVEPOINT s1;
INSERT INTO sv VALUES (2);
ROLLBACK TO SAVEPOINT s1;
INSERT INTO sv VALUES (3);
COMMIT;
SELECT v FROM sv ORDER BY v;

---

-- RELEASE keeps the work
CREATE TABLE sv2 (v int);
BEGIN;
INSERT INTO sv2 VALUES (1);
SAVEPOINT a;
INSERT INTO sv2 VALUES (2);
RELEASE SAVEPOINT a;
COMMIT;
SELECT v FROM sv2 ORDER BY v;

---

-- An error aborts the transaction, and rollback to a savepoint recovers it
CREATE TABLE sv3 (v int UNIQUE);
INSERT INTO sv3 VALUES (1);
BEGIN;
SAVEPOINT before;
INSERT INTO sv3 VALUES (2);
INSERT INTO sv3 VALUES (1);
ROLLBACK TO SAVEPOINT before;
INSERT INTO sv3 VALUES (3);
COMMIT;
SELECT v FROM sv3 ORDER BY v;

---

-- VALUES lists: inline tables with and without column names
SELECT v FROM (VALUES (1), (2), (3)) AS t(v) ORDER BY v;
SELECT a, b FROM (VALUES (1, 'x'), (2, 'y')) AS t(a, b) ORDER BY a;
SELECT sum(v) FROM (VALUES (10), (20)) AS t(v);
SELECT t.v, u.w FROM (VALUES (1), (2)) AS t(v) JOIN (VALUES (1), (3)) AS u(w) ON t.v = u.w;
SELECT count(*) FROM (VALUES (1), (2), (3)) AS t(v) WHERE v > 1;

---

-- Arrays: literals, output format, subscripting, length
CREATE TABLE ar (id int, tags int[]);
INSERT INTO ar VALUES (1, '{10,20,30}'), (2, '{5}');
SELECT id, tags FROM ar ORDER BY id;
SELECT id, tags[1], tags[2] FROM ar ORDER BY id;
SELECT id, array_length(tags, 1), cardinality(tags) FROM ar ORDER BY id;

---

-- Arrays: ARRAY[] constructor and ANY
SELECT ARRAY[1, 2, 3];
CREATE TABLE an (v int);
INSERT INTO an VALUES (1), (5), (9);
SELECT v FROM an WHERE v = ANY ('{1,9}') ORDER BY v;
SELECT v FROM an WHERE v <> ALL ('{1,9}') ORDER BY v;

---

-- Arrays: empty array and NULL elements
SELECT ARRAY[]::int[];
CREATE TABLE ae (v int[]);
INSERT INTO ae VALUES ('{}');
SELECT cardinality(v) FROM ae;

---

-- Sequences: nextval/currval, defaults, and restart
CREATE SEQUENCE s1;
SELECT nextval('s1');
SELECT nextval('s1');
SELECT currval('s1');
CREATE TABLE st (id bigint DEFAULT nextval('s1'), v text);
INSERT INTO st (v) VALUES ('a'), ('b');
SELECT id, v FROM st ORDER BY id;

---

-- Sequences with START/INCREMENT
CREATE SEQUENCE s2 START WITH 100 INCREMENT BY 10;
SELECT nextval('s2');
SELECT nextval('s2');
CREATE SEQUENCE s3 START WITH 5 INCREMENT BY -1 MAXVALUE 5;
SELECT nextval('s3');
SELECT nextval('s3');

---

-- TRUNCATE empties the table but keeps the definition
CREATE TABLE tr1 (v int);
INSERT INTO tr1 VALUES (1), (2), (3);
SELECT count(*) FROM tr1;
TRUNCATE tr1;
SELECT count(*) FROM tr1;
INSERT INTO tr1 VALUES (9);
SELECT v FROM tr1;

---

-- COMMENT ON and GRANT are accepted without changing results
CREATE TABLE cm (v int);
COMMENT ON TABLE cm IS 'a comment';
COMMENT ON COLUMN cm.v IS NULL;
GRANT SELECT ON cm TO PUBLIC;
INSERT INTO cm VALUES (1);
SELECT v FROM cm;

---

-- Cursors: DECLARE / FETCH / CLOSE
CREATE TABLE cu (v int);
INSERT INTO cu VALUES (1), (2), (3);
BEGIN;
DECLARE c1 CURSOR FOR SELECT v FROM cu ORDER BY v;
FETCH 1 FROM c1;
FETCH 2 FROM c1;
FETCH ALL FROM c1;
CLOSE c1;
COMMIT;

---

-- EXPLAIN runs (plan text itself is PostgreSQL-internal: costs, timings and
-- row estimates differ by design, so it is checked for acceptance only).
CREATE TABLE ex2 (v int);
INSERT INTO ex2 VALUES (1);
EXPLAIN SELECT v FROM ex2;
SELECT count(*) FROM ex2;

---

-- ORDER BY on expressions and positional references
CREATE TABLE ob (c text, v int);
INSERT INTO ob VALUES ('Beta', 3), ('alpha', 1), ('Gamma', 2);
SELECT c FROM ob ORDER BY lower(c);
SELECT c, v FROM ob ORDER BY v DESC;
SELECT c FROM ob ORDER BY 1;
SELECT v FROM ob ORDER BY v * -1;

---

-- VACUUM / ANALYZE are accepted maintenance commands
CREATE TABLE vc (v int);
INSERT INTO vc VALUES (1);
VACUUM vc;
ANALYZE vc;
SELECT count(*) FROM vc;

---

-- DELETE with a target alias
CREATE TABLE da (id int, v int);
INSERT INTO da VALUES (1, 10), (2, 20), (3, 30);
DELETE FROM da AS d WHERE d.v > 15;
SELECT id, v FROM da ORDER BY id;

---

-- SERIAL creates a sequence-backed default and implies NOT NULL
CREATE TABLE se (id serial PRIMARY KEY, v text);
INSERT INTO se (v) VALUES ('a'), ('b');
SELECT id, v FROM se ORDER BY id;
INSERT INTO se (v) VALUES ('c');
SELECT count(*) FROM se;

---

-- Regex match operator
CREATE TABLE rx2 (s text);
INSERT INTO rx2 VALUES ('alpha'), ('Beta'), ('gamma9'), ('x1y');
SELECT s FROM rx2 WHERE s ~ '^[a-z]+$' ORDER BY s;
SELECT s FROM rx2 WHERE s ~ '[0-9]' ORDER BY s;
SELECT s FROM rx2 WHERE s !~ '^a' ORDER BY s;
SELECT s FROM rx2 WHERE s ~ 'a|e' ORDER BY s;

---

-- IS [NOT] TRUE/FALSE never produce NULL (boolean column: an int column is a
-- type error in PostgreSQL, which we match)
CREATE TABLE bo (id int, v boolean);
INSERT INTO bo VALUES (1, true), (2, NULL), (3, false);
SELECT id, v IS TRUE, v IS NOT TRUE, v IS FALSE, v IS NOT FALSE FROM bo ORDER BY id;

---

-- HAVING without GROUP BY treats the table as one group
CREATE TABLE hv2 (a int);
INSERT INTO hv2 VALUES (1), (2), (3);
SELECT min(a), max(a) FROM hv2 HAVING min(a) = max(a);
SELECT min(a), max(a) FROM hv2 HAVING min(a) < max(a);
SELECT 1 AS one FROM hv2 HAVING 1 < 2;
SELECT 1 AS one FROM hv2 HAVING 1 > 2;

---

-- CREATE TYPE AS ENUM and CREATE DOMAIN, then use them
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE mt (id int, m mood);
INSERT INTO mt VALUES (1, 'happy'), (2, 'sad');
SELECT id, m FROM mt ORDER BY id;
CREATE DOMAIN posint AS int;
CREATE TABLE dm (v posint);
INSERT INTO dm VALUES (5);
SELECT v FROM dm;
DROP TABLE mt;
DROP TABLE dm;
DROP TYPE mood;

---

-- FULL and RIGHT OUTER JOIN
CREATE TABLE fj_l (id int, v text);
CREATE TABLE fj_r (id int, w text);
INSERT INTO fj_l VALUES (1, 'a'), (2, 'b'), (4, 'd');
INSERT INTO fj_r VALUES (2, 'X'), (3, 'Y'), (4, 'Z');
SELECT l.id, l.v, r.id, r.w FROM fj_l l FULL JOIN fj_r r ON l.id = r.id ORDER BY l.id, r.id;
SELECT l.id, l.v, r.id, r.w FROM fj_l l RIGHT JOIN fj_r r ON l.id = r.id ORDER BY r.id;
SELECT count(*) FROM fj_l l FULL OUTER JOIN fj_r r ON l.id = r.id;

---

-- Declarative partitioning: RANGE with routing to children
CREATE TABLE pr (id int, logdate date) PARTITION BY RANGE (id);
CREATE TABLE pr_1 PARTITION OF pr FOR VALUES FROM (1) TO (10);
CREATE TABLE pr_2 PARTITION OF pr FOR VALUES FROM (10) TO (20);
INSERT INTO pr VALUES (1, '2020-01-01'), (5, '2020-01-02'), (15, '2020-01-03');
SELECT id FROM pr ORDER BY id;
SELECT id FROM pr_1 ORDER BY id;
SELECT id FROM pr_2 ORDER BY id;
SELECT count(*) FROM pr;

---

-- LIST partitioning
CREATE TABLE pl (v text) PARTITION BY LIST (v);
CREATE TABLE pl_a PARTITION OF pl FOR VALUES IN ('a', 'b');
CREATE TABLE pl_c PARTITION OF pl FOR VALUES IN ('c');
INSERT INTO pl VALUES ('a'), ('c');
SELECT v FROM pl ORDER BY v;
SELECT v FROM pl_a;

---

-- DEFAULT partition catches rows outside every bound
CREATE TABLE pd (v int) PARTITION BY RANGE (v);
CREATE TABLE pd_lo PARTITION OF pd FOR VALUES FROM (0) TO (100);
CREATE TABLE pd_def PARTITION OF pd DEFAULT;
INSERT INTO pd VALUES (50), (500);
SELECT v FROM pd ORDER BY v;
SELECT v FROM pd_def;

---

-- CTEs: column aliases, VALUES bodies, self-join of a CTE
WITH q1(x, y) AS (SELECT 1, 2) SELECT * FROM q1;
WITH q1(x, y) AS (SELECT 1, 2) SELECT a.x, b.y FROM q1 a, q1 b;
WITH v(a, b) AS (VALUES (1, 'x'), (2, 'y')) SELECT a, b FROM v ORDER BY a;
WITH n AS (VALUES (5)) SELECT count(*) FROM n;

---

-- ALTER TABLE ATTACH/DETACH PARTITION
CREATE TABLE ap (v int) PARTITION BY RANGE (v);
CREATE TABLE ap_lo (v int);
ALTER TABLE ap ATTACH PARTITION ap_lo FOR VALUES FROM (0) TO (10);
INSERT INTO ap VALUES (5);
SELECT v FROM ap;
SELECT v FROM ap_lo;

---

-- Builtins the official suite calls before any real work
SELECT getdatabaseencoding();
CREATE TABLE own_t (own_id int);
ALTER TABLE own_t OWNER TO postgres;
SELECT attstorage FROM pg_attribute WHERE attname = 'own_id';

---

-- generate_series and ORDER BY ... USING
SELECT g FROM generate_series(1, 4) AS s(g) ORDER BY g USING <;

---

-- macaddr input forms and trunc
CREATE TABLE mac_t (a int, b macaddr);
INSERT INTO mac_t VALUES (1, '08:00:2b:01:02:03');
INSERT INTO mac_t VALUES (2, '08-00-2b-01-02-03');
INSERT INTO mac_t VALUES (3, '08002b010203');
INSERT INTO mac_t VALUES (8, '0800:2b01:0203');
SELECT a, b FROM mac_t ORDER BY a;
SELECT trunc(b) FROM mac_t WHERE a = 1;
SELECT b < '08:00:2b:01:02:04' FROM mac_t WHERE a = 1;

---

-- point input and SELECT alias.*
CREATE TABLE pt (f1 point);
INSERT INTO pt VALUES ('(10.0, 10.0)');
INSERT INTO pt VALUES ('(1,2)');
INSERT INTO pt VALUES ('asdf');
SELECT p.* FROM pt p;

---

-- circle input and center/radius/diameter
CREATE TABLE circ (id int, c circle);
INSERT INTO circ VALUES (1, '<(5,1),3>');
INSERT INTO circ VALUES (2, '((1,2),100)');
INSERT INTO circ VALUES (3, '1,3,5');
INSERT INTO circ VALUES (4, ' ( ( 1 , 2 ) , 3 ) ');
INSERT INTO circ VALUES (5, '<(1,2),-1>');
INSERT INTO circ VALUES (6, 'nope');
SELECT c FROM circ ORDER BY id;
SELECT center(c), radius(c), diameter(c) FROM circ ORDER BY id;

---

-- box input is rewritten to the upper-right and lower-left corners
CREATE TABLE bx (id int, b box);
INSERT INTO bx VALUES (1, '(1,3),(4,2)');
INSERT INTO bx VALUES (2, '(4,2),(1,3)');
INSERT INTO bx VALUES (3, '1,1,2,2');
INSERT INTO bx VALUES (4, '(3.5,1),(1,2.5)');
INSERT INTO bx VALUES (5, 'nope');
SELECT b FROM bx ORDER BY id;

---

-- lseg keeps endpoint order
CREATE TABLE sg (id int, s lseg);
INSERT INTO sg VALUES (1, '[(1,2),(3,4)]');
INSERT INTO sg VALUES (2, '(1,2),(3,4)');
INSERT INTO sg VALUES (3, '1,2,3,4');
INSERT INTO sg VALUES (4, '[(3,4),(1,2)]');
INSERT INTO sg VALUES (5, '[(1.5,2),(3,4.25)]');
INSERT INTO sg VALUES (6, 'nope');
SELECT s FROM sg ORDER BY id;

---

-- path: '[' is open, anything else is closed
CREATE TABLE ph (id int, p path);
INSERT INTO ph VALUES (1, '[(1,2),(3,4)]');
INSERT INTO ph VALUES (2, '((1,2),(3,4),(5,6))');
INSERT INTO ph VALUES (3, '(1,2),(3,4)');
INSERT INTO ph VALUES (4, '1,2,3,4');
INSERT INTO ph VALUES (5, '(10,20)');
INSERT INTO ph VALUES (6, '(1,2,3)');
INSERT INTO ph VALUES (7, 'nope');
SELECT p FROM ph ORDER BY id;

---

-- polygon is always closed; a leading bracket is an error
CREATE TABLE py (id int, p polygon);
INSERT INTO py VALUES (1, '((1,2),(3,4),(5,6))');
INSERT INTO py VALUES (2, '(1,2),(3,4),(5,6)');
INSERT INTO py VALUES (3, '1,2,3,4,5,6');
INSERT INTO py VALUES (4, '((1,2))');
INSERT INTO py VALUES (5, '[(1,2),(3,4),(5,6)]');
INSERT INTO py VALUES (6, 'nope');
SELECT p FROM py ORDER BY id;

---

-- line: {A,B,C} or two distinct points
CREATE TABLE ln (id int, l line);
INSERT INTO ln VALUES (1, '{1,-1,0}');
INSERT INTO ln VALUES (2, '{2,-2,2}');
INSERT INTO ln VALUES (3, '(1,2),(3,4)');
INSERT INTO ln VALUES (4, '[(0,0),(0,5)]');
INSERT INTO ln VALUES (5, '[(0,0),(5,0)]');
INSERT INTO ln VALUES (6, '{0,0,1}');
INSERT INTO ln VALUES (7, '1,2,3');
SELECT l FROM ln ORDER BY id;

---

-- BETWEEN, including NULL short-circuit and a trailing AND
CREATE TABLE bt (id int, x int);
INSERT INTO bt VALUES (1, 1), (2, 2), (3, 3), (4, 5), (5, NULL);
SELECT id, x BETWEEN 2 AND 4, x NOT BETWEEN 2 AND 4 FROM bt ORDER BY id;
SELECT 0 BETWEEN 1 AND NULL;
SELECT 5 BETWEEN 1 AND NULL;
SELECT NULL BETWEEN 1 AND 2;
SELECT 3 BETWEEN 1 + 1 AND 2 + 2;
SELECT 1 BETWEEN 2 AND 4 AND 1 = 1;

---

-- IS [NOT] UNKNOWN is the null test for booleans
SELECT true IS UNKNOWN, false IS UNKNOWN, NULL::boolean IS UNKNOWN;
SELECT true IS NOT UNKNOWN, false IS NOT UNKNOWN, NULL::boolean IS NOT UNKNOWN;
SELECT 1 IS UNKNOWN;

---

-- SIMILAR TO: % and _ and alternation. Parentheses are still an error.
SELECT 'abc' SIMILAR TO 'a%',
       'abc' SIMILAR TO 'a_c',
       'ab' SIMILAR TO 'a%',
       'xyz' SIMILAR TO '%y%',
       'a' SIMILAR TO 'b|a',
       'abc' NOT SIMILAR TO 'x%',
       'a.c' SIMILAR TO 'a.c',
       'abc' SIMILAR TO 'a.*',
       NULL SIMILAR TO 'a';
SELECT 'ab' SIMILAR TO '(a|b)%',
       'ab' SIMILAR TO '(a|b)',
       'ac' SIMILAR TO 'a(b|c)',
       'aaa' SIMILAR TO '(a)*',
       'abab' SIMILAR TO '(ab)*',
       'ac' SIMILAR TO 'a[bc]%',
       '' SIMILAR TO '(a)*',
       'b' SIMILAR TO '(a|b)(a|b)*';

---

-- translate, ascii, chr, and byte length
SELECT translate('12345', '143', 'ax'),
       translate('abc', 'a', ''),
       translate(NULL, 'a', 'b'),
       ascii('A'),
       ascii(''),
       ascii('é'),
       chr(65),
       octet_length('a'),
       octet_length('é'),
       char_length('é');

---

-- starts_with and overlay
SELECT starts_with('abc', 'ab'),
       starts_with('abc', 'b'),
       starts_with('', ''),
       starts_with(NULL, 'a');
SELECT overlay('Txxxxas' placing 'hom' from 2 for 4);
SELECT overlay('abcdef' placing 'XX' from 3);
SELECT overlay('abcdef' placing 'X' from 2 for 3);
SELECT overlay('abcdef' placing 'XYZ' from 8);

---

-- right() and trim against a character set
SELECT right('abcde', 2), right('abcde', 0), right('abcde', 9), right('abcde', -2), right(NULL, 1);
SELECT btrim('xyxtrimxyx', 'xy'), ltrim('xyxtrimxyx', 'xy'), rtrim('xyxtrimxyx', 'xy');

---

-- quote_ident, quote_literal, quote_nullable
SELECT quote_ident('foo'), quote_ident('Foo'), quote_ident('foo bar'), quote_ident('a"b');
SELECT quote_literal('a'), quote_literal('a''b'), quote_literal(NULL);
SELECT quote_nullable('a'), quote_nullable(NULL);

---

-- string_to_array and array_to_string
SELECT string_to_array('a,b,c', ',');
SELECT string_to_array('a,,c', ',');
SELECT string_to_array('xx~^~yy~^~zz', '~^~', 'yy');
SELECT array_to_string(ARRAY['a','b',NULL], ',');
SELECT array_to_string(ARRAY['a','b',NULL], ',', '*');
SELECT string_to_array(NULL, ',');

---

-- string_to_array null and empty delimiters
SELECT string_to_array('abc', '');
SELECT string_to_array('abc', NULL);
SELECT string_to_array('', NULL);
SELECT string_to_array('', '');
SELECT string_to_array(NULL, NULL);
SELECT string_to_array('aba', NULL, 'a');
SELECT string_to_array('a,b,', ',');
SELECT string_to_array('héllo', NULL);

---

-- current_setting
SELECT current_setting('standard_conforming_strings');
SELECT current_setting('client_encoding');
SELECT current_setting('integer_datetimes');
SELECT current_setting('max_identifier_length');
SELECT current_setting('TimeZone');
SELECT current_setting('search_path');
SELECT current_setting('nope', true);
SELECT current_setting('nope');
SELECT current_setting(NULL);

---

-- concat skips nulls; concat_ws also skips nulls but keeps the separator
SELECT concat('a', NULL, 'b'), concat(1, 'x', 2);
SELECT concat_ws(',', 'a', NULL, 'b'), concat_ws(',', NULL, NULL), concat_ws(NULL, 'a', 'b');
SELECT concat_ws(' ', 'hello', 'world');

---

-- format(): %s, %I, %L, positions, and width
SELECT format('Hello %s', 'world');
SELECT format('%s-%s', 1, 2);
SELECT format('%%');
SELECT format('%1$s %1$s', 'x');
SELECT format('%I', 'Foo'), format('%I', 'foo');
SELECT format('%L', 'a''b'), format('%L', NULL);
SELECT format('[%10s]', 'ab');

---

-- initcap word boundaries, reverse, repeat, and negative left()
SELECT initcap('hi THERE'), initcap('hello-world');
SELECT reverse('abcé'), reverse('');
SELECT repeat('ab', 3), repeat('ab', 0), repeat('ab', -1);
SELECT left('abcde', -2), left('abcde', 2), left('ab', -5);

---

-- bit_length, to_hex, div, gcd, lcm, num_nulls
SELECT bit_length('é'), bit_length('ab'), bit_length('');
SELECT to_hex(255), to_hex(0), to_hex(4095);
SELECT div(9, 4), div(-9, 4), div(9, -4);
SELECT gcd(12, 18), lcm(6, 8), gcd(0, 5);
SELECT num_nonnulls(1, NULL, 2), num_nulls(1, NULL, NULL);

---

-- bool_and / bool_or / every ignore nulls
CREATE TABLE ba (id int, b boolean);
INSERT INTO ba VALUES (1, true), (2, false), (3, NULL);
SELECT bool_and(b), bool_or(b) FROM ba;
SELECT bool_and(b), bool_or(b) FROM ba WHERE b IS TRUE;
SELECT bool_and(b), bool_or(b) FROM ba WHERE b IS NOT TRUE;
SELECT bool_and(b) FROM ba WHERE b IS NULL;
SELECT every(b) FROM ba WHERE id = 1;

---

-- LIKE / ILIKE ESCAPE makes the next character literal
SELECT 'a%b' LIKE 'a!%b' ESCAPE '!',
       'axb' LIKE 'a!%b' ESCAPE '!',
       'a_b' LIKE 'a#_b' ESCAPE '#',
       '100%' LIKE '%!%' ESCAPE '!',
       'ab' LIKE 'a%' ESCAPE '',
       'A%b' ILIKE 'a!%B' ESCAPE '!',
       NULL LIKE 'a' ESCAPE '!',
       'a' LIKE 'a' ESCAPE NULL;
SELECT 'a' LIKE 'a' ESCAPE '!!';

---

-- regexp_replace: first match, global, case-insensitive, classes
SELECT regexp_replace('foo bar foo', 'foo', 'X');
SELECT regexp_replace('foo bar foo', 'foo', 'X', 'g');
SELECT regexp_replace('abc123def456', '[0-9]+', '#', 'g');
SELECT regexp_replace('AbC', 'b', 'x', 'i');
SELECT regexp_replace('abc', 'x', 'y');
SELECT regexp_replace(NULL, 'a', 'b');
SELECT regexp_replace('a.b', 'a.b', 'Z');
SELECT regexp_replace('axb', '^a.*b$', 'Z');

---

-- substring(text FROM pattern) returns the match, or NULL
SELECT substring('foobar' FROM 'o.b');
SELECT substring('foobar' FROM 'x');
SELECT substring('foobar' FROM '^f.*');
SELECT substring(NULL FROM 'a');
SELECT substring('foobar' FROM NULL);
SELECT substring('AbC' FROM 'b');
SELECT substring('abc123' FROM '[0-9]+');

---

-- sign, roots, ln, factorial, width_bucket
SELECT sign(-4), sign(0), sign(4), sign(-1.5), sign(NULL);
SELECT sqrt(9), cbrt(8), ln(1);
SELECT factorial(5), factorial(0);
SELECT width_bucket(5, 0, 10, 5), width_bucket(0, 0, 10, 5), width_bucket(10, 0, 10, 5);

---

-- pi, degrees, radians, base-10 log, pg_typeof
SELECT pi();
SELECT degrees(0), radians(0), degrees(pi());
SELECT log(100), log(10), log(1000);
SELECT pg_typeof(1), pg_typeof(1.5), pg_typeof(true), pg_typeof(NULL);

---

-- NULLS FIRST / NULLS LAST is independent of ASC / DESC
CREATE TABLE ns (id int, v int);
INSERT INTO ns VALUES (1, NULL), (2, 1), (3, NULL), (4, 0);
SELECT id FROM ns ORDER BY v ASC NULLS FIRST, id;
SELECT id FROM ns ORDER BY v ASC NULLS LAST, id;
SELECT id FROM ns ORDER BY v DESC NULLS FIRST, id;
SELECT id FROM ns ORDER BY v DESC NULLS LAST, id;
SELECT id FROM ns ORDER BY v, id;
SELECT id FROM ns ORDER BY v DESC, id;

---

-- SQL-standard OFFSET / FETCH FIRST
SELECT g FROM generate_series(1, 5) s(g) ORDER BY g FETCH FIRST 2 ROWS ONLY;
SELECT g FROM generate_series(1, 5) s(g) ORDER BY g OFFSET 1 ROW FETCH NEXT 2 ROWS ONLY;
SELECT g FROM generate_series(1, 5) s(g) ORDER BY g OFFSET 2 ROWS;
SELECT g FROM generate_series(1, 5) s(g) ORDER BY g FETCH FIRST 1 ROW ONLY;

---

-- sin, cos, tan, exp, inverse trig, cot
SELECT sin(0), cos(0), tan(0), exp(0);
SELECT exp(1);
SELECT atan(0), asin(0), acos(1);
SELECT cot(0);

---

-- hyperbolic functions and atan2
SELECT sinh(0), cosh(0), tanh(0);
SELECT atan2(0, 1), atan2(1, 0), atan2(1, 1);
SELECT asinh(0), acosh(1), atanh(0);

---

-- regexp_count, regexp_like, regexp_substr, regexp_instr
SELECT regexp_count('abcabc', 'ab'), regexp_count('aaa', 'a');
SELECT regexp_like('abc', 'a.c'), regexp_like('abc', '^d');
SELECT regexp_substr('xx123yy', '[0-9]+'), regexp_substr('none', '[0-9]+');
SELECT regexp_instr('abcabc', 'b'), regexp_instr('abc', 'z');

---

-- SQL-standard TRIM
SELECT trim(both 'x' from 'xxaxx');
SELECT trim(leading 'x' from 'xxaxx');
SELECT trim(trailing 'x' from 'xxaxx');
SELECT trim('x' from 'xxaxx');
SELECT trim(both from '  a  ');
SELECT trim(leading from '  a');
SELECT trim(trailing from 'a  ');
SELECT trim(both 'xy' from 'xyax');

---

-- BETWEEN SYMMETRIC
SELECT 2 BETWEEN SYMMETRIC 3 AND 1;
SELECT 2 BETWEEN SYMMETRIC 1 AND 3;
SELECT 0 BETWEEN SYMMETRIC 1 AND 3;
SELECT 2 NOT BETWEEN SYMMETRIC 3 AND 1;
SELECT 0 NOT BETWEEN SYMMETRIC 1 AND 3;
SELECT 2 BETWEEN SYMMETRIC NULL AND 1;
SELECT 2 BETWEEN SYMMETRIC 1 AND NULL;
SELECT NULL BETWEEN SYMMETRIC 3 AND 1;
SELECT 5 BETWEEN SYMMETRIC NULL AND NULL;
SELECT 2 BETWEEN SYMMETRIC 2 AND 5;

---

-- integer bitwise operators
SELECT 5 & 3, 5 | 2, 5 # 1;
SELECT ~1, ~0;
SELECT 1 << 3, 8 >> 2;
SELECT 1 + 2 & 3, 1 & 2 + 3;
SELECT ~1 + 1, 1 + ~1;
SELECT 1 << 2 + 1, 1 + 2 << 3;
SELECT 5 & NULL;
SELECT (-2) & 7;

---

-- make_time and make_timestamp
SELECT make_time(1, 2, 3);
SELECT make_time(1, 2, 3.5);
SELECT make_time(0, 0, 0);
SELECT make_time(24, 0, 0);
SELECT make_timestamp(2020, 1, 2, 3, 4, 5);
SELECT make_timestamp(2020, 1, 2, 3, 4, 5.25);
SELECT make_timestamp(2020, 2, 29, 0, 0, 0);
SELECT make_time(1, 2, NULL);
SELECT make_time(1, 60, 0);

---

-- setseed makes random() repeatable; the seed must stay in [-1, 1]
SELECT setseed(0);
SELECT random(), random(), random();
SELECT setseed(0.5);
SELECT random();
SELECT setseed(-1);
SELECT random();
SELECT setseed(1.1);
SELECT setseed(NULL);

---

-- make_date builds a date or rejects a field that is out of range
SELECT make_date(2020, 1, 2);
SELECT make_date(2020, 2, 29);
SELECT make_date(2019, 2, 29);
SELECT make_date(2020, 13, 1);
SELECT make_date(2020, 1, 0);
SELECT make_date(NULL, 1, 1);

---

-- isfinite is false only for infinite timestamps
SELECT isfinite('2020-01-01'::timestamp),
       isfinite('infinity'::timestamp),
       isfinite('-infinity'::timestamp),
       isfinite(NULL::timestamp);

---

-- date plus an integer, and the number of days between two dates
SELECT '2020-01-31'::date + 1;
SELECT '2020-02-28'::date + 1;
SELECT '2020-02-28'::date + 2;
SELECT '2020-01-01'::date - 1;
SELECT '2020-03-01'::date - '2020-02-28'::date;
SELECT '2019-03-01'::date - '2019-02-28'::date;
SELECT 1 + '2020-01-31'::date;
SELECT NULL::date + 1;

---

-- jsonb -> and ->>
SELECT '{"a":1}'::jsonb -> 'a';
SELECT '{"a":1}'::jsonb ->> 'a';
SELECT '[10,20,30]'::jsonb -> 1;
SELECT '[10,20,30]'::jsonb ->> 0;
SELECT '{"a":{"b":2}}'::jsonb -> 'a' ->> 'b';
SELECT '{"a":null}'::jsonb -> 'a';
SELECT '{"a":null}'::jsonb ->> 'a';
SELECT '{"a":1}'::jsonb -> 'z';
SELECT '{"a":"hi"}'::jsonb ->> 'a';
SELECT '["x"]'::jsonb -> 1;

---

-- jsonb ?, ?|, and ?&
SELECT '{"a":1,"b":2}'::jsonb ? 'a';
SELECT '{"a":1}'::jsonb ? 'z';
SELECT '["a","b"]'::jsonb ? 'a';
SELECT '[1,2]'::jsonb ? '1';
SELECT '{"a":1,"b":2}'::jsonb ?| ARRAY['z','b'];
SELECT '{"a":1,"b":2}'::jsonb ?| ARRAY['z','y'];
SELECT '{"a":1,"b":2}'::jsonb ?& ARRAY['a','b'];
SELECT '{"a":1,"b":2}'::jsonb ?& ARRAY['a','z'];
SELECT '["x"]'::jsonb ?| ARRAY['x','y'];

---

-- jsonb concatenation and deletion
SELECT '{"a":1}'::jsonb || '{"b":2}'::jsonb;
SELECT '{"a":1,"c":3}'::jsonb || '{"a":9}'::jsonb;
SELECT '[1]'::jsonb || '[2,3]'::jsonb;
SELECT '[1]'::jsonb || '2'::jsonb;
SELECT '1'::jsonb || '[2]'::jsonb;
SELECT '{"a":1,"b":2}'::jsonb - 'a';
SELECT '{"a":1}'::jsonb - 'z';
SELECT '[10,20,30]'::jsonb - 1;
SELECT '[10,20,30]'::jsonb - 0;
SELECT '[10,20,30]'::jsonb - 5;

---

-- jsonb_set
SELECT jsonb_set('{"a":1}'::jsonb, '{a}', '9');
SELECT jsonb_set('{"a":{"b":1}}'::jsonb, '{a,b}', '2');
SELECT jsonb_set('{"a":1}'::jsonb, '{b}', '2');
SELECT jsonb_set('[10,20,30]'::jsonb, '{1}', '9');
SELECT jsonb_set('{"a":1}'::jsonb, '{b}', '2', false);
SELECT jsonb_set('{"a":1}'::jsonb, '{a,b}', '2');
SELECT jsonb_set('{"a":1}'::jsonb, '{a}', '"hi"');
SELECT jsonb_set('{"a":1}'::jsonb, '{}', '9');

---

-- jsonb_insert
SELECT jsonb_insert('{"a":1}'::jsonb, '{b}', '2');
SELECT jsonb_insert('[10,20,30]'::jsonb, '{1}', '15');
SELECT jsonb_insert('[10,20,30]'::jsonb, '{1}', '15', true);
SELECT jsonb_insert('{"a":{"b":1}}'::jsonb, '{a,c}', '3');
SELECT jsonb_insert('[10]'::jsonb, '{5}', '9');
SELECT jsonb_insert('{"a":1}'::jsonb, '{b}', '"x"');
SELECT jsonb_insert('{"a":1}'::jsonb, '{a}', '9');

---

-- jsonb_set_lax
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', NULL);
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', NULL, true, 'delete_key');
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', NULL, true, 'return_target');
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', NULL, true, 'use_json_null');
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{b}', '2');
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', '9', false);
SELECT jsonb_set_lax(NULL::jsonb, '{a}', '1');
SELECT jsonb_set_lax('{"a":1}'::jsonb, '{a}', NULL, true, 'raise_exception');

---

-- num_nulls and num_nonnulls
SELECT num_nulls(1, NULL, 2, NULL);
SELECT num_nonnulls(1, NULL, 2);
SELECT num_nulls(NULL);
SELECT num_nonnulls('a', NULL, 'b');
SELECT num_nulls(NULL, NULL);
SELECT num_nulls();
SELECT num_nonnulls();

---

-- jsonb_build_object and jsonb_build_array
SELECT jsonb_build_object('a', 1, 'b', 2);
SELECT jsonb_build_object('a', NULL);
SELECT jsonb_build_object('b', 2, 'a', 1);
SELECT jsonb_build_array(1, 2, NULL);
SELECT jsonb_build_object();
SELECT jsonb_build_array();
SELECT jsonb_build_object('a', 'hi', 'b', true);
SELECT jsonb_build_array('x', 2);

---

-- jsonb_extract_path and jsonb_extract_path_text
SELECT jsonb_extract_path('{"a":{"b":1}}'::jsonb, 'a', 'b');
SELECT jsonb_extract_path('{"a":{"b":1}}'::jsonb, 'a');
SELECT jsonb_extract_path_text('{"a":{"b":"hi"}}'::jsonb, 'a', 'b');
SELECT jsonb_extract_path('[10,20]'::jsonb, '1');
SELECT jsonb_extract_path('{"a":1}'::jsonb, 'z');
SELECT jsonb_extract_path_text('{"a":null}'::jsonb, 'a');
SELECT jsonb_extract_path('{"a":1}'::jsonb, 'a');

---

-- array_remove, array_replace, and array_position
SELECT array_remove(ARRAY[1,2,2,3], 2);
SELECT array_remove(ARRAY['a','b','a'], 'a');
SELECT array_replace(ARRAY[1,2,2,3], 2, 9);
SELECT array_replace(ARRAY[1,2], 5, 9);
SELECT array_position(ARRAY[1,2,2,3], 2);
SELECT array_position(ARRAY[1,2,2,3], 2, 3);
SELECT array_position(ARRAY[1,2], 9);
SELECT array_remove(ARRAY[1,NULL,1], NULL);

---

-- jsonb_strip_nulls
SELECT jsonb_strip_nulls('{"a":null,"b":1,"c":{"d":null,"e":2}}'::jsonb);
SELECT jsonb_strip_nulls('[1,null,{"a":null}]'::jsonb);
SELECT jsonb_strip_nulls('[1,null]'::jsonb, true);
SELECT jsonb_strip_nulls('[1,null]'::jsonb, false);
SELECT jsonb_strip_nulls(NULL::jsonb);
SELECT jsonb_strip_nulls('null'::jsonb);
SELECT jsonb_strip_nulls('{"a":null}'::jsonb);
SELECT jsonb_strip_nulls('[null,{"b":null,"c":[null,1]}]'::jsonb, true);

---

-- jsonb_pretty
SELECT jsonb_pretty('{"z":1,"a":{"d":2,"c":[true,null,"x"]}}'::jsonb);
SELECT jsonb_pretty('{"b":[],"a":{}}'::jsonb);
SELECT jsonb_pretty('[]'::jsonb);
SELECT jsonb_pretty('1'::jsonb);
SELECT jsonb_pretty('"a\\b\"c"'::jsonb);
SELECT jsonb_pretty(NULL::jsonb);

---

-- to_jsonb
SELECT to_jsonb(1);
SELECT to_jsonb(1.5::float8);
SELECT to_jsonb('hi'::text);
SELECT to_jsonb('a"b'::text);
SELECT to_jsonb(true);
SELECT to_jsonb(false);
SELECT to_jsonb(NULL::int);
SELECT to_jsonb('{"a":1}'::jsonb);
SELECT to_jsonb(ARRAY[1,2,NULL]);
SELECT to_jsonb(1.20::numeric);

---

-- jsonb_object
SELECT jsonb_object(ARRAY['a','1','b','2']);
SELECT jsonb_object(ARRAY['a','1'], ARRAY['x','y']);
SELECT jsonb_object(ARRAY['a', NULL]);
SELECT jsonb_object(ARRAY['b','1','a','2']);
SELECT jsonb_object(ARRAY['a','1','a','9']);
SELECT jsonb_object(ARRAY[]::text[]);
SELECT jsonb_object(NULL::text[]);
SELECT jsonb_object(ARRAY['a']);
SELECT jsonb_object(ARRAY['a','1'], ARRAY['x']);
SELECT jsonb_object(ARRAY[NULL,'a']::text[]);

---

-- jsonb containment @> and <@
SELECT '{"a":1,"b":2}'::jsonb @> '{"a":1}';
SELECT '{"a":1}'::jsonb @> '{"a":1,"b":2}';
SELECT '{"a":{"b":1,"c":2}}'::jsonb @> '{"a":{"b":1}}';
SELECT '[1,2,3]'::jsonb @> '[3,1]';
SELECT '[1,2]'::jsonb @> '[1,1]';
SELECT '5'::jsonb @> '5';
SELECT '"ab"'::jsonb @> '"a"';
SELECT '{"a":1}'::jsonb <@ '{"a":1,"b":2}';
SELECT NULL::jsonb @> '{"a":1}';
SELECT '{"a":[1,2]}'::jsonb @> '{"a":[1]}';

---

-- jsonb path deletion #-
SELECT '{"a":{"b":1,"c":2}}'::jsonb #- '{a,b}';
SELECT '{"a":1,"b":2}'::jsonb #- '{a}';
SELECT '{"a":1}'::jsonb #- '{z}';
SELECT '[10,20,30]'::jsonb #- '{1}';
SELECT '[10,20,30]'::jsonb #- '{0}';
SELECT '[10,20,30]'::jsonb #- '{5}';
SELECT '{"a":[1,2,3]}'::jsonb #- '{a,1}';
SELECT NULL::jsonb #- '{a}';
SELECT '{"a":1}'::jsonb #- NULL;
SELECT '[10,20,30]'::jsonb #- '{-1}';
SELECT '{"a":1}'::jsonb #- '{}';

---

-- jsonb path operators #> and #>>
SELECT '{"a":{"b":1}}'::jsonb #> '{a,b}';
SELECT '{"a":{"b":1}}'::jsonb #>> '{a,b}';
SELECT '[10,20,30]'::jsonb #> '{1}';
SELECT '[10,20,30]'::jsonb #>> '{0}';
SELECT '{"a":1}'::jsonb #> '{z}';
SELECT '{"a":null}'::jsonb #>> '{a}';
SELECT '{"a":null}'::jsonb #> '{a}';
SELECT NULL::jsonb #> '{a}';
SELECT '{"a":{"b":"hi"}}'::jsonb #>> '{a,b}';

---

-- date_part is the float form of EXTRACT
SELECT date_part('year', '2020-03-15 04:05:06'::timestamp);
SELECT date_part('month', '2020-03-15'::timestamp);
SELECT date_part('day', '2020-03-15'::timestamp);
SELECT date_part('hour', '2020-03-15 04:05:06'::timestamp);
SELECT date_part('epoch', '2020-01-01'::timestamp);
SELECT date_part('dow', '2020-01-05'::timestamp);
SELECT date_part(NULL, '2020-01-01'::timestamp);
SELECT date_part('year', NULL::timestamp);
SELECT date_part('nope', '2020-01-01'::timestamp);

---

-- array_append, array_prepend, and array_cat
SELECT array_append(ARRAY[1,2], 3);
SELECT array_prepend(0, ARRAY[1,2]);
SELECT array_cat(ARRAY[1,2], ARRAY[3]);
SELECT array_append(NULL::int[], 1);
SELECT array_prepend(1, NULL::int[]);
SELECT array_cat(NULL::int[], ARRAY[1,2]);
SELECT array_cat(ARRAY[1], NULL::int[]);
SELECT array_append(ARRAY[1,NULL], NULL);
SELECT array_cat(ARRAY['a'], ARRAY['b','c']);

---

-- numeric scale, min_scale, and trim_scale
SELECT scale(1.20);
SELECT scale(1.2);
SELECT scale(10::numeric);
SELECT scale(1.2300);
SELECT min_scale(1.2300);
SELECT min_scale(1.20);
SELECT trim_scale(1.2300);
SELECT trim_scale(1.20);
SELECT trim_scale(8.4100);
SELECT scale(NULL::numeric);
SELECT trim_scale(NULL::numeric);

---

-- array_fill and array_dims
SELECT array_fill(7, ARRAY[3]);
SELECT array_fill(NULL::int, ARRAY[2]);
SELECT array_fill('a'::text, ARRAY[2]);
SELECT array_fill(1, ARRAY[0]);
SELECT array_dims(ARRAY[1,2,3]);
SELECT array_dims(ARRAY[]::int[]);
SELECT array_dims(NULL::int[]);
SELECT array_fill(1, ARRAY[-1]);
